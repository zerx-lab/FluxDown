//! 引擎领域数据类型。
//!
//! 纯引擎数据模型，不依赖 UI 或 FFI。宿主负责转换为各自的 wire DTO；
//! 字段语义保持持久化数据与协议兼容。

use serde::Deserialize;
use serde::Serialize;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Instant;

/// 内置「主队列」的固定 ID。所有未显式指定队列的新任务归入此队列；
/// 不可删除、不可重命名（宿主 UI 按 ID 本地化显示名称）；始终运行，
/// 不可停止、不可定时（见 [`is_always_running_queue`]）。
pub const MAIN_QUEUE_ID: &str = "main";

/// 内置「稍后下载」队列的固定 ID。默认停止；「稍后下载」入口在未选
/// 队列时落入此队列。不可删除、不可重命名。
pub const LATER_QUEUE_ID: &str = "later";

/// 判断队列 ID 是否为内置队列（`main`/`later`）。
///
/// # Examples
///
/// ```
/// use fluxdown_engine::model::{is_builtin_queue, MAIN_QUEUE_ID};
/// assert!(is_builtin_queue(MAIN_QUEUE_ID));
/// assert!(!is_builtin_queue("some-uuid"));
/// ```
pub fn is_builtin_queue(queue_id: &str) -> bool {
    queue_id == MAIN_QUEUE_ID || queue_id == LATER_QUEUE_ID
}

/// 队列是否恒运行：主队列是新建下载的默认目标，停掉它会让新任务与
/// 「全部恢复」静默失效，所以不可停止、不可设每日定时（启动时由
/// [`crate::db::Db::seed_builtin_queues`] 迁移存量停止 / 定时状态）。
///
/// # Examples
///
/// ```
/// use fluxdown_engine::model::{is_always_running_queue, LATER_QUEUE_ID, MAIN_QUEUE_ID};
/// assert!(is_always_running_queue(MAIN_QUEUE_ID));
/// assert!(!is_always_running_queue(LATER_QUEUE_ID));
/// ```
pub fn is_always_running_queue(queue_id: &str) -> bool {
    queue_id == MAIN_QUEUE_ID
}

/// Source-provided archive classification hints. These are descriptive metadata only:
/// never credentials, URLs, or filesystem paths.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct ArchiveMetadata {
    pub platform: String,
    pub media_kind: String,
    pub creator_id: String,
    pub creator_name: String,
    pub series_id: String,
    pub series_title: String,
    pub collection_id: String,
    pub collection_title: String,
}

/// Lifecycle stage of an archive decision.
///
/// ```
/// use fluxdown_engine::model::ArchivePhase;
/// assert_eq!(serde_json::to_string(&ArchivePhase::Complete).unwrap(), "\"complete\"");
/// ```
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub enum ArchivePhase {
    /// Before writing a single file, or when choosing a task group's root.
    #[default]
    Start,
    /// After final processing of a complete single-file artifact.
    Complete,
}

/// Content-observed format facts, independent of the name and HTTP response MIME.
///
/// ```
/// use fluxdown_engine::model::ArchiveDetectedType;
/// let detected = ArchiveDetectedType { kind: "image", mime: "image/png".into(), extension: "png".into() };
/// assert_eq!(detected.mime, "image/png");
/// ```
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize)]
pub struct ArchiveDetectedType {
    /// The recognizer's broad format kind, not a user-defined classification.
    pub kind: &'static str,
    /// Content-observed media type.
    pub mime: String,
    /// Canonical format extension without the dot; never a rename instruction.
    pub extension: String,
}

/// Context passed to archive-folder plugins.
#[derive(Debug, Clone, Default, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ArchiveContext {
    pub file_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<ArchiveMetadata>,
    pub is_group: bool,
    /// Start prediction or completed-artifact decision.
    pub phase: ArchivePhase,
    /// UTC creation date (`YYYY-MM-DD`); empty for invalid legacy timestamps.
    pub created_date: String,
    /// Bounded local content recognition; absent before completion or when unknown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detected_type: Option<ArchiveDetectedType>,
    /// Whether this host supports resolving archive category identifiers.
    pub category_routing: bool,
    /// Bounded hexadecimal file prefix for host-side signed rule matching.
    /// Never serialized to arbitrary plugin scripts.
    #[serde(skip)]
    pub header_hex: Option<String>,
}

/// Validated archive destination returned by a plugin, with legacy-shape provenance.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ArchiveDirectories {
    pub components: Vec<String>,
    pub legacy: bool,
    /// Stable builtin category identifier, mutually exclusive with directory components.
    pub category: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileClearState {
    None,
    Cleared,
    Pending,
    /// Redownload queued after file removal; the old path is not owned by this task.
    RestartPending,
}

impl FileClearState {
    /// The stored path is a download preference, not an owned output.
    pub(crate) fn retains_path_only(self) -> bool {
        matches!(self, Self::Cleared | Self::RestartPending)
    }
}

/// 持久化任务信息。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TaskInfo {
    pub task_id: String,
    pub url: String,
    pub file_name: String,
    pub save_dir: String,
    /// 0=pending, 1=downloading, 2=paused, 3=completed, 4=error, 5=preparing
    pub status: i32,
    pub downloaded_bytes: i64,
    pub total_bytes: i64,
    pub error_message: String,
    pub offline_failure_revision: i64,
    /// Unix seconds 时间戳
    pub created_at: String,
    /// 单任务代理 URL(空 = 使用全局代理)。
    pub proxy_url: String,
    /// 命名队列 ID(空 = 默认队列)。
    pub queue_id: String,
    /// Checksum spec,格式 `algo=hexhash`(空 = 跳过校验)。
    pub checksum: String,
    /// 是否忽略 HTTPS 证书错误。默认 false；仅由用户为当前任务显式启用。
    pub ignore_tls_errors: bool,
    /// 文件跟踪：completed 任务的目标文件在磁盘上是否已丢失（被删除/移动）。
    /// 由引擎按需扫描计算并落库（见 `crate::download_manager::DownloadManager::spawn_file_scan`）；
    /// 仅对 status=3 语义有效，默认 false。
    pub file_missing: bool,
    pub file_clear_state: FileClearState,
    /// Whether the completed primary artifact is a directory, as observed by the engine.
    pub is_directory: bool,
    /// The completed task points to a verified existing file.
    pub duplicate_download: bool,
    /// 任务结束时间，Unix seconds 时间戳（空 = 尚未完成）。
    /// 记录下载真正完成（status→3）的时刻，不含插件 hook 后处理耗时。
    pub completed_at: String,
    /// 落盘文件的哈希记录，格式 `algo=hexhash`（空 = 尚未计算）。完成时由校验和
    /// 校验或「下载完成后计算哈希」写入，也可按需计算；重新下载时清空。
    pub file_hash: String,
    /// 配置的分段（线程）数。0 = 自动（segment_advisor 动态计算）。
    /// 供 UI 展示与「创建后改线程数」编辑；与运行时实际分片数可能不同。
    pub segments: i32,
    /// 队列内启动顺序（越小越先启动）。0 = 未显式排序，按 `created_at`
    /// 先来先启动；>0 为显式顺序（`reorder_queue_tasks` 或建任务时追加）。
    pub queue_order: i32,
    /// 已上传字节数（BT 做种）。仅对 BT 任务有意义，默认 0。
    pub uploaded_bytes: i64,
    /// 下载完成时已上传字节数（BT 做种后分享率基准）。仅对 BT 任务有意义，默认 0。
    pub uploaded_at_completion: i64,
    /// Seeding status: 0=none, 1=active seeding, 2=ratio reached,
    /// 3=time reached, 4=user stopped, 5=task deleted, 6=session released,
    /// 7=inactive time reached, 8=queued for a seeding slot.
    pub seeding_status: i32,
    /// BT 做种状态的辅助说明（如错误信息）。
    pub seeding_message: String,
    /// 累计做种秒数（活跃做种期间累加；排队/暂停不计）。
    pub seeding_time_secs: i64,
    /// 任务级总分享率上限（千分比：1500 = 1.5）。-2 = 跟随全局，
    /// -1 = 不限制，>=0 = 自定义（0 视同不限制）。
    pub seed_ratio_limit_milli: i64,
    /// 任务级做种后分享率上限（千分比）。哨兵语义同上。
    pub seed_post_ratio_limit_milli: i64,
    /// 任务级做种时长上限（分钟）。哨兵语义同上。
    pub seed_time_limit_minutes: i64,
    /// 任务级不活跃做种时长上限（分钟）。哨兵语义同上。
    pub seed_inactive_time_limit_minutes: i64,
    /// 任务级上传限速（B/s）。0 = 无单任务限制，>0 = 自定义。下载与做种期间都生效，
    /// 加入 librqbit 会话时烘焙，已 live 的句柄经 `set_task_bt_limits` 热改。
    pub seed_upload_limit_bps: i64,
    /// BT 选片：按文件顺序下载（对齐 qBittorrent「按顺序下载」）。默认 false = 最稀有优先。
    pub bt_sequential: bool,
    /// BT 选片：先下载每个选中文件首尾各 1% 的块（对齐 qBittorrent「先下载首尾文件块」）。
    pub bt_first_last_pieces_first: bool,
    /// 任务级 BT 下载限速（B/s）。0 = 无单任务限制。烘焙与热改同上传限速。
    pub bt_download_limit_bps: i64,
    /// 超级做种（BEP 16）：任务完成后以初始做种模式上传。
    pub bt_super_seeding: bool,
    /// Source page URL captured by the browser extension (empty = none).
    pub referrer: String,
    /// 所属任务组 ID（空 = 不属于任何组）。多文件任务组裂变/建组时写入；
    /// `resolver_item`（二段解析标识）不进本结构，走专用 getter
    /// [`crate::db::Db::get_task_resolver_item`]（与 `resolver_plugin_id` 惯例一致）。
    pub group_id: String,
    /// 由哪条 RSS 订阅自动创建（空 = 非 RSS 来源）。任务详情「来源」行据此
    /// 反查订阅（设计文档 P5 / qB#19276）。
    pub rss_source_id: String,
    /// 展示用的原始来源链接（空 = 用 `url`)。`.torrent` 文件任务的 `url` 是
    /// `torrent-file://local` 哨兵(真正的内容在 `torrent_files` 表),对用户
    /// 毫无意义;RSS 自动建任务时把 enclosure 直链存在这里,右键「复制下载
    /// 链接」才有东西可复制。
    pub origin_url: String,
    /// `ProxyMode::Auto` 的任务级最终链路（可追溯性）。wire 标签见
    /// [`crate::auto_proxy::route`]：`direct` / `direct:sampled` /
    /// `direct:pinned` / `proxy:cached` / `proxy:sampled` / `proxy:failover`；
    /// 空 = 非 Auto 模式或任务从未启动。
    pub auto_route: String,
    /// 加速来源累计字节（跨运行累加，进度复位时随之清零）。源站字节 =
    /// `downloaded_bytes` − 各项之和。
    pub source_bytes: SourceBytes,
    /// Non-secret task-level overrides; request credentials live in the credential store.
    pub properties: TaskProperties,
    /// Explicit save-as-HTML task; never a candidate for ordinary URL deduplication.
    pub html_only: bool,
    /// 捕获方识别或换源后经正文确认的 HLS 清单标记，只对当前来源有效。
    pub hls_hint: bool,
    /// Explicit HTTP-FLV intent, never inferred from a filename or response.
    pub record_flv: bool,
    /// 浏览器捕获的非 GET 请求方法（如 `POST`）；空串 = 普通 GET。
    /// 请求体不落库，前端据此在重试 / 恢复前提示用户可能重复提交表单。
    pub request_method: String,
}

/// 按加速来源累计的已写入字节。
///
/// 只覆盖源站主链路之外的路径（多 CDN 钉定节点、Auto 代理候选链路、多网卡
/// 链路、社区里其他用户的设备）；源站字节不单独计数，由 `downloaded_bytes` 减去各项之和得到。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SourceBytes {
    /// 多 CDN 钉定节点（额外源站 IP）。
    pub cdn: i64,
    /// `ProxyMode::Auto` 下走候选代理路径。
    pub proxy: i64,
    /// 多网卡聚合挂入的额外网卡链路。
    pub nic: i64,
    /// 社区加速：其他用户的设备。
    pub peer: i64,
}

impl SourceBytes {
    /// 各项均为 0。
    pub fn is_zero(&self) -> bool {
        self == &Self::default()
    }

    /// 逐项饱和相加。
    pub fn saturating_add(self, other: Self) -> Self {
        Self {
            cdn: self.cdn.saturating_add(other.cdn),
            proxy: self.proxy.saturating_add(other.proxy),
            nic: self.nic.saturating_add(other.nic),
            peer: self.peer.saturating_add(other.peer),
        }
    }

    /// 逐项饱和相减（可能为负；调用方以「累计值 − 已落库值」使用，结果按 `max(0)` 截断）。
    pub fn saturating_sub(self, other: Self) -> Self {
        Self {
            cdn: self.cdn.saturating_sub(other.cdn).max(0),
            proxy: self.proxy.saturating_sub(other.proxy).max(0),
            nic: self.nic.saturating_sub(other.nic).max(0),
            peer: self.peer.saturating_sub(other.peer).max(0),
        }
    }

    /// 逐项取较大值。
    pub fn max(self, other: Self) -> Self {
        Self {
            cdn: self.cdn.max(other.cdn),
            proxy: self.proxy.max(other.proxy),
            nic: self.nic.max(other.nic),
            peer: self.peer.max(other.peer),
        }
    }
}

/// 命名队列元数据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueInfo {
    pub queue_id: String,
    pub name: String,
    /// 速度限制,KB/s。0 = 无限制。
    pub speed_limit_kbps: i64,
    /// 上传速度限制,KB/s。0 = 无限制（BT add/re-add 时折算生效）。
    pub upload_limit_kbps: i64,
    /// 该队列内最大并发任务数。0 = 使用全局设置。
    pub max_concurrent: i32,
    /// 默认保存目录。空 = 使用全局默认值。
    pub default_save_dir: String,
    /// 显示顺序(越小越靠前)。
    pub position: i32,
    /// 新任务默认分段数。0 = 自动(全局 segment advisor)。
    pub default_segments: i32,
    /// 队列内任务默认 User-Agent。空 = 继承全局 UA。
    pub default_user_agent: String,
    /// 队列运行状态。停止的队列不自动启动其中任务（「稍后下载」与定时
    /// 调度的基础）；显式的单任务恢复/立即下载不受影响。
    pub is_running: bool,
    /// 定时计划是否启用。
    pub schedule_enabled: bool,
    /// 每日定时启动时间 `HH:MM`（空 = 不定时启动）。
    pub schedule_start: String,
    /// 每日定时停止时间 `HH:MM`（空 = 不定时停止）。
    pub schedule_stop: String,
    /// 定时生效的星期位掩码：bit0=周一 … bit6=周日；127 = 每天。
    pub schedule_days: i32,
}

/// 单个任务在队列中的位置。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueuePosition {
    pub task_id: String,
    /// 1-based,0 = 不在队列中。
    pub position: i32,
    /// 引擎排序键：任务在队列期间保持不变，队首出队不改变其余任务的键。
    pub order: i64,
}

/// 队列顺序增量里新增 / 更新的一项：任务及其排序键。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QueueOrderEntry {
    pub task_id: String,
    pub order: i64,
}

/// 单个分段的字节范围与进度。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SegmentDetail {
    pub index: i32,
    pub start_byte: i64,
    pub end_byte: i64,
    pub downloaded_bytes: i64,
}

/// 多 CDN 并发的单节点描述（`EngineEvent::TaskCdnEvent` 载荷）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CdnNodeInfo {
    /// 节点 IP；SYS 兜底节点（系统 DNS、无钉定）为 `"SYS"`。
    pub ip: String,
    /// 候选来源标记：`"sys"`（系统 DNS）/ `"doh:<端点IP>"` / `"ecs:<端点IP>"`；
    /// SYS 节点为空串。UI 侧据此本地化展示。
    pub origin: String,
    /// 本任务经该节点实际下载的字节数（`kind="summary"` 有效，其余事件为 0）。
    pub bytes: i64,
    /// EWMA 吞吐（字节/秒）：`kind="pool"` = 健康度先验；`kind="summary"` =
    /// 任务结束时实测。
    pub ewma_bps: i64,
    /// 当前未归还的段租约数（`kind="leases"` 快照有效，其余事件为 0）。
    pub active: i32,
}

/// BT 种子内的单个文件条目。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BtFileEntry {
    /// 种子内从 0 开始的文件索引。
    pub index: i32,
    /// 文件在种子内的相对路径(如 `"folder/sub/file.mp4"`)。
    pub path: String,
    /// 文件大小(字节)。
    pub size: i64,
}

/// HLS 可选码率变体。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HlsQualityOption {
    pub index: i32,
    pub bandwidth: i64,
    pub width: i64,
    pub height: i64,
}
/// 插件 resolve 返回的可选变体（画质/格式），供宿主弹框让用户选择。
/// 含 `String`，非 `Copy`。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolveVariantOption {
    /// 变体在列表中的索引（从 0 开始）。
    pub index: i32,
    /// 展示标签（如 `"1080p MP4"`），由插件提供。
    pub label: String,
    /// 容器格式（如 `"mp4"`/`"webm"`），可为空。
    pub container: String,
    /// 码率（bps），未知为 0。
    pub bandwidth: i64,
    /// 视频宽度（像素），未知为 0。
    pub width: i64,
    /// 视频高度（像素），未知为 0。
    pub height: i64,
    /// 该变体的总字节数，未知为 0。
    pub total_bytes: i64,
}

/// 解析出的种子元数据(用于新建下载对话框预览)。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TorrentMetaResult {
    /// 回显自请求方传入的 probe id,用于匹配响应。
    pub probe_id: String,
    /// 种子的展示名称(顶层 name 字段)。
    pub name: String,
    /// 种子内全部文件的总大小(字节)。
    pub total_bytes: i64,
    /// 解析出的文件列表,出错时为空。
    pub files: Vec<BtFileEntry>,
    /// 解析失败时非空。
    pub error: String,
}

/// 任务组元数据（多文件任务组的壳，纯逻辑聚合层——不参与调度/限速，见
/// `docs/multi-file-task-group-design.md` §4.3）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroupInfo {
    pub group_id: String,
    pub name: String,
    /// 原始分享/清单链接（展示/复制用）。
    pub source_url: String,
    /// 组根目录（= 基础保存目录 + 成员公共目录，组名不参与目录），子任务落盘 = 本值 +
    /// 去掉公共目录后的相对路径。
    pub save_dir: String,
    /// Unix seconds 时间戳。
    pub created_at: String,
}

/// 预解析清单的单个条目（供 [`crate::events::EngineEvent::ResolvePreviewReady`]
/// 展示）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestItemInfo {
    /// 插件自定义标识，回传 `resolver_item` 用（不透明字符串，引擎不解释语义）。
    pub id: String,
    pub name: String,
    /// 相对组根目录的子路径（空 = 根）。
    pub path: String,
    /// 已知大小（字节），未知为 0。
    pub size: i64,
    /// 可选规格（画质/格式），空 = 无规格选择。
    pub variants: Vec<ManifestVariantInfo>,
}

/// [`ManifestItemInfo::variants`] 的单个规格。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ManifestVariantInfo {
    pub id: String,
    pub label: String,
    /// 已知大小（字节），未知为 0。
    pub size: i64,
}

/// 一份可复用的插件认证凭据。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthProfile {
    /// 稳定引用。默认格式为 `plugin_id::site-key`。
    #[serde(default)]
    pub auth_ref: String,
    /// 创建该凭据的插件 ID。
    #[serde(default)]
    pub plugin_id: String,
    /// 站点键（`{scheme}://{host}[:port]`，见 [`site_key`]）。
    #[serde(default)]
    pub site: String,
    /// 平台账户名，可为空。
    #[serde(default)]
    pub account: String,
    /// `basic` / `cookie` / `bearer` / `headers` / `session`。
    #[serde(default)]
    pub kind: String,
    /// Cookie 请求头值。
    #[serde(default)]
    pub cookies: String,
    /// 需要注入的额外请求头。
    #[serde(default)]
    pub headers: HashMap<String, String>,
    /// Bearer access token。保存后自动注入 `Authorization`，除非 headers 已提供。
    #[serde(default)]
    pub access_token: String,
    /// HTTP Basic 用户名（`kind = "basic"` 时使用）。
    #[serde(default)]
    pub username: String,
    /// HTTP Basic 密码（`kind = "basic"` 时使用）。
    #[serde(default)]
    pub password: String,
    /// 平台刷新流程使用的 token，由插件自行消费。
    #[serde(default)]
    pub refresh_token: String,
    /// Unix 秒；为空表示由服务端状态决定有效期（典型 Cookie）。
    #[serde(default)]
    pub expires_at: Option<i64>,
    /// Unix 秒；仅作为插件刷新提示，不会触发通用猜测式刷新。
    #[serde(default)]
    pub refresh_at: Option<i64>,
    /// 平台特有的非敏感元数据。
    #[serde(default)]
    pub metadata: BTreeMap<String, String>,
}

impl AuthProfile {
    /// 当前时间下凭据是否仍可使用。
    pub fn is_valid_at(&self, now: i64) -> bool {
        self.expires_at.is_none_or(|expires_at| expires_at > now)
    }

    /// 将通用认证材料注入请求头。插件自定义 headers 优先于自动生成的 Bearer。
    ///
    /// 调用方须先用 [`site_key`] 校验 `self.site` 与目标请求同源（含 scheme）——
    /// 本方法本身不做该判断，只负责字段→请求头的映射（见
    /// `plugin::bridge::EngineBridge::http_request` 的调用点）。
    pub fn apply_to_headers(&self, headers: &mut HashMap<String, String>) {
        if !self.cookies.is_empty() && !headers.keys().any(|key| key.eq_ignore_ascii_case("cookie"))
        {
            headers.insert("Cookie".to_string(), self.cookies.clone());
        }
        if !self.access_token.is_empty()
            && !headers
                .keys()
                .any(|key| key.eq_ignore_ascii_case("authorization"))
        {
            headers.insert(
                "Authorization".to_string(),
                format!("Bearer {}", self.access_token),
            );
        }
        if self.kind.eq_ignore_ascii_case("basic")
            && (!self.username.is_empty() || !self.password.is_empty())
            && !headers
                .keys()
                .any(|key| key.eq_ignore_ascii_case("authorization"))
        {
            headers.insert(
                "Authorization".to_string(),
                crate::site_auth::basic_auth_value(&self.username, &self.password),
            );
        }
        for (name, value) in &self.headers {
            headers.insert(name.clone(), value.clone());
        }
    }
}

/// Numeric code indicating an active seeder (not a stop reason).
pub const SEEDING_STATUS_ACTIVE: i32 = 1;

/// Numeric code indicating a completed torrent waiting for a free seeding
/// slot (`seed_max_active` reached). Not a stop reason.
pub const SEEDING_STATUS_QUEUED: i32 = 8;

/// Auxiliary message persisted alongside [`SEEDING_STATUS_QUEUED`].
pub const SEEDING_QUEUED_MESSAGE: &str = "queued for seeding";

/// Logical operator used to combine multiple seeding limit conditions.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub enum SeedingLimitOperator {
    /// Stop seeding only when all enabled conditions are reached.
    And,
    /// Stop seeding when any enabled condition is reached.
    #[default]
    Or,
}

/// 一条审计记录。`origin` ∈ `daemon|desktop`，`outcome` ∈ `ok|denied|error`。
#[cfg(feature = "plugins")]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginAuditRow {
    pub id: i64,
    pub at_ms: i64,
    pub plugin_id: String,
    pub origin: String,
    pub action: String,
    pub target: String,
    pub outcome: String,
    pub detail: String,
}

#[cfg(feature = "plugins")]
impl PluginAuditRow {
    /// `id = 0`、`at_ms = 当前时间`；`target` / `detail` 在入队时截断。
    pub fn new(
        plugin_id: &str,
        origin: &str,
        action: &str,
        target: impl Into<String>,
        outcome: &str,
        detail: impl Into<String>,
    ) -> Self {
        Self {
            id: 0,
            at_ms: timestamp_ms(),
            plugin_id: plugin_id.to_string(),
            origin: origin.to_string(),
            action: action.to_string(),
            target: target.into(),
            outcome: outcome.to_string(),
            detail: detail.into(),
        }
    }
}

/// 条目在订阅流中的状态。
///
/// wire 表示为 `i32`（与任务状态码同惯例，见 `.omp/knowledge/engine.md`），转换经
/// [`RssItemStatus::as_i32`] / [`RssItemStatus::from_i32`]。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum RssItemStatus {
    /// 新条目：尚未下载也未被处置（侧边栏 badge 计数的唯一来源）。
    #[default]
    New,
    /// 已创建下载任务（`task_id` 回链）。
    Downloaded,
    /// 用户手动忽略 / 标记已读。
    Ignored,
    /// 未通过订阅的过滤规则（具体原因见 `reason`）。
    Filtered,
    /// 智能剧集去重判定为重复（同源同集已下过）。
    DuplicateEpisode,
    /// 首轮抓取的历史条目：只标记不下载（防「一订阅灌 200 个历史种子」）。
    SeedSkipped,
}

impl RssItemStatus {
    /// wire 编码。
    #[must_use]
    pub fn as_i32(self) -> i32 {
        match self {
            Self::New => 0,
            Self::Downloaded => 1,
            Self::Ignored => 2,
            Self::Filtered => 3,
            Self::DuplicateEpisode => 4,
            Self::SeedSkipped => 5,
        }
    }

    /// wire 解码；未知码回退 [`RssItemStatus::New`]（旧库/新客户端互操作）。
    #[must_use]
    pub fn from_i32(v: i32) -> Self {
        match v {
            1 => Self::Downloaded,
            2 => Self::Ignored,
            3 => Self::Filtered,
            4 => Self::DuplicateEpisode,
            5 => Self::SeedSkipped,
            _ => Self::New,
        }
    }
}

/// 一个订阅源的完整配置与运行态（兼容保留 `Rss` 命名）。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RssSourceInfo {
    /// UUID 主键。
    pub source_id: String,
    /// 负责获取订阅内容的 provider。空值在归一化时回退为 [`RSS_PROVIDER_ID`]。
    pub provider_id: String,
    /// provider 专属配置（JSON 字符串；空值表示无额外配置）。
    pub provider_config: String,
    /// Apply download rules to existing entries on the initial successful poll.
    pub include_existing: bool,
    /// feed 地址（可含 token 的私有 feed）。
    pub url: String,
    /// 显示名（空 = 用 feed 标题；创建时由验证结果回填）。
    pub name: String,
    /// 停用 = 保留配置与历史但不再抓取（区别于删除，qB#23941）。
    pub enabled: bool,
    /// false = 收集模式：只收集条目供手动挑选，不自动建任务。
    pub auto_download: bool,
    /// 自动创建的任务是否以 paused 落库（「稍后下载」语义）。
    pub start_paused: bool,
    /// 目标队列（空 = 内置主队列）。
    pub queue_id: String,
    /// 保存目录（空 = 队列目录 → 全局默认目录）。
    pub save_dir: String,
    /// 抓取间隔（分钟，最小 1）。
    pub interval_minutes: i32,
    /// 包含关键词（`|` = 或，空格 = 且；空 = 不过滤）。
    pub include_pattern: String,
    /// 排除关键词（同上语法；空 = 不排除）。
    pub exclude_pattern: String,
    /// 包含/排除按正则解析。
    pub use_regex: bool,
    /// 智能剧集去重。
    pub smart_episode: bool,
    /// 体积下限（字节，0 = 不限）。
    pub size_min_bytes: i64,
    /// 体积上限（字节，0 = 不限）。
    pub size_max_bytes: i64,
    /// 下载 `.torrent` 时携带 feed 站点 Referer（部分 PT 站校验来源）。
    pub send_referer: bool,
    /// 自动创建任务时发送通知（AutoBangumi #64）。
    pub notify_on_download: bool,
    /// 每轮最多新建任务数（1..=100）。
    pub max_per_fetch: i32,
    /// 请求 Cookie（空 = 无）。
    pub cookies: String,
    /// 独立 User-Agent（空 = 全局）。
    pub user_agent: String,
    /// 独立代理（空 = 全局）。
    pub proxy_url: String,
    /// 上次发起抓取的 Unix 秒（0 = 从未）。due 判定的基准。
    pub last_fetch_at: i64,
    /// 上次抓取成功的 Unix 秒（0 = 从未）。
    pub last_success_at: i64,
    /// 上次失败原因（空 = 健康）。
    pub last_error: String,
    /// 连续失败次数（指数退避的指数；成功清零）。
    pub fail_count: i32,
    /// 首轮抓取是否已完成（false = 下一轮的条目全部标记
    /// [`RssItemStatus::SeedSkipped`] 而不下载）。
    pub seeded: bool,
    /// 侧边栏排序位（越小越靠前）。
    pub position: i32,
    /// 上次修改配置的 Unix 秒（0 = 迁移前未记录；定时抓取与拖拽排序不刷新）。
    pub updated_at: i64,
    /// **派生字段**（不落库）：该源 `status = New` 的条目数，供侧边栏 badge。
    /// 由 [`crate::db::Db::load_all_rss_sources`] 的子查询一次算出——它变化
    /// 比配置频繁得多，但和配置同批推送才不会让 UI 出现「列表已到、计数还
    /// 没到」的两段式闪烁。
    pub unread_count: i32,
}

impl Default for RssSourceInfo {
    fn default() -> Self {
        Self {
            source_id: String::new(),
            provider_id: RSS_PROVIDER_ID.to_string(),
            provider_config: String::new(),
            include_existing: false,
            url: String::new(),
            name: String::new(),
            enabled: true,
            auto_download: true,
            start_paused: false,
            queue_id: String::new(),
            save_dir: String::new(),
            interval_minutes: DEFAULT_INTERVAL_MINUTES,
            include_pattern: String::new(),
            exclude_pattern: String::new(),
            use_regex: false,
            smart_episode: false,
            size_min_bytes: 0,
            size_max_bytes: 0,
            send_referer: true,
            notify_on_download: true,
            max_per_fetch: DEFAULT_MAX_PER_FETCH,
            cookies: String::new(),
            user_agent: String::new(),
            proxy_url: String::new(),
            last_fetch_at: 0,
            last_success_at: 0,
            last_error: String::new(),
            fail_count: 0,
            seeded: false,
            position: 0,
            updated_at: 0,
            unread_count: 0,
        }
    }
}

/// 首轮抓取的历史条目所带的原因码。
pub const REASON_SEED_SKIPPED: &str = "seed_skipped";

/// 一个 feed 条目的引擎投影。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedItem {
    /// True for entries discovered below a subscribed directory's root.
    pub nested: bool,
    /// 去重主键，见 [`crate::rss::parser`] 的回退链说明。
    pub guid: String,
    /// 条目标题（空 = feed 未提供）。
    pub title: String,
    /// 条目页面链接。
    pub link: String,
    /// enclosure 直链（`.torrent`/媒体直链；空 = 无 enclosure）。
    pub enclosure_url: String,
    /// 下载目标声明的 MIME 类型（小写、不含参数；空 = 未声明）。来源优先级同
    /// enclosure 直链：enclosure / media:content，其次是回退链接的 `type`。
    pub enclosure_type: String,
    /// 可选二段解析标识；非空时由核心把条目 link 交给对应 resolver。
    pub resolver_item: String,
    /// enclosure 声明大小（字节，0 = 未知）。
    pub enclosure_length: i64,
    /// 发布时间（Unix 秒，0 = 未知）。
    pub pub_date: i64,
    /// Normalized external image URLs in display order.
    pub image_urls: Vec<String>,
}

/// 内置 RSS/Atom/JSON Feed provider 的稳定 ID。
pub const RSS_PROVIDER_ID: &str = "rss";

/// 默认抓取间隔（分钟）。
pub const DEFAULT_INTERVAL_MINUTES: i32 = 30;

/// 默认单轮新建任务上限。
pub const DEFAULT_MAX_PER_FETCH: i32 = 20;

/// 单轮新建任务上限的合法区间。
pub const MAX_PER_FETCH_RANGE: (i32, i32) = (1, 100);

/// 抓取间隔的合法下限（分钟）——防误配成 0 导致 tick 空转打站点。
pub const MIN_INTERVAL_MINUTES: i32 = 1;

impl RssSourceInfo {
    /// 归一化用户可写字段到合法区间。CRUD 写入前统一调用，让 REST / 信号 /
    /// CLI 三条入口共享同一套边界，而不是各自校验。
    pub fn normalize(&mut self) {
        if self.provider_id.trim().is_empty() {
            self.provider_id = RSS_PROVIDER_ID.to_string();
        } else {
            self.provider_id = self.provider_id.trim().to_string();
        }
        self.provider_config = self.provider_config.trim().to_string();
        self.interval_minutes = self.interval_minutes.max(MIN_INTERVAL_MINUTES);
        self.max_per_fetch = self
            .max_per_fetch
            .clamp(MAX_PER_FETCH_RANGE.0, MAX_PER_FETCH_RANGE.1);
        self.size_min_bytes = self.size_min_bytes.max(0);
        self.size_max_bytes = self.size_max_bytes.max(0);
        self.url = self.url.trim().to_string();
        self.name = self.name.trim().to_string();
    }

    /// 展示名：`name` 为空时回退到 feed 地址（宿主 UI 不必各自兜底）。
    #[must_use]
    pub fn display_name(&self) -> &str {
        if self.name.is_empty() {
            &self.url
        } else {
            &self.name
        }
    }
}

/// 订阅流中的一个条目（`rss_items` 表的一行）。
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RssItemInfo {
    /// 所属订阅（预览态为空）。
    pub source_id: String,
    /// 去重主键（见 [`crate::rss::parser`] 的回退链）。
    pub guid: String,
    /// 条目标题。
    pub title: String,
    /// 条目页面链接。
    pub link: String,
    /// Description image URLs; absent for older rows that have not been backfilled.
    pub image_urls: Option<Vec<String>>,
    /// enclosure 直链（Mikan 即 `.torrent`；空 = 回退 `link`）。
    pub enclosure_url: String,
    /// 下载目标（enclosure / media:content，无 enclosure 时为回退链接）声明的 MIME 类型，
    /// 小写、不含参数（空 = feed 没声明）。引擎内部使用，据此识别无 `.torrent` 扩展名的
    /// 种子直链（`application/x-bittorrent`）。
    pub enclosure_type: String,
    /// 可选二段解析标识；非空时下载地址使用 `link`，由 resolver 获取精确资源。
    pub resolver_item: String,
    /// enclosure 声明大小（字节，0 = 未知）。
    pub enclosure_length: i64,
    /// 发布时间（Unix 秒，0 = 未知）。
    pub pub_date: i64,
    /// 首次入库时间（Unix 秒）。
    pub fetched_at: i64,
    /// 条目状态。
    pub status: RssItemStatus,
    /// `status == Downloaded` 时回链的任务 ID。
    pub task_id: String,
    /// 智能剧集归一键（空 = 未识别 / 未启用去重）。
    pub episode_key: String,
    /// 稳定的处置原因码（空 = 无）。取值见
    /// [`crate::rss::filter::RejectReason::code`] 与
    /// [`crate::rss::REASON_SEED_SKIPPED`]；**宿主负责本地化**，引擎不产出
    /// 面向用户的自然语言。
    pub reason: String,
}

impl RssItemInfo {
    /// 实际下载地址：带 `resolver_item` 时用条目 `link` 触发二段解析；否则优先
    /// `enclosure_url`，为空时回退 `link`（§2.2）。
    #[must_use]
    pub fn download_url(&self) -> &str {
        if !self.resolver_item.is_empty() && !self.link.is_empty() {
            return &self.link;
        }
        if self.enclosure_url.is_empty() {
            &self.link
        } else {
            &self.enclosure_url
        }
    }
}

/// 曲线点数上限（偶数：满额时两两合并）。
pub const SPEED_HISTORY_MAX_POINTS: usize = 240;

/// 一个任务的速度曲线与统计。
///
/// ```
/// use fluxdown_engine::model::SpeedHistory;
/// let mut history = SpeedHistory::default();
/// history.push_second(100);
/// history.push_second(300);
/// assert_eq!(history.points(), vec![100, 300]);
/// assert_eq!(history.peak_bps, 300);
/// assert_eq!(history.transferred_bytes, 400);
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpeedHistory {
    /// 每个已完成点覆盖的下载秒数。
    pub bucket_secs: u32,
    /// 已完成的点（每点为桶内平均速率，字节/秒），最旧在前；长度恒小于上限。
    pub samples: Vec<i64>,
    /// 当前未满桶的速率累计。
    pub pending_sum: i64,
    /// 当前未满桶已累计的秒数（恒小于 `bucket_secs`）。
    pub pending_secs: u32,
    /// 累计下载秒数。
    pub active_secs: i64,
    /// 按逐秒速率累计的传输字节。
    pub transferred_bytes: i64,
    /// 逐秒速率峰值。
    pub peak_bps: i64,
}

impl Default for SpeedHistory {
    fn default() -> Self {
        Self {
            bucket_secs: 1,
            samples: Vec::new(),
            pending_sum: 0,
            pending_secs: 0,
            active_secs: 0,
            transferred_bytes: 0,
            peak_bps: 0,
        }
    }
}

impl SpeedHistory {
    /// 记录一秒下载态的速率（负值按 0 计）。
    pub fn push_second(&mut self, bps: i64) {
        let bps = bps.max(0);
        self.active_secs = self.active_secs.saturating_add(1);
        self.transferred_bytes = self.transferred_bytes.saturating_add(bps);
        self.peak_bps = self.peak_bps.max(bps);
        self.pending_sum = self.pending_sum.saturating_add(bps);
        self.pending_secs += 1;
        if self.pending_secs >= self.bucket_secs {
            self.samples
                .push(self.pending_sum / i64::from(self.pending_secs));
            self.pending_sum = 0;
            self.pending_secs = 0;
            self.compact();
        }
    }

    /// 展示用点序列：已完成的点，外加未满桶的当前均值（若有）。
    #[must_use]
    pub fn points(&self) -> Vec<i64> {
        let mut points = Vec::with_capacity(self.samples.len() + 1);
        points.extend_from_slice(&self.samples);
        if self.pending_secs > 0 {
            points.push(self.pending_sum / i64::from(self.pending_secs));
        }
        points
    }

    /// 满额时相邻两点取均值合并、桶宽翻倍，直到低于上限（落库数据异常时可能多轮）。
    fn compact(&mut self) {
        while self.samples.len() >= SPEED_HISTORY_MAX_POINTS {
            self.samples = self
                .samples
                .chunks(2)
                .map(|pair| {
                    pair.iter().fold(0_i64, |sum, v| sum.saturating_add(*v)) / pair.len() as i64
                })
                .collect();
            self.bucket_secs = self.bucket_secs.saturating_mul(2);
        }
    }

    /// 修正落库值里不满足不变式的字段（桶宽 ≥ 1、未满桶小于桶宽、点数低于上限）。
    pub(crate) fn normalized(mut self) -> Self {
        self.bucket_secs = self.bucket_secs.max(1);
        self.compact();
        if self.pending_secs >= self.bucket_secs {
            self.samples
                .push(self.pending_sum / i64::from(self.pending_secs));
            self.pending_sum = 0;
            self.pending_secs = 0;
            self.compact();
        }
        self
    }
}

/// 下载中任务的内存历史；进度报告器写、daemon 查询读，落库与「重新下载」清空
/// 都在同一把锁内完成，过期的落库不会让已清空的历史复活。
#[derive(Default)]
pub struct SpeedHistoryLive {
    // Synchronous limiter changes must not wait for SQLite. Share task keys with
    // entries and always take entries first when both locks are needed.
    pub(crate) epochs: Arc<Mutex<WindowEpochs>>,
    pub(crate) entries: tokio::sync::Mutex<HashMap<Arc<str>, LiveEntry>>,
}

#[derive(Default)]
pub(crate) struct WindowEpochs {
    last: u64,
    pub(crate) active: HashMap<Arc<str>, u64>,
    // The worker keeps its bucket across queue moves, until the next spawn.
    limiters: HashMap<Arc<str>, String>,
}

impl WindowEpochs {
    // Never reuse a stopped task's generation on restart.
    pub(crate) fn next_generation(&mut self) -> u64 {
        self.last = self.last.wrapping_add(1);
        self.last
    }
}

// Register before the first database read: a policy change while it is pending
// must invalidate that frame too. Cancellation and every removal unregister it.
pub(crate) struct WindowRegistration {
    pub(crate) epochs: Arc<Mutex<WindowEpochs>>,
    pub(crate) id: Arc<str>,
}

impl Drop for WindowRegistration {
    fn drop(&mut self) {
        self.epochs
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .active
            .remove(&self.id);
    }
}

pub(crate) struct LiveEntry {
    pub(crate) _registration: WindowRegistration,
    pub(crate) history: SpeedHistory,
    /// 已计入历史的最后一秒边界。
    pub(crate) last_tick: Instant,
    pub(crate) last_saved: Instant,
}

impl SpeedHistoryLive {
    pub(crate) fn epochs(&self) -> MutexGuard<'_, WindowEpochs> {
        self.epochs
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }

    pub(crate) fn bind_limiter(&self, id: Arc<str>, queue: &str) {
        let mut epochs = self.epochs();
        let generation = epochs.next_generation();
        if let Some(epoch) = epochs.active.get_mut(&id) {
            *epoch = generation;
        }
        epochs.limiters.insert(id, queue.to_owned());
    }

    pub(crate) fn limiter_queue_id(&self, id: &str) -> Option<String> {
        self.epochs().limiters.get(id).cloned()
    }

    pub(crate) fn unbind_limiter(&self, id: &str) {
        let mut epochs = self.epochs();
        if epochs.limiters.remove(id).is_some() {
            let generation = epochs.next_generation();
            if let Some(epoch) = epochs.active.get_mut(id) {
                *epoch = generation;
            }
        }
    }

    pub(crate) fn policy_changed(&self, affected: impl Fn(&str) -> bool) {
        self.limiter_policy_changed(|id, _| affected(id));
    }

    pub(crate) fn limiter_policy_changed(&self, affected: impl Fn(&str, Option<&str>) -> bool) {
        let mut epochs = self.epochs();
        let generation = epochs.next_generation();
        let WindowEpochs {
            active, limiters, ..
        } = &mut *epochs;
        for (id, epoch) in active {
            if affected(id, limiters.get(id).map(String::as_str)) {
                *epoch = generation;
            }
        }
    }

    pub(crate) async fn route_changed(&self, id: &str) {
        self.contexts_changed(std::iter::once(id)).await;
    }

    pub(crate) async fn contexts_changed<'a>(&self, ids: impl Iterator<Item = &'a str>) {
        let _entries = self.entries.lock().await;
        let mut epochs = self.epochs();
        let generation = epochs.next_generation();
        for id in ids {
            if let Some(epoch) = epochs.active.get_mut(id) {
                *epoch = generation;
            }
        }
    }

    // Keep the generation check and synchronous event publication ordered with
    // queue migration. A sample already read by the reporter cannot cross that boundary.
    pub(crate) async fn publish_window(
        &self,
        id: &str,
        generation: u64,
        publish: impl FnOnce(bool, Option<&str>),
    ) {
        let _entries = self.entries.lock().await;
        let epochs = self.epochs();
        publish(
            epochs.active.get(id) == Some(&generation),
            epochs.limiters.get(id).map(String::as_str),
        );
    }
}

/// 源端任务活动；持久化前 ID 为 0，提交后获得数据库分配的递增 ID。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskActivity {
    pub id: i64,
    pub task_id: String,
    pub timestamp_ms: i64,
    pub kind: String,
    pub message: String,
    pub status: Option<i32>,
}

/// 按任务查询活动历史；前向、后向游标互斥，页内结果按 ID 升序排列。
#[derive(Clone, Debug, Default)]
pub struct TaskActivityQuery {
    pub task_id: String,
    pub before_id: Option<i64>,
    pub after_id: Option<i64>,
    pub limit: u32,
}

/// 活动历史页及当前保留范围；`truncated` 表示请求游标已越过保留边界。
#[derive(Clone, Debug, Default)]
pub struct TaskActivityPage {
    pub entries: Vec<TaskActivity>,
    pub has_more: bool,
    pub oldest_id: Option<i64>,
    pub newest_id: Option<i64>,
    pub truncated: bool,
}

/// 记录事件产生时的 UTC 毫秒时间，不用于判断运行态样本的新旧。
pub fn timestamp_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// Browser provenance is display-only; it never becomes a request header or credentials.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct BrowserSource {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_url: Option<String>,
}

impl BrowserSource {
    /// Accept only browser navigation URLs usable as HTTP(S) links, never inline credentials.
    pub fn from_urls(page_url: Option<&str>, first_url: Option<&str>) -> Option<Self> {
        fn clean(raw: &str) -> Option<String> {
            if raw.len() > 8192 {
                return None;
            }
            let mut url = reqwest::Url::parse(raw).ok()?;
            if !matches!(url.scheme(), "http" | "https")
                || !url.username().is_empty()
                || url.password().is_some()
            {
                return None;
            }
            url.set_fragment(None);
            (url.as_str().len() <= 8192).then(|| url.into())
        }
        let page_url = page_url.and_then(clean);
        let first_url = first_url.and_then(clean);
        (page_url.is_some() || first_url.is_some()).then_some(Self {
            page_url,
            first_url,
        })
    }
}

/// Per-task overrides. No passwords, cookies or header values belong here.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct TaskProperties {
    pub download_limit_bps: i64,
    pub user_agent: String,
    pub auth_ref: String,
    pub category: String,
    pub tags: Vec<String>,
    pub scheduled_at: i64,
    /// Reference to this task's own protected request material (never projected).
    pub(crate) credential_ref: String,
    /// An explicit Re-download must not adopt any local artifact, including after a restart.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub(crate) fresh_download: bool,
    /// A resolver can complete the extension but cannot replace a user's own basename.
    pub(crate) name_explicit: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub browser_source: Option<BrowserSource>,
}

impl TaskProperties {
    /// Whether the user explicitly chose the basename.
    pub fn name_explicit(&self) -> bool {
        self.name_explicit
    }
}

/// 一条已落库的投递记录。字段与 `WebhookDelivery` 一一对应；
/// db 层不依赖 webhook 模块的类型，转换在 `webhook.rs` 里做。
#[derive(Debug, Clone, Default)]
pub struct WebhookDeliveryRow {
    pub delivery_id: String,
    pub timestamp_ms: i64,
    pub event: String,
    pub endpoint_id: String,
    pub endpoint_name: String,
    pub url: String,
    pub request_headers: String,
    pub request_body: String,
    pub status_code: i32,
    pub response_body: String,
    pub latency_ms: i64,
    pub attempts: i32,
    pub success: bool,
    pub error: String,
}

/// Public-safe plugin failure category. Original exception and parser text stays in logs.
#[cfg(feature = "plugins")]
#[derive(Debug, Clone)]
pub enum PluginFailureDiagnostic {
    ManifestUnreadable,
    ManifestUnknownField,
    ManifestJsonInvalid,
    ManifestIdentityInvalid,
    ManifestNameMissing,
    ManifestVersionInvalid,
    ManifestMinAppVersionInvalid,
    ManifestUnknownPermission,
    ManifestAuthPermissionMissing,
    ScriptCompileFailed,
    ScriptCompileFailedAt { line: u32, column: u32 },
    MissingFile { path: String },
    LoadFailed,
    NotDevPlugin,
}

/// 传给 UI 的插件视图。
#[cfg(feature = "plugins")]
#[derive(Debug, Clone)]
pub struct PluginInfo {
    pub identity: String,
    pub name: String,
    pub version: String,
    pub description: String,
    pub homepage: String,
    pub enabled: bool,
    pub dev_mode: bool,
    pub disabled_reason: String,
    pub settings: Vec<SettingField>,
    /// 当前设置值（key → value 字符串）。
    pub settings_values: Vec<(String, String)>,
    /// manifest 声明的能力权限（供 UI 展示授权，如 `["ffmpeg"]`）。
    pub permissions: Vec<String>,
    /// 是否声明平台登录入口。
    pub auth_supported: bool,
    /// manifest 声明的订阅 provider ID；仅启用插件会被前端作为可选订阅来源展示。
    pub subscription_provider_ids: Vec<String>,
    /// manifest resolvers[0].match.urls（glob，语义见 url_glob_match）。
    pub resolver_urls: Vec<String>,
    /// 加载状态：`Loaded` 表示已通过启动时的 manifest/源码加载，`Failed` 表示
    /// 目录仍存在但加载失败。与 `enabled` 分离：手动禁用的插件仍可能已加载。
    pub load_status: String,
    /// Safe loading diagnostic for a failed plugin; loaded plugins have none.
    pub load_detail: Option<PluginFailureDiagnostic>,
    /// manifest 声明的贡献点（视图 / 命令 / 嗅探规则）；加载失败的插件为空。
    pub contributions: ContributesDecl,
    /// 视图图标 SVG 文本（view id → 内容）；加载失败的插件为空。
    pub view_icons: Vec<(String, String)>,
    /// manifest 是否声明了 `main`（可移植视图由 main 提供）。
    pub has_main: bool,
    /// 由权限推导的风险等级。
    pub risk: PluginRisk,
    /// 所有 desktop 视图声明的网络主机（排序去重）。
    pub network_hosts: Vec<String>,
    /// 尚未授权的权限（manifest 请求 − `plugin.<id>.consent` 已授权）。
    pub consent_pending: Vec<String>,
    /// 尚未授权的网络主机。
    pub consent_pending_hosts: Vec<String>,
    /// 插件包修订号：包代码被替换（安装 / 升级 / dev 安装 / dev 重载）后变化，只做相等比较。
    pub package_revision: u64,
    /// 插件包绝对目录；仅已加载插件为 Some。
    pub package_dir: Option<String>,
    /// 安装来源：空 = 公开市场 / 本机包 / 旧版安装（及 dev 副本）；[`SOURCE_PRIVATE`] = 私有商店。
    pub source: String,
    /// 云同步用安装来源（[`PluginOrigin::as_str`]）：`market` / `private` / `local` / `dev` / `legacy`。
    pub origin: String,
}

/// 设置项数据类型。
#[cfg(feature = "plugins")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SettingType {
    String,
    Number,
    Boolean,
}

/// 设置项 UI 控件。
#[cfg(feature = "plugins")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SettingWidget {
    Text,
    Password,
    Textarea,
    Select,
    Toggle,
    Number,
    Folder,
}

/// select 控件的选项。
#[cfg(feature = "plugins")]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingOption {
    pub value: String,
    pub label: String,
}

/// Optional display-text overrides for one client locale; setting values never change.
#[cfg(feature = "plugins")]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SettingLocalization {
    #[serde(default)]
    pub title: Option<String>,
    #[serde(default)]
    pub description: Option<String>,
    #[serde(default)]
    pub helper_label: Option<String>,
    /// Existing option value → translated label.
    #[serde(default)]
    pub options: BTreeMap<String, String>,
}

/// 声明式设置项。engine 侧唯一校验语义源。
#[cfg(feature = "plugins")]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SettingField {
    pub key: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    #[serde(rename = "type")]
    pub ty: SettingType,
    /// 缺省按 type 推导（string→text、number→number、boolean→toggle）。
    #[serde(default)]
    pub widget: Option<SettingWidget>,
    #[serde(default)]
    pub options: Vec<SettingOption>,
    /// 默认值（跨端一律字符串序列化）。
    #[serde(default)]
    pub default: Option<String>,
    #[serde(default)]
    pub required: bool,
    /// 仅 number 有效，闭区间下界。
    #[serde(default)]
    pub min: Option<f64>,
    /// 仅 number 有效，闭区间上界。
    #[serde(default)]
    pub max: Option<f64>,
    /// 仅 string 有效，JS RegExp 语法（见模块文档）。
    #[serde(default)]
    pub pattern: Option<String>,
    /// 可选「辅助脚本」：非空时宿主在该字段旁渲染一个复制按钮，把脚本原文
    /// 复制到剪贴板，供用户粘贴到浏览器开发者工具 Console 执行（典型用途：
    /// 在目标站点上提取 document.cookie 填入 cookie 设置）。宿主绝不执行该
    /// 脚本，仅复制文本。仅 string 类型字段有效。
    #[serde(default)]
    pub helper_script: Option<String>,
    /// 辅助脚本按钮文案（空则宿主用默认文案「复制获取脚本」）。
    #[serde(default)]
    pub helper_label: Option<String>,
    /// 是否随云同步上云。缺省（未写）按凭据启发式推导：带 `helper_script`，或 key / 标题里有
    /// 凭据类**整词**（cookie / token / secret / passkey / apikey / auth / session / password 等，
    /// 按驼峰 / 下划线 / 空格拆词比较，`author` 这类只是前缀相同的词不算）或中文凭据词的字段不同步，
    /// 其余同步；作者可显式写 `true` / `false` 覆盖启发式。`password` / `folder` 控件无论此字段
    /// 如何都不同步，见 [`SettingField::is_synced`]。
    #[serde(
        default,
        deserialize_with = "deserialize_explicit_sync",
        skip_serializing_if = "Option::is_none"
    )]
    pub sync: Option<bool>,
    /// Client-local display text; absent translations fall back to the original text.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub localizations: BTreeMap<String, SettingLocalization>,
}

/// 写出的 `sync` 必须是布尔：显式 `null` 不等于「缺省」，与 SDK 校验一致地拒绝。
#[cfg(feature = "plugins")]
pub(crate) fn deserialize_explicit_sync<'de, D>(deserializer: D) -> Result<Option<bool>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    bool::deserialize(deserializer).map(Some)
}

/// 视图放置位置。
#[cfg(feature = "plugins")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ViewLocation {
    Activity,
    Settings,
    TaskDetail,
    Window,
    /// 登录弹窗承载的视图（至多 1 个，要求声明 `auth`）。
    Auth,
}

/// 视图自带的界面入口：`nsh`（NSH 应用，各端同一份）或 `desktop`（旧的 GPUI Shell 脚本，
/// 需要 `desktop` 权限）。引擎只校验路径与存在性，从不编译或执行它；daemon 亦不执行。
#[cfg(feature = "plugins")]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct UiEntryDecl {
    pub entry: String,
    /// 脚本允许访问的网络主机（小写 DNS 主机名或 IP 字面量）。
    #[serde(default)]
    pub network_hosts: Vec<String>,
    /// 初始窗口宽度（仅 `location == window`）。
    #[serde(default)]
    pub width: Option<f32>,
    /// 初始窗口高度（仅 `location == window`）。
    #[serde(default)]
    pub height: Option<f32>,
}

/// 视图贡献。
#[cfg(feature = "plugins")]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ViewDecl {
    pub id: String,
    pub title: String,
    pub location: ViewLocation,
    /// NSH 应用入口：`nsh build` 产出的 bundle，所在目录即应用目录。客户端优先使用它。
    #[serde(default)]
    pub nsh: Option<UiEntryDecl>,
    /// GPUI Shell 脚本入口。
    #[serde(default)]
    pub desktop: Option<UiEntryDecl>,
    /// 声明了 `nsh` / `desktop` 的 view 是否同时由 `main` 提供可移植实现。
    /// 仅允许与它们同时出现；两者都未声明的 view 恒为可移植。
    #[serde(default)]
    pub portable: bool,
    /// 视图图标：包内相对路径的 `.svg` 文件（单色，按宿主主题着色）。加载期读入并随
    /// 插件 DTO 内联下发；未声明时宿主用默认图标。
    #[serde(default)]
    pub icon: Option<String>,
}

/// 命令贡献。
#[cfg(feature = "plugins")]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct CommandDecl {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub palette: bool,
    #[serde(default)]
    pub task_menu: bool,
}

/// 页面脚本运行时机（对应浏览器 `userScripts` 的 `runAt`）。
#[cfg(feature = "plugins")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PageScriptRunAt {
    DocumentStart,
    DocumentEnd,
    #[default]
    DocumentIdle,
}

/// 页面脚本运行世界：`isolated` 有 `fluxdown` 桥，`main` 为页面 world（无桥）。
#[cfg(feature = "plugins")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PageScriptWorld {
    #[default]
    Isolated,
    Main,
}

/// 页面脚本贡献：由浏览器扩展经 `userScripts` API 注册到匹配网页。
#[cfg(feature = "plugins")]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct PageScriptDecl {
    pub id: String,
    pub title: String,
    pub matches: Vec<String>,
    #[serde(default)]
    pub exclude_matches: Vec<String>,
    pub js: Vec<String>,
    #[serde(default)]
    pub run_at: PageScriptRunAt,
    #[serde(default)]
    pub world: PageScriptWorld,
    #[serde(default)]
    pub all_frames: bool,
}

/// Signed archive classification rules; requires the existing `archive` permission.
#[cfg(feature = "plugins")]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ArchiveRulesDecl {
    pub entry: String,
    pub public_key: String,
    #[serde(default)]
    pub update_url: Option<String>,
}

/// Contributions. Empty arrays are equivalent to absent declarations.
#[cfg(feature = "plugins")]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ContributesDecl {
    #[serde(default)]
    pub views: Vec<ViewDecl>,
    #[serde(default)]
    pub commands: Vec<CommandDecl>,
    /// 浏览器扩展嗅探规则包（相对路径，`.json`），需 `browserRules` 权限。
    #[serde(default)]
    pub sniff_rules: Option<String>,
    /// 浏览器页面脚本（0..=16 条），需 `pageScripts` 权限。
    #[serde(default)]
    pub page_scripts: Vec<PageScriptDecl>,
    /// 归档脚本（相对路径，`.js`），需 `archive` 权限。
    #[serde(default)]
    pub archive: Option<String>,
    /// Independently updateable, publisher-signed archive classification rules.
    #[serde(default)]
    pub archive_rules: Option<ArchiveRulesDecl>,
}

/// 插件风险等级（由权限推导）。
#[cfg(feature = "plugins")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PluginRisk {
    Standard,
    Elevated,
    Full,
}

/// One file byte range; `active = None` means this protocol has no observation.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskSegment {
    pub index: i32,
    pub start_byte: i64,
    pub end_byte: i64,
    pub downloaded_bytes: i64,
    pub active: Option<bool>,
}

/// A sampled task runtime, independent from the daemon wire DTO.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TaskRuntime {
    pub task_id: String,
    pub sampled_at_ms: i64,
    pub sample_sequence: u64,
    pub active_transfers: Option<u32>,
    pub connected_peers: Option<u32>,
    pub parallelism_limit: Option<u32>,
    pub total_bytes: i64,
    pub segments: Vec<TaskSegment>,
    pub recording: Option<&'static str>,
    /// HLS 点播已写入的媒体分片数与总数（含独立音轨）；直播不提供。
    pub hls_fragments: Option<(u64, u64)>,
    /// Display progress may include provisional bytes and is not a write counter.
    pub display_only_progress: bool,
    /// Live cumulative accelerated-source bytes (persisted base + this run,
    /// including in-flight); `None` = this protocol/path has no attribution.
    pub source_bytes: Option<crate::model::SourceBytes>,
    /// Bytes per second, oldest window first; absent until three complete windows exist.
    pub diagnostic_rates: Option<[u64; 3]>,
    /// The sampled counter measures received bytes rather than written bytes.
    pub diagnostic_received: bool,
    pub diagnostic_write_stalled: bool,
    /// Computed from byte deltas, not the rounded display rates.
    pub diagnostic_no_progress: bool,
    /// Largest limit for which every window reached at least 90% of the limit.
    pub diagnostic_near_limit_bps: u64,
    /// Actual queue bucket of this generation; the empty ID denotes the global limiter.
    pub diagnostic_limiter_queue_id: Option<String>,
}

/// v1 事件集。wire 名一经发布即为契约，不可改。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum WebhookEventKind {
    /// 任务创建成功（含外部请求确认后）。
    TaskCreated,
    /// 任务首次进入 downloading。
    TaskStarted,
    /// 任务进入终态 completed。
    TaskCompleted,
    /// 自动重试耗尽后仍为 error（重试期间不发）。
    TaskFailed,
    /// 用户显式暂停单任务（全局暂停/退出保存不触发，防通知风暴）。
    TaskPaused,
    /// 某队列由空闲转为有活跃 / 待启动任务（启动恢复不触发）。
    QueueStarted,
    /// 某队列活跃 + 待启动任务清零。
    QueueDrained,
}

impl WebhookEventKind {
    /// 全部事件，顺序即 UI 展示顺序。
    pub const ALL: [WebhookEventKind; 7] = [
        WebhookEventKind::TaskCreated,
        WebhookEventKind::TaskStarted,
        WebhookEventKind::TaskCompleted,
        WebhookEventKind::TaskFailed,
        WebhookEventKind::TaskPaused,
        WebhookEventKind::QueueStarted,
        WebhookEventKind::QueueDrained,
    ];

    /// wire 名（payload `event` 字段与 `X-FluxDown-Event` 头）。
    pub fn wire(self) -> &'static str {
        match self {
            WebhookEventKind::TaskCreated => "task.created",
            WebhookEventKind::TaskStarted => "task.started",
            WebhookEventKind::TaskCompleted => "task.completed",
            WebhookEventKind::TaskFailed => "task.failed",
            WebhookEventKind::TaskPaused => "task.paused",
            WebhookEventKind::QueueStarted => "queue.started",
            WebhookEventKind::QueueDrained => "queue.drained",
        }
    }

    /// wire 名反解；未知名返回 `None`（订阅列表里的未知项被忽略）。
    pub fn from_wire(s: &str) -> Option<WebhookEventKind> {
        WebhookEventKind::ALL.into_iter().find(|k| k.wire() == s)
    }

    /// `{event.title}` 的默认取值。
    ///
    /// 引擎不做 i18n（无 locale 概念），默认模板一律英文；需要本地化文案的
    /// 用户填 `bodyTemplate`（UI 提供变量插入与实时预览）。
    pub(crate) fn title(self) -> &'static str {
        match self {
            WebhookEventKind::TaskCreated => "Download created",
            WebhookEventKind::TaskStarted => "Download started",
            WebhookEventKind::TaskCompleted => "Download completed",
            WebhookEventKind::TaskFailed => "Download failed",
            WebhookEventKind::TaskPaused => "Download paused",
            WebhookEventKind::QueueStarted => "Queue started",
            WebhookEventKind::QueueDrained => "Queue drained",
        }
    }
}

/// 事件里的任务快照。字段名对齐 `fluxdown_protocol::daemon::TaskDto`。
#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebhookTask {
    pub id: String,
    pub file_name: String,
    pub url: String,
    pub save_dir: String,
    pub total_bytes: i64,
    pub status: i32,
    pub error_message: String,
}

/// 一条待投递的语义事件。
#[derive(Debug, Clone)]
pub struct WebhookEvent {
    pub kind: WebhookEventKind,
    /// `queue.drained` 无任务，其余事件必有。
    pub task: Option<WebhookTask>,
    pub queue_id: String,
    pub queue_name: String,
}

impl WebhookEvent {
    /// 任务类事件。
    pub fn task(
        kind: WebhookEventKind,
        task: WebhookTask,
        queue_id: String,
        queue_name: String,
    ) -> Self {
        Self {
            kind,
            task: Some(task),
            queue_id,
            queue_name,
        }
    }

    /// 队列开始事件（队列由空闲转为有活跃/待启动任务）。
    pub fn queue_started(queue_id: String, queue_name: String) -> Self {
        Self {
            kind: WebhookEventKind::QueueStarted,
            task: None,
            queue_id,
            queue_name,
        }
    }

    /// 队列清空事件。
    pub fn queue_drained(queue_id: String, queue_name: String) -> Self {
        Self {
            kind: WebhookEventKind::QueueDrained,
            task: None,
            queue_id,
            queue_name,
        }
    }

    /// 「发送测试 / 模拟一次投递」用的样例事件——用户配完端点无需真下载一个
    /// 文件即可端到端验证。
    pub fn sample() -> Self {
        Self::task(
            WebhookEventKind::TaskCompleted,
            WebhookTask {
                id: "00000000-0000-4000-8000-000000000000".to_string(),
                file_name: "ubuntu-24.04.2-desktop-amd64.iso".to_string(),
                url: "https://releases.ubuntu.com/24.04/ubuntu-24.04.2-desktop-amd64.iso"
                    .to_string(),
                save_dir: "/downloads".to_string(),
                total_bytes: 6_442_450_944,
                status: 3,
                error_message: String::new(),
            },
            "main".to_string(),
            "Main".to_string(),
        )
    }
}

/// 云端推送用的语义事件载荷（[`crate::events::EngineEvent::TaskNotice`]）。
///
/// 与 [`WebhookEvent`] 同源同语义，额外带一次性 `delivery_id`（云端幂等键）与毫秒时间戳。
#[derive(Debug, Clone)]
pub struct TaskNotice {
    /// UUID v4，云端按 `(user, deliveryId)` 去重。
    pub delivery_id: String,
    /// 事件 wire 名（同 [`WebhookEventKind::wire`]）。
    pub event: String,
    /// Unix 毫秒。
    pub timestamp_ms: i64,
    pub queue_id: String,
    pub queue_name: String,
    /// `queue.drained` 无任务，其余事件必有。
    pub task: Option<WebhookTask>,
}

impl TaskNotice {
    /// 由 webhook 事件派生；生成新的投递 ID 与当前时间戳。
    pub fn from_event(event: &WebhookEvent) -> Self {
        Self {
            delivery_id: uuid::Uuid::new_v4().to_string(),
            event: event.kind.wire().to_string(),
            timestamp_ms: chrono::Utc::now().timestamp_millis(),
            queue_id: event.queue_id.clone(),
            queue_name: event.queue_name.clone(),
            task: event.task.clone(),
        }
    }
}

/// 一条投递记录（内存环形缓冲，不落盘）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct WebhookDelivery {
    pub delivery_id: String,
    /// Unix 毫秒。
    pub timestamp_ms: i64,
    /// 事件 wire 名。
    pub event: String,
    pub endpoint_id: String,
    pub endpoint_name: String,
    /// 实际投递 URL（ntfy 已剥 topic）。
    pub url: String,
    /// 请求头摘录，每行 `K: V`；鉴权类值已掩码。
    pub request_headers: String,
    pub request_body: String,
    /// HTTP 状态码；0 = 未拿到响应（网络错误/超时）。
    pub status_code: i32,
    pub response_body: String,
    pub latency_ms: i64,
    /// 实际尝试次数（含首次）。
    pub attempts: i32,
    pub success: bool,
    /// 失败原因（成功时为空）。
    pub error: String,
}

impl From<WebhookDeliveryRow> for WebhookDelivery {
    fn from(r: WebhookDeliveryRow) -> Self {
        Self {
            delivery_id: r.delivery_id,
            timestamp_ms: r.timestamp_ms,
            event: r.event,
            endpoint_id: r.endpoint_id,
            endpoint_name: r.endpoint_name,
            url: r.url,
            request_headers: r.request_headers,
            request_body: r.request_body,
            status_code: r.status_code,
            response_body: r.response_body,
            latency_ms: r.latency_ms,
            attempts: r.attempts,
            success: r.success,
            error: r.error,
        }
    }
}

/// Delivery credentials issued for one specific offline track.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct OfflineDeliverySource {
    pub url: String,
    pub headers: std::collections::HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<OfflineDeliveryDomain>,
}

/// Presence distinguishes a new issuance without a domain ID from legacy metadata.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct OfflineDeliveryDomain {
    pub id: Option<String>,
}

impl std::fmt::Debug for OfflineDeliverySource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OfflineDeliverySource")
            .finish_non_exhaustive()
    }
}
