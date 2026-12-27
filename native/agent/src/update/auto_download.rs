//! 周期检查与自动下载判定：按流量计费的网络只提示新版本，不自动下载。

use std::sync::Arc;

use fluxdown_protocol::UpdatePhase;

use super::{Core, Host, PREF_AUTO_CHECK, PREF_CHANNEL, UpdateService};

/// 当前网络是否按流量计费；可能阻塞，只在 `spawn_blocking` 中调用。
pub type MeteredProbe = Arc<dyn Fn() -> bool + Send + Sync>;

impl UpdateService {
    /// 一次到期的自动检查：查到可一键更新的新版本即后台下载，网络计费时只标记暂停。
    pub(super) async fn scheduled_check(self: &Arc<Self>) {
        // 云同步写入的偏好不经过网关的 `preferences_changed` 调用：到期时按当前偏好复核一次。
        self.preferences_changed();
        if !self.auto_check_enabled() || self.recovery_required().await {
            return;
        }
        let channel = self
            .pref(PREF_CHANNEL)
            .and_then(|value| value.as_str().map(str::to_owned))
            .unwrap_or_else(|| "stable".to_owned());
        if let Err(error) = self.check_inner(&channel, true).await {
            tracing::debug!(error = %error, "periodic update check failed");
            return;
        }
        if !self.auto_download_wanted(&self.lock()) {
            self.mutate(|core| core.status.auto_download_paused = false);
            return;
        }
        if self.on_metered_network().await {
            tracing::info!("metered network; automatic update download paused");
            // 查询期间用户可能已开始下载或跳过该版本：以提交时的状态为准。
            self.mutate(|core| {
                core.status.auto_download_paused = self.auto_download_wanted(core);
            });
            return;
        }
        if let Err(error) = self.download().await {
            tracing::debug!(error = %error, "automatic update download not started");
        }
    }

    /// 偏好变化后撤下不再成立的暂停提示（跳过了该版本，或关闭了自动检查）。
    pub(crate) fn preferences_changed(&self) {
        self.mutate(|core| {
            core.status.auto_download_paused &= self.auto_download_wanted(core);
        });
    }

    fn auto_check_enabled(&self) -> bool {
        self.pref(PREF_AUTO_CHECK).and_then(|value| value.as_bool()) != Some(false)
    }

    /// 有可一键更新的新版本，且用户没有取消过它的下载、没有在提醒窗口「跳过此版本」。
    fn auto_download_wanted(&self, core: &Core) -> bool {
        let status = &core.status;
        let version = status.latest_version.as_str();
        status.phase == UpdatePhase::Available
            && status.has_update
            && status.manual_reason.is_none()
            && core.declined_auto.as_deref() != Some(version)
            && self.auto_check_enabled()
            && self
                .pref(fluxdown_protocol::update_prompt::SKIPPED_VERSION_KEY)
                .is_none_or(|value| value.as_str() != Some(version))
    }

    async fn on_metered_network(&self) -> bool {
        let Host::Agent { metered, .. } = &self.host else {
            return false;
        };
        let probe = Arc::clone(metered);
        match tokio::task::spawn_blocking(move || probe()).await {
            Ok(metered) => metered,
            Err(error) => {
                tracing::debug!(%error, "metered network probe failed");
                false
            }
        }
    }
}
