//! 下载 worker 的输入参数与进度帧。

use crate::db::Db;
use crate::error::DownloadError;
use crate::events::EventSink;
use crate::request_spec::RequestSpec;
use crate::speed_limiter::SpeedLimiter;
use reqwest::Client;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::Ordering;
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::SendError;
#[cfg(feature = "bt")]
use tokio::sync::mpsc::error::TrySendError;
use tokio_util::sync::CancellationToken;

/// 进度帧来自哪里。
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum FrameSource {
    /// 不属于任何一轮运行（重置基线、未登记就失败、独立调用下载入口）。总是接受。
    #[default]
    Unbound,
    /// 某一轮运行的 worker 及其子任务。
    Run(u64),
    /// 该轮运行的终态帧，由 actor 收尾时发出。之后同一轮及更早的帧作废。
    RunEnd(u64),
    /// 任务已删除：任何一轮迟到的帧都作废。
    Deleted,
}

/// 进度通道的发送端。绑定来源后，经它（及其克隆）发出的帧都带该来源。
#[derive(Clone, Debug)]
pub struct ProgressSender {
    tx: mpsc::Sender<ProgressUpdate>,
    source: FrameSource,
}

impl ProgressSender {
    /// 同一通道、绑定到 `source` 的发送端。
    pub(crate) fn bound(&self, source: FrameSource) -> Self {
        Self {
            tx: self.tx.clone(),
            source,
        }
    }

    /// 发送一帧。
    ///
    /// # Errors
    /// 接收方已退出；该帧被丢弃。
    pub async fn send(&self, mut frame: ProgressUpdate) -> Result<(), SendError<()>> {
        frame.source = self.source;
        self.tx.send(frame).await.map_err(|_| SendError(()))
    }

    /// 尽力发送一帧：通道已满或接收方已退出时丢弃，不等待。
    ///
    /// # Errors
    /// 该帧未送出。
    #[cfg(feature = "bt")]
    pub(crate) fn try_send(&self, mut frame: ProgressUpdate) -> Result<(), TrySendError<()>> {
        frame.source = self.source;
        self.tx.try_send(frame).map_err(|error| match error {
            TrySendError::Full(_) => TrySendError::Full(()),
            TrySendError::Closed(_) => TrySendError::Closed(()),
        })
    }

    #[cfg(test)]
    pub(crate) fn channel(&self) -> &mpsc::Sender<ProgressUpdate> {
        &self.tx
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.tx.is_closed()
    }
}

impl From<mpsc::Sender<ProgressUpdate>> for ProgressSender {
    fn from(tx: mpsc::Sender<ProgressUpdate>) -> Self {
        Self {
            tx,
            source: FrameSource::Unbound,
        }
    }
}

pub struct FileInfo {
    pub file_name: String,
    /// `file_name` 的来源：只有 Content-Disposition（含 URL 查询里的 CD）才是权威名，
    /// 作为响应命名证据落库供完成期精修引擎推断的名字。
    pub name_source: crate::naming::NameSource,
    pub(crate) html_attachment: bool,
    pub total_bytes: i64,
    pub supports_range: bool,
    /// MIME content type from the server (e.g. "text/html", "application/octet-stream").
    /// Empty when the probe phase was skipped (hint_file_size > 0).
    pub content_type: String,
    /// ETag header value from the server (e.g. `"abc123"` or `W/"abc123"`).
    /// Used by multi-segment downloads to verify all connections fetch the same
    /// file version.  Empty when the server did not provide an ETag.
    pub etag: String,
    /// Last-Modified header value from the server (RFC 7232 §2.2).
    /// Used together with `etag` for file-identity verification across segments.
    /// Empty when the server did not provide Last-Modified.
    pub last_modified: String,
    /// `true` when the server's probe response included a `Content-Encoding`
    /// other than `identity` (e.g. gzip, br, deflate).  Because reqwest is
    /// built WITHOUT gzip/brotli/deflate Cargo features, the compressed bytes
    /// would be written raw to disk, corrupting the file.  Callers should
    /// treat this as a warning and avoid multi-segment downloads.
    #[allow(dead_code)]
    pub content_encoding_compressed: bool,
}

#[derive(Default)]
pub struct ProgressUpdate {
    pub task_id: String,
    /// 由 [`ProgressSender`] 在发送时填写。
    pub source: FrameSource,
    /// Observed active reads and byte-range geometry; absent when not sampled.
    pub runtime: Option<crate::model::TaskRuntime>,
    /// Cache `runtime` for the next terminal frame without publishing a status.
    pub cache_runtime_only: bool,
    pub downloaded_bytes: i64,
    /// Restored/truncated counter before body reads. Unlike an ordinary lower
    /// progress sample, this explicitly resets host traffic measurement.
    pub download_baseline: Option<i64>,
    /// 本次运行从网络读到的 body 字节累计（单调，含随后被重试丢弃的部分）。
    /// `Some` 时测速与宿主流量统计都以它为准，`downloaded_bytes` 只表示进度：
    /// 先整段缓冲、再按序写盘的协议（HLS）落盘计数只能按段跳变，拿它测速会锯齿。
    pub transfer_bytes: Option<i64>,
    /// Final sample before switching back to measuring traffic from written bytes.
    pub end_transfer_measurement: bool,
    /// Speculative replacement progress is visible but must never be persisted.
    pub staged_download: bool,
    pub total_bytes: i64,
    pub status: i32,
    pub error_message: String,
    /// Non-empty when publishing an initial or newly resolved file name.
    pub file_name: String,
    /// Non-empty when HTTP reuse completes at an already published location.
    pub save_dir: String,
    /// Per-segment progress info (for IDM-style visualization).
    /// `None` for single-thread downloads; `Some(vec)` for multi-segment.
    pub segment_details: Option<Vec<SegmentProgressInfo>>,
    /// BT 数据下载完成标记：`stats.finished` 时刻（piece 全部下完，但校验
    /// 与 staging→save_dir 搬移尚未完成、任务未进终态）置 `true` 一次。
    /// `progress_reporter` 据此立即发 `EngineEvent::BtDataFinished`（按
    /// task_id 去重），对应 aria2 `onBtDownloadComplete` 通知语义。
    pub bt_data_finished: bool,
    /// 已上传字节数（BT 做种）。仅 BT 任务有意义，默认 0。
    pub uploaded_bytes: i64,
    /// Seeding status: 0=none, 1=active seeding, 2=ratio reached,
    /// 3=time reached, 4=user stopped, 5=task deleted, 6=session released,
    /// 7=inactive time reached, 8=queued for a seeding slot.
    pub seeding_status: i32,
    /// BT 做种状态的辅助说明（如停止原因）。无错误/未做种时为空。
    pub seeding_message: String,
    /// 累计做种秒数（发帧时刻；排队/暂停不计）。仅 BT 做种帧非零。
    pub seeding_time_secs: i64,
    /// 非空 = 批量删除通知（其余字段无意义）：reporter 清理这些任务的内部状态，
    /// 并按入队顺序发出一条 `EngineEvent::TasksDeleted`。
    pub deleted_tasks: Vec<String>,
}

/// Snapshot of a single segment's progress, sent from downloader to progress_reporter.
#[derive(Clone)]
pub struct SegmentProgressInfo {
    pub index: i32,
    /// None denotes geometry without a transport-level activity observation.
    pub active: Option<bool>,
    pub start_byte: i64,
    pub end_byte: i64,
    pub downloaded_bytes: i64,
}

pub struct DownloadParams {
    pub task_id: String,
    pub url: String,
    pub save_dir: String,
    pub file_name: String,
    pub segment_count: i32,
    /// When `true`, skip file-name dedup — the file on disk belongs to *this*
    /// task and should be reused, not treated as a naming collision.
    pub is_resume: bool,
    pub db: Db,
    pub client: Client,
    pub progress_tx: ProgressSender,
    pub cancel_token: CancellationToken,
    /// Global speed limiter — shared across all concurrent downloads.
    pub speed_limiter: SpeedLimiter,
    /// 引擎事件接收端(进度/分段拆分等)——由宿主注入。
    pub sink: std::sync::Arc<dyn EventSink>,
    /// Browser cookies for authenticated downloads (e.g. GitHub private repos).
    /// Format: "name1=val1; name2=val2"
    ///
    /// **冗余字段**：值与 `spec.cookies` 始终保持一致——保留是为了让"不感知
    /// RequestSpec"的旧调用路径继续工作。新增代码请优先读 `spec.cookies`。
    pub cookies: String,
    /// HTTP Referer header value captured by the browser extension.
    /// Empty = do not send Referer (manually added downloads).
    ///
    /// **冗余字段**：与 `spec.referrer` 同步。
    pub referrer: String,
    /// File size hint from the browser extension (bytes). 0 = unknown.
    /// When > 0, the probe phase (HEAD + Range:0-0) is skipped entirely.
    /// This prevents one-time CDN URLs from being "consumed" by probe requests.
    pub hint_file_size: i64,
    /// 该任务的 Range 能力是否已被验证（probe 确认过、resolver 插件担保
    /// `rangeSupported`、或此前任一 206/Accept-Ranges 证据，持久化于
    /// tasks.range_verified）。
    /// 非 hint 的 fresh 任务恒 true（probe 会实测）；hint 任务（hint_file_size
    /// != 0）fresh 时由 manager 决定：浏览器扩展 hint → false（保守），插件
    /// rangeSupported 担保 → true（直接多段）。resume 时由 download_manager
    /// 从 DB 读取——`false` 表示该任务源自 hint 且从未拿到 Range 支持证据，
    /// resume 须延续「首连接 plain GET」保守启动，绝不发
    /// bounded Range（配额型端点会被作废 token）。
    pub range_verified: bool,
    /// Proxy configuration — used by FTP downloader for SOCKS/HTTP CONNECT tunneling.
    /// HTTP downloads use the proxy via the `client` field (already configured).
    pub proxy_config: crate::proxy_config::ProxyConfig,
    /// HLS/DASH 画质选择:需要宿主介入决策时通过此 trait 发起等待。
    /// 非 HLS/DASH 下载(HTTP/FTP/BT)也必须提供(可用 `NoopSelection`)。
    pub selector: std::sync::Arc<dyn crate::selection::HostSelection>,
    /// Checksum spec for post-download integrity verification.
    /// Format: "algo=hexhash", e.g. "sha-256=abc123..." or "md5=d41d8c...".
    /// Empty = skip verification.
    pub checksum: String,
    /// 浏览器扩展捕获的额外 HTTP 请求头（如 Authorization）。
    /// 在发起 HTTP 请求时附加到请求头中。
    ///
    /// **冗余字段**：与 `spec.extra_headers` 同步。
    pub extra_headers: std::collections::HashMap<String, String>,
    /// 完整 HTTP 请求事务规格——method + cookies + referrer + headers + body。
    ///
    /// 这是请求构造的**单一权威来源**。`build_request(&client, &url, method, &spec)`
    /// 用此重建浏览器看到的请求，而不是用 GET 重发 URL。修复 form-POST、
    /// 一次性签名 URL 等"URL 之外的输入决定响应"的下载场景。
    pub spec: RequestSpec,
    /// 音频轨 URL（离散轨对下载，DASH 音视频分离场景）。
    ///
    /// `Some` 时表示这是一对分离的音视频轨：`url` 为视频轨、此字段为音频轨，
    /// 引擎分别下载后用 ffmpeg mux 合并为单文件。不依赖 `.mpd` manifest。
    /// `None` 时为普通单 URL 下载。
    pub audio_url: Option<String>,
    /// Auto 模式（segment_count==0）下的最大连接数上限，用于裁剪 segment_advisor
    /// 的推荐值：`effective = min(advisor, auto_max_connections)`。<=0 视为不限
    /// （回退 advisor 原值）。用户显式指定 segment_count 时本字段不参与。
    pub auto_max_connections: i32,
    /// 下载完成后是否把文件修改时间设为服务器提供的原始时间（config
    /// `use_server_time`）：HTTP 取 `Last-Modified`，FTP 取 `MDTM`，音视频轨对取
    /// 轨道探测响应的 `Last-Modified`；HLS/DASH 分片流、BT、eD2k 无服务器文件时间。
    /// 服务器未提供、解析失败或写入失败时保留本地完成时间，绝不影响下载结果。
    pub use_server_time: bool,
    /// 覆盖旧文件的授权（manager 注入）：全局 overwrite → `Any`；逐任务
    /// 「覆盖」答复 → `Only(询问时的文件名)`；其余 `Never`。授权时，起名/
    /// 终名冲突若**仅**来自磁盘上已存在的最终文件，则保留原名并在 finalize
    /// 时删除旧文件后占名；`.fdownloading` 临时文件、并发任务预订（reserved）
    /// 与 avoid 集合仍按编号改名，绝不覆盖其他任务的在途/产物。
    pub overwrite: crate::file_exists::OverwritePolicy,
    /// 段行布局属主令牌（= manager 的 spawn generation）。多段路径起飞时
    /// 写入 `tasks.segments_epoch`，worker 段进度写入以它作存在性守卫——
    /// 快速 pause→resume 后旧 spawn 迟到的写入全类失效（含段 0），杜绝
    /// "迟到写落到重建后段行"的静默空洞。单流路径不使用。
    pub spawn_gen: i64,
    /// mux（DASH/轨对）使用的 ffmpeg 路径，由 manager 经
    /// `components::resolve_ffmpeg` 解析注入（manual → managed → system）。
    /// `None` = 未解析到，dash 下载器回退 `Command::new("ffmpeg")` 走 PATH。
    pub ffmpeg_path: Option<std::path::PathBuf>,
    /// 多 CDN 节点聚合的任务级输入（manager 按全局设置与任务上下文折算，
    /// 见 [`crate::cdn::CdnTaskInput`]）。`enabled == false`（默认）时多段
    /// 路径构造单节点池，行为与现状逐字节一致。
    pub cdn: crate::cdn::CdnTaskInput,
    /// `ProxyMode::Auto` 任务的多路径上下文（起飞路径 + 备选路径及其先验），
    /// 由 manager 构造（见 [`crate::auto_proxy::AutoProxyCtx`]）。`None` =
    /// 非 Auto 模式 / 无候选代理 / 一次性 failover 链路 / 忽略 TLS 错误——
    /// 单路径，多段路径零行为变化。
    pub auto_proxy: Option<std::sync::Arc<crate::auto_proxy::AutoProxyCtx>>,
    /// 多网卡聚合的任务级输入（全局开关打开时由 manager 构造，见
    /// [`crate::multi_nic::MultiNicInput`]）。`None` = 功能关闭，多段路径零
    /// 行为变化。
    pub multi_nic: Option<std::sync::Arc<crate::multi_nic::MultiNicInput>>,
    /// 对端数据源（见 [`crate::peer_source`]）。`None` = 宿主未装配，或任务的出口、
    /// 来源不适合使用对端；只有多段 HTTP 下载读取它。
    pub peer_source: Option<std::sync::Arc<dyn crate::peer_source::PeerSource>>,
    /// 无人值守任务（`tasks.unattended`，RSS/免打扰接管创建）：HLS/DASH
    /// 画质选择跳过 `HostSelection` 弹窗，直接取最高码率（与超时默认值
    /// 一致）。仅 HLS/DASH 路径读取；BT 文件选择在创建时已落库，不经此。
    pub unattended: bool,
    /// 启动序幕已为本次 fresh 启动跑过的完整探测结果（见 [`PreprobedInfo`]）。
    /// `Some(Ok)` 时 `run_download_inner` 直接采用而不再探测；`Some(Err)` 是序幕
    /// 探测（已含完整重试 / 自适应阶梯）的最终失败，下载器直接上报而不再重跑一遍
    /// 同样的阶梯（否则永久性失败要等两倍时间）；`None`（hint / 续传 / 序幕未探测
    /// 或被取消 / 非 HTTP 协议）时下载器自己探测。
    pub preprobed: Option<Result<PreprobedInfo, DownloadError>>,
    /// 本任务的插件拦截器（无匹配插件时为 [`crate::intercept::noop`]）。
    pub interceptor: std::sync::Arc<dyn crate::intercept_port::TaskInterceptor>,
    /// 本次运行的连接数硬上限（插件 `maxConnections`）；0 = 不限。
    pub connection_cap: i32,
    /// 只读网络信息与有效 UA（插件上下文用）。
    pub run_meta: crate::intercept_port::RunMeta,
}

impl DownloadParams {
    /// 用 `spec` 回填 `cookies` / `referrer` / `extra_headers` 三个冗余字段。
    pub fn sync_request_mirrors(&mut self) {
        self.cookies.clone_from(&self.spec.cookies);
        self.referrer.clone_from(&self.spec.referrer);
        self.extra_headers.clone_from(&self.spec.extra_headers);
    }
}

/// 启动序幕（`download_manager::finalize_start_file_name`）用与下载相同的 client / spec
/// 跑完 [`resolve_file_info_held`] 后交给下载器的结果：序幕据此命名，
/// 下载器据此跳过自己的第二轮探测。仅在序幕与 `run_download` 之间即时传递，不跨暂停 / 续传保留。
pub struct PreprobedInfo {
    pub info: FileInfo,
    /// 探测靠请求头自适应才通过时的适配后 spec；序幕已落库，下载器只需沿用。
    pub adapted: Option<RequestSpec>,
    /// 单请求探测（[`resolve_file_info_held`]）保留下来的响应：已读完响应头、
    /// 已读的文件头随响应保留，随后成为第一条数据连接（见 [`DownloadSpec::take_held_response`]）。
    /// `None` = 探测走的是 HEAD ∥ Range 路径或响应已不可用。
    pub held: Option<reqwest::Response>,
}

/// 探测请求的形态（自适应阶梯共用）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ProbeKind {
    /// HEAD ∥ `Range: bytes=0-0`，响应只读头。
    HeadAndRange,
    /// 单个与数据下载同规格的请求（GET 类 plain GET / 非 GET 原 method + body），响应保留给
    /// 数据下载。
    Held,
}

/// 起飞路径探测的进展信号：探测阶梯（[`adapt_probe_request`]）每轮失败后
/// 上报一次。断在传输层 → 竞速立即放出备选路径；拿到服务器应答（HTTP 层
/// 失败，阶梯会换请求头重试）→ 链路可达，撤销错峰计时，不再因「慢」竞速。
#[derive(Default)]
pub(crate) struct PathSignal {
    pub(crate) notify: tokio::sync::Notify,
    pub(crate) answered: AtomicBool,
    pub(crate) transport_failed: AtomicBool,
}

impl PathSignal {
    /// 记录一轮探测失败的类别并唤醒竞速。
    pub(crate) fn observe(&self, error: &DownloadError) {
        if crate::net_failure::classify_download_error(error).is_some() {
            self.transport_failed.store(true, Ordering::Release);
        } else {
            self.answered.store(true, Ordering::Release);
        }
        self.notify.notify_one();
    }
}
