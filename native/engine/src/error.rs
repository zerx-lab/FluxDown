//! 下载与数据库错误类型，以及面向用户的错误链文案。

use std::error::Error as StdError;
use thiserror::Error;

#[derive(Error, Debug)]
pub enum DbError {
    #[error("database error: {0}")]
    Sqlx(#[from] sqlx::Error),
    #[error("unsupported database url: {0}")]
    UnsupportedUrl(String),
    #[error("database I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("engine writer lease is already held: {0}")]
    WriterLeaseHeld(String),
    #[error(
        "an older version stored the database at {found}, but it cannot be migrated safely; \
         quit every FluxDown process, then copy it to {expected}"
    )]
    MisplacedDatabase { expected: String, found: String },
    #[error("invalid stored configuration: {0}")]
    InvalidConfig(String),
    #[error("invalid task activity query: {0}")]
    InvalidActivityQuery(&'static str),
}

// Stored in error_message and used to suppress automatic retries for existing
// tasks. Do not change this prefix without migrating those persisted messages.
pub(crate) const RANGE_RESTART_FAILED_PREFIX: &str =
    "full GET fallback failed; partial download kept, resume manually: ";

#[derive(Error, Debug)]
pub enum RangeRejection {
    #[error("{0}")]
    Http(reqwest::StatusCode),
    #[error("{0}")]
    Other(String),
}

#[derive(Error, Debug)]
pub enum DownloadError {
    #[error("request failed: {0}")]
    Request(#[from] reqwest::Error),
    #[error("io error: {0}")]
    Io(#[from] std::io::Error),
    /// eD2K 写本地文件失败。与对端连接的 [`Self::Io`] 区分：换源无法解决。
    #[error("io error: {0}")]
    LocalFile(#[source] std::io::Error),
    #[error("db error: {0}")]
    Db(#[from] DbError),
    #[error("cancelled")]
    Cancelled,
    /// 用户在选择窗里取消了文件选择：任务转为暂停，不是失败。
    #[cfg(feature = "bt")]
    #[error("file selection cancelled")]
    SelectionCancelled,
    /// 种子已由另一任务管理：占位任务应删除，不是失败。
    #[cfg(feature = "bt")]
    #[error("duplicate torrent: already managed by task {owner_id}")]
    DuplicateTorrent { owner_id: String },
    #[error("{}", POST_ONLY_RESUME_MESSAGE)]
    BrowserRequestRequired,
    /// 盘重新接入后文件编号变了，内容又没能证明它仍是这段录制：删除任务时保留文件。
    #[error(
        "cannot confirm that {} is still this recording; remove only the task record to keep the file",
        .0.display()
    )]
    RecordingUnconfirmed(std::path::PathBuf),
    #[error("checksum mismatch: {0}")]
    ChecksumMismatch(String),
    /// Server does not honour `Range` requests — returned the enclosed HTTP
    /// status (e.g. `200 OK`) instead of `206 Partial Content`.
    /// Multi-segment assembly is impossible; the caller should fall back to
    /// single-stream mode.
    #[error("server does not support Range requests (returned {0} instead of 206 Partial Content)")]
    RangeNotSupported(RangeRejection),
    /// Retrying ignored Range requests exhausted all workers, but a durable
    /// multi-segment checkpoint must not be discarded to try a full GET.
    #[error(
        "server ignored the remaining Range requests; configured Range window prevents a full GET; partial download kept"
    )]
    RangeResumeRejected { total_bytes: i64 },
    #[error("{prefix}{0}", prefix = RANGE_RESTART_FAILED_PREFIX)]
    RangeRestartFailed(#[source] Box<DownloadError>),
    /// 服务器在 probe 与分段/续传请求之间【更换了文件】：Range 响应的强
    /// validator（ETag）与已落盘版本不一致，或 Last-Modified 不一致且响应
    /// `Content-Range` 总大小与已知总大小【也】不一致（分段路径下起点还须
    /// 不一致）——见 [`crate::http_exchange::validator_mismatch_is_fatal`]。
    /// 与 [`RangeNotSupported`] 严格区分：后者是服务器根本不支持 Range；本
    /// 变体意味着旧数据已不能与当前响应拼接，必须清空临时文件后重新下载。
    /// 文件变化与服务器 Range 能力无关，因此绝不记录主机单连接缓存。仅
    /// Last-Modified 不同但总大小（及分段起点）一致时视为跨 CDN edge 的
    /// 时钟/格式差异，不触发本变体，改为记录一条警告后继续。
    #[error("file changed on server during download (validator mismatch, server returned {0})")]
    VersionChanged(String),
    /// 整文件与对端提供的内容对不上，对端的分段已归零：只用源站补齐即可，其余进度有效。
    #[error("peer data does not match the origin file")]
    PeerContentRejected { total_bytes: i64 },
    #[error("{}", UNVERIFIED_SOURCE_ERROR)]
    UnverifiedSource,
    /// 服务器对 `Range: bytes=X-Y` 请求回了 `206 Partial Content`，但响应的
    /// `Content-Range` 起点与我们请求的偏移【不一致】（或整体缺失且请求非从 0
    /// 起）——典型于劣质 CDN（如 123 盘免费下载节点）在签名 URL 失效/超配额时，
    /// 对任意 Range 请求都回 206 却实际返回【从 byte 0 的全量流】。若不拦截，
    /// seek 到段偏移写入的却是文件开头字节 → 各段字节数写满区间（骗过末尾仅校验
    /// 字节数量的完整性检查），但内容整体错位 → 完整大小的损坏文件（无 checksum
    /// 时无从察觉）。与 [`RangeNotSupported`]（非 206）、[`VersionChanged`]（validator
    /// 不匹配的 200）严格区分：本变体是【206 但区间错位】，重试只会拿到同样的错位
    /// 响应，故调用方应立即回退单流（单流全量请求不带 Range，服务器"忽略 Range 返
    /// 全量"的行为对单流反而正确，能下到完整文件），【绝不】记录主机单连接缓存，
    /// 也【绝不】当瞬时错误退避重试。
    #[error(
        "server returned a misaligned Range response (206 but Content-Range does not match the requested offset: {0})"
    )]
    RangeMisaligned(String),
    /// 多段下载时，服务器在 206 响应的 `Content-Range: bytes X-Y/<total>` 里【自报的
    /// 真实总大小】明显【大于】本次规划的总大小。典型成因（BUG-HTTP-HINT-UNDERSIZED）：
    /// 浏览器扩展在 `<video>` Range 流式播放一段【仍在渐进上传】的视频时，抓到的是
    /// 【当时的部分大小】并作为 `hint_file_size` 传入；hint 模式为保护一次性签名 URL 而
    /// 跳过 probe，把这个偏小的 hint 当作权威总大小，多段只请求 `[0, hint)` → 拿满即
    /// 完成 → 落盘的是完整文件的【前缀】（静默截断，无 checksum 时无从察觉）。
    ///
    /// 与 [`RangeMisaligned`]（206 但区间【错位】、数据错位）严格区分：本变体区间
    /// 【对齐】、已下字节【正确】，只是规划的总量偏小。携带值为服务器自报的真实总
    /// 大小。coordinator 捕获后【就地扩容】（延长预分配 + 追加尾段，已下数据零丢弃，
    /// 见 `segment_coordinator` 的 `MAX_SIZE_EXPANSIONS`）；仅当扩容配额耗尽（文件
    /// 持续增长/病态分母膨胀）或扩容无法执行时才冒泡到 `run_download_inner`，以
    /// status=4 显式终止——DB 段行与临时文件保留，重试时 resume 重新 probe 续下。
    /// 绝不记录主机单连接缓存（与 Range 能力无关），也绝不当瞬时错误退避重试
    /// （重试只会拿到同样的分母）。
    #[error("server reports a larger true size than planned (Content-Range total: {0})")]
    TrueSizeLarger(i64),
    /// 多 CDN 节点池中【单个钉定节点】的可归因失败（连接失败/超时/停滞/
    /// 跨节点 validator 不一致/HTTP 拒绝）。由 worker 在钉定租约上翻译产生
    /// （见 `cdn::is_node_attributable`），coordinator 按 retryable 语义把段
    /// 回收重派（下一次租约自然避开被降权/踢除的节点），【绝不】把单节点
    /// 的问题升级为任务失败。SYS（系统 DNS）节点的错误不经翻译，语义与
    /// 现状完全一致——故本变体永不成为任务的 final_error。
    #[error("cdn node failed: {0}")]
    CdnNodeFailed(String),
    #[error("ed2k error: {0}")]
    Ed2k(String),
    /// ED2K 协议完整性违规：hashset 投毒 / 块 MD4 不匹配 / SENDINGPART 越界 /
    /// 未请求数据 / 区间碎片超限。与 [`DownloadError::Ed2k`]（纯网络类）区分，
    /// 调度层据此把违规 peer 拉黑（贯穿整个下载调用），而非仅退避。
    #[error("ed2k integrity violation: {0}")]
    Ed2kIntegrity(String),
    /// URL 仅因 `.m3u8`/`.m3u` 扩展名被 [`crate::url_kind::is_hls_url`]
    /// 判定为 HLS，但拉取到的内容根本不是合法 M3U8 播放列表——典型场景是
    /// WebDAV/网盘把普通文本文件（曲目列表等）恰好命名为 `.m3u8`。
    /// 与其它变体不同：该错误只可能在 HLS 下载器**拉取并解析 playlist**这
    /// 一最早阶段产生，此时尚未创建任何临时文件、写入任何字节——调度层
    /// （`download_manager::do_start_task` / `do_resume_task`）捕获后不落
    /// 终态失败，而是把任务原样交给普通 HTTP 下载器按字面文件保存。
    #[error("not an HLS playlist: {0}")]
    NotAnHlsPlaylist(String),
    /// 插件拦截器要求中止任务（`fail` 返回值或 `onFailure: "fail"` 的出错，见
    /// [`crate::intercept_port::InterceptAbort`]）。重试不会改变插件的决定：段级 / 请求级
    /// 重试遇到它都直接上抛。
    #[error("{0}")]
    PluginAbort(String),
    /// A successful HTTP response returned a page instead of the requested file.
    /// This is a response-format mismatch, not a transport failure.
    #[error("{0}")]
    UnexpectedHtml(String),
    #[error("HTTP status {status}: {context}; retained direct-track checkpoint")]
    TrackProbeRejected {
        status: reqwest::StatusCode,
        context: &'static str,
    },
    #[error("{0}")]
    Other(String),
}

/// 由浏览器 POST 请求发起的任务在引擎重启后被恢复 / 重试时的错误文案：请求体不落库、
/// 内存副本已随进程消失，无法重放，改发 GET 必然被拒（或下到错误内容）。客户端按全文
/// 匹配本地化，改动须同步各端。
pub const POST_ONLY_RESUME_MESSAGE: &str = "This task was started by a browser POST request and cannot be resumed; start it again from the browser";

/// 由浏览器本地链接（`blob:` / `data:`）发起的代管任务无法由下载引擎恢复 / 重试时的错误文案。
/// 客户端按全文匹配本地化（GPUI / Web / Android / iOS 镜像同一字符串），改动须同步各端。
pub const BROWSER_ONLY_RESUME_MESSAGE: &str = "This task was started from a browser-only link (blob:/data:) and cannot be resumed; start it again from the browser";

/// Walk the std::error::Error source chain and return a " → cause1 → cause2" suffix string.
/// Returns an empty string when there is no source, so it can be appended directly to a message.
pub(crate) fn format_error_chain(mut src: Option<&dyn StdError>) -> String {
    let mut s = String::new();
    while let Some(cause) = src {
        s.push_str(" → ");
        s.push_str(&cause.to_string());
        src = cause.source();
    }
    s
}

/// 错误文本 + 完整 source 链。reqwest 的 Display 只有「error sending request
/// for url (…)」，真正的 connection refused / timed out 在 source 里；传输层
/// 错误分类必须带上链，否则建连失败恒匹配不到。
pub(crate) fn download_error_chain_text(e: &DownloadError) -> String {
    format!("{e}{}", format_error_chain(StdError::source(e)))
}

pub(crate) const UNVERIFIED_SOURCE_ERROR: &str = "download address changed; the existing partial file was kept because the new source could not be verified";
