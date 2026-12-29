//! 社区加速（FluxLink）的账号侧：贡献、加速资格与「帮助其他用户」的同意。
//!
//! 加速由 FluxCloud 按账号权益决定，这里只转述；同意按账号保存，换账号后默认关闭，不参加云同步。

mod cloud;
#[cfg(test)]
mod tests;
mod worker;

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use fluxdown_protocol::{
    ApplicationErrorCode, COMMUNITY_DAILY_UPLOAD_RANGE, COMMUNITY_UPLOAD_LIMIT_RANGE,
    CommunityAccountDto, CommunityLimitsParams, CommunityReportParams, CommunityStateDto,
    RpcErrorData,
};
use tokio::sync::{Notify, watch};

use crate::cloud::{CloudApi, CloudError, RequestEpoch};
use crate::state::{AgentState, StateStore};

/// 反复打开账户页时不重复请求。
const CACHE_TTL: Duration = Duration::from_secs(30);

/// 同意书的版本：披露的事项有实质变化时递增，旧的同意随即失效，须重新征得。
pub(crate) const CONSENT_VERSION: u32 = 1;

struct Known {
    epoch: RequestEpoch,
    read_at: Instant,
    account: CommunityAccountDto,
}

pub struct CommunityService {
    cloud: CloudApi,
    state: Arc<tokio::sync::Mutex<AgentState>>,
    store: Arc<StateStore>,
    known: Mutex<Option<Known>>,
    /// daemon 的数据面正在服务一个账号。
    active: watch::Sender<bool>,
    /// 同意、限速或加速资格可能变了。
    changed: Notify,
    /// daemon 断开过，它的数据面可能已经重新开始。
    daemon_lost: Notify,
    /// 要求退出的次数，与其中已经办完的次数。
    leaving: watch::Sender<u64>,
    left: watch::Sender<u64>,
}

impl CommunityService {
    #[must_use]
    pub fn new(
        cloud: CloudApi,
        state: Arc<tokio::sync::Mutex<AgentState>>,
        store: Arc<StateStore>,
    ) -> Self {
        Self {
            cloud,
            state,
            store,
            known: Mutex::new(None),
            active: watch::Sender::new(false),
            changed: Notify::new(),
            daemon_lost: Notify::new(),
            leaving: watch::Sender::new(0),
            left: watch::Sender::new(0),
        }
    }

    /// `agent.community.get`；未登录时不发云请求。
    pub async fn get(&self) -> Result<CommunityStateDto, RpcErrorData> {
        self.read(CACHE_TTL).await
    }

    /// `agent.community.report`。
    pub async fn report(&self, report: &CommunityReportParams) -> Result<(), RpcErrorData> {
        if report.detail.trim().is_empty() || report.detail.chars().count() > 2000 {
            return Err(invalid("detail"));
        }
        match self.cloud.fluxlink_complain(report).await {
            Ok(_) => Ok(()),
            Err(error) if error.status == Some(409) => {
                Err(RpcErrorData::new(ApplicationErrorCode::Conflict, false))
            }
            Err(error) => Err(error.to_rpc_error()),
        }
    }

    /// `agent.community.refresh`。
    pub async fn refresh(&self) -> Result<CommunityStateDto, RpcErrorData> {
        self.read(Duration::ZERO).await
    }

    /// `agent.community.setSharing`。
    pub async fn set_sharing(&self, enabled: bool) -> Result<CommunityStateDto, RpcErrorData> {
        let epoch = self.cloud.request_epoch();
        let Some(user) = self.cloud.current_user_id().await else {
            return Err(CloudError::unauthorized().to_rpc_error());
        };
        {
            // 同意只记在作出它的账号上：期间换了账号就作废。
            let mut state = self.cloud.lock_epoch(epoch).await.map_err(rpc_error)?;
            state.community.set_consent(&user, enabled);
        }
        if let Err(error) = self.persist().await {
            // 报错的开启不得在后台生效；报错的关闭仍然停止共享。
            if enabled {
                let mut state = self.state.lock().await;
                state.community.set_consent(&user, false);
            }
            return Err(error);
        }
        self.local(true).await
    }

    /// `agent.community.setLimits`。
    pub async fn set_limits(
        &self,
        params: CommunityLimitsParams,
    ) -> Result<CommunityStateDto, RpcErrorData> {
        if params
            .upload_limit_bytes
            .is_some_and(|bytes| bytes != 0 && !COMMUNITY_UPLOAD_LIMIT_RANGE.contains(&bytes))
        {
            return Err(invalid("uploadLimitBytes"));
        }
        if params
            .daily_upload_bytes
            .is_some_and(|bytes| bytes != 0 && !COMMUNITY_DAILY_UPLOAD_RANGE.contains(&bytes))
        {
            return Err(invalid("dailyUploadBytes"));
        }
        let before = {
            let mut state = self.state.lock().await;
            let prefs = &mut state.community;
            let before = (prefs.upload_limit_bytes, prefs.daily_upload_bytes);
            prefs.upload_limit_bytes = params.upload_limit_bytes.unwrap_or(before.0);
            prefs.daily_upload_bytes = params.daily_upload_bytes.unwrap_or(before.1);
            before
        };
        if let Err(error) = self.persist().await {
            let mut state = self.state.lock().await;
            (
                state.community.upload_limit_bytes,
                state.community.daily_upload_bytes,
            ) = before;
            return Err(error);
        }
        self.local(self.cloud.is_authenticated().await).await
    }

    async fn read(&self, max_age: Duration) -> Result<CommunityStateDto, RpcErrorData> {
        if !self.cloud.is_authenticated().await {
            return self.local(false).await;
        }
        let epoch = self.cloud.request_epoch();
        if let Some((account, age)) = self.known(epoch)
            && age < max_age
        {
            return Ok(self.with_account(account, false).await);
        }
        match cloud::account(&self.cloud.at_epoch(epoch), now_unix_ms()).await {
            Ok(account) => {
                // 会话在请求期间换了：结果属于前一个账号，不得显示。
                drop(self.cloud.lock_epoch(epoch).await.map_err(rpc_error)?);
                *self.lock_known() = Some(Known {
                    epoch,
                    read_at: Instant::now(),
                    account: account.clone(),
                });
                self.changed.notify_one();
                Ok(self.with_account(account, false).await)
            }
            Err(error) => {
                tracing::debug!(error = %error, "reading the community account failed");
                match self.known(epoch) {
                    Some((account, _)) if self.cloud.request_epoch() == epoch => {
                        Ok(self.with_account(account, true).await)
                    }
                    _ => Err(rpc_error(error)),
                }
            }
        }
    }

    /// 不访问云端，附上已知的账号数据。
    async fn local(&self, signed_in: bool) -> Result<CommunityStateDto, RpcErrorData> {
        let known = self.known(self.cloud.request_epoch());
        let mut state = self.prefs().await;
        state.signed_in = signed_in;
        state.account = known.filter(|_| signed_in).map(|(account, _)| account);
        Ok(state)
    }

    async fn with_account(&self, account: CommunityAccountDto, stale: bool) -> CommunityStateDto {
        CommunityStateDto {
            signed_in: true,
            account: Some(account),
            stale,
            ..self.prefs().await
        }
    }

    async fn prefs(&self) -> CommunityStateDto {
        let user = self.cloud.current_user_id().await;
        let state = self.state.lock().await;
        CommunityStateDto {
            sharing: user.is_some_and(|user| state.community.consented(&user)),
            upload_limit_bytes: state.community.upload_limit_bytes,
            daily_upload_bytes: state.community.daily_upload_bytes,
            ..CommunityStateDto::default()
        }
    }

    fn known(&self, epoch: RequestEpoch) -> Option<(CommunityAccountDto, Duration)> {
        self.lock_known()
            .as_ref()
            .filter(|known| known.epoch == epoch)
            .map(|known| (known.account.clone(), known.read_at.elapsed()))
    }

    fn lock_known(&self) -> std::sync::MutexGuard<'_, Option<Known>> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    async fn persist(&self) -> Result<(), RpcErrorData> {
        self.store
            .persist(&self.state)
            .await
            .map_err(|error| rpc_error(CloudError::from_state(error)))?;
        self.changed.notify_one();
        Ok(())
    }
}

fn rpc_error(error: CloudError) -> RpcErrorData {
    error.to_rpc_error()
}

fn invalid(field: &str) -> RpcErrorData {
    let mut data = RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false);
    data.field = Some(field.to_owned());
    data
}

fn now_unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|elapsed| i64::try_from(elapsed.as_millis()).ok())
        .unwrap_or(0)
}
