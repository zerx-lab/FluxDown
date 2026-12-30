//! 纯下载 daemon 的传输无关 DTO。

use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};
use serde_json::Value;
/// 内置主队列的稳定 wire ID。
pub const MAIN_QUEUE_ID: &str = "main";
/// 内置“稍后下载”队列的稳定 wire ID。
pub const LATER_QUEUE_ID: &str = "later";

/// 交互选择的种类。
#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(tag = "type", rename_all = "camelCase")]
pub enum SelectionKind {
    Hls {
        options: Vec<HlsQualityOptionDto>,
    },
    /// BT 文件选择。`save_dir` = 任务当前保存目录（主机路径，供选择窗预填；旧 daemon 缺省）。
    #[serde(rename_all = "camelCase")]
    Bt {
        files: Vec<BtFileDto>,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        save_dir: String,
    },
    Variant {
        options: Vec<ResolveVariantOptionDto>,
    },
    /// 保存目录里已有同名最终文件（`file_exists_behavior = ask`）。字段全部由主机算好：
    /// 远程客户端看不到主机文件系统。
    #[serde(rename_all = "camelCase")]
    FileExists {
        /// 发生冲突的目标文件名。
        file_name: String,
        /// 主机上的保存目录（只用于展示）。
        save_dir: String,
        /// 已有文件大小（字节）；读取失败时缺省。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        existing_size: Option<u64>,
        /// 已有文件修改时间（Unix 毫秒）；读取失败时缺省。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        existing_modified_unix_ms: Option<i64>,
        /// 新下载的大小（字节）；未知时缺省。
        #[serde(default, skip_serializing_if = "Option::is_none")]
        incoming_size: Option<i64>,
        /// 选「重命名」时的预览名（询问时刻计算，最终名可能不同）。
        rename_preview: String,
        /// 该任务允许的动作；恒含 `rename`。
        actions: Vec<FileExistsAction>,
    },
    /// 多个已启用插件的 resolver 同时匹配该任务链接，且该站点没有可用的默认插件：
    /// 由用户选择本次使用的插件，可选记为站点默认插件。
    #[serde(rename_all = "camelCase")]
    Plugin {
        /// 站点键（链接主机名，小写、去掉 `www.` 前缀）；也是站点默认插件的键。
        site: String,
        /// 任务原始链接（只用于展示）。
        url: String,
        /// 候选插件，按 identity 升序；默认项见 `default_choice`。
        candidates: Vec<PluginCandidateDto>,
    },
}

/// 多插件选择的候选项（取自插件 manifest，主机侧算好，远程客户端无需再查插件列表）。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginCandidateDto {
    pub identity: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
}

/// 站点默认插件（`daemon.plugin.siteDefaults` 列表项）。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginSiteDefaultDto {
    /// 站点键（主机名，小写、去掉 `www.` 前缀）。
    pub site: String,
    /// 该站点使用的插件。
    pub identity: String,
    /// 记录时的冲突插件集合（升序）；出现集合外的新插件时会重新询问。
    pub candidates: Vec<String>,
    /// `true` = 无人值守下载（RSS / 远程派发 / 免打扰跳过二次选择）自动选用、尚未经用户
    /// 确认；有界面的下载仍会询问。`false` = 用户确认过的站点默认插件。
    pub automatic: bool,
}

/// `daemon.plugin.setSiteDefault`：`identity` 为 `None` 时删除该站点记录；否则把该站点
/// 确认为使用 `identity`（必须是记录里的候选插件之一，或 `candidates` 之一）。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginSetSiteDefaultParams {
    pub site: String,
    #[serde(default)]
    pub identity: Option<String>,
    /// 尚无记录时（如插件页按 `resolverUrlConflicts` 预先选定）一并写入的候选插件；
    /// 与已有记录的候选合并。旧客户端不发送，此时仍要求记录已存在。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<String>,
}
/// `daemon.plugin.archiveRules`：读取已验证包状态；`refresh` 请求显式刷新。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginArchiveRulesParams {
    pub identity: String,
    #[serde(default)]
    pub refresh: bool,
}

/// Verified signed archive-rule pack status returned by `daemon.plugin.archiveRules`.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginArchiveRulesDto {
    pub sequence: u64,
    pub rule_count: usize,
    pub last_checked_at: Option<u64>,
    pub last_updated_at: Option<u64>,
    pub last_error: Option<String>,
    pub public_key: String,
    pub update_url: Option<String>,
    pub automatic_updates: bool,
}

/// 文件已存在时可选的处理动作。
#[derive(Clone, Copy, Debug, Deserialize, Eq, Hash, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum FileExistsAction {
    /// 自动追加序号另存。
    Rename,
    /// 下载完成后替换旧文件（失败或取消不会动旧文件）。
    Overwrite,
    /// 不下载，任务直接记为完成。
    Skip,
}

/// 引擎可接受的类型化选择结果。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(
    tag = "kind",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum SelectionOutcome {
    Hls {
        index: i32,
    },
    /// 应答 [`SelectionKind::Bt`]：`save_dir` 非空且不同于任务当前目录时，引擎丢弃已暂存的
    /// 数据、把任务改到该目录后重新开始；缺省 = 沿用当前目录。`custom_name` 是用户改的落盘名
    /// （单文件种子 = 文件名，多文件种子 = 外层目录名）；缺省 = 种子内名称。
    Bt {
        indices: Vec<i32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        save_dir: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        custom_name: Option<String>,
    },
    Variant {
        index: i32,
    },
    FileExists {
        action: FileExistsAction,
    },
    /// 应答 [`SelectionKind::Plugin`]：`remember` = 记为该站点的默认插件，以后不再询问。
    Plugin {
        identity: String,
        remember: bool,
    },
    Cancelled,
}

/// [`SelectionRequestDto::deadline_unix_ms`] 的「无截止」取值：daemon 不会自动按默认值解析，
/// 一直等到客户端答复；任务暂停 / 删除时引擎放弃询问，daemon 随之撤销请求（广播 `SelectionResolved`）；
/// daemon 关闭时以取消终结；最后一个订阅者离开时保持待处理。客户端据此隐藏倒计时。
/// JSON 里按 `i64::MAX` 序列化；JavaScript 解析后会失真为 ≥ `Number.MAX_SAFE_INTEGER` 的数。
pub const SELECTION_NO_DEADLINE: i64 = i64::MAX;

/// daemon 向已订阅连接发布的待选择请求。
#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SelectionRequestDto {
    pub request_id: String,
    pub task_id: String,
    pub kind: SelectionKind,
    pub default_choice: SelectionOutcome,
    /// 到点由 daemon 按 `default_choice` 自动解析的时刻；[`SELECTION_NO_DEADLINE`] = 不自动解析。
    pub deadline_unix_ms: i64,
}

impl SelectionRequestDto {
    /// 是否有自动解析的截止时刻（否则客户端不显示倒计时）。
    #[must_use]
    pub fn has_deadline(&self) -> bool {
        self.deadline_unix_ms != SELECTION_NO_DEADLINE
    }
}

/// 客户端对待选择请求的终局答复。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SelectionResolutionDto {
    pub request_id: String,
    pub outcome: SelectionOutcome,
}

/// 原子 daemon 配置投影。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct DaemonConfigSnapshot {
    pub revision: u64,
    pub values: BTreeMap<String, String>,
}

/// 带乐观并发版本的 daemon 配置补丁。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct DaemonConfigPatch {
    pub expected_revision: u64,
    pub values: BTreeMap<String, String>,
}

/// daemon 运行状态投影。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct DaemonRuntimeStatsDto {
    pub active_tasks: u32,
    pub pending_tasks: u32,
    pub total_download_bps: i64,
    pub total_upload_bps: i64,
    pub disk_free_bytes: Option<u64>,
    pub save_dir: String,
    /// 「等待自动重试」的任务数：自动重试 / 备用链路 / 插件重试已排程、尚未重新派发。
    /// 这些任务在任务表里仍是失败状态，`activeTasks` / `pendingTasks` 看不到它们；
    /// 「完成后关机」「空闲退出」等联动必须把它们算作仍有工作。
    #[serde(default)]
    pub retry_pending_tasks: u32,
    /// In-flight local verification / finalization jobs. Missing on older daemons:
    /// consumers must not infer that it is safe to execute a low-speed power action.
    #[serde(default)]
    pub local_work_count: Option<u32>,
    /// Advances on download throttle changes, including a change back to the original cap.
    #[serde(default)]
    pub download_policy_epoch: u64,
}

/// daemon 托管组件标识。
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum ComponentKind {
    Ffmpeg,
    Ytdlp,
}

/// 查询或卸载一个托管组件。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ComponentParams {
    pub component: ComponentKind,
}

/// 安装或更新一个托管组件。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ComponentInstallParams {
    pub component: ComponentKind,
    #[serde(default)]
    pub version: Option<String>,
}

/// daemon 受管组件的类型化状态。
#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(tag = "component", content = "status", rename_all = "camelCase")]
pub enum ComponentStatusDto {
    Ffmpeg(ComponentFfmpegStatus),
    Ytdlp(ComponentYtdlpStatus),
}

/// `daemon.task.create` 参数。大种子文件通过一次性 blob 引用传递。
#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct DaemonCreateTaskParams {
    pub request: CreateTaskRequest,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub torrent_blob_id: Option<String>,
    #[serde(default)]
    pub unattended: bool,
    /// Explicit Re-download: transfer the bytes instead of adopting an existing artifact.
    #[serde(default, skip_serializing_if = "is_false")]
    pub fresh_download: bool,
    /// 调用方已知的文件大小（字节，`>0` 才生效；缺省 / 非正数 = 未知）。
    /// 浏览器扩展对一次性 URL 已拿到 Content-Length 时透传，引擎据此创建任务。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint_file_size: Option<i64>,
    /// 浏览器已识别 HLS 播放列表，签名 URL 可以没有 .m3u8 后缀。
    #[serde(default, skip_serializing_if = "is_false")]
    pub hls_hint: bool,
    /// 参照文件名：调用方已知的原始文件名（浏览器捕获时浏览器定下的名字）。仅当
    /// `request.fileName` 是缺扩展名的显式名（用户改名）时，引擎借它的扩展名补全，
    /// 主名不变；缺省 / 空串 = 无参照。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_hint: Option<String>,
    /// The request name came from browser detection, not an explicit form edit.
    #[serde(default, skip_serializing_if = "is_false")]
    pub name_is_hint: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_source: Option<BrowserSource>,
    /// 分类目录路由：调用方未替用户选定保存目录时（外部捕获）携带，引擎据此按初始名与
    /// 下载完成时的最终文件名把产物放进命中分类的目录；`request.saveDir` 为路由未命中时
    /// 的基准目录（空 = daemon 默认）。缺省 = 保存目录即最终目录。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category_route: Option<crate::agent::CategoryRouteDto>,
}

/// Create an interactive BT task from a completed `.torrent` artifact on this host.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DaemonCreateFromTorrentParams {
    pub task_id: String,
}

/// Create a BT task from the `.torrent` that `request.url` points to. The request's cookies,
/// referrer, user agent and proxy are used to fetch that file.
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonCreateFromTorrentUrlParams {
    pub request: CreateTaskRequest,
    #[serde(default)]
    pub unattended: bool,
}

/// Outcome of `daemon.task.restartFile` with `recreateIfPresent` enabled.
///
/// Callers also send the full create parameters as `recreate`. The host then validates them,
/// deletes the original and creates the replacement in one operation, so a rejected or
/// interrupted request can no longer lose both the task and its link.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq)]
#[serde(try_from = "RestartFileReply")]
pub enum TaskRestartFileOutcome {
    RestartedInPlace,
    /// The original is gone and the host created this replacement.
    Recreated(String),
    /// The original is gone and the caller must create the replacement: the host predates
    /// the `recreate` parameter.
    Recreate,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum RestartFileReply {
    Recreate(bool),
    Legacy {
        ok: bool,
    },
    Recreated {
        #[serde(rename = "taskId")]
        task_id: String,
    },
}

impl TryFrom<RestartFileReply> for TaskRestartFileOutcome {
    type Error = &'static str;

    fn try_from(reply: RestartFileReply) -> Result<Self, Self::Error> {
        match reply {
            RestartFileReply::Recreate(true) => Ok(Self::Recreate),
            RestartFileReply::Recreate(false) | RestartFileReply::Legacy { ok: true } => {
                Ok(Self::RestartedInPlace)
            }
            RestartFileReply::Legacy { ok: false } => Err("restart not acknowledged"),
            RestartFileReply::Recreated { task_id } => Ok(Self::Recreated(task_id)),
        }
    }
}

#[cfg(test)]
#[test]
fn restart_file_receipts_only_allow_recreation_on_true() {
    use TaskRestartFileOutcome::{Recreate, Recreated, RestartedInPlace};

    for (wire, outcome) in [
        ("true", Recreate),
        (r#"{"taskId":"new"}"#, Recreated("new".to_owned())),
        ("false", RestartedInPlace),
        (r#"{"ok":true}"#, RestartedInPlace),
    ] {
        assert_eq!(
            serde_json::from_str::<TaskRestartFileOutcome>(wire).unwrap(),
            outcome
        );
    }
    assert!(serde_json::from_str::<TaskRestartFileOutcome>(r#"{"ok":false}"#).is_err());
}

/// Draft-only checks for an ordinary single-link download on the target host.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskCreatePreflightParams {
    pub url: String,
    pub file_name: String,
    pub save_dir: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub name_hint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category_route: Option<crate::agent::CategoryRouteDto>,
}

/// Advisory only: the create/write paths still make their own conflict decisions.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskCreatePreflightResult {
    pub active_duplicate: bool,
    /// `None` means the path was not known or could not be checked.
    pub file_conflict: Option<bool>,
}

/// `daemon.task.seedLocal` 参数：把 daemon 主机磁盘上已有的文件 / 文件夹登记为已完成并开始做种。
/// 路径都指 daemon 所在主机上的绝对路径。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct DaemonSeedLocalParams {
    /// 要做种的文件或文件夹（绝对路径）。
    pub path: String,
    /// 现成的 `.torrent` 文件路径；缺省 / 空 = 由 daemon 为 `path` 现场生成种子。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub torrent_path: Option<String>,
    /// 生成种子时写入的 tracker（每项一条 announce URL）；给了 `torrentPath` 时忽略。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub trackers: Vec<String>,
    /// `true` = 该任务永不因分享率 / 时长 / 不活跃限制停止做种（任务级限制全部「不限制」）。
    #[serde(default)]
    pub unlimited: bool,
    /// 生成的种子格式：`v1`（缺省）/ `v2` / `hybrid`；给了 `torrentPath` 时忽略。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub version: String,
    /// 生成私有种子（只经种子里的 tracker 找对端）。
    #[serde(default, skip_serializing_if = "is_false")]
    pub private: bool,
    /// 分片大小（字节，2 的幂且 ≥ 16384）；`0` = 按内容大小自动选择。
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub piece_length: u32,
    /// 写入种子的 HTTP 源（BEP 19 `url-list`）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub web_seeds: Vec<String>,
    /// 写入种子的注释。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub comment: String,
    /// 写入 info 字典的来源标记（会改变 info hash，私有站点用它区分同内容的种子）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
    /// 任务以超级做种模式做种（同 `daemon.task.setSuperSeeding`）。
    #[serde(default, skip_serializing_if = "is_false")]
    pub super_seeding: bool,
    /// 只在给了 `torrentPath` 时有意义：信任 `path` 下的数据与种子一致，不做哈希校验直接做种。
    #[serde(default, skip_serializing_if = "is_false")]
    pub skip_check: bool,
    /// 非空 = 同时把生成的 `.torrent` 写到 daemon 主机的这个绝对路径（已存在则覆盖）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub torrent_output: String,
    /// `true` = 只生成种子文件、不建任务：此时必须给 `torrentOutput`，结果的 `taskId` 为空。
    #[serde(default, skip_serializing_if = "is_false")]
    pub create_only: bool,
}

/// `daemon.task.hash` 参数。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct DaemonTaskHashParams {
    pub task_id: String,
    /// 摘要算法：[`crate::HASH_ALGORITHMS`] 之一（也接受 `sha-256` 等带连字符写法）。
    pub algorithm: String,
    /// 核对时提供算法对应的十六进制摘要；省略则仅计算。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_hex: Option<String>,
}

/// `daemon.task.hash` 结果。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TaskHashResult {
    /// 记入任务的哈希，格式同 [`TaskDto::file_hash`]。
    pub file_hash: String,
    /// 仅在提供期望摘要时返回；不匹配不是 RPC 错误。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matches: Option<bool>,
}

/// `POST /api/v1/tasks/{id}/verify` 及 MCP `download_verify` 的摘要参数。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct VerifyTaskHashRequest {
    pub algorithm: String,
    pub expected_hex: String,
}

/// 下载产物的实际摘要及与期望值比较的结果。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct VerifyTaskHashResponse {
    pub file_hash: String,
    pub matches: bool,
}

/// `daemon.task.seedLocal` 结果。`duplicate = true` 表示同一个种子（info hash）已被另一任务
/// 持有，**未**创建新任务：`taskId` 是已有任务，`existingName` 是它的显示名（可能为空）。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SeedLocalResultDto {
    pub task_id: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub duplicate: bool,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub existing_name: String,
    /// 写出的 `.torrent` 路径（请求带了 `torrentOutput` 时）；没有则为空。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub torrent_path: String,
}

/// `daemon.task.btStatus` 参数。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct DaemonBtStatusParams {
    pub task_id: String,
}

/// tracker 汇报状态（对齐 qBittorrent：工作 / 更新中 / 未工作 / 未联系）。
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum BtTrackerStatus {
    /// 最近一次 announce 成功。
    Working,
    /// 监控已启动，尚无结果。
    Updating,
    /// 最近一次 announce 失败，原因见 `message`。
    NotWorking,
    /// 任务当前没有在向它汇报（暂停 / 未运行）。
    #[default]
    NotContacted,
    /// 宿主未提供 tracker 状态采集（旧宿主 / 嵌入式宿主）。
    Unknown,
}

/// tracker 来源。
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum BtTrackerSource {
    /// 种子 / 磁力链接自带。
    #[default]
    Torrent,
    /// 会话按设置追加（自定义 / 内置公共 / 订阅）。
    Session,
}

/// 一个 tracker 行。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtTrackerDto {
    pub url: String,
    pub source: BtTrackerSource,
    pub status: BtTrackerStatus,
    /// 最近一次成功 announce 返回的 peer 数；未知缺省。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peers: Option<u64>,
    /// 失败原因的简短归类（qBittorrent 风格，如 `Timed out`），或汇报成功时 tracker 附带的
    /// 警告；都没有为空。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
    /// 失败的原始错误文本（供「复制错误」）；非失败为空。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
    /// 最近一次成功的 unix 秒；0 = 从未成功。
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub last_ok_at: i64,
    /// 预计下次 announce 的 unix 秒；0 = 未知。
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub next_announce_at: i64,
    /// 所在层级（BEP 12，从 0 起；会话追加的 tracker 排在种子自带的层之后）。
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub tier: u32,
    /// tracker 报告的做种数（announce 或 scrape）；未知缺省。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub seeders: Option<u32>,
    /// tracker 报告的下载中对端数；未知缺省。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leechers: Option<u32>,
    /// tracker 统计的完成次数（scrape `downloaded`）；未知缺省。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub downloaded: Option<u32>,
}

/// 一个已连接 peer。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtPeerDto {
    /// `ip:port`。
    pub addr: String,
    /// 对端客户端名（握手上报，可能为空）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub client: String,
    /// `tcp` / `utp` / `socks`。
    pub transport: String,
    /// 从该 peer 下载的字节。
    pub downloaded: u64,
    /// 上传给该 peer 的字节。
    pub uploaded: u64,
    /// 下载速度（字节/秒），按相邻两次采样折算。
    pub down_bps: u64,
    /// 上传速度（字节/秒）。
    pub up_bps: u64,
    /// peer 所在国家（ISO 3166-1 两位大写码）；国家库未就绪 / 内网 / 未收录缺省。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub country: Option<String>,
    /// 防吸血 IP 组文本（IPv4 `1.2.3.4`，IPv6 `2001:db8::/64`）；防吸血未启用 / 旧 daemon 缺省为空。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub ip_group: String,
    /// 该 IP 组在本任务累计送达给我方的字节。
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub group_delivered_bytes: u64,
    /// 嫌疑等级：`none` / `weak` / `medium` / `strong`；未评估缺省。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suspicion: Option<String>,
    /// 命中的规则 id（`excessive` / `rerequest` / `rewind` / `lag` / `fingerprint` / `cloud`）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rules: Vec<String>,
    /// 当前处置：`allow` / `throttle` / `choke` / `banned`。
    #[serde(default = "default_peer_action")]
    pub action: String,
    /// `true` = 命中规则但处于「仅观察」，`action` 为本应执行的动作而未真正执行。
    #[serde(default, skip_serializing_if = "is_false")]
    pub observe_only: bool,
}

impl Default for BtPeerDto {
    fn default() -> Self {
        Self {
            addr: String::new(),
            client: String::new(),
            transport: String::new(),
            downloaded: 0,
            uploaded: 0,
            down_bps: 0,
            up_bps: 0,
            country: None,
            ip_group: String::new(),
            group_delivered_bytes: 0,
            suspicion: None,
            rules: Vec::new(),
            action: default_peer_action(),
            observe_only: false,
        }
    }
}

fn default_peer_action() -> String {
    BT_GUARD_PEER_ACTION_ALLOW.to_owned()
}

fn is_zero_u64(value: &u64) -> bool {
    *value == 0
}

fn is_zero_u32(value: &u32) -> bool {
    *value == 0
}

fn is_zero_u16(value: &u16) -> bool {
    *value == 0
}

fn is_zero_u8(value: &u8) -> bool {
    *value == 0
}

/// [`BtPeerDto::action`] 取值：放行。
pub const BT_GUARD_PEER_ACTION_ALLOW: &str = "allow";
/// 过滤条目所在层（优先级 allow > manual > auto / cloud / file）。
pub const BT_GUARD_LAYERS: &[&str] = &["allow", "manual", "auto", "cloud", "file"];
/// 过滤条目动作。
pub const BT_GUARD_ENTRY_ACTIONS: &[&str] = &["allow", "ban", "choke", "throttle"];
/// 规则 id（事件 / 条目 / 证据共用）。
pub const BT_GUARD_RULES: &[&str] = &[
    "excessive",
    "rerequest",
    "rewind",
    "lag",
    "fingerprint",
    "cloud",
];
/// 条目 / 事件列表单页上限。
pub const BT_GUARD_LIST_MAX_LIMIT: u32 = 500;
/// 条目 / 事件列表默认页大小。
pub const BT_GUARD_LIST_DEFAULT_LIMIT: u32 = 100;
/// `daemon.bt.guard.entries.remove` 单次 id 数上限。
pub const BT_GUARD_REMOVE_MAX_IDS: usize = 1000;

fn default_guard_limit() -> u32 {
    BT_GUARD_LIST_DEFAULT_LIMIT
}

/// 今日（本地日）统计。
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtGuardStatsDto {
    /// 仅观察命中数。
    pub today_observed: u64,
    /// 已执行处置数。
    pub today_enforced: u64,
    /// 因封禁被拒绝的连接数。
    pub today_blocked_connections: u64,
    /// choke / throttle 丢弃或受限的上传请求字节之和。
    pub today_refused_bytes: u64,
}

/// 云名单状态。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtGuardCloudStatusDto {
    /// 当前已应用文档序号；0 = 无。
    pub sequence: u64,
    /// 文档应用时间（unix 秒）；0 = 无。
    pub updated_at: i64,
    /// 文档过期时间（unix 秒）；0 = 无。
    pub expires_at: i64,
    /// 云层 IP 条目数。
    pub entries: u32,
    /// 客户端指纹规则数。
    pub client_rules: u32,
    /// 文档已过期，云层停用。
    pub stale: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// 最近一份被拒绝文档的原因；成功应用后清空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejected_reason: Option<String>,
    /// 文档要求展示的署名行（CC BY 4.0 等）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub attribution: Vec<String>,
}

/// 过滤文件订阅状态。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtGuardFilterSourceDto {
    pub url: String,
    pub ok: bool,
    pub entries: u32,
    /// 最近一次成功时间（unix 秒）；0 = 从未成功。
    pub updated_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// 各层未过期条目数。
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtGuardCountsDto {
    pub allow: u32,
    pub manual: u32,
    pub auto: u32,
    pub cloud: u32,
    pub file: u32,
}

/// 一条客户端名字规则（云名单下发的只读展示形态；本机规则存 `bt_guard_client_rules`，元素同形）。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtGuardClientRuleDto {
    pub id: String,
    /// `peerIdPrefix` | `clientName`。
    pub field: String,
    /// `prefix` | `contains`。
    pub op: String,
    pub value: String,
    /// `allow` | `throttle` | `choke` | `ban`。
    pub action: String,
    /// `seeding` | `downloading` | `always`。
    pub when: String,
    /// 仅 `ban` 使用。
    pub ban_minutes: u32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
}

/// `daemon.bt.guard.state` 结果。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtGuardStateDto {
    /// `bt_guard_enabled`。
    pub enabled: bool,
    /// BT 会话存活（防吸血仅在会话内生效）。
    pub session_active: bool,
    pub stats: BtGuardStatsDto,
    pub cloud: BtGuardCloudStatusDto,
    pub filter_sources: Vec<BtGuardFilterSourceDto>,
    pub counts: BtGuardCountsDto,
    /// 云名单下发的名字规则（按匹配顺序；云名单失效时仍列出但不生效）。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cloud_rules: Vec<BtGuardClientRuleDto>,
}

/// 一条过滤条目。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtGuardEntryDto {
    pub id: i64,
    /// 见 [`BT_GUARD_LAYERS`]。
    pub layer: String,
    /// `1.2.3.4` / `1.2.3.0/24` / `2001:db8::/64`。
    pub cidr: String,
    /// 见 [`BT_GUARD_ENTRY_ACTIONS`]。
    pub action: String,
    /// 触发规则 id（见 [`BT_GUARD_RULES`]）；手动条目为 `manual`、订阅文件条目为 `file`；其余可为空。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub rule: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
    /// 证据摘要（JSON）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[cfg_attr(feature = "openapi", schema(value_type = Option<Object>))]
    pub evidence: Option<Value>,
    /// 来源（`auto` / `user` / 订阅 URL / `cloud:community` 等）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
    pub created_at: i64,
    /// 到期 unix 秒；缺省 = 永久。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<i64>,
    /// 距到期的剩余秒数（服务端按当前时间折算，≥ 0）；永久缺省。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub remaining_secs: Option<i64>,
}

/// `daemon.bt.guard.entries.list` 参数。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtGuardEntriesListParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    /// 对 cidr / reason 的子串搜索。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub query: Option<String>,
    /// 只返回 CIDR 覆盖该 IP 的条目（含云 / 订阅层的宽网段）；与其他过滤叠加。非法 IP → `invalidArgument`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub contains_ip: Option<String>,
    #[serde(default)]
    pub offset: u32,
    /// 1..=[`BT_GUARD_LIST_MAX_LIMIT`]，缺省 [`BT_GUARD_LIST_DEFAULT_LIMIT`]。
    #[serde(default = "default_guard_limit")]
    pub limit: u32,
}

impl Default for BtGuardEntriesListParams {
    fn default() -> Self {
        Self {
            layer: None,
            rule: None,
            query: None,
            contains_ip: None,
            offset: 0,
            limit: BT_GUARD_LIST_DEFAULT_LIMIT,
        }
    }
}

/// `daemon.bt.guard.entries.list` 结果。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtGuardEntriesListDto {
    /// 满足过滤条件的总数（不受分页影响）。
    pub total: u64,
    pub items: Vec<BtGuardEntryDto>,
}

/// `daemon.bt.guard.entries.add` 参数。`action == allow` 进白名单层，其余进手动层。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtGuardEntriesAddParams {
    pub cidr: String,
    /// 见 [`BT_GUARD_ENTRY_ACTIONS`]。
    pub action: String,
    /// 有效期秒数；缺省 = 永久。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub duration_secs: Option<i64>,
    #[serde(default)]
    pub reason: String,
}

/// `daemon.bt.guard.entries.remove` 参数。云层条目拒绝删除（`invalidArgument`），应改为加白。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtGuardEntriesRemoveParams {
    pub ids: Vec<i64>,
}

/// `daemon.bt.guard.entries.remove` 结果。
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtGuardEntriesRemoveDto {
    pub removed: u32,
}

/// 事件日志一行。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtGuardEventDto {
    pub id: i64,
    pub at: i64,
    /// 事件类型：`observed` / `enforced` / `probe` / `probe_cleared` / `entry_added` /
    /// `entry_removed` / `cloud_applied` / `cloud_rejected` / `filter_applied`。
    pub kind: String,
    pub ip_group: String,
    /// 种子 infohash（40 hex）；无关种子的事件为空。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub info_hash: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub rule: String,
    /// 规则当时的模式（`observe` / `enforce`）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub mode: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub action: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub detail: String,
}

/// `daemon.bt.guard.events.list` 参数。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtGuardEventsListParams {
    #[serde(default)]
    pub offset: u32,
    #[serde(default = "default_guard_limit")]
    pub limit: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// 只返回该对端组的事件。可以是 IP（`1.2.3.4`、`2001:db8::1`）或组文本（`2001:db8::/64`）；
    /// daemon 按当前 IPv6 前缀规范化后精确匹配。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ip_group: Option<String>,
}

impl Default for BtGuardEventsListParams {
    fn default() -> Self {
        Self {
            offset: 0,
            limit: BT_GUARD_LIST_DEFAULT_LIMIT,
            rule: None,
            kind: None,
            ip_group: None,
        }
    }
}

/// `daemon.bt.guard.events.list` 结果（按时间降序）。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtGuardEventsListDto {
    pub total: u64,
    pub items: Vec<BtGuardEventDto>,
}

/// `daemon.bt.guard.export` 参数。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtGuardExportParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layer: Option<String>,
}

/// `daemon.bt.guard.export` 结果：每行 `cidr # layer rule reason expires`。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtGuardExportDto {
    pub text: String,
    pub lines: u32,
}

/// `daemon.bt.guard.filterSources.refresh` 结果。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtGuardFilterSourcesRefreshDto {
    pub sources: Vec<BtGuardFilterSourceDto>,
}

/// `daemon.bt.guard.cloud.apply` 参数（仅 agent 调用，agent 已验签）。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtGuardCloudApplyParams {
    /// 原始签名信封 JSON 文本（仅校验长度；daemon 不保存，agent 自己缓存并在重启后重放）。
    pub envelope: String,
    pub sequence: u64,
    #[cfg_attr(feature = "openapi", schema(value_type = Object))]
    pub verified_payload: Value,
}

/// `daemon.bt.guard.cloud.apply` 结果。拒绝（序号回滚 / 差异防护等）不是 RPC 错误：保留上一份并
/// 以 `rejectedReason` 说明。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtGuardCloudApplyDto {
    pub applied: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rejected_reason: Option<String>,
    pub status: BtGuardCloudStatusDto,
}

/// 待上报的一条证据（字段与 FluxCloud `POST /api/v1/bt-guard/evidence` 的 item 一致）。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtGuardEvidenceItemDto {
    pub ip_group: String,
    /// `excessive` / `rerequest` / `rewind` / `lag` / `fingerprint`。
    pub rule: String,
    /// `strong` / `medium` / `weak`。
    pub strength: String,
    /// 40 位十六进制 infohash（FluxCloud 收到后立即 HMAC）。
    pub info_hash: String,
    pub torrent_size: u64,
    pub delivered_bytes: u64,
    pub dup_bytes: u64,
    pub ratio_milli: u64,
    pub rerequests: u32,
    pub rewind_permille: u32,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub peer_id_prefix: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub client: String,
    pub first_seen: i64,
    pub last_seen: i64,
}

/// `daemon.bt.guard.evidence.drain` 结果。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtGuardEvidenceDrainDto {
    pub items: Vec<BtGuardEvidenceItemDto>,
}

/// peer 数量汇总。
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtPeerCountsDto {
    pub live: u32,
    pub connecting: u32,
    pub queued: u32,
    pub seen: u32,
    pub dead: u32,
}

/// 任务视角的 DHT 状态（[`BtDhtDto::state`]）。
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum BtDhtState {
    /// 设置里关闭了 DHT。
    Disabled,
    /// 私有种子（BEP 27）不走 DHT。
    Private,
    /// 已启用，但 BT 会话未运行（没有在跑的 BT 任务）。
    Idle,
    /// 会话在运行，DHT 却没能启动（只靠 tracker / PeX）。
    Unavailable,
    /// 运行中，节点数见 [`BtDhtDto`]。
    Running,
    /// 对端发送了本端不认识的状态。
    #[default]
    #[serde(other)]
    Unknown,
}

/// `daemon.task.btStatus` 的 DHT 实况。
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtDhtDto {
    pub state: BtDhtState,
    /// IPv4 路由表节点数（会话级，所有 BT 任务共享）；非 `running` 为 0。
    #[serde(default)]
    pub nodes_v4: u32,
    /// IPv6 路由表节点数；非 `running` 或只走 IPv4 时为 0。
    #[serde(default)]
    pub nodes_v6: u32,
}

/// `daemon.task.btStatus` 结果：任务的 peer 与 tracker 实况。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtStatusDto {
    /// 设置里的 DHT 开关（旧客户端只认它）。
    pub dht_enabled: bool,
    /// 任务视角的 DHT 实况；旧 daemon 缺省（客户端退回只看 `dht_enabled`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dht: Option<BtDhtDto>,
    pub peer_counts: BtPeerCountsDto,
    pub trackers: Vec<BtTrackerDto>,
    pub peers: Vec<BtPeerDto>,
    /// info hash（小写十六进制）：v1 / 混合种子为 SHA-1，纯 v2 种子为截断的 SHA-256；未知为空。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub info_hash: String,
    /// v2 info hash（SHA-256，小写十六进制）；v1 种子为空。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub info_hash_v2: String,
    /// HTTP 源（BEP 19 webseed）实况；没有则为空。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub web_seeds: Vec<BtWebSeedDto>,
}

/// 一个 HTTP 源（webseed）。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtWebSeedDto {
    pub url: String,
    /// `idle` / `downloading` / `backingOff` / `disabled`。
    /// `pending` = 已保存待挂载；`rejected` = 当前句柄未接受已保存的来源。
    pub state: String,
    /// 从它下载的字节。
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub downloaded: u64,
    /// 最近一次错误；无则为空。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
}

/// `daemon.task.btFiles` 结果：BT 任务的文件表（不含 padding 文件）。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtFilesDto {
    /// 能否改优先级 / 重命名：任务未完成且已取得种子元数据。
    pub editable: bool,
    pub files: Vec<BtTaskFileDto>,
}

/// [`BtFilesDto`] 的一行。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtTaskFileDto {
    /// 种子内的文件下标（与 `btSelectionRequest` 的 `BtFileDto.index` 同一编号）。
    pub index: u32,
    /// 任务目录内的相对路径（`/` 分隔）；重命名过的文件为当前路径。
    pub path: String,
    pub size: u64,
    /// 已下载并校验通过的字节。
    pub downloaded: u64,
    /// 优先级：见 [`BT_FILE_PRIORITY_SKIP`] 等常量。
    pub priority: u8,
}

/// BT 文件优先级：不下载。
pub const BT_FILE_PRIORITY_SKIP: u8 = 0;
/// BT 文件优先级：普通（默认）。
pub const BT_FILE_PRIORITY_NORMAL: u8 = 1;
/// BT 文件优先级：高。
pub const BT_FILE_PRIORITY_HIGH: u8 = 6;
/// BT 文件优先级：最高。
pub const BT_FILE_PRIORITY_MAXIMUM: u8 = 7;

/// `daemon.task.setFilePriorities` 的一项。
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtFilePriorityDto {
    pub index: u32,
    /// `0..=7`；界面只用 [`BT_FILE_PRIORITY_SKIP`] / `NORMAL` / `HIGH` / `MAXIMUM` 四档。
    pub priority: u8,
}

/// `daemon.task.setFilePriorities` 参数：只改列出的文件，其余不变。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SetTaskFilePrioritiesParams {
    pub task_id: String,
    pub priorities: Vec<BtFilePriorityDto>,
}

/// `daemon.task.renameBtFile` 参数。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct RenameBtFileParams {
    pub task_id: String,
    pub index: u32,
    /// 任务目录内的新相对路径（`/` 分隔，可带子目录）；不得越出任务目录或与其他文件重名。
    pub path: String,
}

/// `daemon.task.moveStorage` 参数。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct MoveTaskStorageParams {
    pub task_id: String,
    /// 新的保存目录（daemon 主机上的绝对路径）。
    pub save_dir: String,
}

/// `daemon.task.setBtLimits` 参数：缺省字段保持不变，`0` = 不限。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SetTaskBtLimitsParams {
    pub task_id: String,
    /// 任务级下载限速（字节/秒），写入 [`TaskDto::bt_download_limit_bps`]。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_limit_bps: Option<i64>,
    /// 任务级上传限速（字节/秒），与 [`TaskDto::seed_upload_limit_bps`] 是同一个值。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_limit_bps: Option<i64>,
}

/// `daemon.task.setSuperSeeding` 参数。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SetTaskSuperSeedingParams {
    pub task_id: String,
    pub enabled: bool,
}

/// `daemon.task.addWebSeed` parameters.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AddTaskWebSeedParams {
    pub task_id: String,
    /// Absolute HTTP or HTTPS resource or mirror root (BEP 19).
    pub url: String,
}

/// `daemon.bt.portStatus` 结果：BT 监听端口与端口映射实况。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtPortStatusDto {
    /// BT 会话是否在运行（没有 BT 任务时会话不创建，也就没有映射）。
    pub running: bool,
    /// 实际监听端口；0 表示未报告监听端口。
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub listen_port: u32,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub mappings: Vec<BtPortMappingDto>,
}

/// 一个端口的映射状态。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtPortMappingDto {
    /// `tcp` / `udp`。
    pub protocol: String,
    pub internal_port: u32,
    /// 路由器上的外部端口；未知为 0。
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub external_port: u32,
    /// `upnp` / `natPmp` / `pcp`；尚未成功为空。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub method: String,
    /// 外网地址；未知为空。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub external_ip: String,
    /// `pending` / `mapped` / `failed`。
    pub state: String,
    /// 失败原因；非失败为空。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
}

/// `daemon.task.ed2kStatus` 参数。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct DaemonEd2kStatusParams {
    pub task_id: String,
}

/// 本机在 eD2K 服务器上的 ID 类型：HighID 可被公网回连，LowID 位于 NAT / 防火墙之后。
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum Ed2kIdKind {
    /// 当前没有登录任何服务器。
    #[default]
    None,
    Low,
    High,
}

/// eD2K 监听端口的 UPnP 映射状态。
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum Ed2kUpnpStatus {
    /// 设置里未启用，或监听器尚未启动。
    #[default]
    Disabled,
    /// 正在查找网关 / 建立映射。
    Pending,
    Mapped,
    /// 没有 IGD 网关或映射被拒绝。
    Failed,
}

/// 本机 eD2K 网络状态（进程级，所有 eD2K 任务共用）。`daemon.ed2k.idCheck` 的结果，
/// 也是 [`Ed2kStatusDto::network`]。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Ed2kNetworkDto {
    pub id: Ed2kIdKind,
    /// 服务器分配的 client ID；未登录为 0。
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub client_id: u32,
    /// 当前会话（或本次检测）所用服务器 `host:port`；没有为空。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub server: String,
    /// 实际监听的 TCP 端口；监听器未启动为 0。
    #[serde(default, skip_serializing_if = "is_zero_u16")]
    pub listen_port: u16,
    pub upnp: Ed2kUpnpStatus,
    /// UPnP 网关报告的公网 IP；未知为空。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub external_ip: String,
    /// `upnp` 为 `failed` 时各方式 / 网关给出的原因（映射器原文，英文）；其余为空。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub upnp_error: String,
    pub upnp_enabled: bool,
    pub kad_enabled: bool,
    /// Kad 引导节点数（nodes.dat 订阅缓存）。
    pub kad_nodes: u32,
    /// 可用服务器数（手填 + 订阅，去重后）。
    pub server_count: u32,
    /// `daemon.ed2k.idCheck` 未能登录任何服务器时的原因；其余情况为空。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

/// `daemon.ed2k.idCheck` 的检测目标。
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum Ed2kIdCheckTarget {
    /// 已登录服务器时报告当前会话，否则同 `list`。
    #[default]
    Auto,
    /// 只报告当前会话，不发起连接；没有会话时结果的 `id` 为 `none`。
    Session,
    /// 向服务器列表（手填 + 订阅）并发登录，取第一个应答。
    List,
    /// 只向 `server` 指定的服务器登录。
    Server,
}

/// `daemon.ed2k.idCheck` 参数（整体可省略，等同 `{target: "auto"}`）。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Ed2kIdCheckParams {
    #[serde(default)]
    pub target: Ed2kIdCheckTarget,
    /// `target = server` 时要登录的服务器 `host:port`（IP 或域名）；其余目标忽略。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub server: String,
}

/// `daemon.ed2k.kadBootstrap` 的节点来源。
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum Ed2kKadBootstrapSource {
    /// 已知节点（nodes.dat 缓存）。
    #[default]
    Known,
    /// 先从网址取 nodes.dat（`url` 为空时用已配置的订阅地址），再联系取到的节点。
    Url,
    /// `host` + `port` 指定的单个节点。
    Node,
}

/// `daemon.ed2k.kadBootstrap` 参数。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Ed2kKadBootstrapParams {
    #[serde(default)]
    pub source: Ed2kKadBootstrapSource,
    /// `source = node`：节点的 IP 或域名。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub host: String,
    /// `source = node`：节点的 Kad UDP 端口。
    #[serde(default, skip_serializing_if = "is_zero_u16")]
    pub port: u16,
    /// `source = url`：nodes.dat 地址；空 = 用已配置的订阅地址。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
}

/// `daemon.ed2k.kadBootstrap` 结果：一次真实的 Kad 引导握手。应答的节点与它们告知的节点
/// 已并入已知节点缓存（`ed2k_nodes_dat_count` 随 `ConfigChanged` 更新）。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Ed2kKadBootstrapDto {
    /// 发过握手请求的节点数。
    pub contacted: u32,
    /// 应答的节点数；0 = Kad 网络当前不可达（或该节点已下线）。
    pub responded: u32,
    /// 应答里新告知的节点数。
    pub discovered: u32,
    /// 引导后已知节点缓存里的节点数。
    pub node_count: u32,
    /// 本次联系与发现的节点（应答的在前，至多 100 个）。
    pub nodes: Vec<Ed2kKadNodeDto>,
    /// 没有可联系的节点时的原因（地址无法解析、网址取不到节点、没有已知节点）；其余情况为空。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error: String,
}

/// eD2K 任务的运行阶段。
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum Ed2kTaskPhase {
    /// 任务没有在运行。
    #[default]
    Idle,
    /// 正在向服务器 / Kad 找源。
    Searching,
    Downloading,
    /// 没有可用的源，等待下一轮找源或重询冷却结束（见 `nextSearchAt`）。
    Waiting,
    /// 全部块已下完，正在读盘终验。
    Verifying,
}

/// 源的发现途径。
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum Ed2kPeerOrigin {
    #[default]
    Server,
    Kad,
}

/// 源的连接状态。
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum Ed2kPeerState {
    /// 已发现，尚未连接。
    #[default]
    Known,
    /// 正在连接 / 握手 / 申请上传槽。
    Connecting,
    /// 在对端上传队列里排队（名次见 `queueRank`）。
    Queued,
    Transferring,
    /// 持有上传槽的空闲连接，等待分配下一个块。
    Connected,
    /// 最近申请过上传槽，冷却到 `retryAt` 后才会再次申请。
    Cooldown,
    /// 连接 / 传输失败，本轮不再使用（原因见 `message`）。
    Failed,
    /// 发来的数据未通过校验，已拉黑。
    Banned,
}

/// eD2K 任务的一个源。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Ed2kPeerDto {
    /// HighID 源的 `ip:port`；LowID 源为空（见 `lowId`）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub addr: String,
    /// LowID 源的 client ID（经服务器回调中转连接）；HighID 源为 0。
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub low_id: u32,
    pub origin: Ed2kPeerOrigin,
    pub state: Ed2kPeerState,
    /// 对端上传队列名次；未排队为 0。
    #[serde(default, skip_serializing_if = "is_zero_u32")]
    pub queue_rank: u32,
    /// 对端客户端软件与版本（握手上报，如 `eMule 0.50a`）；未知为空。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub client: String,
    /// 对端昵称（握手上报）；未知为空。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub nickname: String,
    /// 从该源下载并通过校验的字节，加上当前块已收到的字节。
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub downloaded: u64,
    /// 下载速度（字节/秒），按相邻两次采样折算。
    #[serde(default, skip_serializing_if = "is_zero_u64")]
    pub down_bps: u64,
    /// 对端持有的块数；尚未握手缺省。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parts: Option<u32>,
    /// 正在从该源下载的块序号；未在传输缺省。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub part: Option<u32>,
    /// 最近一次失败的原因；未失败为空。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
    /// 可以再次向该源申请上传槽的 unix 秒；不在冷却为 0。
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub retry_at: i64,
}

/// 源数量汇总（按 [`Ed2kPeerState`] 计数，`total` 为全部已知源）。
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Ed2kPeerCountsDto {
    pub total: u32,
    pub transferring: u32,
    pub connected: u32,
    pub queued: u32,
    pub connecting: u32,
    pub cooldown: u32,
    pub failed: u32,
    pub banned: u32,
}

/// 服务器来源。
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum Ed2kServerSource {
    /// 设置里手动填写。
    #[default]
    Manual,
    /// server.met 订阅。
    Subscription,
}

/// 服务器找源状态。
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum Ed2kServerStatus {
    /// 正在登录 / 查询。
    #[default]
    Querying,
    /// 最近一次查询成功（返回的源数见 `sources`，可能为 0）。
    Working,
    /// 最近一次登录或查询失败（原因见 `message`）。
    NotWorking,
}

/// 本任务查询过的一台 eD2K 服务器。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Ed2kServerDto {
    /// `host:port`。
    pub addr: String,
    pub source: Ed2kServerSource,
    pub status: Ed2kServerStatus,
    /// 本机当前登录的会话服务器（LowID 回调经它中转）。
    #[serde(default, skip_serializing_if = "is_false")]
    pub connected: bool,
    /// 最近一次查询返回的源数；尚无结果或失败缺省。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sources: Option<u32>,
    /// 失败原因；非失败为空。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub message: String,
    /// 最近一次查询结束的 unix 秒；尚无结果为 0。
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub last_query_at: i64,
}

/// Kad 找源阶段。
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum Ed2kKadPhase {
    /// 本次运行尚未做过 Kad 找源。
    #[default]
    Idle,
    /// 向引导节点握手。
    Bootstrapping,
    /// 迭代查找离文件哈希最近的节点。
    FindingNodes,
    /// 向最近的节点查询源。
    Searching,
    /// 最近一轮已结束。
    Done,
}

/// Kad 节点的来历。
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum Ed2kKadNodeOrigin {
    /// nodes.dat 订阅里的引导节点。
    #[default]
    Bootstrap,
    /// 其它节点在应答里告知的节点。
    Discovered,
}

/// 本机与 Kad 节点的交互进度。
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum Ed2kKadNodeState {
    /// 已发现，未向它发过请求。
    #[default]
    Known,
    /// 已发请求，未收到应答。
    Queried,
    /// 收到过它的应答。
    Responded,
}

/// 一个 Kad 节点。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Ed2kKadNodeDto {
    /// `ip:udpPort`。
    pub addr: String,
    /// Kad ID（32 位小写十六进制）。
    pub id: String,
    pub origin: Ed2kKadNodeOrigin,
    pub state: Ed2kKadNodeState,
    /// 节点自报的 TCP 端口；未知为 0。
    #[serde(default, skip_serializing_if = "is_zero_u16")]
    pub tcp_port: u16,
    /// Kad 协议版本；未知为 0。
    #[serde(default, skip_serializing_if = "is_zero_u8")]
    pub version: u8,
}

/// 任务的 Kad 找源实况。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Ed2kKadDto {
    pub phase: Ed2kKadPhase,
    /// 本轮使用的引导节点数。
    pub bootstrap_nodes: u32,
    /// 应答过的节点数。
    pub responded: u32,
    /// 经网络新发现的节点数（不含引导节点）。
    pub discovered: u32,
    /// 最近一轮经 Kad 找到的源数。
    pub sources: u32,
    /// 最近一轮结束的 unix 秒；尚未完成过为 0。
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub last_search_at: i64,
    /// 离文件哈希最近的节点（按 XOR 距离升序，至多 100 个）。
    pub nodes: Vec<Ed2kKadNodeDto>,
}

/// `daemon.task.ed2kStatus` 结果：任务的源、服务器、Kad 与本机网络实况。
/// 任务未在运行时 `phase` 为 `idle`，`peers` / `servers` / `kad` 为空，`network` 仍有效。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Ed2kStatusDto {
    pub phase: Ed2kTaskPhase,
    /// 预计下一次找源 / 申请上传槽的 unix 秒；未知为 0。
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub next_search_at: i64,
    /// 文件的 eD2K 哈希（32 位小写十六进制）。
    pub file_hash: String,
    /// 文件块总数（每块 9.28 MB）。
    pub parts_total: u32,
    /// 已下完并通过校验的块数。
    pub parts_done: u32,
    /// 当前生效的同时连接源数上限（由任务线程数推导，1..=8）。
    pub max_sources: u32,
    /// 任务的线程数设置（`daemon.task.setSegments` 写入的值）；0 = 自动。
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub segments: i32,
    pub network: Ed2kNetworkDto,
    pub peer_counts: Ed2kPeerCountsDto,
    /// 已按活跃度排序（传输中 → 排队 → 连接中 → 其余）。
    pub peers: Vec<Ed2kPeerDto>,
    /// 本次运行查询过的服务器。
    pub servers: Vec<Ed2kServerDto>,
    pub kad: Ed2kKadDto,
}
/// `daemon.task.torrentShare` 参数。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct DaemonTorrentShareParams {
    pub task_id: String,
    /// `true` 时结果带 `.torrent` 文件内容（base64）；只要磁力链接时留 `false`。
    #[serde(default)]
    pub include_torrent: bool,
}

/// `daemon.task.torrentShare` 结果：把 BT 任务分享给别人所需的材料。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TorrentShareDto {
    /// 小写十六进制 info hash。
    pub info_hash: String,
    /// 种子名（磁力任务尚无元数据时可能为空）。
    pub name: String,
    /// 磁力链接：含种子自带 tracker 与本机会话追加的 tracker。
    pub magnet: String,
    /// `.torrent` 内容（base64）；未请求或库里没有种子字节（纯磁力任务）时缺省。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub torrent_b64: Option<String>,
    /// v2 info hash（SHA-256，小写十六进制）；v1 种子为空。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub info_hash_v2: String,
}

/// `daemon.task.createMany` 单次调用的条目上限；客户端须按块拆分更大的导入。
pub const CREATE_TASKS_MAX_ITEMS: usize = 512;
/// `daemon.task.createMany` 幂等键的最大长度（字节）。
pub const CREATE_TASKS_BATCH_ID_MAX_LEN: usize = 128;

/// `daemon.task.createMany` 参数：一块链接共享同一份建任务选项，整块一个事务落库。
///
/// 幂等：同一 `batchId` 已成功落库时，重放直接返回首次结果、不再建任务；连接中断等
/// 结果不确定的调用可以原样重发。
#[derive(Clone, Debug, Deserialize, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct DaemonCreateTasksParams {
    /// 调用方为每块生成的唯一键（非空，不超过 [`CREATE_TASKS_BATCH_ID_MAX_LEN`] 字节）。
    pub batch_id: String,
    /// 整块共享的选项。`url` / `fileName` / `checksum` 由条目决定，这里必须为空；
    /// 不支持种子、音轨与自定义 method / body（这些只走 `daemon.task.create`）。
    pub common: CreateTaskRequest,
    /// 1..=[`CREATE_TASKS_MAX_ITEMS`] 条。
    pub items: Vec<CreateTaskItem>,
    /// 分类目录路由，对整块每一条生效，语义同 [`DaemonCreateTaskParams::category_route`]；
    /// 缺省 = 保存目录即最终目录。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category_route: Option<crate::agent::CategoryRouteDto>,
}

/// `daemon.task.createMany` 的单条链接。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CreateTaskItem {
    pub url: String,
    /// 空 = 从 URL / Content-Disposition 推断；允许 `子目录/文件名`。
    #[serde(default)]
    pub file_name: String,
    /// See [`DaemonCreateTaskParams::name_hint`]; used only to complete the given name's extension.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name_hint: Option<String>,
    /// See [`DaemonCreateTaskParams::name_is_hint`]; detected names may be replaced by the resolver.
    #[serde(default, skip_serializing_if = "is_false")]
    pub name_is_hint: bool,
    /// Checksum spec，格式 `algo=hexhash`（空 = 跳过校验）。
    #[serde(default)]
    pub checksum: String,
    /// 浏览器识别出的 HLS 媒体意图，语义同 [`DaemonCreateTaskParams::hls_hint`]，仅作用于本条。
    #[serde(default, skip_serializing_if = "is_false")]
    pub hls_hint: bool,
}

/// `daemon.task.createMany` 结果：`results` 与请求 `items` 逐条同序对应。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct DaemonCreateTasksResult {
    pub results: Vec<CreateTaskOutcome>,
}

/// 单条建任务结果：成功带 `taskId`（开启 URL 去重时可能是已有任务），失败带 `error`。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CreateTaskOutcome {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<crate::RpcErrorData>,
}

/// 批量任务操作参数（`daemon.task.pauseMany` / `daemon.task.resumeMany`）。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct DaemonTaskIdsParams {
    #[serde(default)]
    pub task_ids: Vec<String>,
}

/// `daemon.task.deleteMany` 参数。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct DaemonDeleteTasksParams {
    #[serde(default)]
    pub task_ids: Vec<String>,
    #[serde(default)]
    pub delete_files: bool,
}

/// CDN 样本的持久化租约。
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CdnReportLeaseDto {
    pub batch_id: String,
    pub samples: Vec<Value>,
}

/// 确认一个 CDN 样本租约。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CdnReportAckParams {
    pub batch_id: String,
}

/// `daemon.egress.plan` 参数。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct EgressPlanParams {
    /// 要请求的原始地址。
    pub url: String,
    /// 调用方会按独立来源的哈希 / 签名校验响应内容：只有这类载荷才允许插件改写地址。
    /// 校验和、索引、版本清单等完整性锚必须为 `false`，否则插件可同时替换载荷与其校验和。
    #[serde(default)]
    pub verified_payload: bool,
}

/// 出口代理。`url` 可能含认证信息，只在本机服务间传递，不得写日志。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct EgressProxyDto {
    /// 完整代理地址（`http://`、`https://`、`socks4://`、`socks5h://` …）。
    pub url: String,
    /// 已规范化的直连名单（逗号分隔，reqwest `NoProxy` 语法）；空 = 无例外。
    #[serde(default)]
    pub no_proxy: String,
}

/// `daemon.egress.plan` 结果：下载任务同一套代理与插件改写规则得出的请求方案。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct EgressPlanDto {
    /// 首选地址：插件改写后的直链；未改写时等于原地址。
    pub url: String,
    /// 改写插件要求附带的请求头（只对改写后的地址生效）。
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    /// 改写地址的插件 identity；`None` = 未改写。改写地址失败或内容校验不符时调用方必须回退原地址。
    #[serde(default)]
    pub plugin: Option<String>,
    /// 出口代理；`None` = 直连，调用方不得再套用环境 / 系统代理。
    #[serde(default)]
    pub proxy: Option<EgressProxyDto>,
}

/// 云端 CDN 先验配置经 agent 专用边界下发的可写键。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CdnConfigApplyParams {
    pub values: BTreeMap<String, String>,
}

/// 旧宿主设备链接数据的一次性迁移结果。敏感内容只允许在鉴权 RPC 内传输。
#[derive(Clone, Debug, Deserialize, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct LinkMigrationExport {
    pub revision: u64,
    pub identity: Value,
    pub roster: Vec<Value>,
}

/// 旧宿主 UI Gateway 设置的一次性迁移结果。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct GatewayMigrationExport {
    pub revision: u64,
    pub takeover_enabled: bool,
    pub jsonrpc_enabled: bool,
    pub api_enabled: bool,
    pub mcp_enabled: bool,
    pub cors_enabled: bool,
    pub user_token_configured: bool,
    /// 仅在鉴权迁移 RPC 中出现；不进入任何 snapshot/event。
    pub user_token: String,
}

/// 确认已持久化的一次性迁移版本。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct MigrationAckParams {
    pub revision: u64,
}

// ---------------------------------------------------------------------------
// 外部下载请求（浏览器扩展 NMH / 油猴脚本接管 / aria2 兼容层共用）
// ---------------------------------------------------------------------------

/// 浏览器原始请求体（form POST / XHR raw body 等）。
///
/// 当用户在 form-submit 触发的下载中点击下载按钮时，浏览器实际发起的是
/// POST 请求并携带表单数据；扩展通过 `webRequest.onBeforeRequest` 抓到 method
/// 与 body 后透传到此字段。宿主端按 `kind` 重建请求体。
///
/// 协议字段：
/// - `formData`：来自 `requestBody.formData`，宿主用 `reqwest::form()` 编码为
///   `application/x-www-form-urlencoded`
/// - `urlencoded`：扩展端已序列化好的 url-encoded 字符串（直接作为 body 发送）
/// - `raw`：base64 编码的二进制 body（XHR / fetch 直接发送 ArrayBuffer 的场景）
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum RequestBody {
    FormData {
        fields: HashMap<String, Vec<String>>,
    },
    Urlencoded {
        raw: String,
    },
    Raw {
        #[serde(rename = "bytesB64")]
        bytes_b64: String,
        #[serde(rename = "contentType", default)]
        content_type: Option<String>,
    },
}

/// Browser-observed navigation, independent from the transmitted HTTP Referer.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", default)]
pub struct BrowserSource {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_url: Option<String>,
}

/// Browser-supplied provenance, not headers captured from the original request.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", default)]
pub struct CaptureRoutingHints {
    /// The scalar `referrer` came from the page URL, not a captured Referer header.
    pub page_referrer: bool,
    /// The sender added the `User-Agent` header after finding no captured or configured UA.
    pub fallback_user_agent: bool,
    /// Some original request context could not be determined (e.g. cookie lookup failed).
    pub context_unknown: bool,
}

/// 外部下载请求载荷（浏览器扩展 / 油猴脚本 / aria2 兼容层）。
///
/// 由宿主的「外部下载」通道消费：缓存请求事务 → 弹出快速下载确认框 →
/// 用户确认后创建任务。与管理 API 的 [`CreateTaskRequest`]（直接建任务、
/// 无确认框）语义不同。
///
/// # Examples
///
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct DownloadRequest {
    pub url: String,
    #[serde(default)]
    pub filename: String,
    /// Optional names observed by the browser. Never substitutes for `filename`.
    #[serde(rename = "nameHints", default, skip_serializing_if = "Option::is_none")]
    pub name_hints: Option<CaptureNameHints>,
    #[serde(
        rename = "browserSource",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub browser_source: Option<BrowserSource>,
    /// 保存目录（aria2 `dir` 选项 / 接管请求 `saveDir` 字段）。
    /// 空 = 由宿主按分类匹配 / 默认目录决定。
    #[serde(rename = "saveDir")]
    #[serde(default)]
    pub save_dir: String,
    #[serde(default)]
    pub referrer: String,
    #[serde(default)]
    pub cookies: String,
    /// 浏览器请求中捕获的额外 HTTP 头（如 Authorization）。
    /// 由下载引擎在发起请求时附加到请求头中。
    #[serde(default)]
    pub headers: Option<HashMap<String, String>>,
    /// 文件大小提示（字节）。
    ///   - `>0` = 已知大小，跳过 probe
    ///   - `-1` = 大小未知但确认是下载资源（webRequest 嗅探），跳过 probe
    ///   - `0` / `None` = 正常 probe
    #[serde(rename = "fileSize")]
    #[serde(default)]
    pub file_size: Option<i64>,
    #[serde(rename = "mimeType")]
    #[serde(default)]
    pub mime_type: Option<String>,
    /// 调用方选择下载 HLS 媒体。缺省按 URL 自动分派，mimeType 本身不改变下载意图。
    #[serde(rename = "hlsHint", default, skip_serializing_if = "is_false")]
    pub hls_hint: bool,
    /// 浏览器原始请求方法（"GET" / "POST" / ...）。
    /// 缺省 = "GET"。POST/PUT/PATCH 类请求由 `body` 携带请求体。
    #[serde(default)]
    pub method: Option<String>,
    /// 浏览器原始请求体（仅在非 GET 时有意义）。
    #[serde(default)]
    pub body: Option<RequestBody>,
    /// 音频轨 URL（可选，通用「视频轨+音频轨」离散下载对语义，按 MIME
    /// video/* vs audio/* 分轨判定，非站点专用协议字段）。
    /// 非空 = 这是一对轨道，引擎分别下载两路后用 ffmpeg mux 合并；
    /// 空/缺省 = 普通单 URL 下载。
    #[serde(rename = "audioUrl", default)]
    pub audio_url: Option<String>,
    /// Internal browser capture metadata; older senders omit it and retain all request context.
    #[serde(
        rename = "routingHints",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    #[cfg_attr(feature = "openapi", schema(ignore))]
    pub routing_hints: Option<CaptureRoutingHints>,
}

impl DownloadRequest {
    /// Whether the URL field can be split or joined without losing a request-specific operation.
    #[must_use]
    pub fn allows_url_split(&self) -> bool {
        self.method
            .as_deref()
            .is_none_or(|method| method.eq_ignore_ascii_case("GET"))
            && self.body.is_none()
            && self.audio_url.as_deref().is_none_or(str::is_empty)
    }
}

/// Display-only naming candidates for the download confirmation form.
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CaptureNameHints {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub page_title: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_text: Option<String>,
}

// ---------------------------------------------------------------------------
// 管理 API（/api/v1）资源类型
// ---------------------------------------------------------------------------

/// 任务信息（`GET /api/v1/tasks`、`GET /api/v1/tasks/{id}` 响应）。
///
/// # Examples
///
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TaskDto {
    pub task_id: String,
    pub url: String,
    pub file_name: String,
    pub save_dir: String,
    /// 0=pending, 1=downloading, 2=paused, 3=completed, 4=error, 5=preparing
    pub status: i32,
    pub downloaded_bytes: i64,
    pub total_bytes: i64,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub error_message: String,
    /// Distinguishes failures of successive attempts at the same delivery URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offline_failure_revision: Option<i64>,
    /// Unix 秒级时间戳（字符串）。
    pub created_at: String,
    /// 单任务代理 URL（空 = 使用全局代理）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub proxy_url: String,
    /// 命名队列 ID（空 = 默认队列）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub queue_id: String,
    /// Checksum spec，格式 `algo=hexhash`（空 = 跳过校验）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub checksum: String,
    /// 是否显式忽略 HTTPS 证书错误。默认 false（严格验证）。
    #[serde(default, skip_serializing_if = "is_false")]
    pub ignore_tls_errors: bool,
    /// 文件跟踪：completed 任务的目标文件是否已丢失（被删除/移动）。默认 false。
    #[serde(default, skip_serializing_if = "is_false")]
    pub file_missing: bool,
    /// The completed primary artifact is a directory; never inferred from its name.
    #[serde(default, skip_serializing_if = "is_false")]
    pub is_directory: bool,
    /// Completed by associating this record with a verified existing file.
    #[serde(default, skip_serializing_if = "is_false")]
    pub duplicate_download: bool,
    /// 任务结束时间，Unix 秒级时间戳（空 = 尚未完成）。
    /// 记录下载真正完成（status→3）的时刻，不含插件 hook 后处理耗时。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub completed_at: String,
    /// 落盘文件的哈希记录，格式 `algo=hexhash`（小写，`algo` ∈ [`crate::HASH_ALGORITHMS`]；
    /// 空 = 尚未计算）。校验和校验通过、下载完成后自动计算或 `daemon.task.hash` 写入；
    /// 重新下载时清空。只对 status=3 有意义。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub file_hash: String,
    /// Source page URL captured by the browser extension (empty = none).
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub referrer: String,
    /// 所属任务组 ID（空 = 不属于任何组）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub group_id: String,
    /// 由哪条 RSS 订阅自动创建（空 = 非 RSS 来源）。P5 任务溯源。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub rss_source_id: String,
    /// 展示用原始来源链接（空 = 用 `url`）。`.torrent` 任务的 `url` 是
    /// `torrent-file://local` 哨兵，客户端「复制链接」应优先取本字段。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub origin_url: String,
    /// 任务出口「链路」标签（可追溯性）：Auto 为 `direct` /
    /// `direct:sampled` / `direct:pinned` / `direct:failover` /
    /// `proxy:cached` / `proxy:sampled` / `proxy:failover`（代理类标签带
    /// 候选来源后缀 `:system`/`:manual`）；站点规则为 `rule:direct` /
    /// `rule:system` / `rule:manual` / `rule:custom`；全局代理为 `global:direct` /
    /// `global:bypass` / `global:manual` / `global:system` / `global:pac`；任务级代理为
    /// `task:proxy` / `task:direct`；协议代理覆盖为 `protocol:direct` / `protocol:proxy`；
    /// BT 会话为 `bt:direct` / `bt:trackers:{manual,system}` / `bt:all:{manual,system}`
    ///（BT 协议代理覆盖生效时为 `protocol:proxy`）。空串 = 尚未启动过（或出口构建失败退回全局直连）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub auto_route: String,
    /// Non-secret task overrides from the unified property editor.
    #[serde(default, skip_serializing_if = "crate::TaskPropertiesDto::is_empty")]
    pub properties: crate::TaskPropertiesDto,
    /// 加速来源累计字节（多 CDN / 智能代理 / 多网卡 / 社区）；源站 = 已下载 − 各项之和。
    #[serde(default, skip_serializing_if = "is_default_source_bytes")]
    pub source_bytes: crate::TaskSourceBytesDto,
    /// 队列内启动顺序（0 = 未显式排序，按创建时间；>0 = 显式顺序）。
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub queue_order: i32,
    /// BT 已上传字节数（做种累计，非 BT 任务恒 0）。
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub uploaded_bytes: i64,
    /// 下载完成时刻的已上传字节数（做种后分享率基准，非 BT 任务恒 0）。
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub uploaded_at_completion: i64,
    /// BT 做种状态：0=无, 1=做种中, 2=达分享率, 3=达时长, 4=用户停止,
    /// 5=任务删除, 6=会话释放, 7=不活跃停止, 8=排队等待做种槽。
    #[serde(default, skip_serializing_if = "is_zero_i32")]
    pub seeding_status: i32,
    /// 做种状态辅助说明（如停止原因，空 = 无）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub seeding_message: String,
    /// 累计做种秒数（活跃做种期间累加；排队/暂停不计，非 BT 任务恒 0）。
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub seeding_time_secs: i64,
    /// 任务级总分享率上限（千分比，1500 = 1.5）。哨兵：-2 = 跟随全局，
    /// -1 = 不限制，>=0 = 自定义（0 视同不限制）。
    #[serde(
        default = "default_seed_limit_inherit",
        skip_serializing_if = "is_seed_limit_inherit"
    )]
    pub seed_ratio_limit_milli: i64,
    /// 任务级做种后分享率上限（千分比）。哨兵语义同上。
    #[serde(
        default = "default_seed_limit_inherit",
        skip_serializing_if = "is_seed_limit_inherit"
    )]
    pub seed_post_ratio_limit_milli: i64,
    /// 任务级做种时长上限（分钟）。哨兵语义同上。
    #[serde(
        default = "default_seed_limit_inherit",
        skip_serializing_if = "is_seed_limit_inherit"
    )]
    pub seed_time_limit_minutes: i64,
    /// 任务级不活跃做种时长上限（分钟）。哨兵语义同上。
    #[serde(
        default = "default_seed_limit_inherit",
        skip_serializing_if = "is_seed_limit_inherit"
    )]
    pub seed_inactive_time_limit_minutes: i64,
    /// 任务级做种上传限速（字节/秒），0 = 未设置（跟随全局）。
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub seed_upload_limit_bps: i64,
    /// BT 选片：按文件顺序下载（qBittorrent「按顺序下载」）。false = 最稀有优先。
    #[serde(default, skip_serializing_if = "is_false")]
    pub bt_sequential: bool,
    /// BT 选片：先下载每个选中文件首尾各 1% 的块（qBittorrent「先下载首尾文件块」）。
    #[serde(default, skip_serializing_if = "is_false")]
    pub bt_first_last_pieces_first: bool,
    /// 任务级 BT 下载限速（字节/秒），0 = 不限（`daemon.task.setBtLimits`）。
    #[serde(default, skip_serializing_if = "is_zero_i64")]
    pub bt_download_limit_bps: i64,
    /// 超级做种（`daemon.task.setSuperSeeding`）。
    #[serde(default, skip_serializing_if = "is_false")]
    pub bt_super_seeding: bool,
    /// Single-connection HTTP-FLV recordings cannot be recreated as ordinary downloads.
    #[serde(default, skip_serializing_if = "is_false")]
    pub record_flv: bool,
    /// 浏览器捕获的非 GET HTTP 方法（如 `"POST"`）；空串 = 普通 GET。
    /// 前端据此在重试 / 恢复前提示用户可能重复提交表单。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub request_method: String,
}

// `TaskDto` 默认值字段不上线：二十万任务的全表传输里它们占了约三分之一字节。反序列化端
// 对应字段都带 `#[serde(default)]`，缺省值与这里判定的「默认」一致。
pub(crate) fn is_false(value: &bool) -> bool {
    !*value
}

fn is_zero_i32(value: &i32) -> bool {
    *value == 0
}

fn is_zero_i64(value: &i64) -> bool {
    *value == 0
}

fn is_seed_limit_inherit(value: &i64) -> bool {
    *value == default_seed_limit_inherit()
}

fn is_default_source_bytes(value: &crate::TaskSourceBytesDto) -> bool {
    *value == crate::TaskSourceBytesDto::default()
}

/// `daemon.task.browserStart` 参数：登记浏览器直接落盘的 POST / `blob:` / `data:` 下载。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonBrowserDownloadStartParams {
    pub url: String,
    #[serde(default)]
    pub file_name: String,
    #[serde(default)]
    pub save_dir: String,
    #[serde(default)]
    pub queue_id: String,
    #[serde(default)]
    pub referrer: String,
    #[serde(default)]
    pub total_bytes: i64,
    #[serde(default)]
    pub request_method: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category_route: Option<crate::CategoryRouteDto>,
}

/// `daemon.task.browserProgress` 参数：镜像浏览器下载的实时字节数与速率。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonBrowserDownloadProgressParams {
    pub task_id: String,
    #[serde(default)]
    pub downloaded_bytes: i64,
    #[serde(default)]
    pub total_bytes: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub speed: Option<i64>,
}

/// `daemon.task.browserProgress` 应答：`cancelled == true` 表示用户已在 FluxDown 侧取消，
/// 扩展应立即取消对应的浏览器下载。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonBrowserDownloadProgressResult {
    pub cancelled: bool,
}

/// `daemon.task.browserComplete` 参数：浏览器落盘完成后由 daemon 原子移入目标目录。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonBrowserDownloadCompleteParams {
    pub task_id: String,
    pub source_path: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
}

/// `daemon.task.browserFail` 参数：浏览器下载失败或用户在浏览器侧取消。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DaemonBrowserDownloadFailParams {
    pub task_id: String,
    #[serde(default)]
    pub error: String,
    #[serde(default)]
    pub cancelled: bool,
}
/// 命名队列信息（`GET /api/v1/queues` 响应）。
///
/// # Examples
///
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct QueueDto {
    pub queue_id: String,
    pub name: String,
    /// 队列限速（KB/s），0 = 不限速。
    pub speed_limit_kbps: i64,
    /// 队列上传限速（KB/s），0 = 不限速。
    #[serde(default)]
    pub upload_limit_kbps: i64,
    /// 队列并发上限，0 = 跟随全局。
    pub max_concurrent: i32,
    pub default_save_dir: String,
    pub position: i32,
    pub default_segments: i32,
    pub default_user_agent: String,
    /// 队列运行状态：停止的队列不自动启动其中任务。
    #[serde(default = "default_true")]
    pub is_running: bool,
    /// 每日定时计划是否启用。
    #[serde(default)]
    pub schedule_enabled: bool,
    /// 每日定时启动时间 `HH:MM`（空 = 不定时启动）。
    #[serde(default)]
    pub schedule_start: String,
    /// 每日定时停止时间 `HH:MM`（空 = 不定时停止）。
    #[serde(default)]
    pub schedule_stop: String,
    /// 定时生效星期位掩码：bit0=周一 … bit6=周日；127 = 每天。
    #[serde(default = "default_schedule_days")]
    pub schedule_days: i32,
}

/// 创建任务请求（`POST /api/v1/tasks`）。
///
/// 与外部下载请求 [`DownloadRequest`] 不同：本请求**直接创建任务**，
/// 不经过快速下载确认弹框（管理 API 的调用方是受信任的自动化客户端）。
///
/// # Examples
///
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CreateTaskRequest {
    pub url: String,
    /// 空 = 从 URL / Content-Disposition 推断。
    #[serde(default)]
    pub file_name: String,
    /// 空 = 使用全局默认保存目录。
    #[serde(default)]
    pub save_dir: String,
    /// 0 = 由 segment_advisor 按文件大小动态决定。
    #[serde(default)]
    pub segments: i32,
    #[serde(default)]
    pub cookies: String,
    #[serde(default)]
    pub referrer: String,
    /// 单任务代理 URL（空 = 使用全局代理）。
    #[serde(default)]
    pub proxy_url: String,
    /// 空 = 使用全局 User-Agent。
    #[serde(default)]
    pub user_agent: String,
    /// 命名队列 ID（空 = 默认队列）。
    #[serde(default)]
    pub queue_id: String,
    /// Checksum spec，格式 `algo=hexhash`（空 = 跳过校验）。
    #[serde(default)]
    pub checksum: String,
    /// 忽略 HTTPS 证书错误。缺省 false（严格验证）。
    #[serde(default)]
    pub ignore_tls_errors: bool,
    /// 附加 HTTP 请求头。
    #[serde(default)]
    pub headers: Option<HashMap<String, String>>,
    /// BT 种子文件字节（base64 编码，aria2 `addTorrent` 兼容入口）。
    /// 非空时按种子任务创建，`url` 允许为空占位。
    #[serde(default)]
    pub torrent_b64: Option<String>,
    /// 浏览器原始 HTTP method（`"GET"`/`"POST"`/…）。缺省 = GET。
    /// form-POST 触发的下载必须携带，否则引擎用 GET 重发会拿到错误内容。
    #[serde(default)]
    pub method: Option<String>,
    /// 浏览器原始请求体（仅非 GET 时有意义）。
    #[serde(default)]
    pub body: Option<RequestBody>,
    /// 音频轨 URL（「视频轨+音频轨」离散下载对语义）。
    /// 非空 = 引擎分别下载两路后 mux 合并；空/缺省 = 普通单 URL 下载。
    #[serde(default)]
    pub audio_url: Option<String>,
    /// 稍后下载：true = 建任务后不启动（paused 落库），待「启动队列」
    /// 按序恢复或用户手动恢复。缺省 false = 立即开始。
    #[serde(default)]
    pub start_paused: bool,
    /// HTTP Basic 认证用户名。非空时引擎生成 `Authorization: Basic` 头
    /// 注入请求（覆盖 `headers` 中的同名头）。空 = 未提供，若该站点有
    /// 已保存凭据则自动套用。
    #[serde(default)]
    pub http_user: String,
    /// HTTP Basic 认证密码（仅 `httpUser` 非空时有意义，允许为空串）。
    #[serde(default)]
    pub http_password: String,
    /// 为此网站保存凭据：true 且 `httpUser` 非空时按站点（host[:port]）
    /// 持久化，供后续同站点任务自动套用。
    #[serde(default)]
    pub save_site_auth: bool,
}

fn default_true() -> bool {
    true
}

fn default_schedule_days() -> i32 {
    127
}

/// 任务级做种限制的反序列化默认值：-2 = 跟随全局（缺字段不得落到 0=自定义）。
fn default_seed_limit_inherit() -> i64 {
    -2
}

/// 创建任务响应（`POST /api/v1/tasks`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CreatedTask {
    pub task_id: String,
}

/// 应用信息（`GET /api/v1/info` 响应）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ApiInfo {
    pub name: String,
    pub version: String,
}

/// 通用结果响应（接管端点应答 / 各端点错误响应统一格式）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct ResultMessage {
    pub success: bool,
    pub message: String,
}

// ---------------------------------------------------------------------------
// 插件系统 DTO（camelCase；双向 serde + ToSchema）
// ---------------------------------------------------------------------------

/// select 控件选项。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SettingOptionDto {
    pub value: String,
    pub label: String,
}

/// 声明式设置项（镜像 `engine::plugin::SettingField`，api 本地定义）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SettingFieldDto {
    pub key: String,
    pub title: String,
    #[serde(default)]
    pub description: String,
    /// `string` / `number` / `boolean`。
    #[serde(rename = "type")]
    pub setting_type: String,
    /// `text`/`password`/`textarea`/`select`/`toggle`/`number`/`folder`。
    pub widget: String,
    #[serde(default)]
    pub options: Vec<SettingOptionDto>,
    #[serde(default)]
    pub default: Option<String>,
    #[serde(default)]
    pub required: bool,
    #[serde(default)]
    pub min: Option<f64>,
    #[serde(default)]
    pub max: Option<f64>,
    #[serde(default)]
    pub pattern: Option<String>,
    /// 辅助脚本（非空时 UI 在字段旁渲染复制按钮，仅复制文本、绝不执行）。
    #[serde(default)]
    pub helper_script: Option<String>,
    /// 辅助脚本按钮文案（空则用默认文案）。
    #[serde(default)]
    pub helper_label: Option<String>,
    /// Per-client display text keyed by locale; technical values remain unchanged.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub localizations:
        std::collections::BTreeMap<String, crate::plugin_i18n::SettingLocalizationDto>,
    /// 是否随云同步上云；manifest `"sync": false` 或 `password` / `folder` 控件为 `false`。
    #[serde(default = "default_true")]
    pub sync: bool,
}

/// `daemon.plugin.removals` 结果：用户 / 同步执行卸载留下的删除事实（identity → 卸载时刻 unix 毫秒）。
/// 插件从列表消失但没有删除记录（目录丢失、被隔离）不算卸载，云同步据此只重装不推墓碑。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginRemovalsDto {
    pub removals: std::collections::BTreeMap<String, i64>,
}

/// `daemon.plugin.updateSettings` 宽松模式（`lenient: true`）的结果：合法键已写入，被拒的键逐条返回。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginSettingsUpdateResultDto {
    pub ok: bool,
    #[serde(default)]
    pub rejected: Vec<PluginSettingRejectionDto>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginSettingRejectionDto {
    pub key: String,
    pub message: String,
}

/// plugin 层嗅探规则包（`daemon.plugin.sniffRules`）：`pack` 为 `null` 表示从未有过插件规则
/// （此时 `sequence == 0`）。`pack` 的形状即浏览器扩展的 `RulePack` JSON。
/// `epoch` 是随序号持久化的实例标识：数据库重置后序号重新计数，`epoch` 必变，
/// 浏览器扩展据此丢弃旧序号而不是把倒退当作回滚。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginSniffRulesDto {
    pub sequence: u64,
    #[serde(default)]
    pub epoch: String,
    #[cfg_attr(feature = "openapi", schema(value_type = Option<Object>))]
    pub pack: Option<Value>,
}

/// 插件页面脚本索引（`daemon.plugin.pageScripts`）。只列「启用、已加载、已授权」插件声明的
/// `contributes.pageScripts`；`sequence` / `epoch` 语义同 [`PluginSniffRulesDto`]：索引内容
/// （含每条脚本的 `sha256`）变化才递增，数据库重置后 `epoch` 必变。源码不随索引下发，
/// 浏览器扩展按需经 `daemon.plugin.pageScriptSource` 逐条拉取（NMH 单帧 1 MiB）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginPageScriptsDto {
    pub sequence: u64,
    #[serde(default)]
    pub epoch: String,
    #[serde(default)]
    pub scripts: Vec<PluginPageScriptDto>,
}

/// 页面脚本索引条目。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginPageScriptDto {
    /// 插件 identity（`author@name`）。
    pub identity: String,
    pub plugin_name: String,
    pub plugin_version: String,
    /// manifest 内的脚本 id（插件内唯一）。
    pub id: String,
    pub title: String,
    /// 浏览器 match pattern。
    pub matches: Vec<String>,
    #[serde(default)]
    pub exclude_matches: Vec<String>,
    /// `document_start` / `document_end` / `document_idle`。
    pub run_at: String,
    /// `isolated`（扩展 USER_SCRIPT world，可用 `fluxdown` 桥）/ `main`（页面 world，无桥）。
    pub world: String,
    #[serde(default)]
    pub all_frames: bool,
    /// 拼接后源码（UTF-8）的 SHA-256 小写十六进制。
    pub sha256: String,
    /// 拼接后源码字节数。
    pub bytes: u64,
}

/// `daemon.plugin.pageScriptSource` 参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginPageScriptSourceParams {
    pub identity: String,
    pub id: String,
}

/// 单条页面脚本源码：manifest `js` 各文件按声明顺序以 `"\n;\n"` 拼接。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginPageScriptSourceDto {
    pub identity: String,
    pub id: String,
    pub sha256: String,
    pub code: String,
}

/// `daemon.plugin.ui.package` 参数。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginUiPackageParams {
    pub identity: String,
    pub view: String,
}

/// 运行一个视图所需的包内文件，供读不到插件目录的客户端使用（总大小有上限）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginUiPackageDto {
    /// `app`（视图声明了 `nsh`）/ `gpui`（只有 `desktop`，经兼容层运行）。
    pub mode: String,
    /// 入口文件，与 `files[].path` 同一基准。
    pub entry: String,
    #[serde(default)]
    pub network_hosts: Vec<String>,
    /// 插件有 `desktop` 权限：界面可用 `fluxdown.call` 与系统能力。
    #[serde(default)]
    pub privileged: bool,
    /// 同 [`PluginDto::package_revision`]，只做相等比较。
    #[serde(default)]
    pub revision: u64,
    pub files: Vec<PluginUiFileDto>,
}

/// 界面包内的一个文件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginUiFileDto {
    pub path: String,
    /// `utf8` / `base64`。
    pub encoding: String,
    pub data: String,
}

/// 已安装插件视图（列表/设置表单）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginDto {
    pub identity: String,
    pub name: String,
    pub version: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub homepage: String,
    pub enabled: bool,
    pub dev_mode: bool,
    /// `None` / `Manual` / `CircuitBreaker` / `Revoked`。
    pub disabled_reason: String,
    pub settings: Vec<SettingFieldDto>,
    /// 当前设置值（key → value 字符串）。
    pub settings_values: HashMap<String, String>,
    /// manifest 声明的能力权限（如 `["ffmpeg"]`，供 UI 展示授权徽章）。
    #[serde(default)]
    pub permissions: Vec<String>,
    /// 是否声明平台登录入口。
    #[serde(default)]
    pub auth_supported: bool,
    /// manifest 声明的订阅 provider ID，供订阅创建界面生成可选来源。
    #[serde(default)]
    pub subscription_provider_ids: Vec<String>,
    /// manifest resolvers[0].match.urls（glob，语义见 url_glob_match）。
    #[serde(default)]
    pub resolver_urls: Vec<String>,
    /// 已安装插件列表中的 resolver URL 重叠提示。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub resolver_url_conflicts: Vec<PluginResolverUrlConflictDto>,
    /// `Loaded` / `Failed`；与 `enabled` 独立，手动禁用的插件仍可能已加载。
    #[serde(default = "default_plugin_load_status")]
    pub load_status: String,
    /// Generic safe fallback for clients that do not understand `loadDetail`.
    #[serde(default)]
    pub load_error: String,
    /// Redacted load failure category and safe arguments; omitted for loaded plugins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub load_detail: Option<crate::PluginFailureDetail>,
    /// manifest `contributes`：视图 / 命令 / 嗅探规则贡献点。
    #[serde(default)]
    pub contributions: PluginContributionsDto,
    /// 风险等级（由权限推导）：`standard` / `elevated` / `full`。
    #[serde(default = "default_plugin_risk")]
    pub risk: String,
    /// 尚未授权的权限（授权流程启用前恒为空）。
    #[serde(default)]
    pub consent_pending: Vec<String>,
    /// 尚未授权的网络主机（授权流程启用前恒为空）。
    #[serde(default)]
    pub consent_pending_hosts: Vec<String>,
    /// 全部桌面视图声明的网络主机（排序去重）。
    #[serde(default)]
    pub network_hosts: Vec<String>,
    /// 插件包在 daemon 主机上的绝对目录（仅已加载插件有值）；本机桌面端据此读取界面文件。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub package_dir: Option<String>,
    /// 插件包修订号：包代码被替换（安装 / 升级 / dev 安装 / dev 重载）后变化，只做相等比较；
    /// 桌面端据此重新挂载桌面脚本视图。旧 daemon 不下发时为 0。
    #[serde(default)]
    pub package_revision: u64,
    /// 安装来源：空 = 公开市场 / 本机包 / 旧版安装；`"private"` = FluxCloud 私有商店
    /// （不受公开市场更新 / 撤回影响，由私有目录单独对账）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub source: String,
    /// 云同步用安装来源：`market` / `private` / `local` / `dev` / `legacy`（旧版安装、来源未知）。
    /// 只有 `market` / `private`（以及市场索引有同 identity 的 `legacy`）可跨设备同步。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub origin: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginResolverUrlConflictDto {
    pub pattern: String,
    pub other_identity: String,
    pub other_pattern: String,
    /// 重叠所在站点的站点键（同 `PluginSiteDefaultDto.site`），可据此设置站点默认插件；
    /// 两侧主机都是通配或非层级 URL（`magnet:` 等）时为空，同插件重复声明恒为空。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub site: Option<String>,
}

/// 插件贡献点（镜像 `engine::plugin::ContributesDecl`）。
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginContributionsDto {
    #[serde(default)]
    pub views: Vec<PluginViewDeclDto>,
    #[serde(default)]
    pub commands: Vec<PluginCommandDeclDto>,
    /// 是否贡献浏览器扩展嗅探规则。
    #[serde(default)]
    pub sniff_rules: bool,
    /// Whether the plugin contributes signed archive classification rules.
    #[serde(default)]
    pub archive_rules: bool,
    /// 浏览器页面脚本声明（供授权 / 详情界面展示将在哪些网站运行脚本）。
    #[serde(default)]
    pub page_scripts: Vec<PluginPageScriptDeclDto>,
}

/// 页面脚本贡献声明（镜像 manifest `contributes.pageScripts[]` 的展示字段）。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginPageScriptDeclDto {
    pub id: String,
    pub title: String,
    pub matches: Vec<String>,
    /// `isolated` / `main`。
    pub world: String,
}

/// 视图贡献声明。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginViewDeclDto {
    pub id: String,
    pub title: String,
    /// `activity` / `settings` / `taskDetail` / `window`。
    pub location: String,
    /// 是否有可移植实现（由 main 内的 `flux.ui.view` 提供）：没有自带界面的视图恒为 true，
    /// 带 `nsh` / `desktop` 的视图仅在 manifest 显式 `portable: true` 时为 true。
    #[serde(default)]
    pub portable: bool,
    /// NSH 应用入口，各端同一份；客户端优先使用它。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nsh: Option<PluginUiEntryDto>,
    /// GPUI Shell 脚本入口：桌面端原生运行，其他端经兼容层运行；daemon 不执行。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop: Option<PluginUiEntryDto>,
    /// 视图图标 SVG 文本（manifest `icon` 指向的包内文件，加载期读入并校验）；客户端
    /// 只把它当单色蒙版按主题着色渲染。未声明时为 `None`，客户端用默认图标。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_svg: Option<String>,
}

/// 视图自带的界面入口。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginUiEntryDto {
    /// 包内相对路径：`nsh` 为 `nsh build` 的 bundle，`desktop` 为默认导出 `View` 子类的 ES 模块。
    pub entry: String,
    /// 初始窗口宽度（逻辑像素，仅 `window` 视图）。
    #[serde(default)]
    pub width: Option<f32>,
    /// 初始窗口高度（逻辑像素，仅 `window` 视图）。
    #[serde(default)]
    pub height: Option<f32>,
    /// 界面可直连的网络主机（逐个主机名，无通配）。
    #[serde(default)]
    pub network_hosts: Vec<String>,
}

/// 命令贡献声明。
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginCommandDeclDto {
    pub id: String,
    pub title: String,
    #[serde(default)]
    pub palette: bool,
    #[serde(default)]
    pub task_menu: bool,
}

fn default_plugin_risk() -> String {
    "standard".to_string()
}

fn default_plugin_load_status() -> String {
    "Loaded".to_string()
}

/// 驱动插件平台登录（二维码/账号登录）的请求。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginAuthRequest {
    #[serde(default)]
    pub identity: String,
    /// `begin` / `poll` / `cancel` / `logout` / `status`。
    pub action: String,
    #[serde(default)]
    pub site: String,
    #[serde(default)]
    pub auth_ref: String,
    #[serde(default)]
    pub session_id: String,
    /// 账号、验证码或平台登录流程需要的额外输入。
    #[serde(default)]
    pub input: String,
}

/// 插件平台登录交互状态。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginAuthResponse {
    /// `pending` / `success` / `error`。
    pub status: String,
    pub session_id: String,
    /// 二维码文本、data URL 或其他挑战内容。
    #[serde(default)]
    pub challenge: Option<String>,
    #[serde(default)]
    pub challenge_type: Option<String>,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub auth_ref: Option<String>,
}

/// 安装 dev 插件请求体。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct InstallPluginDevRequest {
    pub dir_path: String,
}

/// 重命名任务文件请求体。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct RenameTaskRequest {
    /// 新文件名（不含路径分隔符；引擎侧校验非法字符与状态）。
    pub file_name: String,
}

/// 更换任务下载源地址请求体。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ChangeTaskUrlRequest {
    /// 新下载地址（http(s)/ftp，或待解封装的 `thunder://` 链接）。
    pub url: String,
}

/// `daemon.task.changeUrl` 参数。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ChangeTaskUrlParams {
    pub task_id: String,
    /// 新下载地址（http(s)/ftp，或待解封装的 `thunder://` 链接）。
    pub url: String,
    /// 视频 + 音频轨对任务的新音频地址（与 `url` 同协议）。缺省 = 音轨地址不变；只对已有音轨的
    /// 任务有效。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_url: Option<String>,
}

/// Change Link could not verify the replacement without risking existing bytes.
pub const UNVERIFIED_SOURCE_ERROR: &str = "download address changed; the existing partial file was kept because the new source could not be verified";

/// One authoritatively issued download address and its origin-bound headers.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OfflineDeliverySource {
    pub url: String,
    #[serde(default)]
    pub headers: std::collections::HashMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<OfflineDeliveryDomain>,
}

/// Present for issuances whose domain ID (or lack thereof) is known.
#[derive(Clone, Serialize, Deserialize)]
pub struct OfflineDeliveryDomain {
    pub id: Option<String>,
}

/// Renewal scope and failed delivery metadata for one failed attempt.
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OfflineRenewalTarget {
    pub audio_only: bool,
    /// Independent of `audio_only`; absent on daemons that predate track attribution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failed_audio: Option<bool>,
    pub failure_revision: i64,
    pub error_message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub domain: Option<OfflineDeliveryDomain>,
}

/// Internal `daemon.task.renewOffline` parameters; never forwarded by the agent gateway.
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RenewOfflineTaskParams {
    pub task_id: String,
    /// Optional on decode for older senders; renewal requires a verified failure revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_failure_revision: Option<i64>,
    /// Omitted only when renewing the outstanding audio of a direct pair.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<OfflineDeliverySource>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<OfflineDeliverySource>,
}

/// `daemon.task.setSegments` 参数：修改未完成任务的线程（分段）数，已下进度保留。
///
/// `segments <= 0` = 自动；上限 [`crate::MAX_TASK_SEGMENTS`]。下载中任务由引擎
/// 静默暂停 → 改配置 → 恢复，其余状态下次开始时生效。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SetTaskSegmentsParams {
    pub task_id: String,
    pub segments: i32,
}

/// `daemon.task.setProxy` 参数：修改未完成 HTTP / FTP 任务的出口。
///
/// 活跃任务立即重建连接，失败任务立即重试；暂停 / 排队任务保留原状态。
/// 不支持续传的源站可能从头下载，直播可能出现缺口；无需重启宿主。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SetTaskProxyParams {
    pub task_id: String,
    /// 空 = 跟随全局与站点规则；也接受 `direct://` / `system://`。
    pub proxy_url: String,
}

/// `daemon.task.setPiecePicking` 参数：修改 BT 任务的选片方式（对齐 qBittorrent 右键
/// 「按顺序下载」「先下载首尾文件块」）。缺省字段保持不变；两项都关 = 最稀有优先。
/// 下载中的任务从下一个请求的块起生效，其余状态下次开始时生效。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SetTaskPiecePickingParams {
    pub task_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sequential: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first_last_pieces_first: Option<bool>,
}

/// `daemon.task.verify` 结论。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum TaskVerifyStatus {
    /// 全部需要的 piece 哈希一致。
    Intact,
    /// 至少一个需要的 piece 哈希不符或数据缺失 / 截断。
    Damaged,
    /// 本地没有种子元数据（磁力任务未在做种且无缓存），或没有可比对的 piece。
    Unverifiable,
}

/// `daemon.task.verify` 结果：已完成 BT 任务的完整性校验报告。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TaskVerifyResult {
    pub status: TaskVerifyStatus,
    /// 种子 piece 总数（未取得元数据时为 0）。
    pub total_pieces: u64,
    /// 哈希一致的 piece 数。
    pub verified_pieces: u64,
    /// 损坏的 piece 数。
    pub bad_pieces: u64,
    /// 未校验的 piece 数：不属于所选文件，或缺少可比对的字节。
    pub skipped_pieces: u64,
    /// 被损坏 piece 覆盖的选中文件（种子内相对路径，`/` 分隔，种子顺序）。
    #[serde(default)]
    pub damaged_files: Vec<String>,
}

/// 设置插件启用状态请求体。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct SetPluginEnabledRequest {
    pub enabled: bool,
}

/// 安装成功返回体。
///
/// `missing_components` 列出插件声明权限所需、但尚未安装的基础组件
/// （如 `"ffmpeg"`/`"ytdlp"`，依赖表见引擎 `plugin::dependencies`）——
/// 提醒式而非阻断式：安装本身已成功，客户端应提示用户前往组件设置安装依赖。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct InstalledPlugin {
    pub identity: String,
    #[serde(default)]
    pub missing_components: Vec<String>,
}

/// 市场索引条目视图（去中心化插件市场浏览/安装）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct MarketEntryDto {
    pub plugin_id: String,
    pub version: String,
    pub sequence: u64,
    pub content_hash: String,
    #[serde(default)]
    pub min_app_version: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub localizations:
        std::collections::BTreeMap<String, crate::plugin_i18n::MarketLocalizationDto>,
    #[serde(default)]
    pub author: String,
    #[serde(default)]
    pub homepage: String,
    #[serde(default)]
    pub mirrors: Vec<String>,
    #[serde(default)]
    pub publish_time: String,
    #[serde(default)]
    pub yanked: String,
    #[serde(default)]
    pub tags: Vec<String>,
    /// manifest 声明的能力权限（如 `["ffmpeg"]`，供安装前展示授权）。
    #[serde(default)]
    pub permissions: Vec<String>,
    /// 插件桌面视图声明的网络主机（授权界面展示）。
    #[serde(default)]
    pub network_hosts: Vec<String>,
    /// 渠道标记：公开市场条目无此字段；FluxCloud 私有目录恒为 `"private"`。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// 私有条目的授权到期时间（RFC 3339）；缺省 / `null` = 永久（公开条目恒缺省）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
}

/// 从市场安装请求体。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct MarketInstallRequest {
    pub plugin_id: String,
    /// 用户确认权限时看到的版本；最新可装版本与之不一致时拒绝安装（`Conflict`），
    /// 由客户端刷新目录后重新确认。缺省 = 不钉版本。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

/// `daemon.plugin.installPrivate` 参数：agent 已校验 sha256 的包 blob + FluxCloud 私有目录条目。
///
/// 条目 `channel` 必须为 `"private"`；`mirrors` 被忽略（私有包只经 agent 票据下载）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginInstallPrivateParams {
    pub blob_id: String,
    pub entry: MarketEntryDto,
}

/// 一条私有插件撤回：`yanked == "malicious"` 的 `(pluginId, version)`。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PrivateRevocationDto {
    pub plugin_id: String,
    pub version: String,
}

/// `daemon.plugin.revokePrivate` 参数：agent 从 FluxCloud 私有目录取得的撤回清单。
///
/// `scope`：云端声明的「该账号曾有授权的插件」全集；存在时 `revoked` 是 scope 内插件的权威全集，
/// daemon 据此解封已不在清单里的私有撤回。缺省（旧版云端）= 只增不清，不解封。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginRevokePrivateParams {
    pub revoked: Vec<PrivateRevocationDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scope: Option<Vec<String>>,
}

/// `daemon.plugin.consent` 参数：`permissions` / `networkHosts` 必须与插件当前请求的集合完全相等。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginConsentParams {
    pub identity: String,
    #[serde(default)]
    pub permissions: Vec<String>,
    #[serde(default)]
    pub network_hosts: Vec<String>,
}

/// `daemon.plugin.audit.list` 参数。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginAuditListParams {
    /// 只看某插件；缺省 = 全部。
    #[serde(default)]
    pub identity: Option<String>,
    /// 翻页游标：只返回 id 小于它的记录。
    #[serde(default)]
    pub before_id: Option<i64>,
    /// 每页条数，缺省 200，上限 1000。
    #[serde(default)]
    pub limit: Option<u32>,
}

/// 一条插件审计记录。`origin` ∈ `daemon|desktop`，`outcome` ∈ `ok|denied|error`。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginAuditEntryDto {
    pub id: i64,
    pub at_ms: i64,
    pub identity: String,
    pub origin: String,
    pub action: String,
    pub target: String,
    pub outcome: String,
    pub detail: String,
}

/// `daemon.plugin.audit.list` 响应。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginAuditListDto {
    pub entries: Vec<PluginAuditEntryDto>,
    /// 还有更早的记录时给出下一页游标。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_before_id: Option<i64>,
}

/// `daemon.plugin.audit.clear` 参数。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginAuditClearParams {
    #[serde(default)]
    pub identity: Option<String>,
}

/// 客户端上报的一条桌面脚本审计记录（`origin` 由 daemon 强制为 `desktop`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginAuditRecordEntry {
    pub identity: String,
    pub action: String,
    #[serde(default)]
    pub target: String,
    pub outcome: String,
    #[serde(default)]
    pub detail: String,
}

/// `daemon.plugin.audit.record` 参数（每次 ≤100 条）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PluginAuditRecordParams {
    pub entries: Vec<PluginAuditRecordEntry>,
}

// ---------------------------------------------------------------------------
// 任务组与预解析（多文件任务组，Phase D；`docs/multi-file-task-group-design.md`）
// ---------------------------------------------------------------------------

/// 任务组信息（`GET /api/v1/groups` 响应元素）。
///
/// # Examples
///
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct GroupDto {
    pub group_id: String,
    pub name: String,
    /// 原始分享/清单链接（展示/复制用）。
    pub source_url: String,
    /// 组根目录（= 基础保存目录 + 成员公共目录；子任务落盘 = 本值 + 去掉公共目录后的相对路径）。
    pub save_dir: String,
    /// Unix 秒级时间戳（字符串）。
    pub created_at: String,
}

/// [`CreateGroupRequest::items`] 的单个组成员条目（客户端在预览响应上
/// 勾选后的清单条目/规格投影，或调用方直接给出的成员直链）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct GroupItemRequest {
    /// 二段解析标识，按 `<itemId>` 或 `<itemId>@<variantId>` 拼接（见
    /// [`PreviewItemDto::id`]/[`PreviewVariantDto::id`]）。成员直链（`url` 非空）时留空。
    #[serde(default)]
    pub resolver_item: String,
    /// 成员直链：非空 = 直接下载该地址，不经插件二段解析；空 = 组来源地址 + `resolverItem`
    /// 交插件解析。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub url: String,
    /// 只给本成员的额外请求头；与组级 `extraHeaders` 同名（不分大小写）时以本值为准。
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub extra_headers: HashMap<String, String>,
    pub file_name: String,
    /// 相对组根目录的子路径（空 = 组根）。
    #[serde(default)]
    pub rel_path: String,
    /// 已知大小（字节，0 = 未知）。
    #[serde(default)]
    pub size: i64,
}
/// 插件提供的根媒体提示。只作为分类提示，不含凭据、URL 或路径。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", default)]
pub struct ArchiveMetadataDto {
    pub platform: String,
    pub media_kind: String,
    pub creator_id: String,
    pub creator_name: String,
    pub series_id: String,
    pub series_title: String,
    pub collection_id: String,
    pub collection_title: String,
}

/// 创建多文件任务组请求（`POST /api/v1/groups`）。`items` 不可为空
/// （空数组 → 400）。
///
/// # Examples
///
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CreateGroupRequest {
    /// 原始分享/清单链接（组行 `source_url`，展示/复制用）。
    #[serde(default)]
    pub source_url: String,
    /// 组名（仅用于显示，不参与目录）；全体成员共享公共目录时宿主改用该目录名。
    #[serde(default)]
    pub group_name: String,
    /// 基础保存目录；组根 = 本目录 + 全体成员相对路径的公共目录，成员按去掉公共目录后的
    /// 相对路径落在组根下（磁盘布局与 `rel_path` 一致）。空 = 使用全局默认保存目录。
    #[serde(default)]
    pub save_dir: String,
    /// 命名队列 ID（空 = 默认队列）。
    #[serde(default)]
    pub queue_id: String,
    /// 0 = 由 segment_advisor 按文件大小动态决定。
    #[serde(default)]
    pub segments: i32,
    #[serde(default)]
    pub cookies: String,
    #[serde(default)]
    pub referrer: String,
    #[serde(default)]
    pub user_agent: String,
    /// 单任务代理 URL（空 = 使用全局代理）。
    #[serde(default)]
    pub proxy_url: String,
    #[serde(default)]
    pub extra_headers: HashMap<String, String>,
    /// 忽略 HTTPS 证书错误。缺省 false（严格验证）。
    #[serde(default)]
    pub ignore_tls_errors: bool,
    /// 稍后下载：true = 建组后不启动，待「启动队列」或用户手动恢复。
    #[serde(default)]
    pub start_paused: bool,
    /// 预解析命中的插件（[`ResolvePreviewResponse::plugin_id`] 原样回传）。非空 = 成员任务
    /// 固定绑定该插件，建组时它已不可用（禁用 / 卸载 / 无 resolver）则成员以「解析插件不可用」
    /// fail-closed 落库；空 = 旧客户端，引擎按预解析同一规则（仅 `multi` resolver）重新选择。
    #[serde(default)]
    pub resolver_plugin_id: String,
    /// Root metadata shared by all selected members, never per item.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_metadata: Option<ArchiveMetadataDto>,
    /// Classification routing, omitted for callers using an explicit save directory.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub category_route: Option<crate::agent::CategoryRouteDto>,
    /// Browser-observed navigation shared by all selected members.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub browser_source: Option<BrowserSource>,
    /// 组成员清单（不可为空，见本类型文档）。
    #[serde(default)]
    pub items: Vec<GroupItemRequest>,
}

/// 创建任务组响应（`POST /api/v1/groups`）。只有一个条目时不建组，直接建普通任务：
/// 此时 `groupId` 为空、`taskId` 为新任务 ID；建组时 `taskId` 为空。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase", default)]
pub struct CreateGroupResponse {
    pub group_id: String,
    pub task_id: String,
    /// 建组时的成员任务 ID，与请求 `items` 同序；某条目落库失败时为空串。单条目不建组时为空
    /// （见 `taskId`）。旧宿主不发送。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub task_ids: Vec<String>,
}

/// 前置预解析请求（`POST /api/v1/resolve/preview`）。只读、不建任务、
/// 不写库；结果见 [`ResolvePreviewResponse`]。
///
/// # Examples
///
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ResolvePreviewRequest {
    pub url: String,
    #[serde(default)]
    pub cookies: String,
    #[serde(default)]
    pub referrer: String,
    #[serde(default)]
    pub user_agent: String,
    #[serde(default)]
    pub extra_headers: HashMap<String, String>,
}

/// [`ResolvePreviewRequest`] 的结果。`items` 为空且 `error` 为空 = 插件未
/// 返回清单（客户端应回退普通单任务创建对话框）；`error` 非空 = 预解析
/// 失败（同样回退，`error` 供 UI 提示）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ResolvePreviewResponse {
    pub name: String,
    pub source_url: String,
    /// 无错误时为空。
    #[serde(default)]
    pub error: String,
    /// 产出本清单的插件 identity（无清单时为空）；建组时原样填入
    /// [`CreateGroupRequest::resolver_plugin_id`]，保证成员任务交给同一插件二段解析。
    #[serde(default)]
    pub plugin_id: String,
    #[serde(default)]
    pub items: Vec<PreviewItemDto>,
    /// Root-level source metadata shared by all preview items.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_metadata: Option<ArchiveMetadataDto>,
}

/// `daemon.plugin.resolveSource` 的结果：按无人值守规则选插件（不询问、不写站点记录），把链接
/// 解析成最终的单个来源，交给不在本机下载的场景（云端离线下载）。参数为
/// [`ResolvePreviewRequest`]。
///
/// `matched = false` = 没有插件处理该链接，调用方按原链接继续；`error` 非空 = 插件解析失败；
/// `unsupported` 非空 = 结果无法脱离本机使用（见 [`ResolveSourceUnsupported`]）。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ResolveSourceResponse {
    pub matched: bool,
    /// 处理该链接的插件 identity（未命中时为空）。
    #[serde(default)]
    pub plugin_id: String,
    /// 最终下载地址（未命中或失败时为空）。
    #[serde(default)]
    pub url: String,
    /// 视频 + 音频分轨来源的音频地址。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio_url: Option<String>,
    /// 插件给出的文件名。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_bytes: Option<i64>,
    /// 取源须带的 Cookie / Referer / User-Agent 与附加请求头：请求参数与插件改写合并后的结果，
    /// 全是凭据，不进日志。
    #[serde(default)]
    pub cookies: String,
    #[serde(default)]
    pub referrer: String,
    #[serde(default)]
    pub user_agent: String,
    #[serde(default)]
    pub headers: std::collections::BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsupported: Option<ResolveSourceUnsupported>,
    /// 插件解析失败的说明（成功时为空）。
    #[serde(default)]
    pub error: String,
}

/// 插件结果无法交给本机以外的下载方的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum ResolveSourceUnsupported {
    /// 多文件清单（网盘文件夹等），需要逐项二段解析。
    Manifest,
    /// 一次性 / 防探测链接：换一台机器探测或重取即失效。
    Ephemeral,
    /// 插件改写了请求方法或请求体。
    Request,
    /// 结果仍是 HLS / DASH 分段清单。
    Segmented,
    /// 对端发送了本端不认识的原因。
    #[serde(other)]
    Unknown,
}

/// [`ResolvePreviewResponse::items`] 的单个清单条目。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PreviewItemDto {
    /// 插件自定义标识，建组时按 `<id>` 或 `<id>@<variantId>` 拼进
    /// [`GroupItemRequest::resolver_item`]。
    pub id: String,
    pub name: String,
    /// 相对组根目录的子路径（空 = 根）。
    pub path: String,
    /// 已知大小（字节），未知为 0。
    pub size: i64,
    pub variants: Vec<PreviewVariantDto>,
}

/// [`PreviewItemDto::variants`] 的单个规格（画质/格式）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct PreviewVariantDto {
    pub id: String,
    pub label: String,
    /// 已知大小（字节），未知为 0。
    pub size: i64,
}

// ---------------------------------------------------------------------------
// P2P 设备互联（device link）—— 配对握手 + 数据面下发的 wire 契约
// ---------------------------------------------------------------------------

/// `/ping` 透出的本机设备互联身份（无鉴权），供发起方 TOFU 固定 + 展示。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct LinkPingInfo {
    /// 本机 Ed25519 身份指纹（设备 ID）。
    pub fingerprint: String,
    /// 展示名。
    pub name: String,
    /// 平台标识。
    #[serde(default)]
    pub platform: String,
    /// 数据面链路协议版本（`X-FluxLink-Enc` 方案号）。旧版对端没有此字段（按 0 处理）：
    /// 发起方在下发 / 交换信息前据此判定对端过旧并返回 `PeerOutdated`，不发送请求。
    #[serde(default)]
    pub link_protocol: u32,
    /// 设备控制配对能力版本：`>= 1` 表示本机接受带 `requestControl` 的配对 hello。旧版对端没有
    /// 此字段（按 0 处理），发起方据此在发出 hello 之前判定对端不支持并放弃，避免对端静默忽略
    /// 控制请求后只配成一台普通设备。
    #[serde(default)]
    pub link_control: u32,
}

/// 配对 `hello` 请求（发起方 → 响应方）。全部密钥/签名字段为 base64。
///
/// 配对协议版本 2：发起方在这一步只交出临时公钥与随机数的**承诺**，临时公钥本身
/// 要等响应方回出自己的临时值之后才在 `pair/reveal` 里揭示。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct LinkPairHelloRequest {
    /// 发起方的配对协议版本。旧版发起方没有这个字段（按 0 处理），与响应方版本不一致
    /// 一律以版本不兼容拒绝。
    #[serde(default)]
    pub protocol_version: u32,
    /// 一次性配对码（响应方 UI 展示、用户手输）。
    pub code: String,
    /// 发起方 Ed25519 身份公钥（base64）。
    pub initiator_id_pub: String,
    /// 发起方临时 X25519 公钥与随机数的承诺 `sha256(eph_pub || nonce)`（base64）。
    #[serde(default)]
    pub initiator_commit: String,
    /// 发起方对 hello（码、身份公钥、承诺、自报信息）的 Ed25519 签名（base64）。
    pub initiator_sig: String,
    /// 发起方展示名。
    pub name: String,
    /// 发起方平台。
    #[serde(default)]
    pub platform: String,
    /// 发起方客户端版本。
    #[serde(default)]
    pub app_version: String,
    /// 发起方自报可达候选地址（`ip:port`），供响应方存为回连候选。
    #[serde(default)]
    pub initiator_addrs: Vec<String>,
    /// 发起方请求「完全控制」本机（`/rpc`）。受签名保护（`true` 时进入 hello 签名字节与转录）；
    /// `false` 时省略，与旧版 hello 逐字节兼容。
    #[serde(default, skip_serializing_if = "is_false")]
    pub request_control: bool,
}

/// 配对 `hello` 回复（响应方 → 发起方）：本次会话全新的临时公钥与随机数。不含 SAS
/// 与签名——响应方此刻还看不到发起方的临时公钥，两者都在 `pair/reveal` 之后才产生。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct LinkPairHelloResponse {
    /// 响应方的配对协议版本。
    pub protocol_version: u32,
    pub session_id: String,
    /// 响应方本次会话的临时 X25519 公钥（base64）。
    pub responder_eph_pub: String,
    /// 响应方本次会话的随机数（base64）。
    pub responder_nonce: String,
    pub responder_id_pub: String,
    pub name: String,
    #[serde(default)]
    pub platform: String,
    #[serde(default)]
    pub app_version: String,
}

/// 配对 `reveal` 请求（发起方 → 响应方）：揭示 `hello` 里承诺过的临时公钥与随机数。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct LinkPairRevealRequest {
    /// `pair/hello` 回复里的会话 id。
    pub session_id: String,
    /// 发起方临时 X25519 公钥（base64）。
    pub initiator_eph_pub: String,
    /// 发起方随机数（base64）。
    pub initiator_nonce: String,
}

/// 配对 `reveal` 回复（响应方 → 发起方）：响应方对完整握手转录的 Ed25519 签名。SAS
/// 不上线，两端各自在本机屏幕上展示。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct LinkPairRevealResponse {
    /// 响应方对完整转录的 Ed25519 签名（base64）。
    pub responder_sig: String,
}

/// 配对 `confirm` 请求：SAS 核对后确认/拒绝。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct LinkPairConfirmRequest {
    pub session_id: String,
    pub confirm: bool,
}

/// 响应方处理一次入站配对 `confirm` 的终局（HTTP 层用于渲染 `paired` + `reason`）。
///
/// 与引擎 `link::manager::PairConfirmOutcome` 一一对应，但独立定义：`fluxdown_api`
/// 不依赖引擎的 link 模块（后者是可选 feature，移动端整块不编译）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LinkPairConfirmOutcome {
    /// 本机用户批准，发起方已入册。
    Paired,
    /// 发起方自己传了 `confirm=false`。
    Declined,
    /// 本机用户核对 SAS 后拒绝。
    Rejected,
    /// 等待本机用户核验超时（60s 决策窗口耗尽）。
    TimedOut,
}

impl LinkPairConfirmOutcome {
    /// 是否真的完成了配对。
    #[must_use]
    pub fn paired(self) -> bool {
        matches!(self, Self::Paired)
    }

    /// 透出给发起方的稳定判别串；`Paired`/`Declined` 无需额外理由。
    #[must_use]
    pub fn reason(self) -> Option<&'static str> {
        match self {
            Self::Rejected => Some("rejected"),
            Self::TimedOut => Some("timeout"),
            Self::Paired | Self::Declined => None,
        }
    }
}

/// 批准/拒绝一次入站配对核验（管理面版本；`session_id` 对应
/// `LinkEvent{kind:"incomingPairing"}` / WS `linkIncomingPairing` 携带的会话 id）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct LinkPairApproveRequest {
    pub session_id: String,
    pub accept: bool,
}

/// 已配对设备下发下载任务的请求体（鉴权走 `X-FluxLink-*` 头，非 body）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct LinkTaskRequest {
    pub url: String,
    #[serde(default)]
    pub save_dir: String,
    #[serde(default)]
    pub file_name: String,
    /// Advisory name used only when `file_name` is empty. Older peers ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name_hint: Option<String>,
}

/// 数据面链路 HMAC 鉴权凭据（从 `X-FluxLink-*` 请求头提取，非 wire body）。
#[derive(Debug, Clone)]
pub struct LinkAuth {
    /// 发起方设备指纹（响应方据此查每对独立链路密钥）。
    pub device: String,
    /// Unix 秒时间戳（防重放）。
    pub ts: i64,
    /// 一次性随机串。
    pub nonce: String,
    /// HMAC-SHA256 标签（hex，覆盖密文摘要与收发双方指纹，encrypt-then-MAC）。
    pub tag: String,
    /// `X-FluxLink-Enc` 头原始值：数据面方案版本号。当前唯一合法值是 `"v2"`
    /// （MAC 绑定收发双方、请求 / 响应都经 ChaCha20-Poly1305 封装并以 AAD 绑定方向与请求
    /// nonce）；缺失或其他值一律鉴权失败——双端同版本发布，不留降级回退路径。
    pub enc: String,
}

/// 生成配对码的响应（`POST /api/v1/link/code`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct LinkCodeResponse {
    /// 6 位一次性配对码。
    pub code: String,
    /// 有效秒数。
    pub ttl_seconds: i64,
}

// ---------------------------------------------------------------------------
// P2P 设备互联管理面（发现/配对/名册；均需 management token；
// docs 见 local://link_mgmt_contract.md）
// ---------------------------------------------------------------------------

/// 一台被发现、尚未配对的设备（`GET /api/v1/link/discovered` 元素 /
/// `POST /api/v1/link/probe` 响应）。对应引擎 `link::DiscoveredPeer`（宿主层
/// 转换，`kind` → `source` 小写字符串 `"mdns"`/`"manual"`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct LinkDiscoveredPeer {
    /// 对端指纹（经 `/ping` TOFU 获得；mDNS 未探测到时为 `None`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<String>,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    pub host: String,
    pub port: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_version: Option<String>,
    /// 发现途径：`"mdns"` | `"manual"`。
    pub source: String,
}

/// 本地设备发现开关请求体（`POST /api/v1/link/discovery`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct LinkDiscoveryRequest {
    /// `"start"` | `"stop"`。
    pub action: String,
}

/// 手动地址探测请求体（`POST /api/v1/link/probe`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct LinkProbeRequest {
    pub host: String,
    pub port: u16,
}

/// `daemon.link.probe` 参数：待探测的下载链接。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct LinkProbeParams {
    pub url: String,
}

/// 链接探测判定：`"resource"` / `"notResource"` / `"unknown"`。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum LinkProbeVerdict {
    /// 确认是可下载资源。
    Resource,
    /// 确认是网页/文本/图片预览等非下载资源。
    NotResource,
    /// 网络错误、超时、非 2xx 或无 Content-Type，无法判定。
    Unknown,
}

/// `daemon.link.probe` 结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct LinkProbeResult {
    pub verdict: LinkProbeVerdict,
    /// 跟随重定向后的地址；未拿到响应时等于原 url。
    pub final_url: String,
    /// 可推断时的文件名，否则空。
    pub file_name: String,
    /// 小写 MIME essence（去参数），无则空。
    pub mime: String,
    /// 0 = 未知。
    pub total_bytes: i64,
    /// 网站对 HEAD 的最终状态码；0 = 没有收到响应，旧版主机没有这个字段。
    /// 只作提示：有的网站不支持 HEAD，按 GET 签名的链接也会答 403。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub http_status: Option<u16>,
}

/// 发起配对请求体（`POST /api/v1/link/pair/begin`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct LinkPairBeginRequest {
    pub host: String,
    pub port: u16,
    pub code: String,
}

/// 发起配对成功后的待确认结果（`POST /api/v1/link/pair/begin` 响应）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct LinkPairBeginResponse {
    pub token: String,
    /// 供双方肉眼核对的短认证串。
    pub sas: String,
    pub peer_name: String,
    pub peer_fingerprint: String,
}

/// SAS 核对后确认/拒绝配对请求体（`POST /api/v1/link/pair/finish`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct LinkPairFinishRequest {
    pub token: String,
    pub accept: bool,
}

/// 配对完成结果（`POST /api/v1/link/pair/finish` 响应）。`accept=false` 或
/// 对端拒绝时 `paired=false`，`device` 省略。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct LinkPairFinishResponse {
    pub paired: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub device: Option<LinkDeviceInfo>,
}

/// 一台**已配对**设备的对外视图（`GET /api/v1/link/devices` 元素）。严禁透出
/// `link_secret`/`identity_pub` 等敏感字段（对应引擎 `link::PeerRecord`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct LinkDeviceInfo {
    pub fingerprint: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub platform: Option<String>,
    /// 并发探测得到的在线状态（见 `ApiHost::link_devices` 实现）。
    pub online: bool,
    pub paired_at: i64,
    pub last_seen_at: i64,
    /// 对端自报的默认下载目录（经已认证链路获取；旧版对端为 `None`）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_save_dir: Option<String>,
    /// 对端自报的路径风格（旧版对端为 `None`，可按 `platform` 推断）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path_style: Option<crate::agent::PathStyle>,
    /// 本机给该设备设置的备注名（`agent.link.rename`，仅本机可见）；`name` 已是生效名
    /// （备注名优先，否则对端自报名）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_name: Option<String>,
    /// 对端自报的客户端版本（经已认证链路获取）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_version: Option<String>,
    /// 与该设备通信的首选地址（`ip:port` 或完整 `http(s)://` URL）：配对时连上的，或之后经
    /// 已认证链路确认的。局域网里发现、还没验证的地址不会出现在这里。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub address: Option<String>,
    /// 对端已登录云账号时经已认证链路自报的云设备 id。客户端仅当本机云设备名册里存在同 id
    /// 设备时把两者合并为同一台设备展示；直连设备本身永不注册到云端、不占云端设备名额。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cloud_device_id: Option<String>,
    /// 对端已解除与本机的配对（对端经已认证链路通知）：不可再下发，只能删除或重新配对。
    #[serde(default)]
    pub revoked: bool,
    /// 该设备被本机授权可经 `/rpc` 完全控制本机（本机用户批准了其 `requestControl` 配对）。
    #[serde(default, skip_serializing_if = "is_false")]
    pub grants_control: bool,
    /// 本机可经 `/rpc` 控制该设备（本机以 `requestControl` 向它发起并完成了配对）。
    #[serde(default, skip_serializing_if = "is_false")]
    pub controllable: bool,
}

/// 发现快照响应（`GET /api/v1/link/discovered`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct LinkDiscoveredResponse {
    pub peers: Vec<LinkDiscoveredPeer>,
}

/// 已配对设备列表响应（`GET /api/v1/link/devices`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct LinkDevicesResponse {
    pub devices: Vec<LinkDeviceInfo>,
}

/// 已配对设备下发下载任务请求体（管理面，token 鉴权；区别于数据面链路 HMAC
/// 鉴权的 [`LinkTaskRequest`]，字段语义一致）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct LinkDeviceTaskRequest {
    pub url: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub save_dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_name: Option<String>,
    /// Omitted or false means an explicitly provided `file_name`.
    #[serde(default, skip_serializing_if = "is_false")]
    pub name_is_hint: bool,
}

/// 通用 `{"ok":true}` 应答（发现开关 / 解除配对）。与 [`ResultMessage`] 的
/// `{"success","message"}` 形态不同——契约就此路由指定的字面 wire 形状。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
pub struct LinkOkResponse {
    pub ok: bool,
}

/// 一个 RSS 订阅（`GET/POST /api/v1/rss`、`PUT /api/v1/rss/{id}`）。
///
/// 写请求复用同一结构：全字段 `#[serde(default)]`，客户端只需给关心的字段；
/// 运行态字段（`lastFetchAt`/`lastError`/`failCount`/`seeded`/`unreadCount`）
/// 只读，写入时被引擎忽略。
///
/// # Examples
///
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct RssSourceDto {
    #[serde(default)]
    pub source_id: String,
    /// 来源 provider 的稳定 ID；缺省为内置 RSS provider。
    #[serde(default = "default_rss_provider_id")]
    pub provider_id: String,
    /// provider 专属配置 JSON；缺省为空。
    #[serde(default)]
    pub provider_config: String,
    /// 首次成功抓取也按过滤规则处理已有条目。
    #[serde(default)]
    pub include_existing: bool,
    pub url: String,
    /// 空 = 用 feed 标题回填。
    #[serde(default)]
    pub name: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// false = 收集模式（只收集条目供手动挑选）。
    #[serde(default = "default_true")]
    pub auto_download: bool,
    /// 自动创建的任务以 paused 落库。
    #[serde(default)]
    pub start_paused: bool,
    /// 空 = 内置主队列。
    #[serde(default)]
    pub queue_id: String,
    /// 空 = 队列目录 → 全局目录。
    #[serde(default)]
    pub save_dir: String,
    /// 抓取间隔（分钟）；0 = 引擎默认 30。
    #[serde(default)]
    pub interval_minutes: i32,
    /// 包含关键词（`|` = 或，空格 = 且；空 = 不过滤）。
    #[serde(default)]
    pub include_pattern: String,
    #[serde(default)]
    pub exclude_pattern: String,
    #[serde(default)]
    pub use_regex: bool,
    #[serde(default)]
    pub smart_episode: bool,
    /// 体积下限（字节，0 = 不限）。
    #[serde(default)]
    pub size_min_bytes: i64,
    /// 体积上限（字节，0 = 不限）。
    #[serde(default)]
    pub size_max_bytes: i64,
    #[serde(default = "default_true")]
    pub send_referer: bool,
    #[serde(default = "default_true")]
    pub notify_on_download: bool,
    /// 每轮最多新建任务数（1..=100）；0 = 引擎默认 20。
    #[serde(default)]
    pub max_per_fetch: i32,
    #[serde(default)]
    pub cookies: String,
    #[serde(default)]
    pub user_agent: String,
    #[serde(default)]
    pub proxy_url: String,
    /// 只读：上次发起抓取的 Unix 秒（0 = 从未）。
    #[serde(default)]
    pub last_fetch_at: i64,
    /// 只读：上次成功抓取的 Unix 秒（0 = 从未）。
    #[serde(default)]
    pub last_success_at: i64,
    /// 只读：上次失败原因（空 = 健康）。
    #[serde(default)]
    pub last_error: String,
    /// Read-only built-in feed diagnosis, separate from the human-readable error.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health_code: Option<String>,
    /// 只读：连续失败次数（驱动指数退避）。
    #[serde(default)]
    pub fail_count: i32,
    /// 只读：首轮抓取是否已完成。
    #[serde(default)]
    pub seeded: bool,
    #[serde(default)]
    pub position: i32,
    /// 只读：上次修改配置的 Unix 秒（0 = 未记录；抓取与排序不刷新）。
    #[serde(default)]
    pub updated_at: i64,
    /// 只读：未处理条目数（侧边栏 badge）。
    #[serde(default)]
    pub unread_count: i32,
}

fn default_rss_provider_id() -> String {
    "rss".to_string()
}

/// 订阅流中的一个条目（`GET /api/v1/rss/{id}/items`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct RssItemDto {
    pub source_id: String,
    /// 去重主键。
    pub guid: String,
    pub title: String,
    pub link: String,
    /// Number of available description image thumbnails.
    #[serde(default)]
    #[cfg_attr(feature = "openapi", schema(default = 0))]
    pub image_count: u8,
    /// enclosure 直链（空 = 回退 `link`）。
    pub enclosure_url: String,
    /// enclosure 声明大小（字节，0 = 未知）。
    pub enclosure_length: i64,
    /// 发布时间（Unix 秒，0 = 未知）。
    pub pub_date: i64,
    pub fetched_at: i64,
    /// 0=新 1=已下载 2=已忽略 3=规则未命中 4=重复剧集 5=首轮历史条目。
    pub status: i32,
    /// `status == 1` 时回链的任务 ID。
    pub task_id: String,
    /// 智能剧集归一键（空 = 未识别）。
    pub episode_key: String,
    /// 稳定原因码（`excluded`/`too_large`/`dup_episode`/`seed_skipped`/…；
    /// 空 = 无）。**客户端负责本地化**。
    pub reason: String,
}

/// 对条目执行手动操作（`POST /api/v1/rss/{id}/items/action`）。
///
/// guid 走请求体而不是路径段：真实 feed 的 guid 常常就是一整条 URL，
/// 塞进路径要双重编码，且被反向代理规范化后会静默改写。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct RssItemActionRequest {
    /// `action = "readAll"` 时忽略。
    #[serde(default)]
    pub guid: String,
    /// `download`（绕过规则强制下载）/ `ignore` / `readAll`（全部标记已读）。
    pub action: String,
}

/// 验证一个订阅地址（`POST /api/v1/rss/validate`，只读、不落库）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct RssValidateRequest {
    /// Opt in to HTML discovery during this preview only.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub discover: bool,
    /// Original page when verifying a selected candidate. Never persisted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub discovery_page: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_id: Option<String>,
    /// 订阅来源 provider；缺省/空为内置 RSS provider。
    #[serde(default = "default_rss_provider_id")]
    pub provider_id: String,
    /// provider 专属配置 JSON；缺省为空。
    #[serde(default)]
    pub provider_config: String,
    pub url: String,
    #[serde(default)]
    pub cookies: String,
    #[serde(default)]
    pub user_agent: String,
    #[serde(default)]
    pub proxy_url: String,
}

/// A page declaration, not yet verified as a feed.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct RssFeedCandidate {
    pub title: String,
    pub url: String,
    pub same_origin: bool,
}

/// feed 验证结果。`error` 非空即验证失败（HTTP 状态仍是 200——这是一次
/// **诊断**调用，失败原因本身就是有效载荷）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct RssValidateResponse {
    /// Nonempty means selection is required before saving.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub candidates: Vec<RssFeedCandidate>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finding: Option<crate::download_diagnostics::Finding>,
    pub url: String,
    /// feed 标题（供回填订阅名）。
    pub feed_title: String,
    /// 最近条目预览。
    pub items: Vec<RssItemDto>,
    /// 无错误时为空。
    pub error: String,
}

// ---------------------------------------------------------------------------
// WS 服务端 → 客户端
// ---------------------------------------------------------------------------

/// 分段字节范围与进度（`segmentProgress` 载荷）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SegmentDetailDto {
    pub index: i32,
    pub start_byte: i64,
    pub end_byte: i64,
    pub downloaded_bytes: i64,
}

/// 多 CDN 单节点描述（`taskCdnEvent` 载荷）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CdnNodeDto {
    /// 节点 IP；SYS 兜底节点为 "SYS"。
    pub ip: String,
    /// 候选来源："sys" / "doh:<端点IP>" / "ecs:<端点IP>"；SYS 为空串。
    pub origin: String,
    /// 本任务经该节点下载的字节数（summary 有效，其余 0）。
    pub bytes: i64,
    /// EWMA 吞吐（B/s）：pool = 健康度先验（0 = 无先验）；summary = 实测。
    pub ewma_bps: i64,
    /// 当前未归还的段租约数（leases 快照有效，其余 0）。
    pub active: i32,
}

/// 任务在等待队列中的位置（`queuePositionsChanged` 载荷 / 快照 `queuePositions`）。
///
/// 全量列表按 `order` 升序排列，`position` = 下标 + 1。增量见
/// [`WsServerMsg::QueueOrderChanged`]。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct QueuePositionDto {
    pub task_id: String,
    /// 1-based，0 = 不在队列中。
    pub position: i32,
    /// 引擎分配的排序键：升序即启动顺序；任务留在队列期间不变（队首出队不改其余任务的键），
    /// 只有用户调整顺序时整表重排。客户端排序用它，展示序号按键的名次计算。
    #[serde(default)]
    pub order: i64,
}

/// 队列顺序增量的单项（[`WsServerMsg::QueueOrderChanged`]）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct QueueOrderEntryDto {
    pub task_id: String,
    pub order: i64,
}

/// 文件跟踪扫描判定的产物文件存在性变化（`fileMissingChanged` 载荷）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct FileMissingUpdateDto {
    pub task_id: String,
    /// true = 已完成任务的目标文件从磁盘上消失；false = 重新探测到存在（自愈）。
    pub missing: bool,
}

/// HLS 可选码率变体（`hlsSelectionRequest` 载荷）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct HlsQualityOptionDto {
    pub index: i32,
    pub bandwidth: i64,
    pub width: i64,
    pub height: i64,
}

/// 种子内单个文件条目（`btSelectionRequest` 载荷）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct BtFileDto {
    pub index: i32,
    pub path: String,
    pub size: i64,
}

/// 插件 resolve 返回的可选变体（`resolveVariantRequest` 载荷）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ResolveVariantOptionDto {
    pub index: i32,
    pub label: String,
    pub container: String,
    pub bandwidth: i64,
    pub width: i64,
    pub height: i64,
    pub total_bytes: i64,
}

/// 服务端经 `/api/v1/ws` 推送的实时消息。
///
/// JSON 形态：`{"type":"taskProgress","taskId":"…",…}`（`type` 判别 + 扁平
/// camelCase 字段）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum WsServerMsg {
    /// 任务进度（下载中周期推送；含 live speed —— REST `TaskDto` 无此字段）。
    TaskProgress {
        task_id: String,
        /// 0=pending, 1=downloading, 2=paused, 3=completed, 4=error, 5=preparing
        status: i32,
        downloaded_bytes: i64,
        total_bytes: i64,
        /// 字节/秒。
        speed: i64,
        /// BT 上传速率（字节/秒；非 BT 任务恒 0）。
        upload_speed: i64,
        file_name: String,
        save_dir: String,
        url: String,
        error_message: String,
        /// BT 做种累计上传字节数（非 BT 任务恒 0）。
        uploaded_bytes: i64,
        /// 0=none, 1=做种中, 2-7=停止原因, 8=排队做种（等待槽位）
        seeding_status: i32,
        /// 做种停止原因的人类可读描述（无则为空）。
        seeding_message: String,
        /// 累计做种秒数（发帧时刻；排队/暂停不计，非 BT 任务恒 0）。
        seeding_time_secs: i64,
    },
    /// 全部任务快照（连接建立时 + 引擎主动广播）。
    TasksSnapshot { tasks: Vec<TaskDto> },
    /// 分段级进度（详情面板分段可视化）。
    SegmentProgress {
        task_id: String,
        total_bytes: i64,
        segment_count: i32,
        segments: Vec<SegmentDetailDto>,
    },
    /// 动态分段拆分事件（驱动拆分动画）。
    SegmentSplit {
        task_id: String,
        parent_index: i32,
        parent_new_end: i64,
        child_index: i32,
        child_start: i64,
        child_end: i64,
        is_proactive: bool,
        total_segments: i32,
    },
    /// 多 CDN 并发下载的节点级活动事件（任务详情日志）。语义与字段约定见
    /// `fluxdown_engine::events::EngineEvent::TaskCdnEvent`。
    TaskCdnEvent {
        task_id: String,
        /// "pool" | "kick" | "breaker" | "fallback" | "summary"
        kind: String,
        host: String,
        nodes: Vec<CdnNodeDto>,
        ip: String,
        reason: String,
        candidates: i32,
        alive: i32,
        cap: i32,
        auto_cap: bool,
    },
    /// 任务元数据探测完成（文件名/大小确定）。
    TaskMetaProbed {
        task_id: String,
        file_name: String,
        total_bytes: i64,
    },
    /// 命名队列列表变化。
    QueuesChanged { queues: Vec<QueueDto> },
    /// 单任务队列归属变化（move_task_to_queue 定向广播）。
    TaskQueueChanged { task_id: String, queue_id: String },
    /// 任务出口「链路」标签的落定/变更（详情面板「链路」行）。
    /// `route` wire 标签同 `TaskDto.autoRoute`；恒非空（空串不广播）。
    TaskRouteChanged { task_id: String, route: String },
    /// 队列位置全量替换（首次发布 / 用户调整顺序导致整表重排）；按 `order` 升序。
    QueuePositionsChanged { positions: Vec<QueuePositionDto> },
    /// 队列顺序增量：先移除 `removed`，再按 `order` 插入 / 更新 `added`；结果按键升序，
    /// 位置为名次（见 [`crate::event::apply_queue_order`]）。队首出队只发被移除的任务，
    /// 其余任务的键不变，客户端不必逐行重算。
    QueueOrderChanged {
        removed: Vec<String>,
        added: Vec<QueueOrderEntryDto>,
    },
    /// 文件跟踪扫描结果增量：已完成任务的产物文件在磁盘上消失/回归。
    /// 只带本轮变化项，客户端按 taskId patch `fileMissing`，不重发全量快照。
    FileMissingChanged { updates: Vec<FileMissingUpdateDto> },
    /// Boost 优先任务变化。
    PriorityTaskChanged {
        priority_task_id: String,
        auto_paused_count: i32,
    },
    /// 请求客户端选择 HLS 画质（超时自动选最高带宽）。
    HlsSelectionRequest {
        task_id: String,
        options: Vec<HlsQualityOptionDto>,
    },
    /// 请求客户端选择 BT 文件（超时默认全部下载）。
    BtSelectionRequest {
        task_id: String,
        files: Vec<BtFileDto>,
    },
    /// 请求客户端选择插件 resolve 变体（画质/格式）；超时用插件提供的默认索引。
    ResolveVariantRequest {
        task_id: String,
        default_index: i32,
        options: Vec<ResolveVariantOptionDto>,
    },
    /// `ping` 应答（RTT 测量）。
    Pong {},
    /// 插件被自动禁用：`reason` 为 `"CircuitBreaker"`（连续超时/过载熔断）或
    /// `"Revoked"`（被插件市场撤回）。
    PluginAutoDisabled { identity: String, reason: String },
    /// BT 重复添加：新任务的 info-hash 已被 `existingTaskId` 持有，占位任务
    /// （`taskId`）已被引擎删除。客户端据此提示用户；`existingName` 可能为空。
    DuplicateTorrent {
        task_id: String,
        existing_task_id: String,
        existing_name: String,
    },
    /// 插件 onDone 钩子执行中（`running=true` 开始/`false` 结束）；同一任务可
    /// 有多个插件并发钩子，客户端按 `(taskId, pluginId)` 集合跟踪，用于在
    /// 已完成任务旁显示“插件处理中…”指示器。事件可能因 fire-and-forget 丢失
    /// （尤其是 `running=false`），客户端需自带看门狗超时兜底清除。
    PluginHookActivity {
        task_id: String,
        plugin_id: String,
        running: bool,
    },
    /// 插件表发生增删改（安装/卸载/启停/设置变更）；空载荷 ping，客户端收到后
    /// 全量 invalidate 插件列表查询。
    PluginsChanged {},
    /// 任务组列表变化（组建/删除/改名/回收后）；组进度仍由前端按
    /// `groupId` 对 `taskProgress` SUM 聚合，本消息不含进度字段。
    GroupsChanged { groups: Vec<GroupDto> },
    /// RSS 订阅列表变化（增删改 / 抓取状态 / 未读计数）；订阅数量少，直接
    /// 全量推，客户端整表替换。
    RssSourcesChanged { sources: Vec<RssSourceDto> },
    /// 某订阅的条目流快照（新→旧）。只在该源确有变化时下发——定时轮询抓到
    /// 0 条新条目时引擎静默，不打扰 UI。`notifyTitles` 是本轮自动建任务的
    /// 条目标题，客户端据此弹**一条**合批通知（无自动下载时为空数组）。
    RssItemsChanged {
        source_id: String,
        items: Vec<RssItemDto>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        added_count: Option<u64>,
        notify_titles: Vec<String>,
    },
    /// 新建订阅向导的 feed 验证结果。`error` 非空即验证失败——这是诊断
    /// 信息而非传输错误，客户端照常展示。
    RssFeedValidated {
        request_id: String,
        url: String,
        feed_title: String,
        items: Vec<RssItemDto>,
        error: String,
    },
    /// 组件安装/下载进度（`component` 固定 `"ffmpeg"`；`totalBytes=0` 表示未知）。
    ComponentProgress {
        component: String,
        downloaded_bytes: i64,
        total_bytes: i64,
    },
    /// 组件安装/卸载操作结果（成功/失败 + 说明）。
    ComponentResult {
        component: String,
        ok: bool,
        message: String,
    },
    /// 入站配对请求待本机用户核验（本机作为响应方收到远端 hello+配对码后，
    /// 等待管理员核对 SAS 并调用管理面 `POST /api/v1/link/pair/approve`）。
    /// 字段名保持历史 `incomingPairing` 事件兼容。
    LinkIncomingPairing {
        session_id: String,
        sas: String,
        name: String,
        platform: String,
    },
    /// 已配对设备名册发生变化（新增/移除），前端据此 invalidate 名册查询。
    /// 空载荷：名册本身走 REST 拉取，这里只做「该刷新了」的通知——配对落库
    /// （`PairingResponder::handle_confirm` 里的 `store.upsert`）发生在被
    /// 唤醒的后台任务中，早于 `pair/approve` 请求的 HTTP 响应返回；Web 若
    /// 只在 approve 的 onSuccess 里 refetch 名册会读到还没写入新设备的
    /// 陈旧快照，且没有其它机制能纠正它，靠这条消息触发前端重新拉取。
    LinkDevicesChanged {},
    /// 投递日志增量（新→旧，单次最多 100 条，按 `deliveryId` 合并）。任务真完成时的投递、以及
    /// 「模拟一次下载完成」都发生在前端拉过快照之后——没有这条推送，打开着
    /// 的日志面板就停在打开时的样子。引擎侧已按 500ms 节流。
    WebhookDeliveriesChanged { deliveries: Vec<WebhookDeliveryDto> },
}

// ---------------------------------------------------------------------------
// WS 客户端 → 服务端
// ---------------------------------------------------------------------------

/// 客户端经 `/api/v1/ws` 发来的入站消息。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase"
)]
pub enum WsClientMsg {
    /// 应答 `hlsSelectionRequest`。
    HlsSelection {
        task_id: String,
        selected_index: i32,
    },
    /// 应答 `btSelectionRequest`（空数组 = 全部文件）。
    BtSelection {
        task_id: String,
        selected_indices: Vec<i32>,
    },
    /// 应答 `resolveVariantRequest`。
    SelectVariant {
        task_id: String,
        selected_index: i32,
    },
    /// 设置单任务做种限制覆盖（qBittorrent 三态语义：-2 = 跟随全局，
    /// -1 = 不限制，>=0 = 自定义，0 视同不限制；分享率为千分比）。
    /// `upload_limit_bps` 为任务级做种上传限速（B/s，0 = 不限），在
    /// 下一次 torrent add 时烘焙生效。
    SetTaskSeedLimits {
        task_id: String,
        ratio_limit_milli: i64,
        post_ratio_limit_milli: i64,
        seed_time_limit_minutes: i64,
        inactive_time_limit_minutes: i64,
        #[serde(default)]
        upload_limit_bps: i64,
    },
    /// RTT 测量，服务端回 `pong`。
    Ping {},
}

// ---------------------------------------------------------------------------
// 扩展 REST 端点请求/响应体
// ---------------------------------------------------------------------------

/// 代理连通性测试请求（`POST /api/v1/proxy/test`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ProxyTestRequest {
    /// `http` / `https` / `socks4` / `socks5`。
    pub proxy_type: String,
    pub host: String,
    pub port: String,
    #[serde(default)]
    pub username: String,
    #[serde(default)]
    pub password: String,
}

/// 代理连通性测试响应。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ProxyTestResponse {
    pub latency_ms: i64,
}

/// `daemon.config.proxyRoute` 参数：`rules` 为 `Some` 时以该草稿替代已保存的
/// `proxy_rules` 做校验与解释；`url` 为空时只校验。
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ProxyRouteRequest {
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub rules: Option<String>,
}

/// 站点代理规则的一条严格校验问题；`index` 为数组下标（从 0 起），`field` 为空表示整表问题。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ProxyRuleIssueDto {
    pub index: u32,
    pub field: String,
    pub code: String,
    #[serde(default)]
    pub detail: String,
}

/// 「测试网址」命中的规则；`index` 从 0 起。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ProxyRouteMatchDto {
    pub index: u32,
    pub id: String,
    #[serde(default)]
    pub name: String,
}

/// `daemon.config.proxyRoute` 响应：`reason == ""` 表示请求没有给出 url；
/// `endpoint` 为 `type://host:port`，绝不带凭据。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ProxyRouteResponse {
    #[serde(default)]
    pub issues: Vec<ProxyRuleIssueDto>,
    #[serde(default)]
    pub matched: Option<ProxyRouteMatchDto>,
    #[serde(default)]
    pub reason: String,
    #[serde(default)]
    pub endpoint: String,
}

/// 已保存的站点 HTTP Basic 凭据（`daemon.siteAuth.list`）；不携带密码。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SiteAuthEntryDto {
    /// `host` 或 `host:port`。
    pub site: String,
    pub user: String,
}

/// 单站点 HTTP Basic 凭据详情；仅由受保护的定向查询返回（`GET
/// /api/v1/site-auth/{site}`，须管理 token；本机 RPC `daemon.siteAuth.match`）。
/// `pass` 是明文密码，不脱敏——保留是为了表单可以回填原值；只应用于编辑对话框 /
/// 新建下载认证框这类需要原文的场景，不要在列表/日志里回显（L-1；列表接口
/// [`SiteAuthEntryDto`] 本就不含 `pass`）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SiteAuthCredentialDto {
    pub site: String,
    pub user: String,
    pub pass: String,
}

/// 保存单站点 HTTP Basic 凭据的请求。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SiteAuthSaveRequest {
    pub site: String,
    pub user: String,
    pub pass: String,
}

/// `daemon.siteAuth.delete` 参数。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SiteAuthDeleteParams {
    pub site: String,
}

/// `daemon.siteAuth.get` 参数：`site` 可写 `host` / `host:port` 或完整 URL，服务端归一化后查询；
/// 结果为 [`SiteAuthCredentialDto`] 或 `null`。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SiteAuthGetParams {
    pub site: String,
}

/// `daemon.siteAuth.match` 参数：按下载链接的站点键（`host` / `host:port`，与引擎
/// 自动套用规则同一实现）查已保存凭据；结果为 [`SiteAuthCredentialDto`] 或 `null`。
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SiteAuthMatchParams {
    pub url: String,
}

/// 引擎学习到的按域连接上限摘要（`daemon.config.connPolicy`）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ConnPolicySummaryDto {
    pub domain_count: u64,
}

/// 系统代理检测结果（`daemon.config.systemProxy`）。
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SystemProxyDto {
    /// 是否检测到系统代理。
    pub detected: bool,
    /// `http` / `https` / `socks4` / `socks5`；未检测到时为空串。
    pub proxy_type: String,
    pub host: String,
    pub port: u16,
    /// 逗号分隔的排除列表；未检测到时为空串。
    pub no_list: String,
}

/// Tracker 订阅刷新结果（`POST /api/v1/bt/tracker-sub/refresh`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TrackerSubRefreshResponse {
    /// 至少一个订阅源拉取成功。
    pub success: bool,
    /// 去重合并后的唯一 Tracker 数。
    pub tracker_count: i64,
    /// 成功拉取的源数。
    pub ok_sources: i64,
    /// 尝试的订阅源总数。
    pub total_sources: i64,
    /// 缓存更新时间（Unix 秒；本次未成功时沿用旧值）。
    pub updated_at: i64,
    /// 全部源失败时的错误摘要（成功时为空）。
    pub error: String,
}

/// ED2K 服务器订阅刷新结果（`daemon.ed2k.serverSubscription.refresh`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Ed2kServerSubRefreshResponse {
    /// 至少一个订阅源拉取成功。
    pub success: bool,
    /// 去重合并后的唯一服务器（`ip:port`）数。
    pub server_count: i64,
    /// 成功拉取的源数。
    pub ok_sources: i64,
    /// 尝试的订阅源总数。
    pub total_sources: i64,
    /// 缓存更新时间（Unix 秒；本次未成功时沿用旧值）。
    pub updated_at: i64,
    /// 失败源的错误摘要（`源: 原因`，`; ` 拼接）：任一源失败即非空，含 `success = true` 的部分失败；
    /// 全部源成功时为空。
    pub error: String,
}

/// Kad 节点（nodes.dat）订阅刷新结果（`daemon.ed2k.nodesSubscription.refresh`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct Ed2kNodesSubRefreshResponse {
    /// 至少一个订阅源拉取成功。
    pub success: bool,
    /// 去重合并后的 Kad 引导节点数。
    pub node_count: i64,
    /// 成功拉取的源数。
    pub ok_sources: i64,
    /// 尝试的订阅源总数。
    pub total_sources: i64,
    /// 缓存更新时间（Unix 秒；本次未成功时沿用旧值）。
    pub updated_at: i64,
    /// 全部源失败时的错误摘要（成功时为空）。
    pub error: String,
}

/// 创建命名队列请求（`POST /api/v1/queues`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct CreateQueueRequest {
    pub name: String,
    #[serde(default)]
    pub speed_limit_kbps: i64,
    #[serde(default)]
    pub upload_limit_kbps: i64,
    #[serde(default)]
    pub max_concurrent: i32,
    #[serde(default)]
    pub default_save_dir: String,
    #[serde(default)]
    pub default_segments: i32,
    #[serde(default)]
    pub default_user_agent: String,
}

/// 更新命名队列请求（`PUT /api/v1/queues/{id}`），字段同创建。
pub type UpdateQueueRequest = CreateQueueRequest;

/// 移动任务到队列请求（`PUT /api/v1/tasks/{id}/queue`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct MoveQueueRequest {
    /// 空 = 默认队列。
    #[serde(default)]
    pub queue_id: String,
}

/// 队列每日定时计划请求（`PUT /api/v1/queues/{id}/schedule`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct QueueScheduleRequest {
    /// 定时计划是否启用。
    pub enabled: bool,
    /// 每日定时启动时间 `HH:MM`（空 = 不定时启动）。
    #[serde(default)]
    pub start_time: String,
    /// 每日定时停止时间 `HH:MM`（空 = 不定时停止）。
    #[serde(default)]
    pub stop_time: String,
    /// 生效星期位掩码：bit0=周一 … bit6=周日；0/缺省 = 每天。
    #[serde(default)]
    pub days: i32,
}

/// 队列内任务排序请求（`PUT /api/v1/queues/{id}/order`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ReorderQueueRequest {
    /// 队列内任务的完整新顺序（依次写入 1..N 的 queueOrder）。
    pub task_ids: Vec<String>,
}

/// 目录项（`FsListResponse.dirs` 元素）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct FsEntry {
    pub name: String,
    pub path: String,
}

/// 目录列举响应（`GET /api/v1/fs/list`，服务器端保存目录选择器用）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct FsListResponse {
    /// 实际列举的目录（绝对路径）。
    pub path: String,
    /// 上级目录（根目录时为 None）。
    pub parent: Option<String>,
    /// 子目录列表（不含文件）。
    pub dirs: Vec<FsEntry>,
    /// 服务进程对该目录无读取权限（EACCES）。此时 `dirs` 必为空，但语义是
    /// 「看不到」而非「没有」——NAS 套件以受限用户运行、未给共享文件夹授权时
    /// 就是这种情况，前端据此提示授权而不是显示「空目录」。
    #[serde(default)]
    pub denied: bool,
}

/// 服务器运行状态（`GET /api/v1/stats`，前端状态栏用）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct StatsResponse {
    /// 默认保存目录所在磁盘的剩余字节；探测失败为 None。
    pub disk_free_bytes: Option<u64>,
    pub save_dir: String,
    pub server_version: String,
    /// 当前 WS 连接数。
    pub ws_clients: usize,
    /// 演示模式开关（服务器以 `FLUXDOWN_DEMO_URL` 启动时为 true）。
    pub demo_mode: bool,
    /// 演示模式下唯一允许下载的 URL；非演示模式为空串。
    pub demo_url: String,
}

/// 单个日志文件（`GET /api/v1/logs` 列表项）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct LogFileDto {
    pub name: String,
    pub size: i64,
}

/// 日志目录与文件清单（`GET /api/v1/logs`，前端「关于」页展示 + 导出入口）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct LogsResponse {
    /// 日志目录绝对路径（NAS 用户据此在服务器文件系统定位日志）。
    pub dir: String,
    /// 全部日志文件（按日期 + 分卷序升序）。
    pub files: Vec<LogFileDto>,
    /// 日志 writer 是否已成功初始化。
    pub initialized: bool,
    /// 本次进程生命周期内是否发生过日志写入/轮转/清理失败。
    pub degraded: bool,
    /// 本次进程生命周期内累计日志基础设施失败次数。
    pub failure_count: u64,
    /// 最近一次日志基础设施失败；无失败时为 `null`。
    pub last_error: Option<String>,
}

/// token 重新生成响应（`POST /api/v1/token/regenerate`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct TokenResponse {
    pub token: String,
    /// 生效说明（新 token 立即生效，旧 token 同时失效）。
    pub note: String,
}

/// 首次运行状态（`GET /api/v1/setup/status`，无鉴权，不回传引导码）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SetupStatusResponse {
    /// `true` = 尚未设置访问密钥，Web 端应展示首次运行向导。
    pub setup_required: bool,
    /// 访问密钥最短长度（前端提示与校验用，避免两端各写一份常量）。
    pub min_length: i64,
    /// 密钥仍空且已装入一次性引导码。不回传密文。
    #[serde(default)]
    pub needs_bootstrap: bool,
}

/// 首次运行设置访问密钥请求（`POST /api/v1/setup`）。
///
/// 密钥仍空时必须携带与 `<agent data_dir>/setup-bootstrap` 一致的引导码
/// （body 字段或 `X-FluxDown-Bootstrap`），否则 401。已设密钥时 409。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct SetupRequest {
    /// 用户设定的访问密钥；规则见 `config::validate_access_key`。
    pub token: String,
    /// 一次性引导码。密钥仍空时必填。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bootstrap: Option<String>,
}

// ---------------------------------------------------------------------------
// 组件（v1 仅 ffmpeg）
// ---------------------------------------------------------------------------

/// ffmpeg 组件状态（`GET /api/v1/components/ffmpeg`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ComponentFfmpegStatus {
    /// 生效路径来源：`manual` / `managed` / `system` / `none`。
    pub source: String,
    /// 生效的可执行文件路径（`source == "none"` 时为空）。
    pub path: String,
    /// `ffmpeg -version` 探测到的版本串（探测失败/未找到时为空）。
    pub version: String,
    /// 托管安装记录的版本号（空 = 未托管安装）。
    pub managed_version: String,
    /// 系统 PATH 中探测到的 ffmpeg 路径（无论是否生效；空 = 无）。
    pub system_path: String,
    /// 当前平台是否提供托管安装（FFmpeg-Builds 构建）。`false` = macOS 等——Web UI 隐藏
    /// 托管安装区块，只引导系统 PATH / 手动指定，避免反复弹「不支持安装」。
    pub managed_supported: bool,
}

/// ffmpeg 可安装版本列表（`GET /api/v1/components/ffmpeg/versions`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ComponentVersions {
    /// 降序排列的稳定版本号。
    pub versions: Vec<String>,
    /// 最新稳定版（= `versions` 首个；空 = 解析失败）。
    pub latest_stable: String,
}

/// yt-dlp 组件状态（`GET /api/v1/components/ytdlp`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ComponentYtdlpStatus {
    /// 生效路径来源：`manual` / `managed` / `system` / `none`。
    pub source: String,
    /// 生效的可执行文件路径（`source == "none"` 时为空）。
    pub path: String,
    /// `yt-dlp --version` 探测到的版本串（探测失败/未找到时为空）。
    pub version: String,
    /// 托管安装记录的版本号（空 = 未托管安装）。
    pub managed_version: String,
    /// 系统 PATH 中探测到的 yt-dlp 路径（无论是否生效；空 = 无）。
    pub system_path: String,
    /// 当前平台是否提供托管安装（GitHub Release 构建）。
    pub managed_supported: bool,
}

/// 安装/更新 ffmpeg 请求（`POST /api/v1/components/ffmpeg/install`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct InstallFfmpegRequest {
    /// 钉住的版本号；`None` = 安装/更新到最新稳定版。
    #[serde(default)]
    pub version: Option<String>,
}

// ---------------------------------------------------------------------------
// Doctor 动态探测（`daemon.diagnostics.probe`）
// ---------------------------------------------------------------------------

/// 存储探测目录的用途。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StorageProbeRole {
    /// 全局默认保存目录（`default_save_dir`；未配置时为系统下载目录）。
    DefaultSaveDir,
    /// 队列的默认保存目录。
    Queue,
    /// RSS 源的保存目录。
    Rss,
    /// 分类保存目录（agent 偏好，经 [`DiagnosticsProbeParams::extra_dirs`] 传入）。
    Category,
    /// daemon 数据目录（下载数据库、BT 会话、托管组件、日志）。
    DataDir,
}

/// 待探测的目录。daemon 自己持有的目录（默认 / 队列 / RSS / 数据目录）由 daemon 收集，
/// 调用方只追加 daemon 不知道的目录。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageProbeTarget {
    pub role: StorageProbeRole,
    /// 展示用名称（队列名 / RSS 源名 / 分类名）；默认目录与数据目录为空。
    #[serde(default)]
    pub label: String,
    pub path: String,
}

/// `daemon.diagnostics.probe` 参数。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsProbeParams {
    #[serde(default)]
    pub extra_dirs: Vec<StorageProbeTarget>,
}

/// 存储探测失败的分类（由 IO 错误种类归并，决定 UI 给出的处理建议）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum StorageProbeFailure {
    /// 无权限（含 macOS 隐私授权 / TCC 拒绝、ACL、属主不符）。
    PermissionDenied,
    /// 只读文件系统 / 只读挂载。
    ReadOnly,
    /// 磁盘或配额已满。
    NoSpace,
    /// 路径及其所有上级目录都不存在（如未挂载的移动硬盘 / 网络盘）。
    Missing,
    /// 路径（或最近的已存在上级）不是目录。
    NotDirectory,
    /// 探测在时限内未完成（常见于失联的网络挂载）。
    Timeout,
    /// 其它 IO 错误或读回内容不一致。
    Other,
}

/// 单个目录的动态写入探测结果。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageProbeDto {
    pub role: StorageProbeRole,
    #[serde(default)]
    pub label: String,
    pub path: String,
    /// 目标目录已存在；不存在时在最近的已存在上级目录上探测（首次下载时会自动创建）。
    pub exists: bool,
    /// 实际执行写入探测的目录；找不到可用上级时为空。
    #[serde(default)]
    pub probed_dir: String,
    /// 失败的步骤（`create` / `write` / `sync` / `read` / `rename` / `remove` / `stat`）；通过时为空。
    #[serde(default)]
    pub failed_step: String,
    /// 通过时为 `None`。
    #[serde(default)]
    pub failure: Option<StorageProbeFailure>,
    /// 原始错误描述；通过时为空。
    #[serde(default)]
    pub error: String,
    /// 探测目录所在卷的可用空间；无法获取时为 `None`。
    #[serde(default)]
    pub available_bytes: Option<u64>,
    /// 失败时的系统错误码（`EACCES`=13 / `EPERM`=1 / Windows `ERROR_ACCESS_DENIED`=5 …）；
    /// 同为「无权限」时据此区分属主 / ACL 问题与 macOS 隐私授权（TCC）拒绝。
    #[serde(default)]
    pub os_error: Option<i32>,
}

/// 外部组件（ffmpeg / ffprobe / yt-dlp）的实际运行探测结果。只报告已解析到路径的组件。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentProbeDto {
    /// `ffmpeg` / `ffprobe` / `yt-dlp`。
    pub name: String,
    pub path: String,
    /// 版本输出首行；失败时为空。
    #[serde(default)]
    pub output: String,
    /// 启动被拒（`permissionDenied`）等失败的根因描述；可运行时为空。
    #[serde(default)]
    pub error: String,
    /// 启动被系统拒绝（无执行权限、noexec 挂载、隔离属性 / 安全软件拦截）。
    #[serde(default)]
    pub permission_denied: bool,
    /// 生效路径位于 daemon 数据目录内（托管安装），daemon 可就地修复其执行权限。
    #[serde(default)]
    pub managed: bool,
}

/// `daemon.diagnostics.fixComponent` 参数：把托管组件的执行权限还给当前用户。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ComponentRepairParams {
    /// [`ComponentProbeDto::name`]（`ffmpeg` / `ffprobe` / `yt-dlp`）。
    pub name: String,
}

/// `daemon.diagnostics.probe` 结果。
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagnosticsProbeResult {
    pub storage: Vec<StorageProbeDto>,
    pub components: Vec<ComponentProbeDto>,
}

// ---------------------------------------------------------------------------
// Webhook 任务事件推送（免费自托管）
// ---------------------------------------------------------------------------

/// 一条投递记录（`GET /api/v1/webhooks/deliveries` 列表项）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct WebhookDeliveryDto {
    pub delivery_id: String,
    /// Unix 毫秒。
    pub timestamp_ms: i64,
    /// 事件 wire 名（`task.completed` 等）。
    pub event: String,
    pub endpoint_id: String,
    pub endpoint_name: String,
    pub url: String,
    /// 请求头摘录，每行 `K: V`；鉴权类值已掩码。
    pub request_headers: String,
    pub request_body: String,
    /// HTTP 状态码；0 = 未拿到响应。
    pub status_code: i32,
    pub response_body: String,
    pub latency_ms: i64,
    pub attempts: i32,
    pub success: bool,
    pub error: String,
}

/// 服务预设元数据（`GET /api/v1/webhooks/deliveries` 一并返回）——Web 端
/// 「实时载荷预览」的模板来源，客户端只做占位符替换，不复制模板内容。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct WebhookPresetDto {
    pub id: String,
    pub label: String,
    pub url_placeholder: String,
    pub default_template: String,
    pub content_type: String,
}

/// 投递日志 + 预设目录（`GET /api/v1/webhooks/deliveries`）。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct WebhookDeliveriesResponse {
    /// 新的在前，最多 [`crate::WEBHOOK_DELIVERY_LIMIT`] 条（引擎落盘环形缓冲，重启回灌）。
    pub deliveries: Vec<WebhookDeliveryDto>,
    pub presets: Vec<WebhookPresetDto>,
    /// 可用占位符清单（`{task.fileName}` 等）。
    pub variables: Vec<String>,
}

/// 测试投递请求（`POST /api/v1/webhooks/test`）。
///
/// 直接内嵌端点草稿（**无需先保存**），schema 同 `webhook.endpoints` 数组元素。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct WebhookTestRequest {
    #[serde(flatten)]
    #[cfg_attr(feature = "openapi", schema(value_type = Object))]
    pub endpoint: serde_json::Value,
}

/// 测试投递结果。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct WebhookTestResponse {
    pub success: bool,
    /// HTTP 状态码；0 = 未拿到响应。
    pub status_code: i32,
    pub latency_ms: i64,
    /// 成功时为空。
    pub error: String,
}

/// `POST /api/v1/webhooks/simulate` 的回执。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct WebhookSimulateResponse {
    /// 按订阅规则投出去的端点数。0 = 没有端点订阅 `task.completed`，
    /// 前端该直说而不是干等投递记录。
    pub dispatched: i32,
}

/// `daemon.throttle.set` 参数：纯内存临时限速上限（不持久化、不触发云同步）。
///
/// 两个字段均为 `None` 时清除本连接施加的临时上限；任一字段为 `Some(v)` 且 `v > 0` 时，
/// 生效限速取 `min(常规限速, v)`（常规限速为 0 表示不限，直接取 `v`）。
#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct ThrottleOverrideParams {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download_limit_bytes: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_limit_bytes: Option<u64>,
}
