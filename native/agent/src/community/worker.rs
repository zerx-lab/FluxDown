//! 让 daemon 的数据面跟上账号、同意与本机状态，并代发它的控制面请求。

use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxdown_protocol::{
    ApplicationErrorCode, CommunityAnswerDto, CommunityAnswerParams, CommunityCallDto,
    CommunityCallsDto, CommunityConfigureParams, CommunitySessionDto, RpcErrorData, method,
};
use serde_json::Value;
use tokio::sync::watch;
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::CommunityService;
use crate::daemon_client::DaemonClient;

/// 加速资格多久重新读一次；控制面撮合时另外核对，这里只避免无谓的查询。
const ACCOUNT_EVERY: Duration = Duration::from_secs(30 * 60);
const ACCOUNT_AGAIN: Duration = Duration::from_secs(5 * 60);
/// 共享期间多久看一次计费网络与电池。
const CONDITIONS_EVERY: Duration = Duration::from_secs(60);
const RETRY: Duration = Duration::from_secs(5);
/// 退出登录最多为送出回执等这么久；没送出的留在磁盘上。
const LEAVE_LIMIT: Duration = Duration::from_secs(8);
/// 退出没有成功（会话还在）时，过这么久恢复。
const LEAVE_HOLD: Duration = Duration::from_secs(30);

/// daemon 的 `daemon.community.*`，便于在没有 daemon 的测试里驱动。
#[async_trait]
pub(crate) trait Plane: Clone + Send + Sync + 'static {
    async fn configure(&self, params: CommunityConfigureParams) -> Result<(), RpcErrorData>;
    async fn calls(&self) -> Result<Vec<CommunityCallDto>, RpcErrorData>;
    async fn answer(&self, answer: CommunityAnswerParams) -> Result<(), RpcErrorData>;
}

#[async_trait]
impl Plane for DaemonClient {
    async fn configure(&self, params: CommunityConfigureParams) -> Result<(), RpcErrorData> {
        self.call::<_, Value>(method::DAEMON_COMMUNITY_CONFIGURE, Some(params))
            .await
            .map(|_| ())
    }

    async fn calls(&self) -> Result<Vec<CommunityCallDto>, RpcErrorData> {
        self.call::<Value, CommunityCallsDto>(method::DAEMON_COMMUNITY_CALLS, None)
            .await
            .map(|taken| taken.calls)
    }

    async fn answer(&self, answer: CommunityAnswerParams) -> Result<(), RpcErrorData> {
        self.call::<_, Value>(method::DAEMON_COMMUNITY_ANSWER, Some(answer))
            .await
            .map(|_| ())
    }
}

impl CommunityService {
    /// `downloading`：有没有任务正在下载。
    pub(crate) async fn run<P: Plane>(
        self: Arc<Self>,
        plane: P,
        downloading: watch::Receiver<bool>,
        cancel: CancellationToken,
    ) {
        let work = async { tokio::join!(self.follow(&plane, downloading), self.serve(&plane)) };
        cancel.run_until_cancelled(work).await;
    }

    /// 退出登录之前调用：令牌失效后数据面就送不出回执、撤不回公告了。
    pub(crate) async fn leave(&self) {
        if !*self.active.borrow() {
            return;
        }
        let mut left = self.left.subscribe();
        self.leaving.send_modify(|count| *count += 1);
        let wanted = *self.leaving.borrow();
        let done = left.wait_for(|count| *count >= wanted);
        if tokio::time::timeout(LEAVE_LIMIT, done).await.is_err() {
            tracing::debug!("the community did not finish before signing out");
        }
    }

    /// 账号注销之后调用。先存盘再让 daemon 删除，没有办成的在重启后继续。
    pub(crate) async fn forget(&self, user_id: &str) {
        self.state.lock().await.community.forget(user_id);
        if let Err(error) = self.persist().await {
            tracing::warn!(?error, "a deleted account was not saved for removal");
        }
        self.changed.notify_one();
    }

    /// daemon 已经删除这些账号的本机记录。
    async fn forgot(&self, users: &[String]) {
        if users.is_empty() {
            return;
        }
        let mut state = self.state.lock().await;
        state
            .community
            .forgotten
            .retain(|user| !users.contains(user));
        drop(state);
        if let Err(error) = self.persist().await {
            tracing::warn!(?error, "a finished account removal was not saved");
        }
    }

    async fn follow<P: Plane>(&self, plane: &P, mut downloading: watch::Receiver<bool>) {
        let mut sessions = self.cloud.session_changes();
        let mut leaving = self.leaving.subscribe();
        // `None` = 不知道 daemon 现在的状态。
        let mut sent = None;
        let mut supported = true;
        // 上次读取失败之后，不早于此刻再读。
        let mut not_before = None;
        let mut reading = None;
        loop {
            sessions.borrow_and_update();
            let asked = *leaving.borrow_and_update();
            let goodbye = asked > *self.left.borrow();
            if sent.is_none() && !goodbye && supported && self.due(not_before) <= Instant::now() {
                // daemon 还没有设置可用，先弄清资格，失败也照常下发。
                not_before = self.reread().await;
            }
            let (next, mut wait) = if goodbye {
                (None, LEAVE_HOLD)
            } else {
                self.session().await
            };
            let forget: Vec<String> = {
                let state = self.state.lock().await;
                state.community.forgotten.iter().cloned().collect()
            };
            if sent.as_ref() != Some(&next) || !forget.is_empty() {
                if next.is_some() {
                    self.active.send_replace(true);
                }
                let params = CommunityConfigureParams {
                    session: next.clone(),
                    forget: forget.clone(),
                };
                match plane.configure(params).await {
                    Ok(()) => {
                        supported = true;
                        self.forgot(&forget).await;
                        if next.is_none() {
                            self.active.send_replace(false);
                        }
                        sent = Some(next.clone());
                    }
                    Err(error) if error.code == ApplicationErrorCode::Unsupported => {
                        supported = false;
                        self.active.send_replace(false);
                        wait = ACCOUNT_EVERY;
                    }
                    Err(_) => wait = RETRY,
                }
            }
            if goodbye {
                self.left.send_replace(asked);
                tokio::select! {
                    _ = sessions.changed() => {}
                    () = tokio::time::sleep(LEAVE_HOLD) => {}
                }
                continue;
            }
            // 用户的设置先下发，再更新资格：云端没有应答时，关闭共享也立即生效。
            // 只在用得到时更新，空闲时不联网。
            let busy = *downloading.borrow_and_update();
            let used = next.as_ref().is_some_and(|own| busy || own.sharing);
            if reading.is_none() && supported && used && self.due(not_before) <= Instant::now() {
                reading = Some(Box::pin(self.reread()));
            }
            let due = self.due(not_before);
            tokio::select! {
                _ = sessions.changed() => {
                    // 换了账号，上一次的结果与它无关。
                    (reading, not_before) = (None, None);
                }
                _ = leaving.changed() => {}
                () = self.changed.notified() => {}
                () = self.daemon_lost.notified() => sent = None,
                Ok(()) = downloading.changed() => {}
                again = async {
                    match &mut reading {
                        Some(reading) => reading.await,
                        None => std::future::pending().await,
                    }
                } => (reading, not_before) = (None, again),
                () = tokio::time::sleep_until(due), if used && supported && reading.is_none() => {}
                () = tokio::time::sleep(wait) => {}
            }
        }
    }

    /// 何时应当再读一次资格。
    fn due(&self, not_before: Option<Instant>) -> Instant {
        let known = self.known(self.cloud.request_epoch());
        let fresh = known.and_then(|(_, age)| ACCOUNT_EVERY.checked_sub(age));
        let due = Instant::now() + fresh.unwrap_or_default();
        not_before.map_or(due, |at| due.max(at))
    }

    /// 重新读取资格。失败时返回不早于何时再读。
    async fn reread(&self) -> Option<Instant> {
        match self.read(ACCOUNT_EVERY).await {
            Ok(state) if !state.stale => None,
            Ok(_) => Some(Instant::now() + ACCOUNT_AGAIN),
            Err(error) => {
                tracing::debug!(?error, "the acceleration eligibility could not be read");
                Some(Instant::now() + ACCOUNT_AGAIN)
            }
        }
    }

    /// 数据面此刻应当服务的账号与设置，以及多久之后再看一次。不等待云端。
    async fn session(&self) -> (Option<CommunitySessionDto>, Duration) {
        let Some(user_id) = self.cloud.current_user_id().await else {
            return (None, ACCOUNT_EVERY);
        };
        let mut wait = ACCOUNT_EVERY;
        let known = self.known(self.cloud.request_epoch());
        let accelerated = known
            .and_then(|(account, _)| account.acceleration)
            .is_some_and(|acceleration| acceleration.available);
        let mut session = {
            let state = self.state.lock().await;
            CommunitySessionDto {
                device_id: state.device_id.clone(),
                accelerated,
                sharing: state.community.consented(&user_id),
                upload_limit_bytes: state.community.upload_limit_bytes,
                daily_upload_bytes: state.community.daily_upload_bytes,
                user_id,
                metered: None,
                on_battery: None,
            }
        };
        if session.sharing {
            wait = wait.min(CONDITIONS_EVERY);
            let read = || {
                (
                    crate::platform::known_network_metered(),
                    crate::platform::on_battery(),
                )
            };
            match tokio::task::spawn_blocking(read).await {
                Ok(read) => (session.metered, session.on_battery) = read,
                Err(error) => tracing::warn!(%error, "reading the power source failed"),
            }
        }
        (Some(session), wait)
    }

    async fn serve<P: Plane>(self: &Arc<Self>, plane: &P) {
        let mut active = self.active.subscribe();
        let mut answering = JoinSet::new();
        // 发送端与 `self` 同寿命，不会先关闭。
        while active.wait_for(|active| *active).await.is_ok() {
            match plane.calls().await {
                Ok(calls) => {
                    for call in calls {
                        let (service, plane) = (Arc::clone(self), plane.clone());
                        answering.spawn(async move { service.answer(&plane, call).await });
                    }
                }
                Err(error) => {
                    tracing::debug!(?error, "the daemon gave no community calls");
                    self.daemon_lost.notify_one();
                    tokio::time::sleep(RETRY).await;
                }
            }
            while let Some(answered) = answering.try_join_next() {
                if let Err(error) = answered {
                    tracing::warn!(%error, "answering a community call failed");
                }
            }
        }
    }

    async fn answer<P: Plane>(&self, plane: &P, call: CommunityCallDto) {
        let answer = CommunityAnswerParams {
            id: call.id,
            answer: self.forward(&call).await,
        };
        if let Err(error) = plane.answer(answer).await {
            tracing::debug!(?error, "a community answer was not delivered");
        }
    }

    async fn forward(&self, call: &CommunityCallDto) -> Option<CommunityAnswerDto> {
        // 先记下会话再核对账号：之后换了账号，请求会因会话过期而不发出。
        let cloud = self.cloud.at_epoch(self.cloud.request_epoch());
        if cloud.current_user_id().await.as_ref() != Some(&call.user_id) {
            return None;
        }
        cloud
            .fluxlink_forward(call)
            .await
            .inspect_err(|error| tracing::debug!(%error, path = call.path, "no answer"))
            .ok()
            .map(|(status, body)| CommunityAnswerDto {
                status,
                body_b64: STANDARD.encode(body),
            })
    }
}
