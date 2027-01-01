//! 两个真实节点之间的共享：一个下载并共享，另一个从它取数据。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::atomic::AtomicUsize;
use std::time::Instant;

use fluxdown_engine::peer_source::PeerFile;
use fluxlink_proto::ticket::PeerId;
use tokio::task::JoinHandle;

use super::*;
use crate::testing::{Cloud, Fixture, GROUP, LIMIT, URL, node, query, ticket};
use crate::{Conditions, Delivery, Node, Offer, PausedBy, Reported, UserLimits};

const ON: UserLimits = UserLimits {
    enabled: true,
    bytes_per_sec: 0,
    daily_bytes: 0,
};

struct Pair {
    fixture: Fixture,
    seeder: Node,
    seeder_cloud: Arc<Cloud>,
    leecher: Node,
    leecher_cloud: Arc<Cloud>,
}

impl Pair {
    async fn new(limits: UserLimits) -> Self {
        Self::after(limits, 0).await
    }

    /// `seeder` 刚从源站下载完文件，已经上报并公告。前 `lost` 次上报没有结果。
    async fn after(limits: UserLimits, lost: usize) -> Self {
        let fixture = Fixture::new(20);
        let seeder_cloud = Arc::new(Cloud {
            reported: Some(Reported {
                mapping: fixture.binding.mapping_id,
                active: true,
            }),
            lost_reports: AtomicUsize::new(lost),
            ..Cloud::default()
        });
        let leecher_cloud = Arc::new(Cloud::default());
        let seeder = node(&fixture, &seeder_cloud, 60);
        seeder.set_operator_rules(&serde_json::json!({ "version": 1, "role": "full" }));
        seeder.set_user_limits(limits);
        let leecher = node(&fixture, &leecher_cloud, 61);
        assert!(seeder.source().open(query(&fixture, URL)).await.is_none());
        seeder.source().completed(query(&fixture, URL), 0);
        seeder
            .source()
            .finished("t", &fixture.dir.path().join("source"));
        let announced = seeder_cloud.announced(|now| !now.items.is_empty()).await;
        assert_eq!(announced.items, [fixture.binding]);
        assert!(announced.sharing && announced.upload_bytes_per_sec > 0);
        Self {
            fixture,
            seeder,
            seeder_cloud,
            leecher,
            leecher_cloud,
        }
    }

    fn offer(&self, to: &Cloud, serial: u8) -> Offer {
        let announced = to.announcement.borrow().clone();
        Offer {
            ticket: ticket(
                self.leecher.id(),
                self.seeder.id(),
                self.fixture.binding,
                serial,
                90,
            ),
            endpoints: announced.map(|now| now.reach.endpoints).unwrap_or_default(),
            relayed: false,
            nat: None,
        }
    }

    fn deliver(&self, serial: u8) {
        let delivery = Delivery {
            cursor: serial.into(),
            offer: Some(self.offer(&self.leecher_cloud, serial)),
        };
        self.seeder_cloud.deliveries.lock().unwrap().push(delivery);
    }

    /// 撮合两边并等到连上。
    async fn connect(&self, serial: u8, deliver_first: bool) -> Arc<dyn PeerFile> {
        *self.leecher_cloud.binding.lock().unwrap() = Some(self.fixture.binding);
        let offer = self.offer(&self.seeder_cloud, serial);
        self.leecher_cloud.offers.lock().unwrap().push(offer);
        if deliver_first {
            self.deliver(serial);
        }
        let source = self.leecher.source();
        let file = source.open(query(&self.fixture, URL)).await.unwrap();
        tokio::time::timeout(LIMIT, async {
            while file.lanes() == 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the nodes connect");
        file
    }

    fn receipts(&self) -> JoinHandle<[(PeerId, u64, u64); 2]> {
        let (near, far) = (
            Arc::clone(&self.leecher_cloud),
            Arc::clone(&self.seeder_cloud),
        );
        tokio::spawn(async move {
            let one = |cloud: Arc<Cloud>| async move {
                let receipts = cloud.receipts(1).await;
                assert_eq!(receipts.len(), 1);
                let found = &receipts[0];
                (found.remote_peer, found.verified_bytes, found.sent_bytes)
            };
            [one(near).await, one(far).await]
        })
    }
}

#[tokio::test]
async fn a_finished_download_is_shared_and_both_ends_agree_on_the_bytes() {
    for deliver_first in [true, false] {
        let pair = Pair::new(ON).await;
        {
            let reports = pair.seeder_cloud.reports.lock().unwrap();
            assert_eq!(reports.len(), 1);
            assert_eq!(
                reports[0].root,
                pair.fixture.binding.content_id.blake3_root_hash
            );
            assert_eq!(reports[0].resource.file_name(), "a.iso");
        }
        let file = pair.connect(9, deliver_first).await;
        let total = pair.fixture.data.len() as u64;
        let block = file.read(0, total).await.unwrap();
        assert!(block.data()[..] == pair.fixture.data[..]);
        block.written();
        if !deliver_first {
            // 直接连上来的票据随后才出现在收件箱里：不再记一次账。
            pair.deliver(9);
            tokio::time::sleep(Duration::from_millis(300)).await;
        }
        assert!(
            file.verify(&pair.fixture.dir.path().join("source"), total)
                .await
                .unwrap()
        );
        drop(file);
        let [near, far] = pair.receipts().await.unwrap();
        assert_eq!(near, (pair.seeder.id(), total, 0));
        assert_eq!(far, (pair.leecher.id(), 0, total));
    }
}

#[tokio::test]
async fn pausing_stops_a_running_upload_and_says_why() {
    let pair = Pair::new(ON).await;
    let file = pair.connect(9, true).await;
    assert!(file.read(0, GROUP).await.is_ok());
    pair.seeder.set_conditions(Conditions {
        metered: Some(true),
        ..Conditions::default()
    });
    let started = Instant::now();
    let paused = pair
        .seeder_cloud
        .announced(|now| now.paused_by.is_some())
        .await;
    assert_eq!(paused.paused_by, Some(PausedBy::Metered));
    assert_eq!((paused.upload_bytes_per_sec, paused.items.len()), (0, 0));
    assert!(file.read(GROUP, GROUP).await.is_err());
    assert!(
        started.elapsed() < Duration::from_secs(3),
        "拒绝而不是不理睬"
    );
}

#[tokio::test]
async fn rejection_stops_an_open_upload_without_waiting_for_the_next_disk_poll() -> io::Result<()> {
    let pair = Pair::new(ON).await;
    let file = pair.connect(9, true).await;
    assert!(file.read(0, GROUP).await.is_ok());
    let binding = pair.fixture.binding;
    let inner = &pair.seeder.inner;
    inner.sharing.shelf.reject(&[binding.mapping_id])?;
    assert!(offered(inner, binding).await.is_none());
    let read = tokio::time::timeout(Duration::from_secs(3), file.read(GROUP, GROUP)).await?;
    assert!(read.is_err());
    Ok(())
}

#[tokio::test]
async fn other_files_do_not_interrupt_an_accepted_range_request()
-> Result<(), Box<dyn std::error::Error>> {
    use fluxlink_proto::registry::StreamKind;
    use fluxlink_xfer::RangeRequest;

    let pair = Pair::new(ON).await;
    let shelf = &pair.seeder.inner.sharing.shelf;
    let other = Fixture::new(1);
    let binding = ContentBinding {
        mapping_id: [7; 16],
        ..other.binding
    };
    let resource = crate::Resource::admit(&query(&other, "https://example.com/b.iso"))
        .ok_or("second resource")?;
    let draft = shelf.draft(other.dir.path().join("source"), resource, Some(binding))?;
    let built = draft.build(&|| true)?;

    let peer = &pair.fixture.local;
    let remote = pair.seeder.id();
    let address = pair.seeder.inner.sharing.reach.borrow().endpoints[0];
    let ticket = ticket(peer.id, remote, pair.fixture.binding, 9, 90);
    let session =
        tokio::time::timeout(LIMIT, peer.endpoint.connect(address, remote, ticket)).await??;
    let content = session.content()?;
    let request = RangeRequest {
        content_id: pair.fixture.binding.content_id,
        start_group: 0,
        group_count: 1,
        omit_proof: false,
    };
    let expected = pair.fixture.seed.encode(&request)?;
    let wire = request.encode();
    let open = || content.open_bi(StreamKind::Range, &wire);
    // 后开的流已收到应答时，前两个流已被接收，但还在等请求的 FIN。
    let mut kept = open().await?;
    let mut revoked = open().await?;
    let mut barrier = open().await?;
    barrier.finish()?;
    assert_eq!(barrier.read_to_end(expected.len()).await?, expected);

    shelf.add(built, &|| true)?;
    shelf.reject(&[binding.mapping_id])?;
    kept.finish()?;
    let reply = tokio::time::timeout(LIMIT, kept.read_to_end(expected.len())).await??;
    assert_eq!(reply, expected);

    shelf.reject(&[pair.fixture.binding.mapping_id])?;
    let result = tokio::time::timeout(Duration::from_secs(3), async {
        revoked.finish()?;
        revoked.read_to_end(expected.len()).await
    })
    .await?;
    assert!(result.is_err());
    Ok(())
}

#[test]
fn opening_a_file_rechecks_its_own_retention_after_disk_access()
-> Result<(), Box<dyn std::error::Error>> {
    use futures_util::FutureExt;

    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .max_blocking_threads(1)
        .build()?
        .block_on(async {
            let pair = Pair::new(ON).await;
            let (release, wait) = std::sync::mpsc::channel::<()>();
            let blocked = tokio::task::spawn_blocking(move || wait.recv());
            let mut opening = std::pin::pin!(offered(&pair.seeder.inner, pair.fixture.binding));
            assert!(opening.as_mut().now_or_never().is_none());
            pair.seeder.set_operator_rules(&serde_json::json!({
                "version": 1, "role": "full", "transfer": {"maxCacheAgeSecs": 3600}
            }));
            release.send(())?;
            blocked.await??;
            assert!(opening.await.is_some());
            Ok(())
        })
}

#[tokio::test]
async fn the_daily_limit_ends_uploads_for_the_day() {
    let pair = Pair::new(UserLimits {
        daily_bytes: 5 * GROUP,
        ..ON
    })
    .await;
    let file = pair.connect(9, true).await;
    assert!(file.read(0, 6 * GROUP).await.is_ok());
    let paused = pair
        .seeder_cloud
        .announced(|now| now.paused_by.is_some())
        .await;
    assert_eq!(paused.paused_by, Some(PausedBy::DailyLimit));
    assert!(file.read(0, GROUP).await.is_err());
}

#[tokio::test]
async fn a_new_speed_limit_is_announced_at_once() {
    let pair = Pair::new(ON).await;
    pair.seeder.set_user_limits(UserLimits {
        bytes_per_sec: 600_000,
        ..ON
    });
    let announced = pair
        .seeder_cloud
        .announced(|now| now.upload_bytes_per_sec == 600_000)
        .await;
    assert_eq!(announced.items, [pair.fixture.binding]);
}

#[tokio::test]
async fn turning_sharing_off_withdraws_the_announcement_and_uploads_nothing() {
    let pair = Pair::new(ON).await;
    pair.seeder.set_user_limits(UserLimits::default());
    let mut announcement = pair.seeder_cloud.announcement.subscribe();
    let gone = announcement.wait_for(Option::is_none);
    assert!(tokio::time::timeout(LIMIT, gone).await.is_ok());
    // 关闭之后完成的下载不建立索引，也不上报。
    assert!(
        pair.seeder
            .source()
            .open(query(&pair.fixture, URL))
            .await
            .is_none()
    );
    pair.seeder
        .source()
        .completed(crate::testing::query(&pair.fixture, URL), 0);
    pair.seeder
        .source()
        .finished("t", &pair.fixture.dir.path().join("source"));
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(pair.seeder_cloud.reports.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn forgetting_the_files_ends_a_running_upload_and_empties_the_announcement() {
    let pair = Pair::new(ON).await;
    let file = pair.connect(9, true).await;
    assert!(file.read(0, GROUP).await.is_ok());
    pair.seeder.forget_files().unwrap();
    let empty = pair
        .seeder_cloud
        .announced(|now| now.items.is_empty())
        .await;
    assert!(empty.sharing);
    assert!(file.read(GROUP, GROUP).await.is_err());
}

#[tokio::test]
async fn a_damaged_index_is_no_longer_announced() {
    let pair = Pair::new(ON).await;
    let index = pair.fixture.dir.path().join("60").join("index");
    for entry in std::fs::read_dir(index).unwrap() {
        let path = entry.unwrap().path();
        let len = std::fs::metadata(&path).unwrap().len();
        std::fs::write(&path, vec![0; usize::try_from(len).unwrap()]).unwrap();
    }
    let file = pair.connect(9, true).await;
    assert!(file.read(0, GROUP).await.is_err());
    pair.seeder_cloud
        .announced(|now| now.items.is_empty())
        .await;
}

#[tokio::test]
async fn a_ticket_nobody_used_is_answered_for_on_shutdown() {
    let pair = Pair::new(ON).await;
    let mut offer = pair.offer(&pair.leecher_cloud, 9);
    offer.endpoints.clear();
    let delivery = Delivery {
        cursor: 1,
        offer: Some(offer),
    };
    pair.seeder_cloud.deliveries.lock().unwrap().push(delivery);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(pair.seeder_cloud.receipts.lock().unwrap().is_empty());
    pair.seeder.shutdown(LIMIT).await;
    let receipts = pair.seeder_cloud.receipts.lock().unwrap();
    assert_eq!(receipts.len(), 1);
    assert_eq!(receipts[0].terminal_code.as_deref(), Some("OK_UNUSED"));
}

#[tokio::test]
async fn an_announcement_whose_answer_was_lost_is_still_withdrawn() {
    let pair = Pair::new(ON).await;
    pair.seeder.shutdown(LIMIT).await;
    let cloud = Arc::new(Cloud::default());
    cloud.mute.store(true, Ordering::Relaxed);
    let node = node(&pair.fixture, &cloud, 60);
    node.set_operator_rules(&serde_json::json!({ "version": 1, "role": "full" }));
    node.set_user_limits(ON);
    cloud.announced(|now| now.sharing).await;
    node.set_user_limits(UserLimits::default());
    let mut announcement = cloud.announcement.subscribe();
    let gone = announcement.wait_for(Option::is_none);
    assert!(tokio::time::timeout(LIMIT, gone).await.is_ok());
}

#[tokio::test]
async fn a_report_that_got_no_answer_is_sent_again() {
    let pair = Pair::after(ON, 1).await;
    assert_eq!(pair.seeder_cloud.reports.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_download_faster_than_the_lookup_is_shared() {
    let fixture = Fixture::new(3);
    let cloud = Arc::new(Cloud {
        reported: Some(Reported {
            mapping: fixture.binding.mapping_id,
            active: true,
        }),
        binding: Mutex::new(Some(fixture.binding)),
        delay: Duration::from_millis(300),
        ..Cloud::default()
    });
    let node = node(&fixture, &cloud, 60);
    node.set_operator_rules(&serde_json::json!({ "version": 1, "role": "full" }));
    node.set_user_limits(ON);
    let source = node.source();
    let query = query(&fixture, URL);
    let opening = tokio::spawn(async move { source.open(query).await.is_some() });
    while cloud.lookups.lock().unwrap().is_empty() {
        tokio::task::yield_now().await;
    }
    node.source()
        .completed(crate::testing::query(&fixture, URL), 0);
    node.source()
        .finished("t", &fixture.dir.path().join("source"));
    assert!(!opening.await.unwrap(), "已经完成的下载不再找对端");
    let announced = cloud.announced(|now| !now.items.is_empty()).await;
    assert_eq!(announced.items, [fixture.binding]);
    // 全部字节来自源站，因此可以作为佐证上报。
    assert_eq!(cloud.reports.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn a_control_plane_that_forgot_the_node_is_told_again() {
    let pair = Pair::new(ON).await;
    let cloud = &pair.seeder_cloud;
    cloud.announcement.send_replace(None);
    cloud.forgotten.store(true, Ordering::Relaxed);
    cloud.announced(|now| !now.items.is_empty()).await;
}

#[tokio::test]
async fn idle_renewals_do_not_extend_the_file_check_or_authorize_uploads()
-> Result<(), Box<dyn std::error::Error>> {
    let pair = Pair::new(ON).await;
    let inner = &pair.seeder.inner;
    let mut verified = None;
    let first = announcement(inner, Status::Open, &mut verified, Instant::now())
        .await
        .ok_or("initial announcement")?;
    assert_eq!(first.items, [pair.fixture.binding]);
    let checked = verified.as_ref().ok_or("verified files")?.checked;
    for tick in 1..12 {
        let files = verified.as_ref().ok_or("lost verification")?;
        assert!(files.reusable(&inner.sharing, checked + REANNOUNCE * tick));
        let next = announcement(
            inner,
            Status::Open,
            &mut verified,
            checked + REANNOUNCE * tick,
        )
        .await
        .ok_or("renewal")?;
        assert_eq!(next.items, first.items);
        assert_eq!(verified.as_ref().map(|files| files.checked), Some(checked));
    }
    let files = verified.as_ref().ok_or("verified files")?;
    assert!(!files.reusable(&inner.sharing, checked + VERIFY_FILES));
    std::fs::remove_file(pair.fixture.dir.path().join("source"))?;
    assert!(offered(inner, pair.fixture.binding).await.is_none());
    let expired = announcement(inner, Status::Open, &mut verified, checked + VERIFY_FILES).await;
    assert!(expired.is_none_or(|offer| offer.items.is_empty()));
    assert!(inner.sharing.shelf.locate(pair.fixture.binding).is_none());
    Ok(())
}

#[tokio::test]
async fn renewed_files_must_belong_to_the_current_sharing_epoch_and_shelf()
-> Result<(), Box<dyn std::error::Error>> {
    let pair = Pair::new(ON).await;
    let inner = &pair.seeder.inner;
    let mut verified = None;
    announcement(inner, Status::Open, &mut verified, Instant::now())
        .await
        .ok_or("initial announcement")?;
    let files = verified.as_ref().ok_or("verified files")?;
    assert!(files.reusable(&inner.sharing, Instant::now()));
    inner.sharing.abandon();
    assert!(!files.reusable(&inner.sharing, Instant::now()));
    announcement(inner, Status::Open, &mut verified, Instant::now())
        .await
        .ok_or("rechecked announcement")?;
    let files = verified.as_ref().ok_or("rechecked files")?;
    inner
        .sharing
        .shelf
        .reject(&[pair.fixture.binding.mapping_id])?;
    assert!(!files.reusable(&inner.sharing, Instant::now()));
    let now = announcement(inner, Status::Open, &mut verified, Instant::now())
        .await
        .ok_or("after rejection")?;
    assert!(now.items.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_disk_without_an_answer_only_hides_its_own_files() {
    let pair = Pair::new(ON).await;
    let (release, released) = std::sync::mpsc::channel::<()>();
    let dir = pair.fixture.dir.path();
    let stuck = disk::access(dir, move || released.recv().is_err()).await;
    assert_eq!(stuck, None);
    pair.seeder.inner.sharing.stale.notify_one();
    let without = pair.seeder_cloud.announced(|now| now.items.is_empty());
    assert!(without.await.sharing);

    drop(release);
    while disk::access(dir, || ()).await.is_none() {
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
    pair.seeder.inner.sharing.stale.notify_one();
    let again = pair.seeder_cloud.announced(|now| !now.items.is_empty());
    assert_eq!(again.await.items, [pair.fixture.binding]);
}

/// 打开一个没有写入方的管道会一直等，与断开的网络磁盘相同。丢弃时让读取返回，运行时才能结束。
#[cfg(unix)]
struct Pipes([PathBuf; 4]);

#[cfg(unix)]
impl Drop for Pipes {
    fn drop(&mut self) {
        // 读写方式打开不必等对方。先删掉名字，之后不会再有人打开。
        let mut open = std::fs::OpenOptions::new();
        let open = open.read(true).write(true);
        let held = self.0.each_ref().map(|pipe| open.open(pipe));
        for pipe in &self.0 {
            let _gone = std::fs::remove_file(pipe).is_ok();
        }
        drop(held);
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_node_closes_while_a_file_cannot_be_read() {
    let pair = Pair::new(ON).await;
    let away = pair.fixture.dir.path().join("away");
    std::fs::create_dir(&away).unwrap();
    let source = pair.seeder.source();
    let pipes = Pipes([1, 2, 3, 4].map(|n| away.join(n.to_string())));
    for (n, pipe) in pipes.0.iter().enumerate() {
        let made = std::process::Command::new("mkfifo").arg(pipe).status();
        assert!(made.unwrap().success());
        let mut other = query(&pair.fixture, URL);
        other.task_id = format!("stuck {n}");
        assert!(source.open(other.clone()).await.is_none());
        let id = other.task_id.clone();
        source.completed(other, 0);
        source.finished(&id, pipe);
    }
    tokio::time::sleep(Duration::from_millis(100)).await;

    // 其他目录的文件只等一次，不论那里有几个文件。
    let started = Instant::now();
    pair.seeder.forget_files().unwrap();
    pair.seeder_cloud
        .announced(|now| now.items.is_empty())
        .await;
    assert!(source.open(query(&pair.fixture, URL)).await.is_none());
    source.completed(query(&pair.fixture, URL), 0);
    source.finished("t", &pair.fixture.dir.path().join("source"));
    pair.seeder_cloud
        .announced(|now| !now.items.is_empty())
        .await;
    assert!(started.elapsed() < STALLED * 2);
    drop(source);

    let left = Arc::downgrade(&pair.seeder.inner);
    pair.seeder.shutdown(LIMIT).await;
    drop(pair.seeder);
    tokio::time::timeout(LIMIT, async {
        while left.strong_count() > 0 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("nothing keeps the node");
}
