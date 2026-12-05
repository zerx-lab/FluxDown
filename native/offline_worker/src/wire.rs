//! 节点 API（worker ↔ FluxCloud）的 wire 类型，JSON camelCase。
//!
//! FluxCloud 侧 `cloud/model/worker.rs` 与 `offline/tasks/wire.rs` 持有对应定义，改字段须两侧同步。

use std::collections::BTreeMap;
use std::fmt;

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

/// 本节点宣告的可选能力：
/// - `sourceRequest` = 能把租约里的取源请求上下文（Cookie / UA / Referer / 自定义头 / 表单 POST）原样带给来源。
///   服务端只把带请求上下文的任务租给宣告了它的节点；
/// - `trackPair` = 能取视频 + 音频分轨（租约里 `source.audioUrl` 非空，文件 idx 0 = 视频、idx 1 = 音频）。
///   服务端只把带 `audioUrl` 的任务租给宣告了它的节点；
/// - `contentMatch` = 懂内容匹配：登记带 `evidence` / `torrentInfo`、回答取样挑战、执行 `progress` 应答里的
///   文件指令（`hold` / `sample` / `skip`），`parts/sign` 遇 409 `file_done` 按该文件 `skip` 处理。
///   服务端只对宣告了它的节点下发 `files` 指令。
pub const NODE_FEATURES: &[&str] = &["sourceRequest", "trackPair", "contentMatch"];

/// `reach` 探测：只验证本区域出口能否连上来源源站，不取数据、不带任何请求上下文。
pub const PROBE_REACH: &str = "reach";

#[derive(Clone, Debug, Serialize)]
pub struct LeaseRequest {
    pub free: u32,
    /// 节点能力（见 [`NODE_FEATURES`]）；旧服务端不认识该字段，会忽略它。
    pub features: &'static [&'static str],
}

impl LeaseRequest {
    /// 宣告 [`NODE_FEATURES`] 的租约请求。
    #[must_use]
    pub const fn new(free: u32) -> Self {
        Self {
            free,
            features: NODE_FEATURES,
        }
    }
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
    /// 视频 + 音频分轨来源的音频地址（仅 fetch 模式的 HTTP 来源）：与 `url`（视频）共用同一个取源请求上下文。
    /// 旧服务端不下发。
    #[serde(default)]
    pub audio_url: Option<String>,
    /// 取源请求上下文（仅 fetch 模式的 HTTP 来源；probe 模式永不带）。旧服务端不下发。
    #[serde(default)]
    pub request: Option<SourceRequest>,
}

/// 租约里的取源请求上下文：方法、请求头（Cookie / User-Agent / Referer / 自定义头 / Authorization）与表单 POST 请求体。
///
/// 值都是凭据：`Debug` 只输出头名与请求体长度，永远不带值。
#[derive(Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceRequest {
    /// 缺省 = `GET`；只可能是 `GET` / `POST`。
    #[serde(default)]
    pub method: Option<String>,
    #[serde(default)]
    pub headers: BTreeMap<String, String>,
    #[serde(default)]
    pub body: Option<SourceBody>,
}

/// 请求体：标准 base64，解码后 1..=65536 字节。
#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceBody {
    #[serde(default)]
    pub content_type: Option<String>,
    pub base64: String,
}

impl fmt::Debug for SourceRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SourceRequest")
            .field("method", &self.method)
            .field("headers", &self.headers.keys().collect::<Vec<_>>())
            .field("body", &self.body)
            .finish()
    }
}

impl fmt::Debug for SourceBody {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SourceBody")
            .field("has_content_type", &self.content_type.is_some())
            .field("base64_len", &self.base64.len())
            .finish()
    }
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
    /// `true` = `files` 不是已登记的清单，只列出服务端在建任务时就已匹配落定的文件（只对宣告了 `contentMatch`
    /// 的节点、只在 BT 任务上出现）：节点按未登记任务登记完整清单，这些文件不选、不取、不进 `complete`。
    #[serde(default)]
    pub partial_files: bool,
    /// 探测方式（仅 probe 模式）：[`PROBE_REACH`] = 可达探测；缺省或其它值 = 既有的吞吐探测。
    #[serde(default)]
    pub probe: Option<String>,
}

impl LeasedTask {
    /// 是不是可达探测（只 `HEAD` 来源源站根，不取数据）。
    #[must_use]
    pub fn is_reach_probe(&self) -> bool {
        self.mode == TaskMode::Probe && self.probe.as_deref() == Some(PROBE_REACH)
    }
}

#[derive(Clone, Debug, Deserialize)]
pub struct LeaseResponse {
    #[serde(default)]
    pub tasks: Vec<LeasedTask>,
}

/// 来源摘要的算法（`alg` 取值 `sha-256` | `md5` | `sha1`）；`sha-512` 等其它算法节点直接丢弃。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum DigestAlg {
    #[serde(rename = "sha-256")]
    Sha256,
    #[serde(rename = "md5")]
    Md5,
    #[serde(rename = "sha1")]
    Sha1,
}

/// 来源声明的一条摘要：`value` 小写 hex；`weak` = 由 ETag 形似 md5 猜出（不是来源明说的摘要）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct DigestEntry {
    pub alg: DigestAlg,
    pub value: String,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub weak: bool,
}

/// 内容匹配的证据（仅 HTTP）：节点上报的摘要只是候选查询键，命中必须由服务端取样比对对象字节验证。
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct Evidence {
    /// 探测请求 `Range: bytes=0-` 得到 206 且 `Content-Range` 总长等于文件体积：来源支持取样。
    pub ranges: bool,
    /// 至多 [`MAX_DIGESTS`] 条。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub digests: Vec<DigestEntry>,
}

impl Evidence {
    /// 没有任何证据：登记时不带 `evidence`。
    #[must_use]
    pub fn is_empty(&self) -> bool {
        !self.ranges && self.digests.is_empty()
    }
}

/// 单个文件上报的摘要条数上限。
pub const MAX_DIGESTS: usize = 8;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct FileEntry {
    pub idx: u32,
    pub path: String,
    pub size: u64,
    /// HTTP 来源的校验器（`etag:<强 ETag>` / `lm:<Last-Modified>`，不超过 [`MAX_VALIDATOR_CHARS`] 个字符）；
    /// 来源没有校验器 / BT 时不带。服务端只在首次登记时保存，续租下发给下一个节点核对。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub validator: Option<String>,
    /// 内容匹配证据（仅 HTTP、且为空时不带）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub evidence: Option<Evidence>,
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
    /// magnet 来源与首次登记文件清单同一个请求带上的 info 字典原始字节（标准 base64）；原始字节超过
    /// [`MAX_TORRENT_INFO_BYTES`] 不带，种子文件来源不带。服务端重算 SHA-1 与 infohash 相符才收。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub torrent_info: Option<&'a str>,
    /// 取样挑战的回答。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub samples: Option<&'a [SampleAnswer]>,
}

/// 随登记上报的 info 字典原始字节上限（服务端同值）。
pub const MAX_TORRENT_INFO_BYTES: usize = 3 * 1024 * 1024;

/// 服务端对一个文件的指令动作；未知动作（新服务端的新取值）按 `go` 处理。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DirectiveAction {
    /// 等：还不能取正文（BT v1 分片校验排队 / 进行中）。
    Hold,
    /// 取样：按 `challenge` 读来源里的区间，回答各区间的 sha256。
    Sample,
    /// 已在服务端落定 / 内容匹配命中：停止该文件的一切工作，不进 `complete`。
    Skip,
    /// 照常取（缺省，也是未知动作的归宿）。
    #[serde(other)]
    Go,
}

/// 取样挑战：`ranges` 的每项是 `[偏移, 长度]`。
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct SampleChallenge {
    pub nonce: String,
    #[serde(default)]
    pub ranges: Vec<[u64; 2]>,
}

/// 一条文件指令。服务端只列非默认的文件，未列出的文件 = `go`。
#[derive(Clone, Debug, PartialEq, Eq, Deserialize)]
pub struct FileDirective {
    pub idx: u32,
    pub action: DirectiveAction,
    #[serde(default)]
    pub challenge: Option<SampleChallenge>,
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProgressResponse {
    #[serde(default)]
    pub canceled: bool,
    #[serde(default)]
    pub lease_secs: u32,
    /// 本任务当前全部非默认的文件指令（只对宣告了 `contentMatch` 的节点下发）；每次应答都是完整清单。
    #[serde(default)]
    pub files: Vec<FileDirective>,
    /// 有 `hold` / `sample` 指令时给出的建议下一次 `progress` 间隔（毫秒）。
    #[serde(default)]
    pub poll_ms: Option<u64>,
}

/// 一个文件的取样回答：`sha256` 的个数等于挑战的区间个数（小写 hex）；`ok = false` = 来源不支持 /
/// `If-Range` 不符 / 出错（服务端按未命中）。
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SampleAnswer {
    pub idx: u32,
    pub nonce: String,
    pub ok: bool,
    pub sha256: Vec<String>,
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
    /// 网络失败类别（`dns | refused | timeout | reset | tls | unreachable | connect`）：仅 `source_unreachable`
    /// 失败带；旧服务端不认识该字段，会忽略它。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub net: Option<&'a str>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProbeResultRequest<'a> {
    pub task_id: &'a str,
    pub lease_epoch: i64,
    pub ok: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mbps: Option<f64>,
    /// 可达探测：从发出请求到收到响应头的毫秒数；吞吐探测不带。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rtt_ms: Option<u64>,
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
            "source":{"kind":"torrent","torrentBase64":"AAAA"},
            "files":[{"idx":1,"path":"pack/b.bin","size":5,"done":true}],"partialFiles":true}]}"#;
        let lease: LeaseResponse = serde_json::from_str(raw).unwrap();
        assert_eq!(lease.tasks.len(), 2);
        assert_eq!(lease.tasks[0].files[0].done_parts, vec![1, 2]);
        assert_eq!(lease.tasks[1].mode, TaskMode::Probe);
        assert!(!lease.tasks[0].partial_files);
        assert!(lease.tasks[1].partial_files && lease.tasks[1].files[0].done);
        assert_eq!(lease.tasks[1].source.kind, SourceKind::Torrent);
        assert!(lease.tasks[0].source.request.is_none() && lease.tasks[0].probe.is_none());
    }

    #[test]
    fn lease_request_always_declares_the_source_request_feature() {
        assert_eq!(
            serde_json::to_value(LeaseRequest::new(3)).unwrap(),
            serde_json::json!({"free": 3, "features": ["sourceRequest", "trackPair", "contentMatch"]})
        );
    }

    #[test]
    fn leased_task_reads_the_source_request_and_probe_kind() {
        let raw = r#"{"tasks":[
            {"taskId":"t1","leaseEpoch":1,"leaseSecs":90,"mode":"fetch","name":"",
             "source":{"kind":"http","url":"https://e.test/a","request":{
                "method":"POST","headers":{"Cookie":"sid=1","X-Token":"t"},
                "body":{"contentType":"application/x-www-form-urlencoded","base64":"YT0x"}}}},
            {"taskId":"t2","leaseEpoch":1,"leaseSecs":90,"mode":"probe","name":"","probe":"reach",
             "source":{"kind":"http","url":"https://e.test/a"}},
            {"taskId":"t3","leaseEpoch":1,"leaseSecs":90,"mode":"probe","name":"","probe":"anything-else",
             "source":{"kind":"http","url":"https://e.test/a"}},
            {"taskId":"t4","leaseEpoch":1,"leaseSecs":90,"mode":"fetch","name":"",
             "source":{"kind":"http","url":"https://e.test/a","request":{}}}]}"#;
        let lease: LeaseResponse = serde_json::from_str(raw).unwrap();
        let request = lease.tasks[0].source.request.as_ref().unwrap();
        assert_eq!(request.method.as_deref(), Some("POST"));
        assert_eq!(request.headers["Cookie"], "sid=1");
        assert_eq!(request.headers["X-Token"], "t");
        let body = request.body.as_ref().unwrap();
        assert_eq!(
            body.content_type.as_deref(),
            Some("application/x-www-form-urlencoded")
        );
        assert_eq!(body.base64, "YT0x");
        assert!(lease.tasks[1].is_reach_probe());
        assert!(
            !lease.tasks[2].is_reach_probe(),
            "未知的 probe 值按吞吐探测"
        );
        assert!(lease.tasks[2].probe.is_some());
        let empty = lease.tasks[3].source.request.as_ref().unwrap();
        assert!(empty.method.is_none() && empty.headers.is_empty() && empty.body.is_none());
    }

    #[test]
    fn source_request_debug_prints_header_names_but_never_values() {
        let request = SourceRequest {
            method: Some("POST".to_owned()),
            headers: BTreeMap::from([("Cookie".to_owned(), "sid=SECRET".to_owned())]),
            body: Some(SourceBody {
                content_type: None,
                base64: "U0VDUkVU".to_owned(),
            }),
        };
        let text = format!("{request:?}");
        assert!(text.contains("Cookie"), "{text}");
        assert!(
            !text.contains("SECRET") && !text.contains("U0VDUkVU"),
            "{text}"
        );
    }

    #[test]
    fn probe_result_request_carries_rtt_only_when_measured() {
        let reach = ProbeResultRequest {
            task_id: "t",
            lease_epoch: 1,
            ok: true,
            mbps: None,
            rtt_ms: Some(42),
            error: None,
        };
        assert_eq!(
            serde_json::to_value(reach).unwrap(),
            serde_json::json!({"taskId": "t", "leaseEpoch": 1, "ok": true, "rttMs": 42})
        );
        let speed = ProbeResultRequest {
            task_id: "t",
            lease_epoch: 1,
            ok: true,
            mbps: Some(8.5),
            rtt_ms: None,
            error: None,
        };
        let json = serde_json::to_value(speed).unwrap();
        assert_eq!(json["mbps"], 8.5);
        assert!(json.get("rttMs").is_none());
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
            torrent_info: None,
            samples: None,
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
            torrent_info: None,
            samples: None,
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
            evidence: None,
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

    #[test]
    fn fail_request_carries_the_net_class_only_when_there_is_one() {
        let unreachable = FailRequest {
            task_id: "t1",
            lease_epoch: 2,
            code: "source_unreachable",
            message: "云端节点无法连接下载源",
            retryable: true,
            net: Some("tls"),
        };
        assert_eq!(
            serde_json::to_value(&unreachable).unwrap(),
            serde_json::json!({
                "taskId": "t1",
                "leaseEpoch": 2,
                "code": "source_unreachable",
                "message": "云端节点无法连接下载源",
                "retryable": true,
                "net": "tls",
            })
        );
        let plain = FailRequest {
            code: "fetch_failed",
            net: None,
            ..unreachable
        };
        assert!(serde_json::to_value(&plain).unwrap().get("net").is_none());
    }

    #[test]
    fn leased_source_reads_the_audio_url_and_old_servers_omit_it() {
        let raw =
            r#"{"kind":"http","url":"https://e.test/v.mp4","audioUrl":"https://e.test/a.m4a"}"#;
        let source: TaskSource = serde_json::from_str(raw).unwrap();
        assert_eq!(source.audio_url.as_deref(), Some("https://e.test/a.m4a"));
        let old: TaskSource =
            serde_json::from_str(r#"{"kind":"http","url":"https://e.test/v.mp4"}"#).unwrap();
        assert!(old.audio_url.is_none());
        assert!(NODE_FEATURES.contains(&"trackPair"));
    }

    #[test]
    fn evidence_serializes_in_the_contract_shape_and_is_omitted_when_empty() {
        let entry = FileEntry {
            idx: 0,
            path: "a.bin".to_owned(),
            size: 123,
            validator: Some("etag:\"x\"".to_owned()),
            evidence: Some(Evidence {
                ranges: true,
                digests: vec![
                    DigestEntry {
                        alg: DigestAlg::Sha256,
                        value: "ab".repeat(32),
                        weak: false,
                    },
                    DigestEntry {
                        alg: DigestAlg::Md5,
                        value: "cd".repeat(16),
                        weak: true,
                    },
                ],
            }),
        };
        assert_eq!(
            serde_json::to_value(&entry).unwrap(),
            serde_json::json!({
                "idx": 0, "path": "a.bin", "size": 123, "validator": "etag:\"x\"",
                "evidence": {"ranges": true, "digests": [
                    {"alg": "sha-256", "value": "ab".repeat(32)},
                    {"alg": "md5", "value": "cd".repeat(16), "weak": true},
                ]}
            })
        );
        let ranges_only = Evidence {
            ranges: true,
            digests: Vec::new(),
        };
        assert_eq!(
            serde_json::to_value(&ranges_only).unwrap(),
            serde_json::json!({"ranges": true})
        );
        assert!(Evidence::default().is_empty() && !ranges_only.is_empty());
    }

    #[test]
    fn progress_response_reads_directives_and_unknown_actions_mean_go() {
        let raw = r#"{"canceled":false,"leaseSecs":90,"files":[
            {"idx":0,"action":"hold"},
            {"idx":1,"action":"sample","challenge":{"nonce":"n1","ranges":[[0,262144],[123456,65536]]}},
            {"idx":2,"action":"skip"},
            {"idx":3,"action":"teleport"}],"pollMs":1000}"#;
        let response: ProgressResponse = serde_json::from_str(raw).unwrap();
        assert_eq!(response.poll_ms, Some(1000));
        let actions: Vec<_> = response.files.iter().map(|file| file.action).collect();
        assert_eq!(
            actions,
            [
                DirectiveAction::Hold,
                DirectiveAction::Sample,
                DirectiveAction::Skip,
                DirectiveAction::Go
            ]
        );
        let challenge = response.files[1].challenge.as_ref().unwrap();
        assert_eq!(challenge.nonce, "n1");
        assert_eq!(challenge.ranges, vec![[0, 262_144], [123_456, 65_536]]);
        // 旧服务端 / 没有指令的应答：全部照常取。
        let plain: ProgressResponse = serde_json::from_str(r#"{"canceled":true}"#).unwrap();
        assert!(plain.canceled && plain.files.is_empty() && plain.poll_ms.is_none());
    }

    #[test]
    fn progress_request_carries_torrent_info_and_samples() {
        let answers = [SampleAnswer {
            idx: 0,
            nonce: "n1".to_owned(),
            ok: true,
            sha256: vec!["ab".repeat(32)],
        }];
        let request = ProgressRequest {
            task_id: "t",
            lease_epoch: 2,
            bytes_done: 0,
            bytes_total: None,
            files: None,
            parts: None,
            private: None,
            torrent_info: Some("ZDQ6"),
            samples: Some(&answers),
        };
        assert_eq!(
            serde_json::to_value(&request).unwrap(),
            serde_json::json!({
                "taskId": "t", "leaseEpoch": 2, "bytesDone": 0, "torrentInfo": "ZDQ6",
                "samples": [{"idx": 0, "nonce": "n1", "ok": true, "sha256": ["ab".repeat(32)]}]
            })
        );
    }

    #[test]
    fn lease_request_declares_content_match() {
        assert!(NODE_FEATURES.contains(&"contentMatch"));
    }
}
