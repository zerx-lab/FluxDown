//! agent 私有状态的独占锁、权限与原子持久化。

use std::collections::{BTreeMap, BTreeSet};
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use fluxdown_protocol::local_service::{GATEWAY_ENDPOINT_FILE, LocalEndpoint};
use fluxdown_protocol::{
    AgentPreferencesDto, AgentSessionDto, GatewayStatusDto, RemoteTaskDto, SyncCollectionPolicyDto,
    SyncPendingKind, SyncScopeItemState, SyncStatusDto,
};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncWriteExt;
use tokio::sync::Mutex;
use tokio_util::sync::{CancellationToken, DropGuard};
use uuid::Uuid;

/// FluxCloud 令牌只存在 agent 私有状态与云传输层。
#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CloudCredentials {
    pub access_token: String,
    pub refresh_token: String,
    pub expires_at_unix: i64,
    pub session: Option<AgentSessionDto>,
    /// 签发这组凭据的 FluxCloud 地址（规范化、无尾斜杠）；旧状态文件缺省为空 = 未知。
    /// 仅调试构建据此判断「当前地址的拒绝是否代表会话失效」（见 `CloudClient::reject_refresh_token`）。
    #[serde(default)]
    pub issuer: String,
}

/// 单个配置同步键的私有持久化状态。
#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PersistedSyncEntry {
    pub value: serde_json::Value,
    pub version: u64,
    pub dirty: bool,
    pub deleted: bool,
    /// 该键当前值的编辑时刻（unix 毫秒）：本机编辑取按 FluxCloud 时钟校正的本机时间，云端回写取云端
    /// `editedAt`；推送时作为冲突裁决依据。播种不是真实编辑，为 `None`。旧状态文件缺省为 `None`。
    #[serde(default)]
    pub edited_at_ms: Option<i64>,
    /// 写入该值的设备 id（云端回写 / 回声记录；本机编辑为 `None`）。仅供范围页 / 变更记录显示来源。
    #[serde(default)]
    pub last_device: Option<String>,
}

/// 集合成员的本机对账记录（设备本地，不含凭据与设备字段）。
#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SyncMemberRecord {
    /// 最近一次对账后本机共享字段的投影；本机编辑 ⇔ 当前投影 ≠ 影子。
    pub shadow: serde_json::Value,
    /// 刚把云端值写进本机：下一次观察直接采纳当前投影为影子（daemon 归一化不产生回推）。
    pub adopt_next: bool,
    /// 最近一次应用到本机的云端版本；等于条目版本时不重复应用。
    pub applied_version: u64,
}

/// 待处理项的私有记录（`SyncPendingDto` 加上创建成员所需的线上值）。
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PendingRecord {
    pub id: String,
    pub kind: SyncPendingKind,
    pub key: String,
    pub label: String,
    #[serde(default)]
    pub missing_fields: Vec<String>,
    /// 共享字段（供补填表单预填；不含凭据）。
    #[serde(default)]
    pub fields: serde_json::Value,
    /// 批量删除闸门：将被删除的成员显示名 / 成员键。
    #[serde(default)]
    pub members: Vec<String>,
    #[serde(default)]
    pub member_keys: Vec<String>,
    /// 批量删除方向：`true` = 本机删除待推送，`false` = 云端删除待应用。
    #[serde(default)]
    pub outbound: bool,
    #[serde(default)]
    pub source_device: Option<String>,
    /// 云端成员的完整线上值（创建成员时使用；不下发给 UI）。
    #[serde(default)]
    pub wire: serde_json::Value,
}

/// 变更记录条目：一次应用到本机的云端变更（最多 [`SYNC_HISTORY_LIMIT`] 条）。
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HistoryRecord {
    pub id: String,
    pub key: String,
    pub label: String,
    /// `changed` / `added` / `removed`。
    pub change: String,
    #[serde(default)]
    pub device_name: Option<String>,
    pub at_unix_ms: i64,
    pub revertible: bool,
    /// 撤销用的旧值（私有，永不下发）：设置 = 变更前的本机值（`None` = 原先没有）；
    /// 被删成员 = 删除前的共享字段。
    #[serde(default)]
    pub previous: Option<serde_json::Value>,
}

/// 变更记录保留条数。
pub const SYNC_HISTORY_LIMIT: usize = 100;

/// 一个账号的集合同步记录：成员影子、待处理项、变更记录。
#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SyncCollectionData {
    pub members: BTreeMap<String, SyncMemberRecord>,
    pub pending: Vec<PendingRecord>,
    pub history: Vec<HistoryRecord>,
    /// `members` 这些对账记录所属的 daemon 数据纪元(见 [`AgentState::adopt_data_epoch`]);`None` = 尚未记录。
    pub data_epoch: Option<String>,
    /// 用户选择「以本机为准」重新加入同步的集合范围键 / 成员键:下一轮对账里本机字段胜出、标脏推送
    /// (云端独有的成员不删)。对账执行后移除。
    pub keep_local: BTreeSet<String>,
    /// 关掉「同时同步凭据」后还没清完的集合范围键。仅本机的成员不接收云端更新,手里的值可能过时,
    /// 要等一次整拉取得现值再去掉凭据。
    pub purging: BTreeSet<String>,
    /// 仅本机成员去掉凭据后的云端现值,等待推送。只清掉云端那份凭据,不影响本机,也不让成员恢复同步。
    pub purges: BTreeMap<String, PersistedSyncEntry>,
}

/// 集合成员的运行期视图（不落盘）：范围页展示用。
#[derive(Clone, Debug)]
pub struct MemberView {
    pub label: String,
    pub state: SyncScopeItemState,
    pub reason: Option<String>,
    /// 值含不上云的凭据 / 设备字段。
    pub has_local_fields: bool,
}

/// 集合同步的运行期状态（不落盘）。
#[derive(Clone, Debug, Default)]
pub struct SyncRuntime {
    /// 本机不支持的集合范围键（daemon 缺功能）。
    pub unsupported: BTreeSet<String>,
    /// 成员键 → 最近一次对账得到的视图。
    pub members: BTreeMap<String, MemberView>,
    /// 设备 id → 设备显示名(来自云端设备名册;变更记录 / 待处理项显示来源)。
    pub device_names: BTreeMap<String, String>,
    /// 用户已确认接受的「新同步内容」成员键(入站策略 `ask` 下放行一次)。
    pub accepted: BTreeSet<String>,
    /// 下一次对账要执行「以云端恢复本机」(`restoreFromCloud` 执行阶段)。
    pub restore: bool,
    /// 下一次对账要执行「以本机覆盖云端」(`overwriteCloud` 执行阶段)。
    pub overwrite: bool,
    /// 本进程已检查过旧版本留下的空集合基线（见 `sync::seed::repair_collection_baselines`）。
    pub baselines_checked: bool,
}

/// 单个账号的同步水位、条目与远程任务接单绑定；账号切换 / 登出时暂存，重新登录同一账号时恢复。
#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[serde(default)]
pub struct AccountSyncData {
    pub revision: u64,
    pub entries: BTreeMap<String, PersistedSyncEntry>,
    pub pulled: bool,
    /// 水位被重置前的旧水位(见 [`AgentState::reset_sync_watermark`]):整拉前先用它探测别处的删除。
    pub reset_from: Option<u64>,
    /// 远程任务 → 本机 daemon 任务。设备身份跨登出不变、FluxCloud 登出也不终止任务，所以重新登录同一账号后
    /// 本机仍是这些任务的执行端：恢复绑定才能接着上报进度、执行对端的暂停 / 取消，而不是凭 URL 猜。
    pub remote_bindings: BTreeMap<String, String>,
    pub remote_pending_creates: BTreeSet<String>,
    pub remote_unreported_cancels: BTreeSet<String>,
    /// 取回到本机的离线文件（本机任务 → 云端任务文件）；与 `remote_bindings` 同理随账号暂存。
    pub offline_bindings: BTreeMap<String, OfflineBinding>,
    pub collections: SyncCollectionData,
}

/// 取回到本机的一个离线文件：本机下载任务用的是 FluxCloud 签发的短期地址，地址过期或交付域名
/// 故障导致任务失败时，agent 据此向云端换发新地址续传（见 `crate::offline`）。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[serde(default)]
pub struct OfflineBinding {
    /// 云端离线任务 id。
    pub task_id: String,
    /// 任务内文件序号。
    pub file_idx: u32,
    /// 视频 + 音频分轨任务：本机任务同时承载的音频文件序号（`file_idx` 为视频）。
    pub audio_file_idx: Option<u32>,
    /// 最近一次签发所用的交付域名；换发时若是交付侧故障则排除它。
    pub domain_id: Option<String>,
    /// 音轨上一次签发所用的交付域名，独立于视频轨。
    pub audio_domain_id: Option<String>,
}

/// 暂存账号数上限；超出时丢弃最先的账号，避免状态文件无限增长。
const SYNC_STASH_LIMIT: usize = 8;

/// 状态文件名。
const STATE_FILE: &str = "agent-state.json";

/// 设备身份旁路文件名（与 `agent-state.json` 同目录、同权限）。
const DEVICE_ID_FILE: &str = "device-id";

/// 与 FluxCloud 设备身份契约一致：非空、≤128 字符、不含空白与控制字符。
fn valid_device_id(id: &str) -> bool {
    !id.is_empty()
        && id.chars().count() <= 128
        && !id.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// 云端推送的设备本地偏好；默认全关（上报开启必须经 UI 显式同意）。
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[serde(default)]
pub struct CloudNotifyPrefs {
    /// 本设备是否向 FluxCloud 上报任务事件。
    pub reporting: bool,
    /// 上报时附带下载地址。
    pub include_url: bool,
    /// 上报时附带保存目录。
    pub include_save_dir: bool,
}

/// 社区加速的设备本地设置；不进配置同步。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
#[serde(default)]
pub struct CommunityPrefs {
    /// 上传总速度上限（字节/秒）。
    pub upload_limit_bytes: u64,
    /// 每日上传上限（字节），`0` = 不限。
    pub daily_upload_bytes: u64,
    /// 同意「帮助其他用户」的账号 → 同意时的说明版本。
    pub consents: BTreeMap<String, u32>,
    /// 已经注销、daemon 还没有删除其本机记录的账号。
    pub forgotten: BTreeSet<String>,
}

impl Default for CommunityPrefs {
    fn default() -> Self {
        Self {
            upload_limit_bytes: fluxdown_protocol::COMMUNITY_DEFAULT_UPLOAD_LIMIT,
            daily_upload_bytes: fluxdown_protocol::COMMUNITY_DEFAULT_DAILY_UPLOAD,
            consents: BTreeMap::new(),
            forgotten: BTreeSet::new(),
        }
    }
}

impl CommunityPrefs {
    /// 账号同意过当前版本的说明；说明有实质变化后，旧的同意不再算数。
    #[must_use]
    pub fn consented(&self, user_id: &str) -> bool {
        self.consents.get(user_id) == Some(&crate::community::CONSENT_VERSION)
    }

    pub fn set_consent(&mut self, user_id: &str, enabled: bool) {
        if enabled {
            self.consents
                .insert(user_id.to_owned(), crate::community::CONSENT_VERSION);
        } else {
            self.consents.remove(user_id);
        }
    }

    /// 账号已经注销：同意作废，它的本机记录等 daemon 删除。
    pub fn forget(&mut self, user_id: &str) {
        self.set_consent(user_id, false);
        self.forgotten.insert(user_id.to_owned());
    }
}

/// agent 可恢复状态；不包含 daemon 下载快照或捕获 header/cookie。
#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
#[serde(default)]
pub struct AgentState {
    pub device_id: String,
    pub device_name: String,
    pub platform: String,
    pub credentials: Option<CloudCredentials>,
    pub sync: SyncStatusDto,
    pub preferences: AgentPreferencesDto,
    /// 当前账号的同步条目（水位在 `sync.revision`）；账号切换由 [`AgentState::bind_account`] 隔离。
    pub sync_entries: BTreeMap<String, PersistedSyncEntry>,
    pub sync_pulled: bool,
    /// 水位从 `> 0` 被重置为 0 之前的旧水位;`None` = 真正的首次同步(没有可探测的历史)。
    /// 一轮同步成功完成后清除。随账号暂存。
    pub sync_reset_from: Option<u64>,
    /// `sync_entries` / `sync.revision` / `remote_*` 所属账号；`None` = 未登录。
    pub account_uid: Option<String>,
    /// 其他账号暂存的同步数据（按账号隔离水位与脏键）。
    pub sync_stash: BTreeMap<String, AccountSyncData>,
    /// 用户曾显式关闭同步：登录后不再自动开启。
    pub sync_user_disabled: bool,
    pub gateway: GatewayStatusDto,
    pub gateway_user_token: String,
    pub link_identity: Option<serde_json::Value>,
    pub linked_devices: Vec<serde_json::Value>,
    pub remote_tasks: Vec<RemoteTaskDto>,
    /// 已接单的远程任务 → 本机 daemon 任务；持久化以防重启后重复建任务，并恢复进度绑定。
    pub remote_bindings: BTreeMap<String, String>,
    /// Unconfirmed daemon creates, independent of the current cloud task projection.
    pub remote_pending_creates: BTreeSet<String>,
    /// 本机已取消、`canceled` 尚未送达云端的任务：绑定已解除，重启后既不得重新接单，
    /// 也不得当成绑定丢失上报 `failed`。
    pub remote_unreported_cancels: BTreeSet<String>,
    /// 取回到本机的离线文件：本机 daemon 任务 id → 云端任务文件（当前账号）。
    pub offline_bindings: BTreeMap<String, OfflineBinding>,
    pub link_migration_revision: Option<u64>,
    pub gateway_migration_revision: Option<u64>,
    pub analytics_install_reported: bool,
    pub analytics_last_active_day: u64,
    /// 匿名统计专用随机 ID；刻意与 FluxCloud `device_id` 分离，统计无法关联到账号 / 设备。
    pub analytics_id: String,
    /// 调试构建下用户覆盖的 FluxCloud 地址；正式构建启动时忽略（锁定固定地址）。
    pub cloud_base_url_override: Option<String>,
    /// 云端推送的设备本地偏好（上报开关 / 隐私字段）；不进配置同步，换号不重置。
    pub cloud_notify: CloudNotifyPrefs,
    /// 社区加速的设备本地设置与按账号保存的同意。
    pub community: CommunityPrefs,
    /// 逐项同步选择（范围键 → 是否同步）；未选择的项按目录默认值决定，见 [`sync_key_is_local`]。
    /// 设备本地，不随账号切换。
    pub sync_choices: BTreeMap<String, bool>,
    /// 本设备已整盘拉取过的同步目录代次；低于当前代次时下一轮同步先整盘拉取（见
    /// [`fluxdown_protocol::SYNC_CATALOG_GENERATION`]）。0 = 旧状态文件，按第 1 代处理。
    pub sync_ack_generation: u32,
    /// 旧 `sync.local_only_keys` 已迁入 `sync_choices`。
    pub sync_choices_migrated: bool,
    /// 同步目录 daemon 键最近一次观察到的本机投影（同步键 → 规范化值）。任何写入路径（CLI / REST /
    /// `daemon.config.patch`）改了 daemon 配置，观察时 `当前 ≠ 影子` 即为本机编辑。设备本地。
    pub sync_daemon_shadow: BTreeMap<String, serde_json::Value>,
    /// `sync_daemon_shadow` 所属的 daemon 数据纪元(`data_epoch` 配置);`None` = 尚未记录(旧状态 / 旧 daemon)。
    pub sync_data_epoch: Option<String>,
    /// 集合的入站 / 删除策略（范围键 → 策略）；设备本地。
    pub collection_policies: BTreeMap<String, SyncCollectionPolicyDto>,
    /// 用户标记「地址不含凭据」的成员键：其 `url` 正常上云（设备本地）。
    pub sync_url_safe: BTreeSet<String>,
    /// 当前账号的集合成员影子 / 待处理项 / 变更记录；账号切换由 [`AgentState::bind_account`] 隔离。
    pub sync_collections: SyncCollectionData,
    /// 集合同步的运行期视图。
    #[serde(skip)]
    pub sync_runtime: SyncRuntime,
}

/// 键（按其范围键）在本设备是否不同步：用户选择优先；否则默认本机专属的项不同步。目录外键返回 `true`。
#[must_use]
pub fn sync_key_is_local(choices: &BTreeMap<String, bool>, key: &str) -> bool {
    // 成员选择 > 范围选择 > 目录默认值。
    if let Some(synced) = choices.get(key) {
        return !synced;
    }
    let scope = fluxdown_protocol::sync_scope_key(key);
    if let Some(synced) = choices.get(scope) {
        return !synced;
    }
    fluxdown_protocol::setting_spec(scope).is_none_or(|spec| !spec.default_synced)
}

/// 从已落盘的状态文件读取一项文本偏好，供没有内存状态的入口（一次性进程、系统通知回调）使用。
/// 文件或键不存在时返回 `None`；偏好写入在应答前已落盘，读到的就是用户刚保存的值。
pub(crate) fn persisted_text_preference(data_dir: &Path, key: &str) -> Option<String> {
    #[derive(Default, Deserialize)]
    #[serde(default)]
    struct PreferencesOnly {
        preferences: AgentPreferencesDto,
    }

    let path = data_dir.join(STATE_FILE);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return None,
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "could not read saved preferences");
            return None;
        }
    };
    match serde_json::from_slice::<PreferencesOnly>(&bytes) {
        Ok(state) => state
            .preferences
            .values
            .get(key)?
            .as_str()
            .map(str::to_owned),
        Err(error) => {
            tracing::warn!(path = %path.display(), %error, "could not parse saved preferences");
            None
        }
    }
}

impl AgentState {
    /// 把 daemon 数据纪元与本机观察基线(daemon 影子、集合对账记录)所属的纪元对齐。
    ///
    /// - 当前纪元缺失 / 空白(旧 daemon):不做任何事;
    /// - 之前没有记录(升级):只采纳当前纪元,不改动其它状态;
    /// - 纪元不同(换库 / 重置数据目录):丢弃 daemon 影子与集合对账记录,下一轮当作新设备合并——
    ///   观察不标脏、不推送「本机缺失」造成的删除,云端条目与拉取水位保留。
    ///
    /// 返回是否发生了纪元变化(基线已丢弃)。
    pub fn adopt_data_epoch(&mut self, current: Option<&str>) -> bool {
        let Some(current) = current.map(str::trim).filter(|epoch| !epoch.is_empty()) else {
            return false;
        };
        let mut changed = false;
        match self.sync_data_epoch.as_deref() {
            Some(stored) if stored == current => {}
            Some(_) => {
                self.sync_daemon_shadow.clear();
                self.sync_data_epoch = Some(current.to_owned());
                changed = true;
            }
            None => self.sync_data_epoch = Some(current.to_owned()),
        }
        match self.sync_collections.data_epoch.as_deref() {
            Some(stored) if stored == current => {}
            Some(_) => {
                self.sync_collections.members.clear();
                self.sync_collections.data_epoch = Some(current.to_owned());
                changed = true;
            }
            None => self.sync_collections.data_epoch = Some(current.to_owned()),
        }
        if changed {
            tracing::info!("daemon data epoch changed; discarding observed sync baselines");
        }
        changed
    }

    /// 重置同步水位:下一轮整拉。水位大于 0 时记下旧值(`sync_reset_from`),整拉前先从旧水位增量探测,
    /// 才能区分「别处删除了条目」与「云端被清空 / 数据丢失」;水位本来就是 0 时保持已有记录。
    pub fn reset_sync_watermark(&mut self) {
        if self.sync.revision > 0 {
            self.sync_reset_from = Some(self.sync.revision);
        }
        self.sync.revision = 0;
    }

    /// 把账号维度的状态（同步水位 / 脏键 / 远程任务与绑定）切换到 `uid`；返回是否发生了切换。
    ///
    /// 旧账号的同步数据与接单绑定暂存，重新登录同一账号时恢复；未登录期间产生的本地编辑（无所属账号）
    /// 被首个登录账号接管。远程任务投影属于账号，切换即清空，登录后由云端快照重建。
    pub fn bind_account(&mut self, uid: Option<&str>) -> bool {
        if self.account_uid.as_deref() == uid {
            return false;
        }
        let current = AccountSyncData {
            revision: self.sync.revision,
            reset_from: self.sync_reset_from.take(),
            entries: std::mem::take(&mut self.sync_entries),
            pulled: self.sync_pulled,
            remote_bindings: std::mem::take(&mut self.remote_bindings),
            remote_pending_creates: std::mem::take(&mut self.remote_pending_creates),
            remote_unreported_cancels: std::mem::take(&mut self.remote_unreported_cancels),
            offline_bindings: std::mem::take(&mut self.offline_bindings),
            collections: std::mem::take(&mut self.sync_collections),
        };
        let next = match (self.account_uid.take(), uid) {
            (Some(previous), _) => {
                self.sync_stash.insert(previous, current);
                while self.sync_stash.len() > SYNC_STASH_LIMIT {
                    let Some(oldest) = self.sync_stash.keys().next().cloned() else {
                        break;
                    };
                    self.sync_stash.remove(&oldest);
                }
                uid.and_then(|uid| self.sync_stash.remove(uid))
                    .unwrap_or_default()
            }
            // 未登录期间的本地编辑：新账号有暂存则恢复暂存，否则接管这些编辑（水位从 0 开始）。
            // 未登录时没有绑定可接管。
            (None, Some(uid)) => self.sync_stash.remove(uid).unwrap_or(AccountSyncData {
                revision: 0,
                reset_from: None,
                entries: current.entries,
                pulled: false,
                remote_bindings: BTreeMap::new(),
                remote_pending_creates: BTreeSet::new(),
                remote_unreported_cancels: BTreeSet::new(),
                offline_bindings: BTreeMap::new(),
                collections: SyncCollectionData::default(),
            }),
            (None, None) => AccountSyncData::default(),
        };
        self.sync.revision = next.revision;
        self.sync_reset_from = next.reset_from;
        self.sync_entries = next.entries;
        self.sync_pulled = next.pulled;
        self.remote_bindings = next.remote_bindings;
        self.remote_pending_creates = next.remote_pending_creates;
        self.remote_unreported_cancels = next.remote_unreported_cancels;
        self.offline_bindings = next.offline_bindings;
        self.sync_collections = next.collections;
        self.sync_runtime = SyncRuntime::default();
        self.account_uid = uid.map(str::to_owned);
        self.remote_tasks.clear();
        self.refresh_sync_projection();
        self.reset_sync_runtime();
        true
    }

    /// 升级前的状态没有 `account_uid`：已登录时把现有同步数据归属当前会话账号。
    pub fn adopt_session_account(&mut self) {
        if self.account_uid.is_none()
            && let Some(uid) = self
                .credentials
                .as_ref()
                .and_then(|credentials| credentials.session.as_ref())
                .map(|session| session.user.id.clone())
        {
            self.account_uid = Some(uid);
        }
    }

    /// 由 `sync_entries` 重新推导投影的脏键列表，并由逐项选择推导 `local_only_keys`（兼容旧客户端）。
    pub fn refresh_sync_projection(&mut self) {
        if !self.sync_choices_migrated {
            for key in std::mem::take(&mut self.sync.local_only_keys) {
                self.sync_choices.entry(key).or_insert(false);
            }
            self.sync_choices_migrated = true;
        }
        self.sync.dirty_keys = self
            .sync_entries
            .iter()
            .filter(|(_, entry)| entry.dirty)
            .map(|(key, _)| key.clone())
            .chain(self.sync_collections.purging.iter().cloned())
            .collect();
        self.sync.local_only_keys = fluxdown_protocol::SYNC_SETTING_SPECS
            .iter()
            .filter(|spec| sync_key_is_local(&self.sync_choices, spec.key))
            .map(|spec| spec.key.to_owned())
            .collect();
        self.sync.pending_count =
            u32::try_from(self.sync_collections.pending.len()).unwrap_or(u32::MAX);
    }

    /// 键在本设备是否不同步，见 [`sync_key_is_local`]。
    #[must_use]
    pub fn sync_is_local(&self, key: &str) -> bool {
        sync_key_is_local(&self.sync_choices, key)
    }

    /// 同步的运行期字段不随进程 / 账号存活。
    pub fn reset_sync_runtime(&mut self) {
        self.sync.connected = false;
        self.sync.halted = false;
        self.sync.last_error = None;
        self.sync.last_error_reason = None;
        self.sync.last_synced_at_unix_ms = None;
    }
}

/// 私有状态存储错误。
#[derive(Debug, thiserror::Error)]
pub enum StateError {
    #[error("agent state is already locked")]
    Locked,
    #[error("agent state I/O failed: {0}")]
    Io(#[from] std::io::Error),
    #[error("agent state JSON is invalid: {0}")]
    Json(#[from] serde_json::Error),
    #[error("agent state ACL setup failed: {0}")]
    Acl(String),
}

/// 损坏状态文件的隔离备份保留个数。
const CORRUPT_BACKUP_LIMIT: usize = 3;

/// 持有 agent 独占锁的状态存储。
///
/// 写盘按「序列化时取得的代际」排序：并发调用方各自在持有状态锁时序列化，写盘阶段只需
/// 串行化文件操作，较旧的快照永远不会覆盖较新的快照，慢盘 / ACL 也不会拖住状态锁。
pub struct StateStore {
    data_dir: PathBuf,
    state_path: PathBuf,
    lock: File,
    lock_released: CancellationToken,
    /// 触发 `lock_released`。字段在 [`Drop::drop`] 解锁之后才析构，触发时目录锁已经释放。
    _announce_release: DropGuard,
    /// 下一个快照代际。
    generation: AtomicU64,
    /// 已落盘的最新代际；同时充当写盘互斥锁。
    written: Mutex<u64>,
    /// 数据目录已一次性设置好可继承的 ACL（Windows：私有授权或便携目录的继承恢复），保存时不再
    /// 逐文件 spawn 子进程。
    acl_dir_ready: bool,
    /// 本进程网关 IPC 的 Windows 管道名：随端点文件发布，运行期改端口重写端点时保留。
    gateway_pipe: std::sync::OnceLock<String>,
}

impl Drop for StateStore {
    fn drop(&mut self) {
        // 只关文件不够：刚派生、还没 exec 的子进程仍继承着锁，紧接着的重启会被挡下。
        if let Err(error) = FileExt::unlock(&self.lock) {
            tracing::warn!(%error, "release agent data directory lock failed");
        }
    }
}

/// Windows 上锁争用是 `ERROR_LOCK_VIOLATION`，std 不把它映射为 `WouldBlock`。
fn is_lock_contended(error: &std::io::Error) -> bool {
    error.kind() == std::io::ErrorKind::WouldBlock
        || error
            .raw_os_error()
            .is_some_and(|code| fs2::lock_contended_error().raw_os_error() == Some(code))
}

impl StateStore {
    /// 最后一个持有者放手、`agent.lock` 释放之后触发。
    pub(crate) fn lock_released(&self) -> CancellationToken {
        self.lock_released.clone()
    }

    /// 打开状态目录并获取 `<data-dir>/agent.lock`。
    pub async fn open(data_dir: PathBuf) -> Result<Self, StateError> {
        tokio::fs::create_dir_all(&data_dir).await?;
        set_private_dir_permissions(&data_dir).await?;
        let lock_path = data_dir.join("agent.lock");
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(lock_path)?;
        lock.try_lock_exclusive().map_err(|error| {
            if is_lock_contended(&error) {
                StateError::Locked
            } else {
                StateError::Io(error)
            }
        })?;
        let acl_dir_ready = match apply_windows_dir_acl(&data_dir).await {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(error = %error, "agent data directory ACL setup failed; falling back to per-file ACL");
                false
            }
        };
        remove_stale_temp_files(&data_dir).await;
        let lock_released = CancellationToken::new();
        Ok(Self {
            state_path: data_dir.join(STATE_FILE),
            data_dir,
            lock,
            _announce_release: lock_released.clone().drop_guard(),
            lock_released,
            generation: AtomicU64::new(1),
            written: Mutex::new(0),
            acl_dir_ready,
            gateway_pipe: std::sync::OnceLock::new(),
        })
    }

    /// 读取状态；文件不存在时返回默认状态。
    ///
    /// 文件损坏（JSON 无法解析）时不让 agent 启动失败：把坏文件隔离为
    /// `agent-state.corrupt-<毫秒时间戳>.json` 备份，并以默认状态启动。
    pub async fn load(&self) -> Result<AgentState, StateError> {
        let bytes = match tokio::fs::read(&self.state_path).await {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Ok(AgentState::default());
            }
            Err(error) => return Err(StateError::Io(error)),
        };
        match serde_json::from_slice::<AgentState>(&bytes) {
            Ok(mut state) => {
                state.reset_sync_runtime();
                Ok(state)
            }
            Err(error) => {
                let backup = self.quarantine_corrupt_state().await?;
                tracing::error!(
                    error = %error,
                    backup = %backup.display(),
                    "agent state file is corrupt; started with default state (backup kept)"
                );
                Ok(AgentState::default())
            }
        }
    }

    async fn quarantine_corrupt_state(&self) -> Result<PathBuf, StateError> {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_millis());
        let backup = self
            .data_dir
            .join(format!("agent-state.corrupt-{stamp:020}.json"));
        tokio::fs::rename(&self.state_path, &backup).await?;
        match tokio::fs::read_dir(&self.data_dir).await {
            Ok(mut entries) => {
                let mut backups = Vec::new();
                loop {
                    let entry = match entries.next_entry().await {
                        Ok(Some(entry)) => entry,
                        Ok(None) => break,
                        Err(error) => {
                            tracing::warn!(path = %self.data_dir.display(), error = %error, "could not enumerate corrupt agent state backups");
                            break;
                        }
                    };
                    let name = entry.file_name().to_string_lossy().into_owned();
                    if name.starts_with("agent-state.corrupt-") && name.ends_with(".json") {
                        backups.push(entry.path());
                    }
                }
                backups.sort();
                let surplus = backups.len().saturating_sub(CORRUPT_BACKUP_LIMIT);
                for stale in backups.into_iter().take(surplus) {
                    // 已消失的旧备份无需再清理，其他失败不能掩盖隔离结果。
                    if let Err(error) = tokio::fs::remove_file(&stale).await
                        && error.kind() != std::io::ErrorKind::NotFound
                    {
                        tracing::warn!(path = %stale.display(), error = %error, "could not prune old corrupt agent state backup");
                    }
                }
            }
            Err(error) => {
                tracing::warn!(path = %self.data_dir.display(), error = %error, "could not list corrupt agent state backups");
            }
        }
        Ok(backup)
    }

    /// temp-write + fsync + atomic rename 持久化完整状态。
    ///
    /// 调用方可以持有状态锁调用（序列化在第一个 await 之前完成）；更推荐用 [`StateStore::persist`]
    /// 在写盘期间释放状态锁。
    pub async fn save(&self, state: &AgentState) -> Result<(), StateError> {
        let bytes = serde_json::to_vec(state)?;
        let generation = self.generation.fetch_add(1, Ordering::SeqCst);
        self.write_snapshot(generation, &bytes).await
    }

    /// 持有状态锁只做序列化，写盘期间不占用状态锁。
    pub async fn persist(&self, state: &Mutex<AgentState>) -> Result<(), StateError> {
        let (bytes, generation) = {
            let state = state.lock().await;
            let bytes = serde_json::to_vec(&*state)?;
            (bytes, self.generation.fetch_add(1, Ordering::SeqCst))
        };
        self.write_snapshot(generation, &bytes).await
    }

    /// 读取旁路保存的设备身份（`<data-dir>/device-id`）；不存在、读失败或内容不合法时返回 `None`。
    ///
    /// 设备身份是 FluxCloud 识别「同一台设备」的唯一依据（任务只对发起端 / 执行端可见）。它另存一份，
    /// `agent-state.json` 损坏被隔离、以默认状态启动时仍能找回原身份，重新登录后认回自己的任务。
    pub(crate) async fn load_device_id(&self) -> Option<String> {
        let path = self.data_dir.join(DEVICE_ID_FILE);
        match tokio::fs::read(&path).await {
            Ok(bytes) => {
                let id = String::from_utf8(bytes).ok()?;
                let id = id.trim();
                valid_device_id(id).then(|| id.to_owned())
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => {
                tracing::warn!(path = %path.display(), error = %error, "could not read the saved device identity");
                None
            }
        }
    }

    /// 让旁路设备身份文件与 `device_id` 一致；内容相同不写盘（空闲静默：只在首次 / 身份变化时写一次）。
    pub(crate) async fn save_device_id(&self, device_id: &str) -> Result<(), StateError> {
        if !valid_device_id(device_id) {
            return Ok(());
        }
        let path = self.data_dir.join(DEVICE_ID_FILE);
        match tokio::fs::read(&path).await {
            Ok(current) if current == device_id.as_bytes() => return Ok(()),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(StateError::Io(error)),
        }
        self.write_atomic(&path, ".device-id", device_id.as_bytes())
            .await
    }

    /// 记下本进程网关 IPC 的 Windows 管道名；之后每次发布端点都带上它。只在启动时设置一次。
    pub(crate) fn set_gateway_pipe(&self, pipe: String) {
        if self.gateway_pipe.set(pipe).is_err() {
            tracing::debug!("gateway IPC pipe name was already recorded");
        }
    }

    /// 发布桌面 Gateway 的当前端点；与 bearer 同目录，不携带任何凭据。
    /// 在已验证的运行期切换与启动时调用；相同内容不重复写盘。
    pub(crate) async fn save_gateway_endpoint(
        &self,
        directory: &Path,
        bound: std::net::SocketAddr,
    ) -> Result<(), StateError> {
        let path = directory.join(GATEWAY_ENDPOINT_FILE);
        let rpc_address = gateway_client_address(bound);
        let bytes = serde_json::to_vec(&LocalEndpoint {
            rpc_url: format!("ws://{rpc_address}/rpc"),
            pipe: self.gateway_pipe.get().cloned(),
        })?;
        match tokio::fs::read(&path).await {
            Ok(current) if current == bytes => return Ok(()),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(StateError::Io(error)),
        }
        tokio::fs::create_dir_all(directory).await?;
        self.write_atomic(&path, ".gateway-endpoint", &bytes).await
    }

    /// 状态锁由调用方持有。两个私有文件都落定前，不提交 listener 或发布 GatewayChanged。
    /// 保留原始文件内容，也覆盖 rename 成功但父目录 fsync 失败的回滚路径。
    pub(crate) async fn save_gateway_change(
        &self,
        state: &AgentState,
        directory: &Path,
        bound: std::net::SocketAddr,
    ) -> Result<(), StateError> {
        let endpoint_path = directory.join(GATEWAY_ENDPOINT_FILE);
        let old_state = read_optional_file(&self.state_path).await?;
        let old_endpoint = read_optional_file(&endpoint_path).await?;
        let result = async {
            self.save_gateway_endpoint(directory, bound).await?;
            self.save(state).await
        }
        .await;
        if let Err(error) = result {
            let endpoint_rollback = self
                .restore_gateway_file(&endpoint_path, ".gateway-endpoint", old_endpoint.as_deref())
                .await;
            let state_rollback = self
                .restore_gateway_file(&self.state_path, ".agent-state", old_state.as_deref())
                .await;
            let mut first_rollback_error = None;
            for rollback in [endpoint_rollback, state_rollback] {
                if let Err(rollback) = rollback {
                    tracing::error!(error = %error, rollback = %rollback, "gateway persistence rollback failed");
                    if first_rollback_error.is_none() {
                        first_rollback_error = Some(rollback);
                    }
                }
            }
            if let Some(rollback) = first_rollback_error {
                return Err(StateError::Io(std::io::Error::other(format!(
                    "{error}; gateway rollback failed: {rollback}"
                ))));
            }
            return Err(error);
        }
        Ok(())
    }

    async fn restore_gateway_file(
        &self,
        path: &Path,
        prefix: &str,
        previous: Option<&[u8]>,
    ) -> Result<(), StateError> {
        if read_optional_file(path).await?.as_deref() == previous {
            return Ok(());
        }
        if path == self.state_path {
            // A newer rollback generation also fences already-serialized stale snapshots.
            let generation = self.generation.fetch_add(1, Ordering::SeqCst);
            let mut written = self.written.lock().await;
            match previous {
                Some(bytes) => self.write_atomic(path, prefix, bytes).await?,
                None => remove_optional_file(path).await?,
            }
            *written = generation;
        } else {
            match previous {
                Some(bytes) => self.write_atomic(path, prefix, bytes).await?,
                None => remove_optional_file(path).await?,
            }
        }
        Ok(())
    }

    #[cfg(test)]
    pub(crate) async fn hold_state_write(&self) -> tokio::sync::MutexGuard<'_, u64> {
        self.written.lock().await
    }

    async fn write_snapshot(&self, generation: u64, bytes: &[u8]) -> Result<(), StateError> {
        let mut written = self.written.lock().await;
        if generation < *written {
            // 更新的快照已经落盘。
            return Ok(());
        }
        let result = self
            .write_atomic(&self.state_path, ".agent-state", bytes)
            .await;
        if result.is_ok() {
            *written = generation;
        }
        result
    }

    async fn write_atomic(
        &self,
        destination: &Path,
        prefix: &str,
        bytes: &[u8],
    ) -> Result<(), StateError> {
        let directory = destination.parent().unwrap_or(&self.data_dir);
        let temp = directory.join(format!("{prefix}.{}.tmp", Uuid::new_v4()));
        let result = self.write_temp_then_rename(&temp, destination, bytes).await;
        if result.is_err() {
            // 创建临时文件前失败或 rename 后 fsync 失败时，临时路径可能本就不存在。
            if let Err(error) = tokio::fs::remove_file(&temp).await
                && error.kind() != std::io::ErrorKind::NotFound
            {
                tracing::warn!(path = %temp.display(), error = %error, "could not remove failed agent atomic file");
            }
        }
        result
    }

    async fn write_temp_then_rename(
        &self,
        temp: &Path,
        destination: &Path,
        bytes: &[u8],
    ) -> Result<(), StateError> {
        let mut file = tokio::fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(temp)
            .await?;
        set_private_file_permissions(temp).await?;
        if !self.acl_dir_ready || temp.parent() != Some(self.data_dir.as_path()) {
            apply_windows_acl(temp).await?;
        }
        file.write_all(bytes).await?;
        file.sync_all().await?;
        drop(file);
        tokio::fs::rename(temp, destination).await?;
        sync_parent(destination.parent().unwrap_or(&self.data_dir)).await?;
        Ok(())
    }

    #[must_use]
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }
}

/// Only wildcard binds need a loopback substitution; specific LAN and IPv6 addresses stay intact.
pub(crate) fn gateway_client_address(bound: std::net::SocketAddr) -> std::net::SocketAddr {
    let ip = match bound.ip() {
        std::net::IpAddr::V4(ip) if ip.is_unspecified() => std::net::Ipv4Addr::LOCALHOST.into(),
        std::net::IpAddr::V6(ip) if ip.is_unspecified() => std::net::Ipv6Addr::LOCALHOST.into(),
        ip => ip,
    };
    std::net::SocketAddr::new(ip, bound.port())
}

async fn read_optional_file(path: &Path) -> Result<Option<Vec<u8>>, StateError> {
    match tokio::fs::read(path).await {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(StateError::Io(error)),
    }
}

async fn remove_optional_file(path: &Path) -> Result<(), StateError> {
    match tokio::fs::remove_file(path).await {
        Ok(()) => {
            sync_parent(path.parent().unwrap_or_else(|| Path::new("."))).await?;
            Ok(())
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(StateError::Io(error)),
    }
}

/// 清理上次崩溃遗留的临时状态文件（调用方已持有独占锁，不会误删并发写入）。
async fn remove_stale_temp_files(dir: &Path) {
    let mut entries = match tokio::fs::read_dir(dir).await {
        Ok(entries) => entries,
        Err(error) => {
            tracing::warn!(path = %dir.display(), error = %error, "could not list stale agent state temp files");
            return;
        }
    };
    loop {
        let entry = match entries.next_entry().await {
            Ok(Some(entry)) => entry,
            Ok(None) => break,
            Err(error) => {
                tracing::warn!(path = %dir.display(), error = %error, "could not enumerate stale agent state temp files");
                break;
            }
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        // 清理时已消失的文件已达成目的；保留其他失败的诊断。
        if (name.starts_with(".agent-state.")
            || name.starts_with(".gateway-endpoint.")
            || name.starts_with(".device-id.")
            || name.starts_with(".setup-bootstrap.")
            || name.starts_with(crate::startup_failure::TEMP_PREFIX))
            && name.ends_with(".tmp")
            && let Err(error) = tokio::fs::remove_file(entry.path()).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(file = %name, error = %error, "could not remove stale agent state temp file");
        }
    }
}

#[cfg(unix)]
pub(crate) async fn set_private_dir_permissions(path: &Path) -> Result<(), std::io::Error> {
    use std::os::unix::fs::PermissionsExt;
    tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).await
}

#[cfg(not(unix))]
pub(crate) async fn set_private_dir_permissions(_path: &Path) -> Result<(), std::io::Error> {
    Ok(())
}

#[cfg(unix)]
pub(crate) async fn set_private_file_permissions(path: &Path) -> Result<(), std::io::Error> {
    use std::os::unix::fs::PermissionsExt;
    tokio::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).await
}

#[cfg(not(unix))]
pub(crate) async fn set_private_file_permissions(_path: &Path) -> Result<(), std::io::Error> {
    Ok(())
}

#[cfg(unix)]
async fn sync_parent(path: &Path) -> Result<(), std::io::Error> {
    File::open(path)?.sync_all()
}

#[cfg(not(unix))]
async fn sync_parent(_path: &Path) -> Result<(), std::io::Error> {
    Ok(())
}

/// 私有 ACL 授予的账户：当前用户、SYSTEM 与本机 Administrators 组。保留后两者，管理员在账户 SID
/// 变化（重装系统、换账户）后仍能接管目录，不会出现连管理员都打不开的数据目录（#1222）。
/// 与 daemon `private_fs.rs` 同一组授权。
#[cfg(windows)]
const PRIVATE_ACL_EXTRA_SIDS: [&str; 2] = ["S-1-5-18", "S-1-5-32-544"];

/// 便携目录已恢复为继承父目录 ACL 的标记：存在即不再重复（`icacls /reset /T` 需遍历整棵树）。
#[cfg(windows)]
const INHERITED_ACL_MARKER: &str = ".acl-inherited";

/// 便携版（exe 旁有 `portable` 标记）的数据不收紧 ACL，沿用所在文件夹的权限：便携目录本就随
/// 文件夹在机器与账户之间迁移，旁边的程序文件同样只受文件夹权限保护；锁给单一 SID 后，重装系统
/// 或换账户即连管理员都打不开（#1222）。
#[cfg(windows)]
fn acl_exempt(path: &Path) -> bool {
    crate::runtime::portable_data_dir().is_some_and(|portable| path.starts_with(portable))
}

/// `%SystemRoot%\System32\icacls.exe`；取不到时退回按 PATH 查找。
#[cfg(windows)]
fn icacls_program() -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(|root| PathBuf::from(root).join("System32").join("icacls.exe"))
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("icacls"))
}

#[cfg(windows)]
async fn run_icacls(path: &Path, args: Vec<String>) -> Result<(), StateError> {
    use std::os::windows::process::CommandExt;

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    let path = path.to_owned();
    let status = tokio::task::spawn_blocking(move || {
        std::process::Command::new(icacls_program())
            .arg(path)
            .args(args)
            .creation_flags(CREATE_NO_WINDOW)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
    })
    .await
    .map_err(|error| StateError::Acl(error.to_string()))??;
    if status.success() {
        Ok(())
    } else {
        Err(StateError::Acl(format!("icacls failed ({status})")))
    }
}

/// 去掉继承，只授予当前用户、SYSTEM 与 Administrators 完全控制。SID 取自进程令牌
/// （`platform::pipe_security`），不依赖 `whoami` 与控制台代码页。
#[cfg(windows)]
async fn icacls_grant_full(path: &Path, inheritable: bool) -> Result<(), StateError> {
    let sid = crate::platform::pipe_security::current_user_sid()?;
    let inherit = if inheritable { "(OI)(CI)" } else { "" };
    let mut args = vec!["/inheritance:r".to_owned(), "/grant:r".to_owned()];
    args.extend(
        std::iter::once(sid.as_str())
            .chain(PRIVATE_ACL_EXTRA_SIDS)
            .map(|sid| format!("*{sid}:{inherit}(F)")),
    );
    run_icacls(path, args).await
}

/// 便携目录：一次性把整棵树恢复为继承所在文件夹的 ACL（撤销旧版本锁给单一 SID 的权限）。
/// 失败只记录：可能有旧版本留下、当前账户无权改的条目；结果写入标记，不在每次启动重复遍历。
#[cfg(windows)]
async fn restore_inherited_acl(path: &Path) -> Result<(), StateError> {
    let marker = path.join(INHERITED_ACL_MARKER);
    if tokio::fs::try_exists(&marker).await? {
        return Ok(());
    }
    let args = ["/reset", "/T", "/C", "/Q"].map(str::to_owned).to_vec();
    if let Err(error) = run_icacls(path, args).await {
        tracing::warn!(path = %path.display(), error = %error, "could not restore inherited ACLs on the portable data directory");
    }
    tokio::fs::write(&marker, b"").await?;
    Ok(())
}

/// 单个文件仅当前用户（及 SYSTEM / Administrators）可访问；便携目录内不收紧。
#[cfg(windows)]
pub(crate) async fn apply_windows_acl(path: &Path) -> Result<(), StateError> {
    if acl_exempt(path) {
        return Ok(());
    }
    icacls_grant_full(path, false).await
}

/// 数据目录仅当前用户（及 SYSTEM / Administrators）可访问，且 ACL 可继承：其后在目录内新建的文件
/// 自动继承，无需每次保存都 spawn `icacls`。便携目录改为恢复继承（见 [`acl_exempt`]）。
#[cfg(windows)]
pub(crate) async fn apply_windows_dir_acl(path: &Path) -> Result<(), StateError> {
    if acl_exempt(path) {
        return restore_inherited_acl(path).await;
    }
    icacls_grant_full(path, true).await
}

#[cfg(not(windows))]
pub(crate) async fn apply_windows_acl(_path: &Path) -> Result<(), StateError> {
    Ok(())
}

#[cfg(not(windows))]
pub(crate) async fn apply_windows_dir_acl(_path: &Path) -> Result<(), StateError> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use tokio::sync::Mutex;

    use super::{AgentState, DEVICE_ID_FILE, PersistedSyncEntry, StateError, StateStore};

    #[test]
    fn platform_lock_contention_error_is_recognized() {
        assert!(super::is_lock_contended(&fs2::lock_contended_error()));
        assert!(super::is_lock_contended(&std::io::Error::from(
            std::io::ErrorKind::WouldBlock
        )));
        assert!(!super::is_lock_contended(&std::io::Error::from(
            std::io::ErrorKind::PermissionDenied
        )));
    }

    fn temp_dir(label: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "fluxdown_agent_{label}_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ))
    }

    fn dirty_entry(value: &str) -> PersistedSyncEntry {
        PersistedSyncEntry {
            value: serde_json::json!(value),
            version: 1,
            dirty: true,
            deleted: false,
            edited_at_ms: None,
            last_device: None,
        }
    }

    #[test]
    fn account_switch_isolates_sync_watermark_dirty_keys_and_remote_state() {
        let mut state = AgentState::default();
        // 未登录期间的本地编辑被首个登录账号接管，水位从 0 开始。
        state
            .sync_entries
            .insert("appearance.theme_mode".to_owned(), dirty_entry("dark"));
        state.sync.revision = 9;
        assert!(state.bind_account(Some("user-a")));
        assert_eq!(state.sync.revision, 0);
        assert!(state.sync_entries["appearance.theme_mode"].dirty);
        assert_eq!(state.sync.dirty_keys, ["appearance.theme_mode"]);

        state.sync.revision = 40;
        state
            .remote_tasks
            .push(serde_json::from_value(serde_json::json!({"id": "r1"})).expect("remote task"));
        state
            .remote_bindings
            .insert("r1".to_owned(), "t1".to_owned());

        // 切到账号 B：A 的脏键与水位不外泄，远程任务 / 绑定清空。
        assert!(state.bind_account(Some("user-b")));
        assert_eq!(state.sync.revision, 0);
        assert!(state.sync_entries.is_empty());
        assert!(state.sync.dirty_keys.is_empty());
        assert!(state.remote_tasks.is_empty());
        assert!(state.remote_bindings.is_empty());
        state
            .remote_bindings
            .insert("rb".to_owned(), "tb".to_owned());

        // 登出后再登录 A：恢复 A 的水位、脏键与接单绑定（本机仍是这些任务的执行端），B 的绑定不串号。
        state.sync.revision = 5;
        assert!(state.bind_account(None));
        assert_eq!(state.account_uid, None);
        assert!(state.remote_bindings.is_empty());
        assert!(state.bind_account(Some("user-a")));
        assert_eq!(state.sync.revision, 40);
        assert!(state.sync_entries["appearance.theme_mode"].dirty);
        assert_eq!(
            state.remote_bindings,
            BTreeMap::from([("r1".to_owned(), "t1".to_owned())])
        );
        assert!(state.remote_tasks.is_empty(), "投影由云端快照重建");
        assert!(state.bind_account(Some("user-b")));
        assert_eq!(
            state.remote_bindings,
            BTreeMap::from([("rb".to_owned(), "tb".to_owned())])
        );
        assert!(state.bind_account(Some("user-a")));

        // 相同账号再次绑定是空操作。
        assert!(!state.bind_account(Some("user-a")));
    }

    #[test]
    fn stash_is_bounded() {
        let mut state = AgentState::default();
        for index in 0..20 {
            state.bind_account(Some(&format!("user-{index:02}")));
        }
        assert!(state.sync_stash.len() <= super::SYNC_STASH_LIMIT);
    }

    #[tokio::test]
    async fn gateway_endpoint_is_private_credential_free_and_only_rewritten_on_change() {
        let dir = temp_dir("gateway_endpoint");
        let store = StateStore::open(dir.clone()).await.expect("open store");
        // 显式 bearer 覆盖目录与 agent 状态目录可以不同。
        let endpoint_dir = dir.join("bearer-location");
        tokio::fs::create_dir(&endpoint_dir)
            .await
            .expect("create external bearer directory");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            tokio::fs::set_permissions(&endpoint_dir, std::fs::Permissions::from_mode(0o755))
                .await
                .expect("set external directory permissions");
        }
        let bound = "0.0.0.0:17999".parse().expect("LAN bind");
        store
            .save_gateway_endpoint(&endpoint_dir, bound)
            .await
            .expect("publish endpoint");
        let path = endpoint_dir.join("gateway-endpoint.json");
        let first = tokio::fs::read(&path).await.expect("read endpoint");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&first).expect("endpoint JSON"),
            serde_json::json!({ "rpcUrl": "ws://127.0.0.1:17999/rpc" })
        );
        let metadata = tokio::fs::metadata(&path).await.expect("endpoint metadata");
        store
            .save_gateway_endpoint(&endpoint_dir, bound)
            .await
            .expect("publish identical endpoint");
        let unchanged = tokio::fs::metadata(&path)
            .await
            .expect("unchanged metadata");
        assert_eq!(
            metadata.modified().expect("first modification time"),
            unchanged.modified().expect("unchanged modification time")
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            assert_eq!(metadata.permissions().mode() & 0o777, 0o600);
            assert_eq!(
                metadata.ino(),
                unchanged.ino(),
                "identical endpoint must not be replaced"
            );
            assert_eq!(
                tokio::fs::metadata(&endpoint_dir)
                    .await
                    .expect("external directory metadata")
                    .permissions()
                    .mode()
                    & 0o777,
                0o755,
                "endpoint publication must not chmod an external bearer parent"
            );
        }
        store
            .save_gateway_endpoint(&endpoint_dir, "[::1]:18001".parse().expect("IPv6 loopback"))
            .await
            .expect("publish changed endpoint");
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(
                &tokio::fs::read(&path).await.expect("read changed endpoint")
            )
            .expect("changed endpoint JSON"),
            serde_json::json!({ "rpcUrl": "ws://[::1]:18001/rpc" })
        );
        let temps: Vec<_> = std::fs::read_dir(&endpoint_dir)
            .expect("list endpoint directory")
            .map(|entry| entry.expect("read endpoint directory entry").file_name())
            .filter(|name| name.to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(
            temps.is_empty(),
            "endpoint atomic writes must not leak temporary files"
        );
        drop(store);
        if let Err(error) = tokio::fs::remove_dir_all(&dir).await {
            tracing::warn!(path = %dir.display(), error = %error, "remove endpoint test directory");
        }
    }

    #[tokio::test]
    async fn gateway_endpoint_io_failure_is_reported_without_replacing_the_destination() {
        let dir = temp_dir("gateway_endpoint_failure");
        let store = StateStore::open(dir.clone()).await.expect("open store");
        let path = dir.join("gateway-endpoint.json");
        tokio::fs::create_dir(&path)
            .await
            .expect("block endpoint destination");
        let error = store
            .save_gateway_endpoint(&dir, "127.0.0.1:18001".parse().expect("loopback bind"))
            .await
            .expect_err("endpoint failure must propagate");
        assert!(matches!(error, StateError::Io(_)));
        assert!(
            path.is_dir(),
            "failed endpoint write must preserve the destination"
        );
        drop(store);
        if let Err(error) = tokio::fs::remove_dir_all(&dir).await {
            tracing::warn!(path = %dir.display(), error = %error, "remove failed endpoint directory");
        }
    }

    #[tokio::test]
    async fn failed_atomic_rename_removes_temp_and_does_not_report_a_saved_snapshot() {
        let dir = temp_dir("state_failed_rename");
        let store = StateStore::open(dir.clone()).await.expect("open store");
        // 用目录阻止状态文件原子替换：temp 已创建且写入，rename 必须失败。
        let state_path = dir.join("agent-state.json");
        tokio::fs::create_dir(&state_path)
            .await
            .expect("block state rename");
        let state = AgentState {
            device_id: "must-not-report-saved".to_owned(),
            ..AgentState::default()
        };
        let error = store
            .save(&state)
            .await
            .expect_err("state rename must fail");
        assert!(matches!(error, StateError::Io(_)));
        assert!(
            state_path.is_dir(),
            "failed save must preserve the destination"
        );
        let temps: Vec<_> = std::fs::read_dir(&dir)
            .expect("list state directory")
            .map(|entry| entry.expect("read state directory entry").file_name())
            .filter(|name| name.to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(
            temps.is_empty(),
            "failed save must remove its temporary snapshot"
        );
        tokio::fs::remove_dir(&state_path)
            .await
            .expect("unblock state rename");
        store.save(&state).await.expect("save after rename failure");
        assert_eq!(
            store.load().await.expect("load saved state").device_id,
            state.device_id
        );
        drop(store);
        if let Err(error) = tokio::fs::remove_dir_all(&dir).await {
            tracing::warn!(path = %dir.display(), error = %error, "remove failed rename directory");
        }
    }

    #[tokio::test]
    async fn corrupt_state_is_quarantined_and_agent_starts_from_default() {
        let dir = temp_dir("state_corrupt");
        let store = StateStore::open(dir.clone()).await.expect("open store");
        tokio::fs::write(dir.join("agent-state.json"), b"{ not json")
            .await
            .expect("write corrupt state");
        let loaded = store
            .load()
            .await
            .expect("corrupt state must not fail load");
        assert!(loaded.device_id.is_empty());
        assert!(!dir.join("agent-state.json").exists());
        let backups = std::fs::read_dir(&dir)
            .expect("list dir")
            .map(|entry| entry.expect("read backup directory entry"))
            .filter(|entry| {
                entry
                    .file_name()
                    .to_string_lossy()
                    .starts_with("agent-state.corrupt-")
            })
            .count();
        assert_eq!(backups, 1);
        // 之后可以正常保存并读回。
        let state = AgentState {
            device_id: "fresh".to_owned(),
            ..AgentState::default()
        };
        store.save(&state).await.expect("save after recovery");
        assert_eq!(store.load().await.expect("reload").device_id, "fresh");
        drop(store);
        if let Err(error) = std::fs::remove_dir_all(&dir) {
            tracing::warn!(path = %dir.display(), error = %error, "remove recovered state directory");
        }
    }

    /// 设备身份旁路文件：状态文件损坏被隔离后仍能读回原身份；不合法内容不被采用；内容相同不重写。
    #[tokio::test]
    async fn device_identity_backup_survives_a_corrupt_state_file() {
        let dir = temp_dir("state_device_id");
        let store = StateStore::open(dir.clone()).await.expect("open store");
        assert_eq!(store.load_device_id().await, None);
        store
            .save_device_id("device-1")
            .await
            .expect("save device id");
        let path = dir.join(DEVICE_ID_FILE);
        let written = std::fs::metadata(&path)
            .expect("device id file")
            .modified()
            .expect("mtime");
        store
            .save_device_id("device-1")
            .await
            .expect("save unchanged device id");
        assert_eq!(
            std::fs::metadata(&path)
                .expect("device id file")
                .modified()
                .expect("mtime"),
            written,
            "内容相同不重写"
        );

        tokio::fs::write(dir.join("agent-state.json"), b"{ not json")
            .await
            .expect("write corrupt state");
        assert!(store.load().await.expect("load").device_id.is_empty());
        assert_eq!(store.load_device_id().await.as_deref(), Some("device-1"));

        for invalid in ["", "has space", "a\u{0}b"] {
            tokio::fs::write(&path, invalid)
                .await
                .expect("write invalid id");
            assert_eq!(store.load_device_id().await, None, "{invalid:?}");
        }
        store
            .save_device_id("bad id")
            .await
            .expect("invalid id is ignored");
        drop(store);
        if let Err(error) = std::fs::remove_dir_all(&dir) {
            tracing::warn!(path = %dir.display(), error = %error, "remove device id directory");
        }
    }

    #[tokio::test]
    async fn concurrent_persists_never_let_an_older_snapshot_win() {
        let dir = temp_dir("state_persist_order");
        let store = Arc::new(StateStore::open(dir.clone()).await.expect("open store"));
        let state = Arc::new(Mutex::new(AgentState::default()));
        let mut tasks = Vec::new();
        for index in 0..16 {
            let store = store.clone();
            let state = state.clone();
            tasks.push(tokio::spawn(async move {
                state.lock().await.device_name = format!("name-{index}");
                store.persist(&state).await.expect("persist");
            }));
        }
        for task in tasks {
            task.await.expect("join persist task");
        }
        let in_memory = state.lock().await.device_name.clone();
        assert_eq!(store.load().await.expect("load").device_name, in_memory);
        let temps = std::fs::read_dir(&dir)
            .expect("list dir")
            .map(|entry| entry.expect("read state directory entry"))
            .filter(|entry| entry.file_name().to_string_lossy().ends_with(".tmp"))
            .count();
        assert_eq!(temps, 0, "no temp files may leak");
        drop(store);
        if let Err(error) = std::fs::remove_dir_all(&dir) {
            tracing::warn!(path = %dir.display(), error = %error, "remove concurrent persist directory");
        }
    }

    #[tokio::test]
    async fn state_is_atomic_private_and_exclusively_locked() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdown_agent_state_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let store = StateStore::open(dir.clone()).await.expect("open store");
        assert!(matches!(
            StateStore::open(dir.clone()).await,
            Err(StateError::Locked)
        ));
        let state = AgentState {
            device_id: "device-1".to_owned(),
            device_name: "Desktop".to_owned(),
            platform: "linux".to_owned(),
            ..AgentState::default()
        };
        store.save(&state).await.expect("save");
        let loaded = store.load().await.expect("load");
        assert_eq!(loaded.device_id, "device-1");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.join("agent-state.json"))
                .expect("metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }
        drop(store);
        let reopened = StateStore::open(dir.clone()).await.expect("reopen");
        drop(reopened);
        if let Err(error) = std::fs::remove_dir_all(&dir) {
            tracing::warn!(path = %dir.display(), error = %error, "remove state directory");
        }
    }
}
