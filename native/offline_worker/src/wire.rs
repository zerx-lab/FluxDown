//! 节点 API（worker ↔ FluxCloud）的 wire 类型，JSON camelCase。
//!
//! FluxCloud 侧 `cloud/model/worker.rs` 与 `offline/*` 持有对应定义，改字段须两侧同步。

use serde::{Deserialize, Serialize};

/// 节点 API 路径前缀；签名串里的 path 以它开头。
pub const NODE_API_PREFIX: &str = "/api/v1/offline-node/";

/// 元数据加固模式的 token 获取方式：`PUT {metadata_base}{path}`，请求头 `ttl_header: ttl_secs`，
/// 响应体即 token；之后访问元数据时带请求头 `token_header: token`。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TokenFetch {
    pub path: String,
    pub ttl_header: String,
    pub ttl_secs: u32,
    pub token_header: String,
}

/// 抢占回收通知：每 `interval_secs` 秒 GET `{metadata_base}{path}`；HTTP 200 且响应体非空即视为
/// 即将回收（响应体为回收时间，原样上报）；404 表示未被回收。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpotNotice {
    pub path: String,
    pub interval_secs: u32,
}

/// worker 的厂商环境描述；worker 不内置任何厂商常量。
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct WorkerCloudProfile {
    /// 元数据服务根地址（如 `http://100.100.100.200`），不带结尾 `/`。
    pub metadata_base: String,
    #[serde(default)]
    pub metadata_token: Option<TokenFetch>,
    /// 实例 ID 的元数据路径（`GET {metadata_base}{path}`，响应体即实例 ID）。
    pub instance_id_path: String,
    #[serde(default)]
    pub spot_notice: Option<SpotNotice>,
    /// 连接期校验在核心拒绝清单之外额外拒绝的网段（CIDR）。
    #[serde(default)]
    pub deny_extra: Vec<String>,
    /// 连接期校验例外放行的网段（CIDR）：只对 worker 自身的控制 / 上传流量生效。
    #[serde(default)]
    pub allow_platform: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct JoinRequest<'a> {
    pub token: &'a str,
    pub instance_id: &'a str,
    pub pubkey: &'a str,
    pub arch: &'a str,
    pub worker_version: &'a str,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct JoinResponse {
    pub node_id: String,
    pub profile: WorkerCloudProfile,
    pub heartbeat_secs: u32,
    pub api_hosts: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HeartbeatRequest<'a> {
    pub active_tasks: u32,
    pub slots: u32,
    pub rx_bytes: u64,
    pub tx_bytes: u64,
    pub disk_free_bytes: u64,
    pub worker_version: &'a str,
}

/// 服务端对节点的状态指令。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NodeDirective {
    Ready,
    /// 不再 lease 新任务，做完手头任务。
    Draining,
    /// 立即停止、不再请求。
    Terminate,
}

/// 服务端下发的自升级目标。
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpgradeOffer {
    pub version: String,
    pub url: String,
    /// 文件原始字节的 sha256（小写十六进制）。
    pub sha256: String,
    /// 对文件原始字节的 ed25519 签名（标准 base64）。
    pub signature: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HeartbeatResponse {
    pub state: NodeDirective,
    #[serde(default)]
    pub upgrade: Option<UpgradeOffer>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpotNoticeRequest<'a> {
    pub termination_time: &'a str,
}

#[derive(Clone, Debug, Serialize)]
pub struct LeaseRequest {
    pub free: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskMode {
    Fetch,
    Probe,
}

#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SourceKind {
    Http,
    Magnet,
    Torrent,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskSource {
    pub kind: SourceKind,
    #[serde(default)]
    pub url: Option<String>,
    #[serde(default)]
    pub torrent_base64: Option<String>,
}

/// 续传用的已登记文件。
#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeasedFile {
    pub idx: u32,
    pub path: String,
    pub size: u64,
    #[serde(default)]
    pub upload_id: Option<String>,
    #[serde(default)]
    pub done_parts: Vec<u32>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeasedTask {
    pub task_id: String,
    pub lease_epoch: i64,
    pub lease_secs: u32,
    pub mode: TaskMode,
    #[serde(default)]
    pub name: String,
    pub source: TaskSource,
    #[serde(default)]
    pub files: Vec<LeasedFile>,
}

#[derive(Clone, Debug, Deserialize)]
pub struct LeaseResponse {
    #[serde(default)]
    pub tasks: Vec<LeasedTask>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FileEntry {
    pub idx: u32,
    pub path: String,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PartEntry {
    pub idx: u32,
    pub number: u32,
    pub etag: String,
    pub size: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressRequest<'a> {
    pub task_id: &'a str,
    pub lease_epoch: i64,
    pub bytes_done: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bytes_total: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub files: Option<&'a [FileEntry]>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parts: Option<&'a [PartEntry]>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressResponse {
    #[serde(default)]
    pub canceled: bool,
    #[serde(default)]
    pub lease_secs: u32,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SignPartsRequest<'a> {
    pub task_id: &'a str,
    pub lease_epoch: i64,
    pub idx: u32,
    pub parts: &'a [u32],
}

#[derive(Clone, Debug, Deserialize)]
pub struct SignedPart {
    pub number: u32,
    pub url: String,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignPartsResponse {
    #[serde(default)]
    pub upload_id: String,
    pub urls: Vec<SignedPart>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FileDigest {
    pub idx: u32,
    pub sha256: String,
    pub size: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompleteRequest<'a> {
    pub task_id: &'a str,
    pub lease_epoch: i64,
    pub files: &'a [FileDigest],
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FailRequest<'a> {
    pub task_id: &'a str,
    pub lease_epoch: i64,
    pub code: &'a str,
    pub message: &'a str,
    pub retryable: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeResultRequest<'a> {
    pub task_id: &'a str,
    pub lease_epoch: i64,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mbps: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<&'a str>,
}

/// 无内容的响应（`{}`）。
#[derive(Clone, Debug, Default, Deserialize)]
pub struct Empty {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leased_task_parses_contract_shape() {
        let raw = r#"{"tasks":[{"taskId":"t1","leaseEpoch":3,"leaseSecs":90,"mode":"fetch",
            "name":"a.bin","source":{"kind":"http","url":"https://e.test/a.bin"},
            "files":[{"idx":0,"path":"a.bin","size":10,"uploadId":"u","doneParts":[1,2]}]},
            {"taskId":"t2","leaseEpoch":1,"leaseSecs":90,"mode":"probe","name":"",
            "source":{"kind":"torrent","torrentBase64":"AAAA"}}]}"#;
        let lease: LeaseResponse = serde_json::from_str(raw).unwrap();
        assert_eq!(lease.tasks.len(), 2);
        assert_eq!(lease.tasks[0].files[0].done_parts, vec![1, 2]);
        assert_eq!(lease.tasks[1].mode, TaskMode::Probe);
        assert!(lease.tasks[1].files.is_empty());
        assert_eq!(lease.tasks[1].source.kind, SourceKind::Torrent);
    }

    #[test]
    fn progress_request_omits_absent_sections() {
        let request = ProgressRequest {
            task_id: "t",
            lease_epoch: 2,
            bytes_done: 5,
            bytes_total: None,
            files: None,
            parts: None,
        };
        let json = serde_json::to_string(&request).unwrap();
        assert_eq!(json, r#"{"taskId":"t","leaseEpoch":2,"bytesDone":5}"#);
    }

    #[test]
    fn heartbeat_response_accepts_null_upgrade() {
        let resp: HeartbeatResponse =
            serde_json::from_str(r#"{"state":"draining","upgrade":null}"#).unwrap();
        assert_eq!(resp.state, NodeDirective::Draining);
        assert!(resp.upgrade.is_none());
    }
}
