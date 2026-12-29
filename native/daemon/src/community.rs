//! 社区加速数据面的装配口。
//!
//! 数据面经 [`CommunityFactory`] 注入，`fluxdownd` 用 [`factory`] 给出的（`community` 特性）。没有
//! 注入时下载主链路不变，`daemon.community.*` 答 `unsupported`。数据面自己没有凭据，发往 FluxCloud 的请求排进
//! [`CommunityCalls`]，由 agent 取走代发。

#[cfg(feature = "community")]
mod plane;
#[cfg(all(feature = "community", debug_assertions))]
mod rehearsal;

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use fluxdown_engine::peer_source::PeerSource;
use fluxdown_protocol::{
    COMMUNITY_CALLS_WAIT_SECS, CommunityAnswerDto, CommunityCallDto, CommunityFileDto,
    CommunitySessionDto, RpcErrorObject,
};
use tokio::sync::{Notify, oneshot};

/// 控制面自己的等待时间之外，留给 agent 取走、发送与送回的时间。
const CALL_MARGIN: Duration = Duration::from_secs(20);

#[async_trait]
pub trait CommunityPlane: Send + Sync {
    /// 装配给引擎的数据源，换账号后仍然有效。
    fn source(&self) -> Arc<dyn PeerSource>;

    /// 换成这个账号与设置。`None` = 没有登录：结束会话并送出回执后返回。
    async fn configure(&self, session: Option<CommunitySessionDto>);

    /// 这个账号最近含有社区数据的下载，新的在前。
    async fn received(&self, user_id: &str) -> std::io::Result<Vec<CommunityFileDto>>;

    /// 账号已经注销：结束它的会话，并删除它在本机的一切。
    async fn forget(&self, user_id: &str) -> std::io::Result<()>;
}

pub struct CommunityHost {
    /// 数据面专用的目录，不一定存在。
    pub dir: PathBuf,
    pub calls: Arc<CommunityCalls>,
}

pub type CommunityFactory = Box<dyn FnOnce(CommunityHost) -> Arc<dyn CommunityPlane> + Send>;

/// `fluxdownd` 的数据面；没有编译 `community` 特性时为 `None`。
#[cfg(feature = "community")]
pub(crate) fn factory() -> Result<Option<CommunityFactory>, plane::SetupError> {
    #[cfg(debug_assertions)]
    {
        let setup = rehearsal::setup()?;
        if let Some(origin) = rehearsal::Origin::from_env() {
            return Ok(Some(Box::new(|host| {
                let plane = plane::Plane::new(setup, host);
                Arc::new(rehearsal::Rehearsal { plane, origin })
            })));
        }
        Ok(Some(Box::new(|host| {
            Arc::new(plane::Plane::new(setup, host))
        })))
    }
    #[cfg(not(debug_assertions))]
    {
        let setup = plane::Setup::production()?;
        Ok(Some(Box::new(|host| {
            Arc::new(plane::Plane::new(setup, host))
        })))
    }
}

#[cfg(not(feature = "community"))]
pub(crate) fn factory() -> Result<Option<CommunityFactory>, std::convert::Infallible> {
    Ok(None)
}

#[derive(Default)]
struct Book {
    last_id: u64,
    waiting: VecDeque<CommunityCallDto>,
    asked: HashMap<u64, oneshot::Sender<Option<CommunityAnswerDto>>>,
    closed: bool,
}

/// 等 agent 代发的控制面请求。
#[derive(Default)]
pub struct CommunityCalls {
    book: Mutex<Book>,
    ready: Notify,
}

/// 不再等待时撤下请求，无论原因。
struct Asked<'a>(&'a CommunityCalls, u64);

impl Drop for Asked<'_> {
    fn drop(&mut self) {
        let mut book = self.0.book();
        book.asked.remove(&self.1);
        book.waiting.retain(|call| call.id != self.1);
    }
}

impl CommunityCalls {
    fn book(&self) -> MutexGuard<'_, Book> {
        self.book.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 经 agent 发出一个请求，`call.id` 由这里指定。`None` = 没有得到应答。
    pub async fn send(&self, mut call: CommunityCallDto) -> Option<CommunityAnswerDto> {
        let limit = Duration::from_secs(call.wait_secs) + CALL_MARGIN;
        let (reply, answer) = oneshot::channel();
        let _asked = {
            let mut book = self.book();
            if book.closed {
                return None;
            }
            book.last_id += 1;
            call.id = book.last_id;
            let id = call.id;
            book.asked.insert(id, reply);
            book.waiting.push_back(call);
            Asked(self, id)
        };
        self.ready.notify_one();
        tokio::time::timeout(limit, answer).await.ok()?.ok()?
    }

    /// 取走全部等待的请求；没有时等待一段时间。
    pub(crate) async fn take(&self) -> Vec<CommunityCallDto> {
        let some = async {
            loop {
                let calls: Vec<_> = self.book().waiting.drain(..).collect();
                if !calls.is_empty() {
                    return calls;
                }
                self.ready.notified().await;
            }
        };
        let limit = Duration::from_secs(COMMUNITY_CALLS_WAIT_SECS);
        tokio::time::timeout(limit, some).await.unwrap_or_default()
    }

    pub(crate) fn answer(&self, id: u64, answer: Option<CommunityAnswerDto>) {
        if let Some(reply) = self.book().asked.remove(&id)
            && reply.send(answer).is_err()
        {
            tracing::debug!("a community call was answered after it was given up");
        }
    }

    /// 停机：agent 已经断开，之后的请求立即以「没有应答」结束。
    fn close(&self) {
        let mut book = self.book();
        book.closed = true;
        book.waiting.clear();
        book.asked.clear();
    }
}

/// 已经注入的数据面。
#[derive(Clone)]
pub(crate) struct Community {
    pub(crate) calls: Arc<CommunityCalls>,
    plane: Arc<dyn CommunityPlane>,
}

impl Community {
    pub(crate) fn new(factory: CommunityFactory, dir: PathBuf) -> Self {
        let calls = Arc::<CommunityCalls>::default();
        let plane = factory(CommunityHost {
            dir,
            calls: calls.clone(),
        });
        Self { calls, plane }
    }

    pub(crate) fn source(&self) -> Arc<dyn PeerSource> {
        self.plane.source()
    }

    /// 连接断开会丢弃 RPC 的 future，换账号不能因此停在半途。
    pub(crate) async fn configure(
        &self,
        session: Option<CommunitySessionDto>,
        forget: Vec<String>,
    ) -> Result<(), RpcErrorObject> {
        let plane = self.plane.clone();
        let configured = tokio::spawn(async move {
            plane.configure(session).await;
            for user_id in forget {
                plane.forget(&user_id).await?;
            }
            std::io::Result::Ok(())
        });
        let failed = match configured.await {
            Ok(Ok(())) => return Ok(()),
            Ok(Err(error)) => format!("{error:#}"),
            Err(error) => format!("{error:#}"),
        };
        tracing::error!(error = failed, "configuring the community failed");
        Err(crate::service::internal_error(failed))
    }

    pub(crate) async fn received(
        &self,
        user_id: &str,
    ) -> Result<Vec<CommunityFileDto>, RpcErrorObject> {
        let files = self.plane.received(user_id).await;
        files.map_err(|error| crate::service::internal_error(format!("{error:#}")))
    }

    /// 没有送出的回执已在磁盘上，下次启动补交。
    pub(crate) async fn shutdown(&self) {
        self.calls.close();
        // 失败已经记入日志，停机继续。
        if self.configure(None, Vec::new()).await.is_err() {
            tracing::warn!("the community did not stop cleanly");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(path: &str) -> CommunityCallDto {
        CommunityCallDto {
            id: 0,
            user_id: "u1".to_owned(),
            method: "GET".to_owned(),
            path: path.to_owned(),
            query: Vec::new(),
            body: None,
            signed_in: true,
            wait_secs: 0,
        }
    }

    #[tokio::test]
    async fn each_answer_reaches_the_call_it_belongs_to() {
        let calls = CommunityCalls::default();
        let ok = |body: &str| CommunityAnswerDto {
            status: 200,
            body_b64: body.to_owned(),
        };
        let serve = async {
            let mut taken = Vec::new();
            while taken.len() < 2 {
                taken.extend(calls.take().await);
            }
            for call in taken.iter().rev() {
                calls.answer(call.id, Some(ok(&call.path)));
            }
        };
        let (first, second, ()) = tokio::join!(calls.send(call("a")), calls.send(call("b")), serve);
        assert_eq!((first, second), (Some(ok("a")), Some(ok("b"))));
    }

    #[tokio::test(start_paused = true)]
    async fn unanswered_and_abandoned_calls_leave_nothing_behind() {
        let calls = CommunityCalls::default();
        assert_eq!(calls.send(call("nobody")).await, None);
        assert!(calls.take().await.is_empty());
        let taken = async { calls.take().await };
        let (answer, taken) = tokio::join!(calls.send(call("lost")), taken);
        assert_eq!((answer, taken.len()), (None, 1));
        assert!(calls.book().asked.is_empty());
        calls.answer(taken[0].id, None);
    }

    #[tokio::test]
    async fn closing_ends_waiting_calls_and_refuses_new_ones() {
        let calls = CommunityCalls::default();
        let close = async {
            assert_eq!(calls.take().await.len(), 1);
            calls.close();
        };
        assert_eq!(tokio::join!(calls.send(call("a")), close).0, None);
        assert_eq!(calls.send(call("b")).await, None);
    }
}
