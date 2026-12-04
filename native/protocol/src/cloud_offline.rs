//! FluxCloud 离线下载的 wire 契约（`agent.offline.*`）。
//!
//! 离线任务在 FluxCloud 的服务器池里取源，成品存进云端存储；客户端只经 agent 建任务、看进度、
//! 删除，并把完成的文件「取回」到本机。取回 = agent 向 FluxCloud 签发短期下载地址（约 15 分钟），
//! 交 daemon 建本机 HTTP 任务（一次取回多个文件时建成一个任务组，组根 = 任务文件夹），并在本机
//! 记住「本机任务 → 云端任务文件」的对应关系；地址过期或交付域名故障导致本机任务失败时，agent
//! 自动换发新地址后续传，客户端不接触签名地址。
//!
//! 全部方法需要登录。未登录时 `quota` / `list` 不发云请求，返回 `signedIn: false`；其余方法
//! 返回 `ErrorReason::SessionExpired`。

use serde::{Deserialize, Serialize};

use crate::error::ErrorReason;

/// 离线任务的来源种类。
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum OfflineSourceKind {
    Http,
    Magnet,
    Torrent,
    /// 对端发送了本端不认识的种类。
    #[serde(other)]
    Unknown,
}

/// 离线任务的来源。新建时 `http` / `magnet` 给 `url`，`torrent` 给 `torrentBase64`（种子文件
/// 原始字节的标准 base64，解码后不超过 4 MiB）；任务视图里只回显 `url`（种子来源为空）。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct OfflineSourceDto {
    pub kind: OfflineSourceKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub torrent_base64: Option<String>,
}

/// 离线任务阶段。
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub enum OfflinePhase {
    /// 排队等待离线节点。
    Queued,
    /// 正在判定从哪个区域取源。
    Probing,
    /// 离线节点正在下载。
    Fetching,
    /// 离线节点正在把文件上传到云端存储。
    Uploading,
    /// 云端正在校验与归档。
    Finalizing,
    /// 已完成，可取回。
    Done,
    Failed,
    Canceled,
    /// 对端发送了本端不认识的阶段（按进行中展示）。
    #[serde(other)]
    Unknown,
}

impl OfflinePhase {
    /// 任务已结束（完成 / 失败 / 取消），状态不再变化。
    pub fn is_terminal(self) -> bool {
        matches!(self, Self::Done | Self::Failed | Self::Canceled)
    }
}

/// 离线任务失败原因：`code` 为云端稳定错误码（客户端按码本地化），`message` 为云端给出的
/// 用户可读说明（不含节点内部信息，未知码时展示）。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct OfflineTaskErrorDto {
    pub code: String,
    #[serde(default)]
    pub message: String,
}

/// 离线任务中的一个文件。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct OfflineFileDto {
    /// 任务内文件序号。
    pub idx: u32,
    /// 任务内相对路径（`/` 分隔；来自来源元数据，展示前须按不可信文本处理）。
    pub path: String,
    pub size: u64,
    /// 已归档到云端存储，可取回。
    pub ready: bool,
    /// 已取回到本机且本机任务仍在：对应的本机任务 id。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub local_task_id: Option<String>,
}

/// 一个离线任务。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct OfflineTaskDto {
    pub id: String,
    pub name: String,
    pub source: OfflineSourceDto,
    pub phase: OfflinePhase,
    /// 总字节数；取源前未知。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bytes_total: Option<u64>,
    #[serde(default)]
    pub bytes_done: u64,
    /// 命中云端缓存秒完成。
    #[serde(default)]
    pub cache_hit: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<OfflineTaskErrorDto>,
    /// 文件清单：只有 `agent.offline.get` / `create` 带，列表为空。
    #[serde(default)]
    pub files: Vec<OfflineFileDto>,
    /// 已取回到本机且本机任务仍在的文件数（列表与详情都带）。
    #[serde(default)]
    pub fetched_files: u32,
    /// 云端已登记的文件数（列表与详情都带）；离线节点还没登记文件清单时为 0。大于 1 即多文件
    /// （BT 文件夹）任务，取回时建成本机任务组。
    #[serde(default)]
    pub file_count: u32,
    /// RFC 3339。
    pub created_at: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    /// 云端保留到期时间（完成 / 失败后才有）；到期后任务与文件被清理。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    /// 云端最近一次刷新任务进度的时间（RFC 3339；离线节点每次上报进度都会刷新）。客户端用相邻
    /// 两次的 `bytesDone` / `updatedAt` 估算速度；旧云端不发送。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub updated_at: Option<String>,
}

/// `agent.offline.quota`：本账号的离线下载额度。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct OfflineQuotaDto {
    pub signed_in: bool,
    /// 当前套餐开通了离线下载。
    #[serde(default)]
    pub enabled: bool,
    #[serde(default)]
    pub quota_bytes: u64,
    /// 已占用：未失败、未取消任务的文件体积之和。
    #[serde(default)]
    pub used_bytes: u64,
    /// 完成后在云端保留的天数。
    #[serde(default)]
    pub retention_days: u32,
    /// 同时进行（排队 + 处理中）的任务数上限。
    #[serde(default)]
    pub max_concurrent: u32,
}

/// `agent.offline.list` 参数。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct OfflineListParams {
    /// 上一页的 `nextCursor`；缺省为第一页。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
    /// 页大小（1–100，缺省 20）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// `agent.offline.list`：一页离线任务，最近创建在前。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct OfflineTaskPageDto {
    pub signed_in: bool,
    #[serde(default)]
    pub items: Vec<OfflineTaskDto>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
}

/// `agent.offline.create` 参数。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct OfflineCreateParams {
    pub source: OfflineSourceDto,
    /// 自定义任务名；缺省由来源推导。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// `agent.offline.create` 结果。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct OfflineCreateResultDto {
    pub task: OfflineTaskDto,
    /// `false` = 本账号同一来源已有未结束或未过期的任务，直接返回了它。
    pub created: bool,
}

/// `agent.offline.get` / `agent.offline.delete` 参数。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct OfflineTaskIdParams {
    pub task_id: String,
}

/// `agent.offline.fetch` 参数：把已完成离线任务的文件取回本机。
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct OfflineFetchParams {
    pub task_id: String,
    /// 要取回的文件序号；空 = 全部可取回文件。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub files: Vec<u32>,
    /// 保存目录（宿主上的绝对路径）；缺省 = 下载设置的默认目录。多文件任务在其下以任务名建子目录
    /// 并保留文件的相对目录层级。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub save_dir: Option<String>,
}

/// `agent.offline.fetch` 结果。已取回且本机任务仍在的文件不重复建任务（计入 `existing`），
/// 所以部分失败后再次取回只补齐缺的文件。
#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[cfg_attr(feature = "openapi", derive(utoipa::ToSchema))]
#[serde(rename_all = "camelCase")]
pub struct OfflineFetchResultDto {
    /// 本次新建的本机任务 id。
    pub task_ids: Vec<String>,
    /// 已取回过、本机任务仍在而跳过的文件数。
    #[serde(default)]
    pub existing: u32,
    /// 本次没能建任务的文件数。
    #[serde(default)]
    pub failed: u32,
    /// 第一个失败文件的原因（`failed > 0` 时）。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub failure: Option<ErrorReason>,
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn unknown_phase_and_kind_decode_as_unknown() {
        let task: OfflineTaskDto = serde_json::from_value(serde_json::json!({
            "id": "t1",
            "name": "a.iso",
            "source": {"kind": "ed2k"},
            "phase": "archived",
            "createdAt": "2026-12-03T00:00:00Z"
        }))
        .unwrap();
        assert_eq!(task.phase, OfflinePhase::Unknown);
        assert_eq!(task.source.kind, OfflineSourceKind::Unknown);
        assert!(task.files.is_empty());
        assert!(!task.phase.is_terminal());
    }

    #[test]
    fn create_params_use_camel_case_wire_names() {
        let params = OfflineCreateParams {
            source: OfflineSourceDto {
                kind: OfflineSourceKind::Torrent,
                url: None,
                torrent_base64: Some("ZA==".to_string()),
            },
            name: None,
        };
        assert_eq!(
            serde_json::to_value(params).unwrap(),
            serde_json::json!({"source": {"kind": "torrent", "torrentBase64": "ZA=="}})
        );
    }
}
