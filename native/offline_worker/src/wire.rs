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
    /// 正在运行的可执行文件的 sha256（小写十六进制）；服务端据此判断节点是否已经是目标发布包，
    /// 登记版本号与二进制内版本号不一致时不会反复下发同一个升级。读不出来时缺省。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub binary_sha256: Option<&'a str>,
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
    /// 全部 node_api 域名（健康的在前，down 的在最后）；非空且与本地不同就整体替换。
    #[serde(default)]
    pub api_hosts: Vec<String>,
    /// 服务端要这个节点代为探测的交付域名。
    #[serde(default)]
    pub domain_probes: Vec<DomainProbeTask>,
}

/// 交付域名探测任务：对 `url` 发一次 `Range: bytes=0-(expect_bytes-1)` 的 GET。
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DomainProbeTask {
    pub domain_id: String,
    pub url: String,
    pub expect_bytes: u64,
}

/// 单个域名的探测结果。
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DomainProbeResult {
    pub domain_id: String,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status_code: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ttfb_ms: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mbps: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Debug, Serialize)]
pub struct DomainProbeResultRequest<'a> {
    pub results: &'a [DomainProbeResult],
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
    /// 该文件已经在服务端落定：不下载、不上传、也不进 `complete`。
    #[serde(default)]
    pub done: bool,
    /// 服务端为该文件定的分片大小；缺省时按 [`crate::parts::part_bytes`] 计算。
    #[serde(default)]
    pub part_bytes: Option<u64>,
    /// 首次登记时节点上报的来源校验器（`etag:<强 ETag>` / `lm:<Last-Modified>`）；续租时与探测结果核对，
    /// 不一致说明来源内容变了。缺省 = 登记时来源没有校验器（或服务端没存），不核对。
    #[serde(default)]
    pub validator: Option<String>,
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
    /// HTTP 来源的校验器（`etag:<强 ETag>` / `lm:<Last-Modified>`，不超过 [`MAX_VALIDATOR_CHARS`] 个字符）；
    /// 来源没有校验器 / BT 时不带。服务端只在首次登记时保存，续租下发给下一个节点核对。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub validator: Option<String>,
}

/// 校验器字符串长度上限（服务端同值，超过的不保存）。
pub const MAX_VALIDATOR_CHARS: usize = 256;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PartEntry {
    pub idx: u32,
    pub number: u32,
    pub etag: String,
    pub size: u64,
    /// 成功那次 PUT 的实际耗时（毫秒），服务端据此算上传吞吐。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub elapsed_ms: Option<u64>,
    /// 该分片在成功之前失败的 PUT 次数。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub failures: Option<u32>,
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
    /// 取到种子元数据后 info 字典的 `private` 标志(BEP 27)。服务端据此决定该 infohash 的内容能否
    /// 秒传给只提交 magnet 的请求方;不知道(HTTP 来源 / 元数据未到)时不带。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub private: Option<bool>,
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

/// `complete` 里的一个文件：只有序号与大小。内容哈希由服务端在收尾时从对象存储整读后自己算，节点不上报。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CompleteFile {
    pub idx: u32,
    pub size: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CompleteRequest<'a> {
    pub task_id: &'a str,
    pub lease_epoch: i64,
    pub files: &'a [CompleteFile],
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
            private: None,
        };
        let json = serde_json::to_string(&request).unwrap();
        assert_eq!(json, r#"{"taskId":"t","leaseEpoch":2,"bytesDone":5}"#);
    }

    #[test]
    fn progress_request_carries_private_flag() {
        let request = ProgressRequest {
            task_id: "t",
            lease_epoch: 2,
            bytes_done: 5,
            bytes_total: None,
            files: None,
            parts: None,
            private: Some(true),
        };
        let json = serde_json::to_string(&request).unwrap();
        assert_eq!(
            json,
            r#"{"taskId":"t","leaseEpoch":2,"bytesDone":5,"private":true}"#
        );
    }

    #[test]
    fn heartbeat_response_accepts_null_upgrade() {
        let resp: HeartbeatResponse =
            serde_json::from_str(r#"{"state":"draining","upgrade":null}"#).unwrap();
        assert_eq!(resp.state, NodeDirective::Draining);
        assert!(resp.upgrade.is_none());
    }
}

#[cfg(test)]
mod contract_tests {
    use super::*;

    #[test]
    fn heartbeat_response_carries_api_hosts_and_domain_probes() {
        let raw = r#"{"state":"ready","upgrade":null,"apiHosts":["a.example","b.example"],
            "domainProbes":[{"domainId":"d1","url":"https://cdn.example/x","expectBytes":1048576}]}"#;
        let resp: HeartbeatResponse = serde_json::from_str(raw).unwrap();
        assert_eq!(resp.api_hosts, vec!["a.example", "b.example"]);
        assert_eq!(
            resp.domain_probes,
            vec![DomainProbeTask {
                domain_id: "d1".to_owned(),
                url: "https://cdn.example/x".to_owned(),
                expect_bytes: 1_048_576,
            }]
        );
        let bare: HeartbeatResponse = serde_json::from_str(r#"{"state":"ready"}"#).unwrap();
        assert!(bare.api_hosts.is_empty() && bare.domain_probes.is_empty());
    }

    #[test]
    fn leased_file_reads_done_and_part_bytes() {
        let raw = r#"{"idx":3,"path":"a","size":9,"done":true,"partBytes":33554432}"#;
        let file: LeasedFile = serde_json::from_str(raw).unwrap();
        assert!(file.done);
        assert_eq!(file.part_bytes, Some(33_554_432));
        let legacy: LeasedFile = serde_json::from_str(r#"{"idx":0,"path":"a","size":1}"#).unwrap();
        assert!(!legacy.done && legacy.part_bytes.is_none());
    }

    #[test]
    fn leased_file_reads_the_source_validator_and_old_servers_omit_it() {
        let raw = r#"{"idx":0,"path":"a","size":9,"validator":"etag:\"v1\""}"#;
        let file: LeasedFile = serde_json::from_str(raw).unwrap();
        assert_eq!(file.validator.as_deref(), Some("etag:\"v1\""));
        let old: LeasedFile = serde_json::from_str(r#"{"idx":0,"path":"a","size":9}"#).unwrap();
        assert!(old.validator.is_none());
    }

    #[test]
    fn file_entry_carries_the_validator_only_when_there_is_one() {
        let with = FileEntry {
            idx: 0,
            path: "a".to_owned(),
            size: 9,
            validator: Some("lm:Sun, 06 Nov 1994 08:49:37 GMT".to_owned()),
        };
        assert_eq!(
            serde_json::to_value(&with).unwrap(),
            serde_json::json!({"idx":0,"path":"a","size":9,"validator":"lm:Sun, 06 Nov 1994 08:49:37 GMT"})
        );
        let without = FileEntry {
            validator: None,
            ..with
        };
        assert_eq!(
            serde_json::to_value(&without).unwrap(),
            serde_json::json!({"idx":0,"path":"a","size":9})
        );
    }

    #[test]
    fn part_entry_serializes_optional_meter_fields_in_camel_case() {
        let timed = PartEntry {
            idx: 0,
            number: 2,
            etag: "\"e\"".to_owned(),
            size: 5,
            elapsed_ms: Some(1200),
            failures: Some(3),
        };
        assert_eq!(
            serde_json::to_value(&timed).unwrap(),
            serde_json::json!({"idx":0,"number":2,"etag":"\"e\"","size":5,"elapsedMs":1200,"failures":3})
        );
        let bare = PartEntry {
            elapsed_ms: None,
            failures: None,
            ..timed
        };
        let json = serde_json::to_value(&bare).unwrap();
        assert!(json.get("elapsedMs").is_none() && json.get("failures").is_none());
    }

    #[test]
    fn domain_probe_result_omits_absent_fields() {
        let result = DomainProbeResult {
            domain_id: "d1".to_owned(),
            ok: false,
            status_code: Some(403),
            ttfb_ms: None,
            mbps: None,
            error: Some("HTTP 403".to_owned()),
        };
        assert_eq!(
            serde_json::to_value(DomainProbeResultRequest { results: &[result] }).unwrap(),
            serde_json::json!({"results":[{"domainId":"d1","ok":false,"statusCode":403,"error":"HTTP 403"}]})
        );
    }
}
