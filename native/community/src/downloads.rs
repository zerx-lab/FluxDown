//! 进行中的下载：开始时得知、完成时才用得上的事实。
//!
//! 快的下载在查询有结果、甚至节点打开之前就已完成，因此一开始就登记，查到的随后补上。

use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use fluxdown_engine::peer_source::PeerQuery;
use fluxlink_proto::ticket::ContentBinding;

use crate::reports::Outcome;
use crate::{Resource, unix_now};

/// 记住这么多个下载；取消的下载没有通知，靠它淘汰。
const MOST: usize = 256;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Download {
    pub(crate) resource: Resource,
    /// 查到的同一个文件。有它时，部分字节可能来自对端。
    pub(crate) known: Option<ContentBinding>,
    /// 引擎确认过全部字节，并且完成时仍是公开的资源。
    complete: bool,
    started_at: i64,
    started: Instant,
}

/// 由服务持有，节点重开时不丢。
#[derive(Default)]
pub struct Downloads(Mutex<Vec<(String, Download)>>);

impl Downloads {
    fn list(&self) -> MutexGuard<'_, Vec<(String, Download)>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn put(&self, task_id: &str, resource: &Resource, complete: bool) {
        let mut list = self.list();
        let at = list.iter().position(|(id, _)| id == task_id);
        // 同一个资源重新开始时，保留之前查到的。
        let earlier = at
            .map(|at| list.remove(at).1)
            .filter(|earlier| earlier.resource == *resource);
        let download = earlier.map_or_else(
            || Download {
                resource: resource.clone(),
                known: None,
                complete,
                started_at: unix_now(),
                started: Instant::now(),
            },
            |earlier| Download {
                complete,
                ..earlier
            },
        );
        list.push((task_id.to_owned(), download));
        let excess = list.len().saturating_sub(MOST);
        list.drain(..excess);
    }

    pub(crate) fn begin(&self, task_id: &str, resource: &Resource) {
        self.put(task_id, resource, false);
    }

    /// 引擎的完成通知。途中发现不公开的不再共享；含有对端数据、却不知道是哪个文件的也不，
    /// 否则会当作全部来自源站上报（FLH-CONTENT-09）。换过账号的下载就是这样。
    pub(crate) fn complete(&self, query: &PeerQuery, peer_bytes: u64) {
        if let Some(resource) = Resource::admit(query) {
            self.put(&query.task_id, &resource, true);
            if peer_bytes == 0 {
                return;
            }
        }
        let known = |download: &Download| download.complete && download.known.is_some();
        self.list()
            .retain(|(id, download)| *id != query.task_id || known(download));
    }

    /// 查询命中。`false` = 下载已经完成，不再需要对端。
    pub(crate) fn recognise(&self, task_id: &str, found: ContentBinding) -> bool {
        let mut list = self.list();
        let download = list.iter_mut().find(|(id, _)| id == task_id);
        download.is_some_and(|(_, download)| {
            download.known = Some(found);
            !download.complete
        })
    }

    /// 整个文件核对之后要上报的结果；`root` 为 `None` 表示与 `used` 不一致。
    pub(crate) fn outcome(
        &self,
        task_id: &str,
        used: &ContentBinding,
        root: Option<[u8; 32]>,
        peer_bytes: u64,
    ) -> Option<Outcome> {
        let mut id = [0; 16];
        getrandom::fill(&mut id).ok()?;
        let list = self.list();
        let (_, download) = list.iter().find(|(id, _)| id == task_id)?;
        // 单调时钟在电脑睡眠时可能不走，墙上时钟可能被调回，取较大的一个。
        let wall = unix_now().saturating_sub(download.started_at);
        let wall = Duration::from_secs(u64::try_from(wall).unwrap_or(0));
        let elapsed = download.started.elapsed().max(wall).as_millis();
        Some(Outcome {
            id,
            resource: download.resource.clone(),
            mapping: used.mapping_id,
            root,
            peer_bytes: peer_bytes.min(download.resource.total_bytes()),
            started_at: download.started_at,
            duration_ms: u64::try_from(elapsed).unwrap_or(u64::MAX),
        })
    }

    pub(crate) fn is_running(&self, task_id: &str) -> bool {
        let list = self.list();
        list.iter()
            .any(|(id, download)| id == task_id && !download.complete)
    }

    /// 文件已经改成最终的名字。没有收到完成通知的不能共享。
    pub(crate) fn take(&self, task_id: &str) -> Option<Download> {
        let mut list = self.list();
        let at = list.iter().position(|(id, _)| id == task_id)?;
        Some(list.remove(at).1).filter(|download| download.complete)
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use fluxdown_engine::peer_source::OriginHop;

    use super::*;
    use crate::testing::{Fixture, URL, query};

    #[tokio::test]
    async fn only_a_completed_public_download_is_shared() {
        let fixture = Fixture::new(1);
        let downloads = Downloads::default();
        let public = query(&fixture, URL);
        let resource = Resource::admit(&public).unwrap();

        downloads.begin("t", &resource);
        assert!(downloads.is_running("t"));
        assert_eq!(downloads.take("t"), None, "没有完成通知");

        downloads.begin("t", &resource);
        assert!(downloads.recognise("t", fixture.binding));
        downloads.complete(&public, 0);
        assert!(!downloads.is_running("t"));
        assert!(!downloads.recognise("t", fixture.binding), "不再需要对端");
        assert_eq!(downloads.take("t").unwrap().known, Some(fixture.binding));

        // 开始之后才跳转到内网。
        downloads.begin("t", &resource);
        let mut moved = public;
        moved.route.push(OriginHop {
            url: "http://files.corp.example/a.iso".into(),
            address: Some([10, 0, 0, 1].into()),
        });
        downloads.complete(&moved, 0);
        assert_eq!(downloads.take("t"), None);
    }
    #[tokio::test]
    async fn peer_data_of_an_unknown_file_is_never_shared_as_origin_only() {
        let fixture = Fixture::new(1);
        let downloads = Downloads::default();
        let public = query(&fixture, URL);
        downloads.complete(&public, 5);
        assert_eq!(downloads.take("t"), None);
        downloads.begin("t", &Resource::admit(&public).unwrap());
        assert!(downloads.recognise("t", fixture.binding));
        downloads.complete(&public, 5);
        assert_eq!(downloads.take("t").unwrap().known, Some(fixture.binding));
    }

    #[tokio::test]
    async fn the_duration_includes_the_time_asleep() {
        let fixture = Fixture::new(1);
        let downloads = Downloads::default();
        let resource = Resource::admit(&query(&fixture, URL)).unwrap();
        downloads.begin("t", &resource);
        downloads.list()[0].1.started_at -= 7200;
        let outcome = downloads.outcome("t", &fixture.binding, None, 0).unwrap();
        assert!(outcome.duration_ms >= 7_200_000);
    }
}
