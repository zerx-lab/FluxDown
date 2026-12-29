//! 集合对账执行:观察 → 规划 → 应用 → 收敛;本机集合变化指纹;自动安装通知。

use std::collections::hash_map::DefaultHasher;
use std::collections::{BTreeMap, BTreeSet};
use std::hash::{Hash, Hasher};

use fluxdown_protocol::SyncCollectionPolicyDto;
use fluxdown_protocol::sync_collections::collection_scope_of;

use super::catalog::now_unix_ms;
use super::collections::{
    self, Collection, CollectionError, Ctx, Mode, Observation, Op, Outcome, PlanInput,
    PrivateInstaller, ScopeSummary, finish_scope, plan_scope,
};
use super::observe::{daemon_data_epoch, daemon_loaded};
use super::{SyncError, SyncService};
use crate::cloud::{CloudError, RequestEpoch};
use crate::event_hub::AgentEventHub;

/// 一个集合的本机观察结果(连同当时的策略)。
pub(super) struct Observed {
    pub col: &'static dyn Collection,
    pub obs: Observation,
    pub policy: SyncCollectionPolicyDto,
}

#[derive(Default)]
pub(super) struct ReconcileReport {
    /// 持久化状态有变化,需要落盘。
    pub changed: bool,
    /// 有操作失败或被推迟,应按间隔重试。
    pub retry: bool,
}

/// 集合对账会改动的持久化状态(成员影子 / 待处理 / 变更记录)的序列化快照,用来判断是否需要落盘。
fn collections_snapshot(state: &crate::state::AgentState) -> Option<Vec<u8>> {
    match serde_json::to_vec(&state.sync_collections) {
        Ok(bytes) => Some(bytes),
        Err(error) => {
            tracing::warn!(%error, "could not snapshot collection sync state");
            None
        }
    }
}

impl SyncService {
    /// 就绪门:daemon 快照已载入才观察集合,否则空快照会被当成「本机全删了」。
    pub(super) fn collections_ready(&self) -> bool {
        daemon_loaded(&self.events)
    }

    pub(super) async fn current_uid(&self) -> Result<String, SyncError> {
        self.cloud
            .current_user_id()
            .await
            .ok_or_else(|| SyncError::Cloud(CloudError::unauthorized()))
    }

    pub(super) fn ctx<'a>(
        &'a self,
        policy: SyncCollectionPolicyDto,
        url_safe: &'a BTreeSet<String>,
    ) -> Ctx<'a> {
        Ctx {
            daemon: self.rpc.as_ref(),
            policy,
            url_safe,
            app_version: self.app_version,
            private: self
                .private
                .get()
                .map(|service| &**service as &dyn PrivateInstaller),
        }
    }

    /// 某集合的策略与「地址不含凭据」标记快照。
    pub(super) async fn scope_settings(
        &self,
        epoch: RequestEpoch,
        uid: &str,
        scope: &str,
    ) -> Result<(SyncCollectionPolicyDto, BTreeSet<String>), SyncError> {
        let state = self.cloud.lock_epoch(epoch).await?;
        if state.account_uid.as_deref() != Some(uid) {
            return Err(SyncError::AccountChanged);
        }
        Ok((
            super::scope::effective_policy(
                scope,
                state
                    .collection_policies
                    .get(scope)
                    .copied()
                    .unwrap_or_default(),
            ),
            state.sync_url_safe.clone(),
        ))
    }

    /// 观察全部集合。daemon 缺功能的集合记为不支持;暂时读不到的集合本轮跳过。
    pub(super) async fn observe_all(
        &self,
        epoch: RequestEpoch,
        uid: &str,
    ) -> Result<Vec<Observed>, SyncError> {
        let mut observed = Vec::new();
        for col in collections::all() {
            let scope = col.scope();
            let (policy, url_safe) = self.scope_settings(epoch, uid, scope).await?;
            let result = col.observe(&self.ctx(policy, &url_safe)).await;
            let mut state = self.cloud.lock_epoch(epoch).await?;
            if state.account_uid.as_deref() != Some(uid) {
                return Err(SyncError::AccountChanged);
            }
            match result {
                Ok(obs) => {
                    state.sync_runtime.unsupported.remove(scope);
                    observed.push(Observed { col, obs, policy });
                }
                Err(CollectionError::Unsupported) => {
                    state.sync_runtime.unsupported.insert(scope.to_owned());
                    state
                        .sync_runtime
                        .members
                        .retain(|key, _| collection_scope_of(key) != Some(scope));
                    state.refresh_sync_projection();
                }
                Err(CollectionError::Unavailable(reason)) => {
                    tracing::debug!(scope, %reason, "skipping a collection this round");
                }
            }
        }
        Ok(observed)
    }

    /// 对本机执行一批操作并把结果收敛进状态(影子 / 已应用版本 / 待处理 / 变更记录);自动安装的插件
    /// 发本机通知。调用方持有同步闸门。
    pub(super) async fn run_ops(
        &self,
        epoch: RequestEpoch,
        uid: &str,
        col: &'static dyn Collection,
        ops: &[Op],
    ) -> Result<(Vec<Outcome>, ScopeSummary), SyncError> {
        let scope = col.scope();
        let (policy, url_safe) = self.scope_settings(epoch, uid, scope).await?;
        let ctx = self.ctx(policy, &url_safe);
        let mut outcomes = Vec::with_capacity(ops.len());
        for op in ops {
            outcomes.push(col.apply(&ctx, op).await);
        }
        let mut summary = ScopeSummary::default();
        let locale = {
            let mut state = self.cloud.lock_epoch(epoch).await?;
            if state.account_uid.as_deref() != Some(uid) {
                return Err(SyncError::AccountChanged);
            }
            finish_scope(
                &mut state,
                scope,
                col,
                ops,
                outcomes.clone(),
                now_unix_ms(),
                &mut summary,
            );
            state
                .preferences
                .values
                .get("general.locale")
                .and_then(serde_json::Value::as_str)
                .filter(|locale| *locale != "system")
                .map(str::to_owned)
        };
        if !summary.installed.is_empty() {
            self.announce_installed(&summary.installed, locale.as_deref());
        }
        Ok((outcomes, summary))
    }

    /// 一轮集合对账:观察本机 → 规划(出站标脏 / 入站决策)→ 应用到本机 → 收敛状态。
    /// 调用方持有同步闸门;daemon 快照未载入时不对账。
    pub(super) async fn reconcile_collections(
        &self,
        epoch: RequestEpoch,
        uid: &str,
    ) -> Result<ReconcileReport, SyncError> {
        let mut report = ReconcileReport::default();
        if !self.collections_ready() {
            return Ok(report);
        }
        let (mode, before) = {
            let mut state = self.cloud.lock_epoch(epoch).await?;
            if state.account_uid.as_deref() != Some(uid) {
                return Err(SyncError::AccountChanged);
            }
            // daemon 数据纪元变了(换库 / 重置):丢弃对账记录,本轮按新设备合并处理。
            state.adopt_data_epoch(daemon_data_epoch(&self.events).as_deref());
            let mode = if std::mem::take(&mut state.sync_runtime.restore) {
                Mode::RestoreFromCloud
            } else if std::mem::take(&mut state.sync_runtime.overwrite) {
                Mode::OverwriteCloud
            } else {
                Mode::Normal
            };
            (mode, collections_snapshot(&state))
        };
        for Observed { col, obs, policy } in self.observe_all(epoch, uid).await? {
            let scope = col.scope();
            let edited_at = self.cloud.server_now_ms();
            let plan = {
                let mut state = self.cloud.lock_epoch(epoch).await?;
                if state.account_uid.as_deref() != Some(uid) {
                    return Err(SyncError::AccountChanged);
                }
                plan_scope(
                    &mut state,
                    &PlanInput {
                        scope,
                        col,
                        obs: &obs,
                        policy,
                        edited_at,
                        mode,
                    },
                )
            };
            report.changed |= plan.dirtied;
            let (_, summary) = self.run_ops(epoch, uid, col, &plan.ops).await?;
            report.retry |= summary.retry;
        }
        let state = self.cloud.lock_epoch(epoch).await?;
        report.changed |= collections_snapshot(&state) != before;
        Ok(report)
    }

    /// 自动安装插件的本机通知:每个来源设备一条。
    fn announce_installed(&self, installed: &BTreeMap<String, Vec<String>>, locale: Option<&str>) {
        let Some(notifier) = self.notifier.get() else {
            return;
        };
        let template = crate::notification::NoticeText.text("syncAutoInstallNotice", locale);
        for (device, names) in installed {
            let device = if device.is_empty() {
                "FluxCloud"
            } else {
                device.as_str()
            };
            let body = template
                .replace("{device}", device)
                .replace("{count}", &names.len().to_string());
            notifier.show("FluxDown", &body);
        }
    }
}

/// 本机集合相关状态的指纹(RSS 订阅用户字段、插件清单与配置、webhook 端点配置)。
/// 运行态字段(最近抓取时间 / 未读数)不计入,否则每次抓取都会触发同步。
pub(super) fn collections_fingerprint(events: &AgentEventHub) -> u64 {
    events.inspect(|snapshot| {
        let mut hasher = DefaultHasher::new();
        for source in &snapshot.daemon.rss_sources {
            let mut stable = source.clone();
            stable.last_fetch_at = 0;
            stable.last_success_at = 0;
            stable.last_error.clear();
            stable.fail_count = 0;
            stable.seeded = false;
            stable.unread_count = 0;
            format!("{stable:?}").hash(&mut hasher);
        }
        for plugin in &snapshot.daemon.plugins {
            // `settings_values` 是 HashMap,迭代序随实例变化:排序后再哈希,内容不变指纹就不变。
            let mut stable = plugin.clone();
            let settings = std::mem::take(&mut stable.settings_values)
                .into_iter()
                .collect::<BTreeMap<_, _>>();
            format!("{stable:?}{settings:?}").hash(&mut hasher);
        }
        snapshot
            .daemon
            .config
            .values
            .get("webhook.endpoints")
            .hash(&mut hasher);
        hasher.finish()
    })
}
