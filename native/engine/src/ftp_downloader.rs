//! FTP protocol download engine.
//!
//! Uses suppaftp's **synchronous** FTP API with `tokio::task::spawn_blocking`
//! to avoid async-runtime conflicts (suppaftp async depends on async-std).
//!
//! Architecture:
//! - Single-thread and multi-segment download modes
//! - REST command for breakpoint resume
//! - Each segment opens its own FTP connection (standard parallel FTP approach)
//! - Shared SpeedLimiter, DB persistence, progress reporting
//! - CancellationToken for pause/cancel

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use tokio::fs::{File, OpenOptions};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::db::Db;
use crate::downloader::outcome::WorkerOutcome;
use crate::downloader::{BUF_WRITER_CAPACITY, DB_SAVE_INTERVAL_SECS};
use crate::error::DownloadError;
use crate::events::EventSink;
use crate::job::ProgressSender;
use crate::job::{DownloadParams, FileInfo, ProgressUpdate, SegmentProgressInfo};
use crate::logger::log_info;
use crate::model::{TaskRuntime, TaskSegment};
use crate::naming::{extract_from_url, sanitize_filename};
use crate::path_guard::TEMP_EXT;
use crate::proxy_config::{self, ProxyConfig, host_matches_no_proxy};
use crate::publication::ReusePublication;
use crate::speed_limiter::SpeedLimiter;
use crate::transfer_activity::TransferTracker;

mod cancel;
#[cfg(test)]
mod cancel_tests;

use cancel::{SocketRegistry, interrupt_pair};

pub(crate) mod listing;
pub(crate) use listing::{FtpEntry, entry_parent, list_directory};

fn ftp_runtime(
    task_id: &str,
    total_bytes: i64,
    limit: u32,
    tracker: &TransferTracker,
    segments: &[SegmentProgressInfo],
    sample_sequence: u64,
) -> TaskRuntime {
    TaskRuntime {
        task_id: task_id.to_owned(),
        sampled_at_ms: chrono::Utc::now().timestamp_millis(),
        sample_sequence,
        active_transfers: Some(tracker.active()),
        connected_peers: None,
        parallelism_limit: Some(limit),
        total_bytes,
        segments: segments
            .iter()
            .map(|s| TaskSegment {
                index: s.index,
                start_byte: s.start_byte,
                end_byte: s.end_byte,
                downloaded_bytes: s.downloaded_bytes,
                active: s.active,
            })
            .collect(),
        source_bytes: None,
        recording: None,
        hls_fragments: None,
        ..Default::default()
    }
}
// ---------------------------------------------------------------------------
// FTP URL parsing
// ---------------------------------------------------------------------------

#[derive(Clone)]
pub struct FtpUrl {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub path: String,
}

impl FtpUrl {
    pub(crate) fn file_name(&self) -> String {
        self.path
            .rsplit('/')
            .next()
            .filter(|s| !s.is_empty())
            .map(sanitize_filename)
            .or_else(|| extract_from_url(&format!("ftp://{}{}", self.host, self.path)))
            .unwrap_or_else(|| "download".to_string())
    }
}

pub fn parse_ftp_url(url: &str) -> Result<FtpUrl, DownloadError> {
    let lower = url.to_ascii_lowercase();
    let stripped = if lower.starts_with("ftp://") {
        &url[6..]
    } else {
        return Err(DownloadError::Other("not an FTP URL".to_string()));
    };

    // authority 以第一个 '/' 为界：路径/文件名里的 '@'（如 icon@2x.png）不属于 userinfo。
    // authority 内用 rfind 兼容密码里的裸 '@'（ftp://user:p@ss@host/file）。
    let (authority, path_part) = match stripped.find('/') {
        Some(slash) => (&stripped[..slash], &stripped[slash..]),
        None => (stripped, "/"),
    };
    let (userinfo, hostport) = if let Some(at_pos) = authority.rfind('@') {
        (&authority[..at_pos], &authority[at_pos + 1..])
    } else {
        ("", authority)
    };

    let (username, password) = if userinfo.is_empty() {
        ("anonymous".to_string(), "anonymous@".to_string())
    } else if let Some(colon) = userinfo.find(':') {
        (
            url_decode(&userinfo[..colon]),
            url_decode(&userinfo[colon + 1..]),
        )
    } else {
        (url_decode(userinfo), String::new())
    };
    let path = url_decode(path_part);

    // 解码结果会原样拼进 FTP 命令行；CR/LF/NUL 会切断命令边界，一律拒绝。
    if [&username, &password, &path]
        .iter()
        .any(|s| s.contains(['\r', '\n', '\0']))
    {
        return Err(DownloadError::Other(
            "FTP URL contains control characters".to_string(),
        ));
    }

    let (host, port) = if let Some(colon) = hostport.rfind(':') {
        let port_str = &hostport[colon + 1..];
        match port_str.parse::<u16>() {
            Ok(p) => (hostport[..colon].to_string(), p),
            Err(_) => (hostport.to_string(), 21),
        }
    } else {
        (hostport.to_string(), 21)
    };

    if host.is_empty() {
        return Err(DownloadError::Other("empty FTP host".to_string()));
    }

    Ok(FtpUrl {
        host,
        port,
        username,
        password,
        path,
    })
}

/// 将单个十六进制字符（ASCII）转换为 0..=15 的 nibble 值。
///
/// 仅接受 `0-9` / `a-f` / `A-F`；其它字节返回 `None`。按字节解析可避免对
/// `&str` 做切片，从而消除 `%` 后紧跟多字节 UTF-8 字符时的 char-boundary panic。
fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

pub(crate) fn url_decode(s: &str) -> String {
    let mut result = Vec::new();
    let bytes = s.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        // 命中 `%` 且后面还有两个字节时，按字节解析两位十六进制。
        // 不再用 `&s[i+1..i+3]` 切片，避免切点落在多字节 UTF-8 字符内部时 panic。
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let Some(hi) = hex_nibble(bytes[i + 1])
            && let Some(lo) = hex_nibble(bytes[i + 2])
        {
            result.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        result.push(bytes[i]);
        i += 1;
    }
    // 优先 UTF-8，否则旧式字节打分解码（老旧中文 FTP 服务器常用 GBK），恒成功。
    crate::naming::decode_legacy_bytes(&result, crate::naming::NameHints::default())
}

// ---------------------------------------------------------------------------
// Sync FTP helper: connect + login + binary mode
// ---------------------------------------------------------------------------

use suppaftp::FtpStream;
use suppaftp::types::FileType;

/// Timeout for FTP data-connection reads.  Prevents blocking threads from
/// hanging indefinitely when the server stops sending data (e.g. on cancel).
/// Applied to the data stream TCP socket after `retr_as_stream`.
/// 30 seconds balances between handling slow servers and avoiding indefinite
/// hangs.  Combined with MAX_CONSECUTIVE_TIMEOUTS, the maximum blocking time
/// before error is 30s × 3 = 90s.
const FTP_DATA_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// BUG-FTP-CONTROL-IDLE-421 修复：在调用 finalize_retr_stream 读取 226 响应前，
/// 先给控制连接套接字设置读超时，防止服务器因长传输期间控制连接空闲而发 421
/// 断开后，finalize_retr_stream 永久阻塞等待永不到来的响应。
/// 60 秒足够覆盖正常的 226 延迟，同时保证控制连接掉线时表现为可重试错误而非
/// 无限挂起。
const FTP_CONTROL_READ_TIMEOUT: Duration = Duration::from_secs(60);

fn set_control_timeouts(tcp: &std::net::TcpStream) -> std::io::Result<()> {
    tcp.set_read_timeout(Some(FTP_CONTROL_READ_TIMEOUT))?;
    tcp.set_write_timeout(Some(FTP_CONTROL_READ_TIMEOUT))?;
    Ok(())
}

/// Connect to an FTP server, optionally through a proxy.
///
/// Proxy modes:
/// - `None` / `ProxyMode::None` → direct connection
/// - SOCKS4/SOCKS5 → tunnel control connection through SOCKS proxy, also sets
///   `passive_stream_builder` so data connections go through the same proxy
/// - HTTP/HTTPS → tunnel via HTTP CONNECT (control only; data connections
///   in passive mode also go through HTTP CONNECT)
fn ftp_connect_sync_with_proxy(
    ftp_url: &FtpUrl,
    proxy: Option<&ProxyConfig>,
    sockets: &SocketRegistry,
) -> Result<FtpStream, DownloadError> {
    ftp_connect_sync(ftp_url, proxy, false, sockets)
}

/// 本次连接是否经代理隧道（命中 no_proxy 的主机直连，不算）。
fn connects_via_proxy(ftp_url: &FtpUrl, proxy: Option<&ProxyConfig>) -> bool {
    proxy
        .map(|p| {
            p.is_active()
                && !p.host.is_empty()
                && p.port > 0
                && !host_matches_no_proxy(&ftp_url.host, &p.no_proxy_list)
        })
        .unwrap_or(false)
}

/// [`ftp_connect_sync_with_proxy`] 的完整版：`prefer_epsv` 让直连的数据通道从
/// 一开始就走 EPSV（IPv6 控制连接本就强制 EPSV；代理路径不受影响）。
fn ftp_connect_sync(
    ftp_url: &FtpUrl,
    proxy: Option<&ProxyConfig>,
    prefer_epsv: bool,
    sockets: &SocketRegistry,
) -> Result<FtpStream, DownloadError> {
    sockets.ensure_active()?;
    let timeout = Duration::from_secs(30);

    // 与 HTTP 路径一致：命中 no_proxy 的主机直连。
    let should_proxy = connects_via_proxy(ftp_url, proxy);

    let default_proxy = ProxyConfig::default();
    let mut stream = if should_proxy {
        let proxy = proxy.unwrap_or(&default_proxy);
        log_info!(
            "[ftp-connect] using {} proxy {}:{} for {}:{}",
            proxy.proxy_type.as_str(),
            proxy.host,
            proxy.port,
            ftp_url.host,
            ftp_url.port,
        );

        // Establish a TCP connection through the proxy
        let tcp = proxy_config::proxy_connect_sync(proxy, &ftp_url.host, ftp_url.port, timeout)?;
        // 代理握手完成后超时会被清除，这里重新设置，保证欢迎语/登录可超时。
        set_control_timeouts(&tcp)?;
        sockets.ensure_active()?;

        // Build FtpStream from the pre-established (proxied) TCP connection
        let mut ftp =
            FtpStream::connect_with_stream(tcp).map_err(|e| ftp_error("FTP connect error", &e))?;

        // Set passive_stream_builder so data connections also go through the proxy.
        // In passive mode, the FTP server tells us the data endpoint address.
        // We need to connect to that address through the proxy too.
        //
        // NAT 容忍：很多 NAT 后的 FTP 服务器在 PASV/EPSV 227 响应里报告的是
        // 私网/不可路由 IP（如 192.168.x.x）。标准客户端的做法是忽略 PASV 报告
        // 的 IP，复用控制连接的主机名，只采用 PASV 报告的端口。经代理隧道时若
        // 直接连服务器自报的 IP，代理往往无法到达，导致数据连接失败。这里改为
        // 复用控制主机 + PASV 端口，对齐标准 NAT 容忍行为。
        let proxy_clone = proxy.clone();
        let control_host = ftp_url.host.clone();
        ftp = ftp.passive_stream_builder(move |data_addr: std::net::SocketAddr| {
            let port = data_addr.port();
            proxy_config::proxy_connect_sync(
                &proxy_clone,
                &control_host,
                port,
                Duration::from_secs(30),
            )
            .map_err(|e| suppaftp::FtpError::ConnectionError(std::io::Error::other(e.to_string())))
        });

        ftp
    } else {
        // Direct connection (no proxy)
        // 依次尝试所有解析出的地址（双栈下首选地址不通时回落到另一族），并在读
        // 220 欢迎语之前就设好控制连接超时，避免静默服务器无限阻塞登录/探测。
        let addrs: Vec<std::net::SocketAddr> = {
            use std::net::ToSocketAddrs;
            (ftp_url.host.as_str(), ftp_url.port)
                .to_socket_addrs()
                .map_err(|e| crate::net_failure::dns_error("DNS resolve error", &e))?
                .collect()
        };
        if addrs.is_empty() {
            return Err(DownloadError::Other(
                "DNS returned no addresses".to_string(),
            ));
        }
        let mut last_err = None;
        let mut tcp = None;
        for sock_addr in addrs {
            sockets.ensure_active()?;
            match std::net::TcpStream::connect_timeout(&sock_addr, timeout) {
                Ok(s) => {
                    tcp = Some(s);
                    break;
                }
                Err(e) => last_err = Some(e),
            }
        }
        let tcp = tcp.ok_or_else(|| {
            last_err.map_or_else(
                || DownloadError::Other("FTP connect error".to_string()),
                |e| crate::net_failure::socket_error("FTP connect error", &e),
            )
        })?;
        set_control_timeouts(&tcp)?;
        sockets.ensure_active()?;
        let mut ftp =
            FtpStream::connect_with_stream(tcp).map_err(|e| ftp_error("FTP connect error", &e))?;
        // IPv6 控制连接上 PASV 只能返回 IPv4 地址，服务器通常直接拒绝；RFC 2428 的
        // EPSV 只返回端口，与下面的 NAT 容忍（复用控制主机）天然契合。
        if prefer_epsv
            || ftp
                .get_ref()
                .peer_addr()
                .map(|a| a.is_ipv6())
                .unwrap_or(false)
        {
            ftp.set_mode(suppaftp::Mode::ExtendedPassive);
        }
        // NAT 容忍：很多 NAT 后的 FTP 服务器在 PASV 227 响应里报告私网/不可路由
        // IP（如 192.168.x.x）。开启该开关后 suppaftp 忽略 PASV 自报 IP，复用控制
        // 连接的主机 + PASV 端口建立数据连接，对齐标准客户端行为（代理路径已在
        // 上面的 passive_stream_builder 中做了等价处理；此处覆盖直连路径）。
        ftp.set_passive_nat_workaround(true);
        // 默认 builder 用无超时的 TcpStream::connect；换成带连接超时的版本，防止数据
        // 连接被防火墙静默丢包时线程长时间卡在 connect。
        ftp = ftp.passive_stream_builder(move |data_addr: std::net::SocketAddr| {
            std::net::TcpStream::connect_timeout(&data_addr, timeout)
                .map_err(suppaftp::FtpError::ConnectionError)
        });
        ftp
    };

    stream
        .login(&ftp_url.username, &ftp_url.password)
        .map_err(|e| ftp_error("FTP login error", &e))?;

    stream
        .transfer_type(FileType::Binary)
        .map_err(|e| ftp_error("FTP set binary mode error", &e))?;

    // 欢迎语与登录应答可能是多行，到这里才进入可中断的单行应答阶段。
    sockets.register_control(stream.get_ref())?;
    Ok(stream)
}

/// 控制 / 数据连接的错误转成文案，断网类失败带上分类标签，供自动重试与换路判断。
fn ftp_error(context: &str, error: &suppaftp::FtpError) -> DownloadError {
    let failure = match error {
        suppaftp::FtpError::ConnectionError(io) => crate::net_failure::classify_socket(io),
        _ => None,
    };
    DownloadError::Other(crate::net_failure::append_tag(
        format!("{context}: {error}"),
        failure,
    ))
}

/// 服务器因单 IP 连接数超限拒绝新连接（欢迎语或登录应答 421 / 530）。
fn is_connection_limit(error: &DownloadError) -> bool {
    matches!(error, DownloadError::Other(message)
        if (message.starts_with("FTP connect error") || message.starts_with("FTP login error"))
            && (message.contains("[421]") || message.contains("[530]")))
}

/// 多段下载的连接名额。服务器限制单 IP 连接数时逐个收回，至少留一个。
struct FtpSlots {
    permits: tokio::sync::Semaphore,
    limit: std::sync::atomic::AtomicUsize,
}

impl FtpSlots {
    fn new(limit: usize) -> Self {
        Self {
            permits: tokio::sync::Semaphore::new(limit),
            limit: std::sync::atomic::AtomicUsize::new(limit),
        }
    }

    /// 排队中的段遇到取消要立即退出，否则每个排队段都会先完整握手再发现已取消。
    async fn acquire(
        &self,
        cancel: &CancellationToken,
    ) -> Result<tokio::sync::SemaphorePermit<'_>, DownloadError> {
        let permit = tokio::select! {
            _ = cancel.cancelled() => return Err(DownloadError::Cancelled),
            permit = self.permits.acquire() => permit.map_err(|_| DownloadError::Cancelled)?,
        };
        if cancel.is_cancelled() {
            return Err(DownloadError::Cancelled);
        }
        Ok(permit)
    }

    /// 收回一个名额；只剩一个时返回 `false`，调用方按普通失败重试。
    fn shrink(&self) -> bool {
        self.limit
            .try_update(Ordering::Relaxed, Ordering::Relaxed, |limit| {
                (limit > 1).then(|| limit - 1)
            })
            .is_ok()
    }
}

/// 被动模式建立阶段的失败（PASV 应答错误 / 数据连接建立失败），而非 RETR 本身被拒
/// （450/550 等）。只有前者值得换 EPSV 再试。
fn is_passive_setup_failure(e: &suppaftp::FtpError) -> bool {
    match e {
        suppaftp::FtpError::ConnectionError(_) | suppaftp::FtpError::BadResponse => true,
        suppaftp::FtpError::UnexpectedResponse(r) => {
            matches!(r.status.code(), 425 | 500..=504 | 522)
        }
        _ => false,
    }
}

/// 打开一条数据通道（`open` 通常是 `retr_as_stream`）。
///
/// IPv4 控制连接上的 PASV 路径失败（应答错误或数据连接建立失败）时，丢弃这条
/// 控制连接（数据命令可能已发出，应答流已不同步），重连后改用 EPSV 再试一次，
/// 成功则 `ftp` 替换为新连接。`rest_offset` 在新连接上重新发 REST。
///
/// 代理路径保持原样不回退：数据连接经代理隧道由 `passive_stream_builder` 建立，
/// EPSV 只换应答格式，解决不了隧道本身的可达性。IPv6 控制连接本就强制 EPSV。
fn open_data_with_epsv_fallback<R>(
    ftp: &mut FtpStream,
    ftp_url: &FtpUrl,
    proxy: Option<&ProxyConfig>,
    rest_offset: Option<usize>,
    sockets: &SocketRegistry,
    open: impl Fn(&mut FtpStream) -> suppaftp::FtpResult<R>,
) -> suppaftp::FtpResult<R> {
    let first = match open(ftp) {
        Ok(stream) => return Ok(stream),
        Err(e) => e,
    };
    let ipv4_control = ftp
        .get_ref()
        .peer_addr()
        .map(|a| a.is_ipv4())
        .unwrap_or(false);
    // 中断关闭控制连接也表现为连接错误，不能当成 PASV 失败去重连。
    if sockets.is_interrupted()
        || connects_via_proxy(ftp_url, proxy)
        || !ipv4_control
        || !is_passive_setup_failure(&first)
    {
        return Err(first);
    }
    log_info!(
        "[ftp-connect] PASV data channel failed ({}), retrying with EPSV on a fresh control connection",
        first
    );
    // 重连成功即把控制登记换成新连接。旧连接此后至多用来 QUIT，不需要再登记。
    let mut fresh = match ftp_connect_sync(ftp_url, proxy, true, sockets) {
        Ok(f) => f,
        Err(e) => {
            log_info!("[ftp-connect] EPSV reconnect failed: {}", e);
            return Err(first);
        }
    };
    if let Some(offset) = rest_offset {
        fresh.resume_transfer(offset)?;
    }
    let stream = open(&mut fresh)?;
    *ftp = fresh;
    Ok(stream)
}

/// 数据连接建立后的统一准备：登记供取消中断，并设读超时兜底。
fn prepare_data_socket(
    socket: &std::net::TcpStream,
    sockets: &SocketRegistry,
) -> Result<(), DownloadError> {
    sockets.register_data(socket)?;
    socket.set_read_timeout(Some(FTP_DATA_READ_TIMEOUT))?;
    Ok(())
}

/// 已中断时不再 QUIT，直接由调用方丢弃连接。
fn quit_session(ftp: &mut FtpStream, sockets: &SocketRegistry) {
    if sockets.release().is_err() {
        return;
    }
    if let Err(error) = ftp.quit() {
        tracing::debug!(%error, "FTP session shutdown did not receive QUIT acknowledgement");
    }
}

/// 提前中止传输：直接关闭数据连接，不调用 `finalize_retr_stream`（会阻塞等 226）。
fn abort_transfer(ftp: &mut FtpStream, data_stream: impl Read, sockets: &SocketRegistry) {
    drop(data_stream);
    quit_session(ftp, sockets);
}

// ---------------------------------------------------------------------------
// Resolve FTP file info
// ---------------------------------------------------------------------------

const PROBE_MAX_RETRIES: u32 = 2;
const PROBE_RETRY_BASE_DELAY: Duration = Duration::from_secs(1);

/// 探测 FTP 文件信息（SIZE；`query_mtime` 为真时另发 `MDTM` 取服务器修改时间，
/// 结果以 IMF-fixdate 写入 `FileInfo::last_modified`，供续传比对与「使用服务器文件时间」）。
///
/// `require_size`：续传已知大小的任务时为真，`SIZE` 失败即报错。当成大小未知会改走单流并清空已下进度。
pub async fn resolve_ftp_file_info(
    url: &str,
    proxy: &ProxyConfig,
    query_mtime: bool,
    require_size: bool,
) -> Result<FileInfo, DownloadError> {
    let ftp_url = parse_ftp_url(url)?;
    probe_ftp_url(&ftp_url, proxy, query_mtime, require_size).await
}

async fn probe_ftp_url(
    ftp_url: &FtpUrl,
    proxy: &ProxyConfig,
    query_mtime: bool,
    require_size: bool,
) -> Result<FileInfo, DownloadError> {
    let mut last_err = None;
    for attempt in 0..PROBE_MAX_RETRIES {
        let fu = ftp_url.clone();
        let px = proxy.clone();
        // 调用方以丢弃本 future 的方式取消；届时 `_interrupter` 随之丢弃并关闭控制连接。
        let (_interrupter, sockets) = interrupt_pair();
        let result = tokio::task::spawn_blocking(move || {
            resolve_ftp_info_sync(&fu, &px, query_mtime, require_size, &sockets)
        })
        .await
        .map_err(|e| DownloadError::Other(format!("spawn_blocking join error: {}", e)))?;

        match result {
            Ok(info) => return Ok(info),
            Err(e) => {
                log_info!(
                    "[ftp-resolve] attempt {}/{} failed: {}",
                    attempt + 1,
                    PROBE_MAX_RETRIES,
                    e
                );
                last_err = Some(e);
                if attempt + 1 < PROBE_MAX_RETRIES {
                    let delay = PROBE_RETRY_BASE_DELAY * 2u32.saturating_pow(attempt);
                    tokio::time::sleep(delay).await;
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| DownloadError::Other("FTP probe failed".to_string())))
}

fn resolve_ftp_info_sync(
    ftp_url: &FtpUrl,
    proxy: &ProxyConfig,
    query_mtime: bool,
    require_size: bool,
    sockets: &SocketRegistry,
) -> Result<FileInfo, DownloadError> {
    let proxy_opt = if proxy.is_active() { Some(proxy) } else { None };
    let mut ftp = ftp_connect_sync_with_proxy(ftp_url, proxy_opt, sockets)?;

    let total_bytes = match ftp.size(&ftp_url.path) {
        Ok(size) => size as i64,
        Err(e) if require_size => return Err(ftp_error("FTP SIZE error", &e)),
        Err(e) => {
            log_info!("[ftp-resolve] SIZE failed: {}, assuming unknown", e);
            0
        }
    };

    // MDTM（RFC 3659）返回 UTC 时间。服务器不支持 / 拒绝时只记日志、留空，
    // 由完成期按「无服务器时间」处理，绝不影响下载本身。
    let last_modified = if query_mtime {
        match ftp.mdtm(&ftp_url.path) {
            Ok(time) => crate::downloader::format_http_date(time),
            Err(e) => {
                log_info!(
                    "[ftp-resolve] MDTM failed: {}, server file time unavailable",
                    e
                );
                String::new()
            }
        }
    } else {
        String::new()
    };

    let file_name = ftp_url.file_name();

    let supports_range = total_bytes > 0;

    quit_session(&mut ftp, sockets);

    log_info!(
        "[ftp-resolve] path={}, name={}, size={}, range={}, mtime={}",
        ftp_url.path,
        file_name,
        total_bytes,
        supports_range,
        last_modified
    );

    Ok(FileInfo {
        file_name,
        name_source: crate::naming::NameSource::UrlPath,
        html_attachment: false,
        total_bytes,
        supports_range,
        content_type: String::new(),
        etag: String::new(),
        last_modified,
        // FTP has no Content-Encoding concept.
        content_encoding_compressed: false,
    })
}

// ---------------------------------------------------------------------------
// FTP bandwidth probe
// ---------------------------------------------------------------------------

pub async fn probe_ftp_bandwidth(
    url: &str,
    cancel_token: &CancellationToken,
    proxy: &ProxyConfig,
) -> Option<f64> {
    probe_ftp_bandwidth_url(parse_ftp_url(url).ok()?, cancel_token, proxy).await
}

async fn probe_ftp_bandwidth_url(
    ftp_url: FtpUrl,
    cancel_token: &CancellationToken,
    proxy: &ProxyConfig,
) -> Option<f64> {
    const PROBE_BYTES: u64 = 512 * 1024;

    let (interrupter, sockets) = interrupt_pair();
    let proxy_clone = proxy.clone();
    let sampler = tokio::task::spawn_blocking(move || {
        let proxy_opt = if proxy_clone.is_active() {
            Some(&proxy_clone)
        } else {
            None
        };
        let mut ftp = match ftp_connect_sync_with_proxy(&ftp_url, proxy_opt, &sockets) {
            Ok(f) => f,
            Err(error) => {
                sockets.report_unless_interrupted(
                    "ftp-probe",
                    "connect for bandwidth sample",
                    &error,
                );
                return None;
            }
        };

        let start = std::time::Instant::now();

        let mut data_stream =
            match open_data_with_epsv_fallback(&mut ftp, &ftp_url, proxy_opt, None, &sockets, |f| {
                f.retr_as_stream(&ftp_url.path)
            }) {
                Ok(s) => s,
                Err(error) => {
                    sockets.report_unless_interrupted(
                        "ftp-probe",
                        "open bandwidth data connection",
                        &error,
                    );
                    quit_session(&mut ftp, &sockets);
                    return None;
                }
            };

        if let Err(error) = prepare_data_socket(data_stream.get_ref(), &sockets) {
            sockets.report_unless_interrupted("ftp-probe", "prepare data connection", &error);
            return None;
        }

        let mut buf = vec![0u8; 64 * 1024];
        let mut total: u64 = 0;

        loop {
            match data_stream.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    total += n as u64;
                    if total >= PROBE_BYTES {
                        break;
                    }
                }
                Err(error) => {
                    tracing::debug!(%error, "FTP bandwidth sample ended after read error");
                    break;
                }
            }
        }

        if sockets.release().is_err() {
            return None;
        }
        if let Err(error) = ftp.finalize_retr_stream(data_stream) {
            sockets.report_unless_interrupted(
                "ftp-download",
                "finalize known-size transfer",
                &error,
            );
        }
        quit_session(&mut ftp, &sockets);

        let elapsed = start.elapsed();
        if elapsed.as_millis() < 50 || total < 1024 {
            return None;
        }

        Some(total as f64 / elapsed.as_secs_f64())
    });
    match interrupter.join(sampler, cancel_token).await? {
        Ok(rate) => rate,
        Err(error) if error.is_cancelled() => {
            tracing::debug!("FTP bandwidth reader cancelled");
            None
        }
        Err(error) => {
            crate::logger::report_warning("ftp-probe", "join bandwidth reader", &error);
            None
        }
    }
}

// ---------------------------------------------------------------------------
// REST honouring verification (guards multi-segment correctness)
// ---------------------------------------------------------------------------

/// 多段下载前对服务器是否真正执行 REST 偏移做一次内容无关的探测。
///
/// 背景：HTTP 多段路径通过 `206 Partial Content` 显式校验 Range 是否被执行；
/// FTP 没有等价机制——`ftp_do_segment` 先 `resume_transfer(actual_start)`（发
/// REST）再 `retr_as_stream`，然后把从数据流读到的字节写到文件偏移
/// `actual_start`。若服务器对 REST 返回 350 却仍从文件头开始发送数据（部分老旧
/// /代理 FTP 服务器行为），每个段都会把“文件头部内容”写到各自的目标偏移，导致
/// 最终文件字节数正确但内容整体错位的静默数据损坏。
///
/// 探测原理（无需任何文件内容知识）：REST 到 `total_bytes - 1`，RETR：
/// - 合规服务器：该范围恰好 1 字节，读到 1 字节后即 EOF。
/// - 忽略 REST 的服务器：从字节 0 开始发送整文件，会在 1 字节之后继续送达。
///
/// 因此只要读到的字节数 > 1，即可断定 REST 被忽略 → 返回 `Some(false)`，调用方
/// 应降级为单流（单流起始全新下载不依赖 REST 写偏移）。读到 ≤1 字节即 EOF 视为
/// REST 被执行，返回 `Some(true)`。
///
/// 为避免对合规服务器的误降级（rule: 不得误降级合规服务器多段下载），任何探测
/// 过程中的网络/协议错误（连接失败、REST 返回非 350、RETR 失败、读超时等）一律
/// 视为“不确定”，返回 `None`，调用方应信任 REST 并继续多段——错误更可能是瞬时
/// 故障而非 REST 失效，不能据此剥夺合规服务器的多段能力。
fn verify_ftp_rest_honoured_sync(
    ftp_url: &FtpUrl,
    proxy: Option<&ProxyConfig>,
    total_bytes: i64,
    sockets: &SocketRegistry,
) -> Option<bool> {
    // 仅对可定位、且至少 2 字节的文件有意义（多段门槛 >1MB，必然满足）。
    if total_bytes < 2 {
        return None;
    }
    let probe_offset = (total_bytes - 1) as usize;

    let mut ftp = match ftp_connect_sync_with_proxy(ftp_url, proxy, sockets) {
        Ok(ftp) => ftp,
        Err(error) => {
            sockets.report_unless_interrupted("ftp-probe", "connect for REST verification", &error);
            return None;
        }
    };

    if let Err(e) = ftp.resume_transfer(probe_offset) {
        quit_session(&mut ftp, sockets);
        // 500–504（命令未实现/参数错误）是服务器对 REST 的确定性拒绝：多段每段都要
        // REST，必败，降级单流。其它错误（网络、421 等）可能是瞬时故障，不确定。
        return match e {
            suppaftp::FtpError::UnexpectedResponse(ref r)
                if (500..=504).contains(&r.status.code()) =>
            {
                Some(false)
            }
            _ => None,
        };
    }

    let mut data_stream = match open_data_with_epsv_fallback(
        &mut ftp,
        ftp_url,
        proxy,
        Some(probe_offset),
        sockets,
        |f| f.retr_as_stream(&ftp_url.path),
    ) {
        Ok(s) => s,
        Err(error) => {
            sockets.report_unless_interrupted(
                "ftp-probe",
                "open REST verification data connection",
                &error,
            );
            quit_session(&mut ftp, sockets);
            return None;
        }
    };

    if let Err(error) = prepare_data_socket(data_stream.get_ref(), sockets) {
        sockets.report_unless_interrupted("ftp-probe", "prepare data connection", &error);
        return None;
    }

    // 读取至多 2 字节即可判别：合规服务器只会送 1 字节。
    let mut buf = [0u8; 2];
    let mut got: usize = 0;
    let honoured = loop {
        match data_stream.read(&mut buf[got..]) {
            Ok(0) => break got <= 1, // EOF：≤1 字节 → REST 被执行
            Ok(n) => {
                got += n;
                if got > 1 {
                    break false; // 1 字节之后仍有数据 → REST 被忽略
                }
            }
            // 读错误（含超时）：不确定，不降级。
            Err(error) => {
                tracing::debug!(%error, "FTP REST verification inconclusive after read error");
                abort_transfer(&mut ftp, data_stream, sockets);
                return None;
            }
        }
    };
    // 中断造成的 EOF 不能证明 REST 被执行。
    let interrupted = sockets.is_interrupted();
    abort_transfer(&mut ftp, data_stream, sockets);
    (!interrupted).then_some(honoured)
}

/// 异步包装：在 blocking 线程内执行 REST 探测，避免阻塞单线程 runtime。
/// 取消时返回 `None`，调用方须自行检查 `cancel_token`。
async fn verify_ftp_rest_honoured(
    ftp_url: &FtpUrl,
    proxy: &ProxyConfig,
    total_bytes: i64,
    cancel_token: &CancellationToken,
) -> Option<bool> {
    let fu = ftp_url.clone();
    let px = proxy.clone();
    let (interrupter, sockets) = interrupt_pair();
    let verifier = tokio::task::spawn_blocking(move || {
        let proxy_opt = if px.is_active() { Some(&px) } else { None };
        verify_ftp_rest_honoured_sync(&fu, proxy_opt, total_bytes, &sockets)
    });
    match interrupter.join(verifier, cancel_token).await? {
        Ok(result) => result,
        Err(error) if error.is_cancelled() => {
            tracing::debug!("FTP REST verification reader cancelled");
            None
        }
        Err(error) => {
            crate::logger::report_warning("ftp-probe", "join REST verification reader", &error);
            None
        }
    }
}

// ---------------------------------------------------------------------------
// Entry point
// ---------------------------------------------------------------------------

pub(crate) async fn run_ftp_download(params: DownloadParams) -> WorkerOutcome {
    let result = run_ftp_download_inner(&params).await;
    finish_ftp_run(&params, result).await
}

/// FTP 类传输（含目录来源的 SFTP / WebDAV / FTPS）的收尾：按分类落位并交回结果。
pub(crate) async fn finish_ftp_run(
    params: &DownloadParams,
    result: Result<(i64, String, Arc<Path>), DownloadError>,
) -> WorkerOutcome {
    let result = match result {
        Ok((total, file_name, landed)) => crate::category_route::finalize_output(
            params,
            crate::url_kind::ProtocolKind::Ftp,
            Some(landed),
        )
        .await
        .map(|replaced| replaced.unwrap_or((file_name, total))),
        Err(error) => Err(error),
    };
    match result {
        Ok((file_name, total)) => {
            log_info!(
                "[ftp-download] task {} published, total={} bytes",
                params.task_id,
                total
            );
            WorkerOutcome::completed(params.task_id.clone(), total, file_name)
        }
        Err(error) => {
            if matches!(error, DownloadError::Cancelled) {
                log_info!("[ftp-download] task {} cancelled", params.task_id);
            } else {
                crate::logger::report_error("ftp-download", "run task", &error);
            }
            WorkerOutcome::from_transfer_error(&error)
        }
    }
}

async fn compute_ftp_segments(
    p: &DownloadParams,
    ftp_url: &FtpUrl,
    info: &FileInfo,
) -> Result<i32, DownloadError> {
    use crate::segment_advisor::{AdvisorInput, advise_static, advise_with_bandwidth};

    let advisor_input = AdvisorInput {
        total_bytes: info.total_bytes,
        supports_range: info.supports_range,
    };

    let static_advice = advise_static(&advisor_input);
    log_info!(
        "[ftp-download] task {} static advice: segments={}, reason={}",
        p.task_id,
        static_advice.segments,
        static_advice.reason
    );

    let result = if static_advice.segments > 1 {
        match probe_ftp_bandwidth_url(ftp_url.clone(), &p.cancel_token, &p.proxy_config).await {
            Some(bw) => {
                let bw_advice = advise_with_bandwidth(&advisor_input, bw);
                log_info!(
                    "[ftp-download] task {} bandwidth: {:.1} KB/s → segments={}",
                    p.task_id,
                    bw / 1024.0,
                    bw_advice.segments
                );
                bw_advice.segments
            }
            None => static_advice.segments,
        }
    } else {
        static_advice.segments
    };
    // 被取消的采样没有参考价值，不能把由它得出的分段数落库给下次续传用。
    if p.cancel_token.is_cancelled() {
        return Err(DownloadError::Cancelled);
    }

    // Auto 模式最大连接数上限（与 HTTP 一致的全局语义，<=0 = 不限）。
    let result = if p.auto_max_connections > 0 {
        result.min(p.auto_max_connections)
    } else {
        result
    };

    if let Err(e) = p.db.update_task_segments(&p.task_id, result).await {
        log_info!(
            "[ftp-download] task {} failed to persist segment count: {}",
            p.task_id,
            e
        );
    }

    Ok(result)
}

const FTP_VERSION_CHANGED: &str = "FTP file changed since discovery";

async fn subscription_matches(
    subscription: &FtpSubscription,
    url: &str,
    proxy: &ProxyConfig,
    cancel_token: &CancellationToken,
) -> Result<bool, DownloadError> {
    tokio::select! {
        biased;
        _ = cancel_token.cancelled() => Err(DownloadError::Cancelled),
        result = subscription.matches(url, proxy) => result.map_err(DownloadError::Other),
    }
}

/// 目录订阅建的 FTP 任务：下载前与发布前核对文件仍是订阅时的版本。
pub(crate) struct FtpSubscription {
    pub(crate) parent: String,
    pub(crate) version: String,
    pub(crate) login: Option<(String, String)>,
}

impl FtpSubscription {
    pub(crate) async fn matches(&self, url: &str, proxy: &ProxyConfig) -> Result<bool, String> {
        let entries = list_directory(
            &self.parent,
            proxy.is_active().then(|| proxy.clone()),
            self.login.clone(),
            false,
        )
        .await?;
        Ok(entries
            .iter()
            .any(|entry| entry.url == url && ftp_version(entry) == self.version))
    }
}
pub(crate) fn ftp_version(f: &FtpEntry) -> String {
    crate::file_hash::sha256_hex(format!("{}\0{}\0{}", f.url, f.identity, f.revision).as_bytes())
}

async fn resolve_ftp_task_url(
    db: &Db,
    task_id: &str,
    url: &str,
    proxy: &ProxyConfig,
    cancel_token: &CancellationToken,
) -> Result<(FtpUrl, Option<FtpSubscription>), DownloadError> {
    let mut ftp_url = parse_ftp_url(url)?;
    let subscription = tokio::select! {
        biased;
        _ = cancel_token.cancelled() => return Err(DownloadError::Cancelled),
        result = db.ftp_task_subscription(task_id, url) => result.map_err(DownloadError::Other)?,
    };
    if let Some(source) = &subscription {
        if !subscription_matches(source, url, proxy, cancel_token).await? {
            return Err(DownloadError::Other(FTP_VERSION_CHANGED.into()));
        }
        if let Some((user, password)) = &source.login {
            ftp_url.username.clone_from(user);
            ftp_url.password.clone_from(password);
        }
    }
    Ok((ftp_url, subscription))
}

/// 进入「准备中」并通知界面。
pub(crate) async fn begin_ftp_run(p: &DownloadParams) -> Result<(), DownloadError> {
    log_info!("[ftp-download] task {} starting", p.task_id);

    // Transition to status=5 (preparing) — probing FTP server, resolving file info
    crate::downloader::enter_run_phase(&p.db, &p.task_id, 5).await?;
    if p.progress_tx
        .send(ProgressUpdate {
            task_id: p.task_id.clone(),
            downloaded_bytes: 0,
            total_bytes: 0,
            status: 5,
            error_message: String::new(),
            file_name: p.file_name.clone(),
            segment_details: None,
            ..Default::default()
        })
        .await
        .is_err()
    {
        tracing::debug!("FTP progress receiver closed");
    }
    Ok(())
}

async fn run_ftp_download_inner(
    p: &DownloadParams,
) -> Result<(i64, String, Arc<Path>), DownloadError> {
    begin_ftp_run(p).await?;

    let size_known = p.is_resume
        && !p.db.task_source_changed(&p.task_id).await?
        && p.db
            .load_task_by_id(&p.task_id)
            .await?
            .is_some_and(|task| task.total_bytes > 0 && task.downloaded_bytes > 0);

    let (ftp_url, subscription) =
        resolve_ftp_task_url(&p.db, &p.task_id, &p.url, &p.proxy_config, &p.cancel_token).await?;
    // 探测期间的暂停/删除要立即生效，不能等阻塞线程里的握手超时。
    let info = tokio::select! {
        _ = p.cancel_token.cancelled() => return Err(DownloadError::Cancelled),
        r = probe_ftp_url(&ftp_url, &p.proxy_config, true, size_known) => r?,
    };
    log_info!(
        "[ftp-download] task {} resolved: name={}, size={}, range={}",
        p.task_id,
        info.file_name,
        info.total_bytes,
        info.supports_range
    );

    let mut requested_segments = p.segment_count;
    let mut connection_cap = p.connection_cap;
    if crate::intercept::wants(
        p.interceptor.as_ref(),
        crate::intercept_port::InterceptStage::Probed,
    ) {
        let task_ctx = crate::intercept::ctx::task_ctx(p, crate::url_kind::ProtocolKind::Ftp);
        let notes = crate::intercept::ActivityNotes::of(p);
        let decision = crate::intercept::drive::run_probed(
            p.interceptor.as_ref(),
            &notes,
            &p.cancel_token,
            &task_ctx,
            crate::intercept::patch::request_snapshot(&p.url, &p.spec, &p.run_meta),
            crate::intercept::ctx::ConnectionsCtx {
                segments: p.segment_count,
                max_connections: p.connection_cap,
                auto_max_connections: p.auto_max_connections,
            },
            crate::intercept::ctx::ProbeCtx {
                total_bytes: info.total_bytes,
                supports_range: info.supports_range,
                file_name: info.file_name.clone(),
                content_type: String::new(),
                etag: String::new(),
                last_modified: info.last_modified.clone(),
            },
        )
        .await?;
        requested_segments = decision.segments.unwrap_or(requested_segments);
        connection_cap = decision.max_connections.unwrap_or(connection_cap);
    }

    // p.file_name 来自外部（aria2 out、云端下发、接管请求等），与 HTTP/HLS 一致地清洗，
    // 否则 save_dir.join 可被 `..`/绝对路径带出保存目录。
    let auto_name = if p.file_name.is_empty() {
        info.file_name.clone()
    } else {
        sanitize_filename(&p.file_name)
    };

    let save_dir = PathBuf::from(&p.save_dir);
    // 文件名由 DownloadManager 在 do_start_task 同步段统一决策（含 dedup 和
    // 兄弟任务预订协调），FTP downloader 内不再做名称变更——保留
    // p.file_name 即可，仅当为空时（兜底）使用 probe 结果。
    let actual_name = auto_name.clone();

    // 续传须先比对大小与修改时间，再覆盖库里的旧值。
    // 不一致 = 换成了另一个文件（换链接或服务器上被替换），清空进度并删除旧临时文件。
    // 先删后清：反过来的话，中途退出或删除失败后，下次会在旧残片后面续写新文件。
    if p.is_resume
        && p.db
            .ftp_source_replaced(&p.task_id, info.total_bytes, &info.last_modified)
            .await?
    {
        log_info!(
            "[ftp-download] task {} 源文件已改变（大小={}，修改时间={}），丢弃已下进度从头下载",
            p.task_id,
            info.total_bytes,
            info.last_modified
        );
        let stale = PathBuf::from(format!(
            "{}{}",
            save_dir.join(&actual_name).display(),
            TEMP_EXT
        ));
        match tokio::fs::remove_file(&stale).await {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    if p.is_resume {
        p.db.settle_ftp_source_change(&p.task_id, info.total_bytes, &info.last_modified)
            .await?;
    }
    // 续传时这次没问到修改时间，就保留上次的供以后比对。
    if !p.is_resume || !info.last_modified.is_empty() {
        p.db.set_task_validator(&p.task_id, "", &info.last_modified)
            .await?;
    }
    p.db.update_task_file_info(&p.task_id, &actual_name, info.total_bytes)
        .await?;

    // 早期取消检查：probe 完成后、创建文件之前检测 pause/delete，
    // 防止已取消的任务仍然在磁盘上创建临时文件。
    if p.cancel_token.is_cancelled() {
        return Err(DownloadError::Cancelled);
    }

    crate::downloader::enter_run_phase(&p.db, &p.task_id, 1).await?;

    // For resume tasks, send persisted downloaded bytes as baseline so speed
    // smoothing won't misinterpret resumed bytes as fresh transfer rate.
    let initial_downloaded = if p.is_resume {
        p.db.load_task_by_id(&p.task_id)
            .await?
            .map(|t| t.downloaded_bytes.max(0))
            .unwrap_or(0)
    } else {
        0
    };

    if p.progress_tx
        .send(ProgressUpdate {
            task_id: p.task_id.clone(),
            downloaded_bytes: initial_downloaded,
            download_baseline: Some(initial_downloaded),
            total_bytes: info.total_bytes,
            status: 1,
            error_message: String::new(),
            file_name: actual_name.clone(),
            segment_details: None,
            ..Default::default()
        })
        .await
        .is_err()
    {
        tracing::debug!("FTP progress receiver closed");
    }

    let dest_path = save_dir.join(&actual_name);
    let temp_path = PathBuf::from(format!("{}{}", dest_path.display(), TEMP_EXT));

    // Dynamic segment calculation
    let segments = if requested_segments <= 0 {
        if p.is_resume {
            let existing = p.db.load_segments(&p.task_id).await?;
            if !existing.is_empty() {
                existing.len() as i32
            } else {
                compute_ftp_segments(p, &ftp_url, &info).await?
            }
        } else {
            compute_ftp_segments(p, &ftp_url, &info).await?
        }
    } else {
        requested_segments
    };
    let segments = if connection_cap > 0 {
        segments.min(connection_cap)
    } else {
        segments
    };

    let mut use_segments = info.supports_range && info.total_bytes > 1_048_576 && segments > 1;
    let mut supports_range = info.supports_range;

    // F022 防护：多段下载把每段数据写到各自的文件偏移，完全依赖服务器正确执行
    // REST 偏移。若服务器对 REST 返回 350 却仍从字节 0 发送，多段会产生“字节数
    // 正确但内容整体错位”的静默损坏（最终 DB 求和与磁盘大小核对都无法发现）。
    // 因此在启用多段前先做一次内容无关的 REST 探测；仅当探测明确判定 REST 被
    // 忽略（Some(false)）时降级为单流。探测出错/不确定（None）不降级，避免误伤
    // 合规服务器。
    if use_segments {
        let rest_honoured =
            verify_ftp_rest_honoured(&ftp_url, &p.proxy_config, info.total_bytes, &p.cancel_token)
                .await;
        if p.cancel_token.is_cancelled() {
            return Err(DownloadError::Cancelled);
        }
        match rest_honoured {
            Some(false) => {
                log_info!(
                    "[ftp-download] task {} server ignores REST offset; \
                     downloading as a single stream from the start",
                    p.task_id
                );
                use_segments = false;
                // 单流也不能按偏移续传：整份内容会接在残片后面。
                supports_range = false;
                // 降级单流时清除可能残留的旧多段记录,维持"不使用分段则 DB 无段行"
                // 的不变式;否则下次续传 load_segments 命中残留行会误入多段,而这些段
                // 的内容实际由单流写入,造成内容空洞(与 HTTP RangeNotSupported 回退一致)。
                // 多段写下的字节已不可信，进度一并清零，否则写满的残片会被当成单流已收完。
                if !p.db.load_segments(&p.task_id).await?.is_empty() {
                    p.db.delete_segments(&p.task_id).await?;
                    p.db.update_task_progress(&p.task_id, 0).await?;
                }
            }
            Some(true) => {
                log_info!("[ftp-download] task {} REST offset verified", p.task_id);
            }
            None => {
                log_info!(
                    "[ftp-download] task {} REST verification inconclusive; proceeding",
                    p.task_id
                );
            }
        }
    }

    log_info!(
        "[ftp-download] task {} mode={}, segments={}",
        p.task_id,
        if use_segments {
            "multi-segment"
        } else {
            "single"
        },
        segments,
    );

    let tracker = TransferTracker::new();

    if use_segments {
        let outcome = ftp_download_multi_segment(
            &p.task_id,
            &ftp_url,
            &temp_path,
            info.total_bytes,
            segments,
            &p.db,
            &p.progress_tx,
            &p.cancel_token,
            &p.speed_limiter,
            &p.proxy_config,
            &tracker,
            &p.sink,
            p.spawn_gen,
            crate::intercept::cap_connections(MAX_CONCURRENT_FTP_CONNECTIONS, connection_cap),
        )
        .await;
        // 暂停终态帧读 tasks.downloaded_bytes：退出前按已落库分段对齐（同 HTTP 多段）。
        // 传完也要对齐：随后核对校验和时仍可能暂停。
        if matches!(outcome, Ok(_) | Err(DownloadError::Cancelled))
            && let Err(error) =
                p.db.sync_task_progress_from_segments(&p.task_id, p.spawn_gen)
                    .await
        {
            crate::logger::report_warning("ftp-download", "sync paused progress", &error);
        }
        outcome?;
    } else {
        // Retry wrapper for single-thread FTP download.
        // ftp_download_single supports resume (checks existing file length),
        // so retrying after a transient failure is safe.
        let mut attempts = 0u32;
        let mut rest_verified = false;
        loop {
            // 从残片续传同样依赖 REST：恢复的任务和断线重试都先探测一次。
            if supports_range
                && !rest_verified
                && tokio::fs::metadata(&temp_path)
                    .await
                    .is_ok_and(|partial| (1..info.total_bytes).contains(&(partial.len() as i64)))
            {
                let honoured = verify_ftp_rest_honoured(
                    &ftp_url,
                    &p.proxy_config,
                    info.total_bytes,
                    &p.cancel_token,
                )
                .await;
                if p.cancel_token.is_cancelled() {
                    return Err(DownloadError::Cancelled);
                }
                rest_verified = honoured == Some(true);
                if honoured == Some(false) {
                    log_info!(
                        "[ftp-download] task {} server ignores REST offset; restarting from zero",
                        p.task_id
                    );
                    supports_range = false;
                }
            }
            let received = ftp_download_single(
                &p.task_id,
                &ftp_url,
                &temp_path,
                info.total_bytes,
                supports_range,
                &p.db,
                &p.progress_tx,
                &p.cancel_token,
                &p.speed_limiter,
                &p.proxy_config,
                &tracker,
            )
            .await;
            // 数据连接被正常关闭也会提前结束：短读从断点再试。
            let received = match received {
                Ok(()) if info.total_bytes > 0 => {
                    let len = crate::output::existing_len(&temp_path).await?.unwrap_or(0);
                    if len < info.total_bytes.unsigned_abs() {
                        Err(DownloadError::Other(crate::net_failure::append_tag(
                            format!(
                                "FTP size mismatch: expected {} bytes, got {len} bytes",
                                info.total_bytes
                            ),
                            Some(crate::net_failure::NetFailure::Interrupted),
                        )))
                    } else {
                        Ok(())
                    }
                }
                received => received,
            };
            match received {
                Ok(()) => break,
                Err(DownloadError::Cancelled) => return Err(DownloadError::Cancelled),
                Err(e) => {
                    attempts += 1;
                    if attempts >= MAX_RETRIES {
                        return Err(e);
                    }
                    log_info!(
                        "[ftp-download] task {} single-thread attempt {}/{} failed: {}",
                        p.task_id,
                        attempts,
                        MAX_RETRIES,
                        e
                    );
                    if let Err(journal_error) = crate::task_activity::record(
                        &p.db,
                        p.sink.as_ref(),
                        &p.task_id,
                        "retry",
                        format!("FTP 单流第 {attempts}/{MAX_RETRIES} 次尝试失败，即将重试：{e}"),
                        None,
                    )
                    .await
                    {
                        crate::log_error!(
                            "[task-activity] failed to persist retry: {}",
                            journal_error
                        );
                    }
                    let delay = RETRY_BASE_DELAY * 2u32.saturating_pow(attempts - 1);
                    tokio::select! {
                        _ = p.cancel_token.cancelled() => return Err(DownloadError::Cancelled),
                        _ = tokio::time::sleep(delay) => {}
                    }
                }
            }
        }
    }

    // Integrity check
    if info.total_bytes > 0 {
        if use_segments {
            let segs = p.db.load_segments(&p.task_id).await?;
            let seg_total: i64 = segs.iter().map(|s| s.downloaded_bytes).sum();
            if seg_total != info.total_bytes {
                return Err(DownloadError::Other(format!(
                    "FTP segment integrity failed: DB sum={} bytes, expected {} bytes",
                    seg_total, info.total_bytes
                )));
            }
            // 磁盘大小核对：注意多段路径在下载前已用 set_len(total_bytes) 预分配
            // （见 ftp_download_multi_segment 的预分配块），因此正常情况下
            // file_len 恒等于 total_bytes，此处的 `file_len < total_bytes` 仅能
            // 捕获“临时文件被外部删除/截断”这类极端情形，**无法**检测预分配区域
            // 内的内容空洞（稀疏空洞读为 0 但 len 不变）。真正的内容完整性依赖上面
            // 的 DB 求和核对，以及多段启用前的 REST 偏移探测（verify_ftp_rest_*）。
            // 此处保留为对“文件被外部删除/截断”的最后一道防线。
            let file_len = tokio::fs::metadata(&temp_path)
                .await
                .map(|m| m.len() as i64)
                .unwrap_or(0);
            if file_len < info.total_bytes {
                return Err(DownloadError::Other(format!(
                    "FTP file integrity failed: disk size={} bytes, expected {} bytes",
                    file_len, info.total_bytes
                )));
            }
        } else {
            let meta = tokio::fs::metadata(&temp_path).await?;
            let disk_len = meta.len() as i64;
            if disk_len != info.total_bytes {
                // 文件比期望更大：几乎必然是服务器接受 REST(350) 却从字节 0 开始
                // 发送（REST 被忽略），导致整文件被追加到旧分片之后。保留这种
                // oversized 临时文件毫无意义——下次续传会从更大的 existing_len
                // 继续，陷入永久失败且每次浪费整文件流量。这里主动删除损坏文件，
                // 让下次重试从零开始。
                if disk_len > info.total_bytes {
                    log_info!(
                        "[ftp-download] task {} temp file oversized ({} > {} bytes), \
                         REST may have been ignored by server; removing corrupted temp file",
                        p.task_id,
                        disk_len,
                        info.total_bytes
                    );
                    if let Err(error) = tokio::fs::remove_file(&temp_path).await
                        && error.kind() != std::io::ErrorKind::NotFound
                    {
                        crate::logger::report_warning(
                            "ftp-download",
                            "remove invalid partial file",
                            &error,
                        );
                    }
                }
                return Err(DownloadError::Other(format!(
                    "FTP size mismatch: expected {} bytes, got {} bytes",
                    info.total_bytes, disk_len
                )));
            }
        }
    }

    // When total_bytes is unknown (server didn't report size), read actual file
    // size so the completion signal carries accurate byte counts.
    let _local_work = crate::transfer_activity::LocalWorkGuard::new(p.sink.clone());

    if !p.checksum.is_empty() {
        crate::downloader::verify_partial(
            &p.db,
            &p.task_id,
            &temp_path,
            &p.checksum,
            &p.cancel_token,
        )
        .await?;
    }

    let actual_total = if info.total_bytes > 0 {
        info.total_bytes
    } else {
        match tokio::fs::metadata(&temp_path).await {
            Ok(m) => m.len() as i64,
            Err(e) => {
                log_info!(
                    "[ftp-download] task {} warning: cannot read temp file size: {}",
                    p.task_id,
                    e
                );
                0
            }
        }
    };

    // REST and parallel RETRs can splice different revisions even when SIZE is unchanged.
    if let Some(source) = subscription
        && !subscription_matches(&source, &p.url, &p.proxy_config, &p.cancel_token).await?
    {
        // Single-stream resume trusts the file length; segments trust the database.
        if let Err(error) = tokio::fs::remove_file(&temp_path).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            return Err(error.into());
        }
        p.db.delete_segments(&p.task_id).await?;
        return Err(DownloadError::Other(FTP_VERSION_CHANGED.into()));
    }

    let (chosen, landed) = publish_output(p, &temp_path, &actual_name, &p.overwrite, None).await?;
    if p.use_server_time {
        crate::downloader::apply_server_mtime(&landed, &info.last_modified, &p.task_id).await;
    }

    Ok((actual_total, chosen, landed))
}

pub(crate) async fn publish_output(
    p: &DownloadParams,
    temp_path: &Path,
    actual_name: &str,
    overwrite: &crate::file_exists::OverwritePolicy,
    verified: Option<&std::fs::Metadata>,
) -> Result<(String, Arc<Path>), DownloadError> {
    let save_dir = Path::new(&p.save_dir);
    let avoid =
        p.db.list_active_sibling_file_names(&p.save_dir, &p.task_id)
            .await?
            .into_iter()
            .map(|name| name.to_lowercase())
            .collect();
    let publication = ReusePublication::lock(&p.db).await;
    if let Some(expected) = verified
        && !crate::file_hash::same_file_version(
            expected,
            &tokio::fs::symlink_metadata(temp_path).await?,
        )
    {
        return Err(DownloadError::UnverifiedSource);
    }
    if p.cancel_token.is_cancelled() {
        return Err(DownloadError::Cancelled);
    }
    let chosen = crate::output::claim_output_name_locked(
        &publication,
        temp_path,
        save_dir,
        actual_name,
        overwrite,
        &avoid,
        false,
    )
    .await?;
    let landed = save_dir.join(&chosen);
    if chosen != actual_name
        && let Err(error) = p.db.set_task_file_name(&p.task_id, &chosen).await
    {
        if let Err(rollback) = crate::output::claim_rename(&landed, temp_path).await {
            crate::logger::report_error("ftp-download", "roll back output publication", &rollback);
        }
        return Err(error.into());
    }
    Ok((chosen, publication.protect_intermediate(landed)))
}

// ---------------------------------------------------------------------------
// Single-thread FTP download
// ---------------------------------------------------------------------------

const MAX_RETRIES: u32 = 3;
const RETRY_BASE_DELAY: Duration = Duration::from_secs(2);
/// 服务器明确拒绝 REST 时 reader 返回的错误前缀，写端据此清空临时文件从头重下。
const REST_REJECTED_MSG: &str = "FTP REST rejected by server";

/// Maximum consecutive read timeouts before aborting the FTP reader.
/// Prevents infinite retry loops when set_read_timeout silently fails
/// or the server stops sending data without closing the connection.
const MAX_CONSECUTIVE_TIMEOUTS: u32 = 3;

/// Maximum simultaneous FTP connections for multi-segment downloads.
/// Most FTP servers limit 5-10 connections per IP; exceeding this causes
/// connection refusals and potential IP bans.
const MAX_CONCURRENT_FTP_CONNECTIONS: usize = 4;

pub(crate) fn single_progress(
    task_id: &str,
    total_bytes: i64,
    downloaded: i64,
    tracker: &TransferTracker,
) -> ProgressUpdate {
    let segment = SegmentProgressInfo {
        index: 0,
        start_byte: 0,
        end_byte: if total_bytes > 0 { total_bytes - 1 } else { 0 },
        downloaded_bytes: downloaded,
        active: Some(tracker.is_active(0)),
    };
    let runtime = ftp_runtime(
        task_id,
        total_bytes,
        1,
        tracker,
        std::slice::from_ref(&segment),
        crate::transfer_activity::next_sample_sequence(),
    );
    ProgressUpdate {
        task_id: task_id.to_owned(),
        downloaded_bytes: downloaded,
        total_bytes,
        status: 1,
        segment_details: Some(vec![segment]),
        runtime: Some(runtime),
        ..Default::default()
    }
}

pub(crate) async fn persist_ftp_single_checkpoint(
    file: Option<&mut tokio::io::BufWriter<File>>,
    db: &Db,
    task_id: &str,
    downloaded: i64,
) -> Result<(), DownloadError> {
    if let Some(file) = file {
        file.flush().await?;
        crate::output::flush_data(file.get_ref()).await?;
    }
    db.update_task_progress(task_id, downloaded).await?;
    Ok(())
}

async fn truncate_partial(path: &Path, len: i64) -> std::io::Result<()> {
    let file = OpenOptions::new().write(true).open(path).await?;
    file.set_len(u64::try_from(len).unwrap_or(0)).await
}

#[allow(clippy::too_many_arguments)]
async fn ftp_download_single(
    task_id: &str,
    ftp_url: &FtpUrl,
    dest: &Path,
    total_bytes: i64,
    supports_range: bool,
    db: &Db,
    progress_tx: &ProgressSender,
    cancel_token: &CancellationToken,
    speed_limiter: &SpeedLimiter,
    proxy_config: &ProxyConfig,
    tracker: &TransferTracker,
) -> Result<(), DownloadError> {
    crate::path_guard::ensure_parent(dest).await?;

    let existing_size = match tokio::fs::metadata(dest).await {
        Ok(m) => Some(m.len() as i64),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let existing_len = existing_size.unwrap_or(0);

    // 上一轮收完全部字节、还没等到服务器结束应答就被暂停：直接交给完整性核对，不重下整个文件。
    // 只看磁盘长度不够——多段预分配的文件同样是总大小。
    if total_bytes > 0
        && existing_len == total_bytes
        && db
            .load_task_by_id(task_id)
            .await?
            .is_some_and(|task| task.downloaded_bytes == total_bytes)
        && db.load_segments(task_id).await?.is_empty()
    {
        return Ok(());
    }

    let resume =
        supports_range && existing_len > 0 && (total_bytes == 0 || existing_len < total_bytes);

    // Reset DB progress if starting fresh
    if !resume {
        // 单流新起时一并清除可能残留的多段记录(上次多段失败/降级遗留),保证
        // "不使用分段则 DB 无段行"不变式,防止后续续传被 load_segments 误判为多段。
        db.delete_segments(task_id).await?;
        db.update_task_progress(task_id, 0).await?;
    }

    let ftp_url = ftp_url.clone();
    let dest = dest.to_path_buf();
    let task_id = task_id.to_string();
    let db = db.clone();
    let progress_tx = progress_tx.clone();
    let cancel_token = cancel_token.clone();
    let speed_limiter = speed_limiter.clone();
    let tracker = tracker.clone();

    // The blocking thread reads FTP data and sends chunks via channel
    // to the async side which handles file I/O and progress reporting.
    let (chunk_tx, mut chunk_rx) = mpsc::channel::<Vec<u8>>(32);
    let (interrupter, sockets) = interrupt_pair();

    // Blocking FTP reader thread
    let ftp_reader = {
        let ftp_url = ftp_url.clone();
        let resume_offset = if resume { existing_len } else { 0 };
        let proxy = proxy_config.clone();
        let tracker_reader = tracker.clone();
        let size_known = total_bytes > 0;

        tokio::task::spawn_blocking(move || -> Result<(), DownloadError> {
            let proxy_opt = if proxy.is_active() {
                Some(&proxy)
            } else {
                None
            };
            let mut ftp = ftp_connect_sync_with_proxy(&ftp_url, proxy_opt, &sockets)?;

            if resume_offset > 0 {
                ftp.resume_transfer(resume_offset as usize).map_err(|e| {
                    if let suppaftp::FtpError::UnexpectedResponse(r) = &e
                        && (500..=504).contains(&r.status.code())
                    {
                        DownloadError::Other(format!("{REST_REJECTED_MSG}: {e}"))
                    } else {
                        ftp_error("FTP REST error", &e)
                    }
                })?;
            }

            let mut data_stream = open_data_with_epsv_fallback(
                &mut ftp,
                &ftp_url,
                proxy_opt,
                (resume_offset > 0).then_some(resume_offset as usize),
                &sockets,
                |f| f.retr_as_stream(&ftp_url.path),
            )
            .map_err(|e| ftp_error("FTP RETR error", &e))?;
            prepare_data_socket(data_stream.get_ref(), &sockets)?;

            let mut buf = vec![0u8; 64 * 1024];
            let mut consecutive_timeouts: u32 = 0;

            while !sockets.is_interrupted() {
                let read = {
                    let _transfer = tracker_reader.start(0);
                    data_stream.read(&mut buf)
                };
                match read {
                    Ok(0) => break,
                    Ok(n) => {
                        consecutive_timeouts = 0;
                        if chunk_tx.blocking_send(buf[..n].to_vec()).is_err() {
                            break; // receiver dropped
                        }
                    }
                    Err(e)
                        if e.kind() == std::io::ErrorKind::TimedOut
                            || e.kind() == std::io::ErrorKind::WouldBlock =>
                    {
                        consecutive_timeouts += 1;
                        if consecutive_timeouts >= MAX_CONSECUTIVE_TIMEOUTS {
                            abort_transfer(&mut ftp, data_stream, &sockets);
                            return Err(DownloadError::Other(format!(
                                "FTP read timed out {} consecutive times",
                                consecutive_timeouts
                            )));
                        }
                    }
                    Err(e) => {
                        abort_transfer(&mut ftp, data_stream, &sockets);
                        return Err(crate::net_failure::socket_error(
                            "FTP data connection error",
                            &e,
                        ));
                    }
                }
            }

            sockets.release()?;
            // BUG-FTP-CONTROL-IDLE-421 修复：读取 226 前给控制连接设超时，
            // 防止服务器 421 断开后 finalize_retr_stream 无限阻塞。
            // 无法设置超时就停止本次传输，不能让 blocking reader 无界挂起。
            set_control_timeouts(ftp.get_ref())?;
            match ftp.finalize_retr_stream(data_stream) {
                Ok(()) => {}
                // 大小未知时没有任何其它完整性核对手段，收尾应答异常（426/451、
                // 超时等）意味着传输可能被截断，必须作为失败重试。
                Err(e) if !size_known => {
                    quit_session(&mut ftp, &sockets);
                    return Err(DownloadError::Other(format!(
                        "FTP transfer did not complete cleanly: {e}"
                    )));
                }
                Err(error) => {
                    sockets.report_unless_interrupted(
                        "ftp-download",
                        "finalize known-size transfer",
                        &error,
                    );
                }
            }
            quit_session(&mut ftp, &sockets);
            Ok(())
        })
    };

    let open_from_zero = async || {
        OpenOptions::new()
            .write(true)
            .create_new(existing_size.is_none())
            .truncate(existing_size.is_some())
            .open(&dest)
            .await
    };
    // 本次打开的文件里已确认落盘的长度；`None` = 还没打开文件。
    let mut durable = None;
    // Every writer exit closes the channel and joins the blocking reader below.
    let writer_result = async {
        let mut downloaded = if resume { existing_len } else { 0 };
        let start_offset = downloaded;
        // A fresh output file is created on the first received byte, so a refused
        // or empty RETR leaves no temp file and never truncates a file this attempt
        // did not write. Resume reopens the partial that already exists.
        let mut file: Option<tokio::io::BufWriter<File>> = if resume {
            let f = OpenOptions::new().write(true).open(&dest).await?;
            let mut f = tokio::io::BufWriter::with_capacity(BUF_WRITER_CAPACITY, f);
            f.seek(std::io::SeekFrom::End(0)).await?;
            durable = Some(existing_len);
            Some(f)
        } else {
            None
        };
        // The actual file offset can differ from tasks.downloaded_bytes, and
        // REST fallback retries may have truncated it since the outer probe.
        // Establish this attempt's starting point before consuming body data.
        if progress_tx
            .send(ProgressUpdate {
                task_id: task_id.clone(),
                downloaded_bytes: downloaded,
                download_baseline: Some(downloaded),
                total_bytes,
                status: 1,
                ..Default::default()
            })
            .await
            .is_err()
        {
            tracing::debug!("FTP progress receiver closed");
            return Err(DownloadError::Cancelled);
        }
        let mut last_report = std::time::Instant::now();
        let mut last_db_save = std::time::Instant::now();
        loop {
            let bytes = tokio::select! {
                // 取消与数据同时就绪时取消优先：暂停后不再写入。
                biased;
                _ = cancel_token.cancelled() => {
                    persist_ftp_single_checkpoint(file.as_mut(), &db, &task_id, downloaded).await?;
                    return Err(DownloadError::Cancelled);
                }
                chunk = chunk_rx.recv() => match chunk { Some(bytes) => bytes, None => break },
            };
            let mut offset = 0;
            while offset < bytes.len() {
                let allowed = tokio::select! {
                    biased;
                    _ = cancel_token.cancelled() => {
                        persist_ftp_single_checkpoint(file.as_mut(), &db, &task_id, downloaded).await?;
                        return Err(DownloadError::Cancelled);
                    }
                    allowed = speed_limiter.consume((bytes.len() - offset) as u64) => allowed,
                };
                let end = offset + allowed as usize;
                let writer = match file.as_mut() {
                    Some(writer) => writer,
                    None => {
                        let opened = open_from_zero().await?;
                        durable = Some(0);
                        file.insert(tokio::io::BufWriter::with_capacity(
                            BUF_WRITER_CAPACITY,
                            opened,
                        ))
                    }
                };
                writer.write_all(&bytes[offset..end]).await?;
                downloaded += (end - offset) as i64;
                offset = end;
            }
            if last_report.elapsed().as_millis() >= 200 && !progress_tx.is_closed() {
                if progress_tx
                    .send(single_progress(&task_id, total_bytes, downloaded, &tracker))
                    .await
                    .is_err()
                {
                    tracing::debug!("FTP progress receiver closed");
                }
                last_report = std::time::Instant::now();
            }
            if last_db_save.elapsed().as_secs() >= DB_SAVE_INTERVAL_SECS {
                persist_ftp_single_checkpoint(file.as_mut(), &db, &task_id, downloaded).await?;
                if file.is_some() {
                    durable = Some(downloaded);
                }
                last_db_save = std::time::Instant::now();
            }
        }
        persist_ftp_single_checkpoint(file.as_mut(), &db, &task_id, downloaded).await?;
        Ok(downloaded - start_offset)
    }
    .await;
    if writer_result.is_err() {
        interrupter.interrupt();
    }
    chunk_rx.close();
    let reader_result = interrupter.join_reader(ftp_reader, &cancel_token).await;
    let received = match writer_result {
        Ok(received) => received,
        Err(error) => {
            if let Err(reader_error) = reader_result
                && !matches!(reader_error, DownloadError::Cancelled)
            {
                crate::logger::report_warning(
                    "ftp-download",
                    "stop reader after writer failure",
                    &reader_error,
                );
            }
            // 续传按文件长度接着下：写盘失败后，未确认落盘的尾部可能有空洞，必须截掉。
            if matches!(error, DownloadError::Io(_))
                && let Some(len) = durable
                && let Err(error) = truncate_partial(&dest, len).await
            {
                crate::logger::report_warning(
                    "ftp-download",
                    "drop unsynced tail after write failure",
                    &error,
                );
            }
            return Err(error);
        }
    };
    match reader_result {
        Err(DownloadError::Other(m)) if m.starts_with(REST_REJECTED_MSG) => {
            // A rejected REST cannot resume; reset only after the reader has exited.
            tokio::fs::remove_file(&dest).await?;
            db.update_task_progress(&task_id, 0).await?;
            Err(DownloadError::Other(m))
        }
        // A clean end without a single byte. A cancelled reader also ends cleanly,
        // so cancellation must not be mistaken for an empty remote file.
        Ok(()) if received == 0 => {
            if cancel_token.is_cancelled() {
                return Err(DownloadError::Cancelled);
            }
            if total_bytes > 0 {
                return Err(DownloadError::Other(format!(
                    "FTP server sent no data for a file declared as {total_bytes} bytes"
                )));
            }
            // Legitimately empty remote file: materialise the (empty) output.
            // A resumed partial already exists and is left as is.
            if !resume {
                crate::output::flush_data(&open_from_zero().await?).await?;
            }
            Ok(())
        }
        other => other,
    }
}

// ---------------------------------------------------------------------------
// Multi-segment FTP download
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
async fn ftp_download_multi_segment(
    task_id: &str,
    ftp_url: &FtpUrl,
    dest: &Path,
    total_bytes: i64,
    segment_count: i32,
    db: &Db,
    progress_tx: &ProgressSender,
    cancel_token: &CancellationToken,
    speed_limiter: &SpeedLimiter,
    proxy_config: &ProxyConfig,
    tracker: &TransferTracker,
    sink: &Arc<dyn EventSink>,
    spawn_gen: i64,
    max_connections: usize,
) -> Result<(), DownloadError> {
    crate::path_guard::ensure_parent(dest).await?;

    // Claim the layout epoch before loading rows or launching any writer.
    db.set_segments_epoch(task_id, spawn_gen).await?;

    // Load or create segment definitions
    let mut existing_segments = db.load_segments(task_id).await?;

    if !existing_segments.is_empty() {
        let db_downloaded: i64 = existing_segments.iter().map(|s| s.downloaded_bytes).sum();
        let file_len = match tokio::fs::metadata(dest).await {
            Ok(m) => m.len() as i64,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
            Err(error) => return Err(error.into()),
        };

        // 注意（best-effort）：本检查只能检测“临时文件被删除/整体截断”
        // （file_len==0 或明显小于 DB 记账量）。由于本函数随后会用
        // set_len(total_bytes) 稀疏预分配，多段乱序写入下 file_len 反映的是
        // “最高已写偏移”而非“实际已写内容总量”——即使中间段全是空洞（读为 0），
        // 只要末段写过一点 file_len 就会接近 total_bytes，使
        // `file_len < db_downloaded` 多为假，**无法**检测中间内容空洞。真正的
        // 内容正确性依赖多段启用前的 REST 偏移探测（verify_ftp_rest_*）与每段
        // 短读校验，不能依赖此处的 file_len 断言。
        if db_downloaded > 0 && (file_len == 0 || file_len < db_downloaded) {
            db.reset_segments_progress(task_id).await?;
            existing_segments = db.load_segments(task_id).await?;
        }

        if !existing_segments.is_empty() && total_bytes > 0 {
            let last_seg = existing_segments.iter().max_by_key(|s| s.index);
            if let Some(last) = last_seg
                && last.end_byte != total_bytes - 1
            {
                db.delete_segments(task_id).await?;
                existing_segments.clear();
            }
        }
    }

    let seg_defs: Vec<(i32, i64, i64, i64)> = if existing_segments.is_empty() {
        // 防御:用户手动把分段数设得比文件总字节数还大时,chunk_size = total/count
        // 会变 0,导致非末段 end_byte=-1 被跳过、只下载末段造成不完整传输。夹紧到
        // [1, total_bytes],保证每段至少 1 字节(自动分段路径永不触发,仅极端手动值)。
        let segment_count = if (segment_count as i64) > total_bytes {
            total_bytes.max(1) as i32
        } else {
            segment_count.max(1)
        };
        let chunk_size = total_bytes / segment_count as i64;
        let mut defs = Vec::new();
        for i in 0..segment_count {
            let start = i as i64 * chunk_size;
            let end = if i == segment_count - 1 {
                total_bytes - 1
            } else {
                (i as i64 + 1) * chunk_size - 1
            };
            defs.push((i, start, end, 0i64));
        }
        let db_segs: Vec<(i32, i64, i64)> = defs.iter().map(|(i, s, e, _)| (*i, *s, *e)).collect();
        db.insert_segments(task_id, &db_segs).await?;
        defs
    } else {
        existing_segments
            .iter()
            .map(|s| (s.index, s.start_byte, s.end_byte, s.downloaded_bytes))
            .collect()
    };

    let total_downloaded = Arc::new(AtomicI64::new(
        seg_defs.iter().map(|(_, _, _, d)| d).sum::<i64>(),
    ));

    let seg_states: Arc<StdMutex<Vec<SegmentProgressInfo>>> = Arc::new(StdMutex::new(
        seg_defs
            .iter()
            .map(|(idx, start, end, dl)| SegmentProgressInfo {
                index: *idx,
                start_byte: *start,
                end_byte: *end,
                downloaded_bytes: *dl,
                active: Some(false),
            })
            .collect(),
    ));

    // Pre-allocate file
    {
        let file = OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(dest)
            .await?;
        if file.metadata().await?.len() < total_bytes as u64 {
            file.set_len(total_bytes as u64).await?;
        }
    }

    // Use repaired segment checkpoints, not the independently persisted task
    // counter. No worker has started, so this contains restored bytes only.
    let baseline = total_downloaded.load(Ordering::Relaxed);
    if progress_tx
        .send(ProgressUpdate {
            task_id: task_id.to_owned(),
            downloaded_bytes: baseline,
            download_baseline: Some(baseline),
            total_bytes,
            status: 1,
            ..Default::default()
        })
        .await
        .is_err()
    {
        tracing::debug!("FTP progress receiver closed");
        return Err(DownloadError::Cancelled);
    }

    // Limit concurrent FTP connections to avoid server-side per-IP limits
    // (most FTP servers cap at 5-10 simultaneous connections per IP).
    let slots = Arc::new(FtpSlots::new(max_connections));
    let mut handles = Vec::new();

    for (idx, start, end, already_downloaded) in &seg_defs {
        let actual_start = start + already_downloaded;
        if actual_start > *end {
            continue;
        }

        let ftp_url = ftp_url.clone();
        let dest = dest.to_path_buf();
        let cancel = cancel_token.clone();
        let total_dl = total_downloaded.clone();
        let seg_states = seg_states.clone();
        let db = db.clone();
        let task_id = task_id.to_string();
        let seg_idx = *idx;
        let seg_start = *start;
        let seg_end = *end;
        let progress_tx = progress_tx.clone();
        let total = total_bytes;
        let limiter = speed_limiter.clone();
        let slots = Arc::clone(&slots);
        let proxy = proxy_config.clone();
        let tracker = tracker.clone();
        let sink = sink.clone();
        let parallelism = max_connections as u32;

        let handle = tokio::spawn(async move {
            let result = ftp_do_segment_with_retry(
                &task_id,
                seg_idx,
                &ftp_url,
                &dest,
                seg_start,
                actual_start,
                seg_end,
                &cancel,
                &total_dl,
                total,
                &db,
                &progress_tx,
                &seg_states,
                &limiter,
                &proxy,
                &tracker,
                sink.as_ref(),
                spawn_gen,
                parallelism,
                &slots,
            )
            .await;
            // 立即停掉其余段：外层按序等待，可能正等着还在排队的段。
            if let Err(error) = &result
                && !matches!(error, DownloadError::Cancelled)
            {
                cancel.cancel();
            }
            result
        });
        handles.push(handle);
    }

    let mut final_error = None;
    for handle in handles {
        let result = match handle.await {
            Ok(result) => result,
            Err(error) if error.is_cancelled() => {
                tracing::debug!("FTP worker task cancelled");
                Err(DownloadError::Cancelled)
            }
            Err(error) => Err(DownloadError::Other(format!(
                "FTP worker join failed: {error}"
            ))),
        };
        if let Err(error) = result {
            if !matches!(error, DownloadError::Cancelled) {
                cancel_token.cancel();
            }
            if final_error.is_none()
                || matches!(final_error, Some(DownloadError::Cancelled))
                    && !matches!(error, DownloadError::Cancelled)
            {
                final_error = Some(error);
            } else if !matches!(error, DownloadError::Cancelled) {
                crate::logger::report_warning(
                    "ftp-download",
                    "stop another segment after failure",
                    &error,
                );
            }
        }
    }

    if let Some(err) = final_error {
        return Err(err);
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Per-segment download with retry
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
async fn ftp_do_segment_with_retry(
    task_id: &str,
    seg_idx: i32,
    ftp_url: &FtpUrl,
    dest: &Path,
    seg_start: i64,
    mut actual_start: i64,
    seg_end: i64,
    cancel: &CancellationToken,
    total_downloaded: &AtomicI64,
    total_bytes: i64,
    db: &Db,
    progress_tx: &ProgressSender,
    seg_states: &Arc<StdMutex<Vec<SegmentProgressInfo>>>,
    speed_limiter: &SpeedLimiter,
    proxy_config: &ProxyConfig,
    tracker: &TransferTracker,
    sink: &dyn EventSink,
    spawn_gen: i64,
    parallelism: u32,
    slots: &FtpSlots,
) -> Result<(), DownloadError> {
    let mut permit = slots.acquire(cancel).await?;
    let mut attempts = 0u32;

    loop {
        match ftp_do_segment(
            task_id,
            seg_idx,
            ftp_url,
            dest,
            seg_start,
            actual_start,
            seg_end,
            cancel,
            total_downloaded,
            total_bytes,
            db,
            progress_tx,
            seg_states,
            speed_limiter,
            proxy_config,
            tracker,
            spawn_gen,
            parallelism,
        )
        .await
        {
            Ok(()) => return Ok(()),
            Err(DownloadError::Cancelled) => return Err(DownloadError::Cancelled),
            Err(e) => {
                if cancel.is_cancelled() {
                    return Err(e);
                }
                // 连接数超限不算本段失败：收回名额，等其他段空出连接。
                if is_connection_limit(&e) && slots.shrink() {
                    log_info!(
                        "[ftp-download] task {} segment {} waits for a free connection: {}",
                        task_id,
                        seg_idx,
                        e
                    );
                    permit.forget();
                    permit = slots.acquire(cancel).await?;
                    continue;
                }
                attempts += 1;
                if attempts >= MAX_RETRIES {
                    return Err(e);
                }
                let segs = db.load_segments(task_id).await?;
                if let Some(seg) = segs.iter().find(|s| s.index == seg_idx) {
                    actual_start = seg_start + seg.downloaded_bytes;
                    if actual_start > seg_end {
                        return Ok(());
                    }
                }
                if let Err(journal_error) = crate::task_activity::record(
                    db,
                    sink,
                    task_id,
                    "retry",
                    format!(
                        "FTP 段 {seg_idx} 第 {attempts}/{MAX_RETRIES} 次尝试失败，即将重试：{e}"
                    ),
                    None,
                )
                .await
                {
                    crate::log_error!("[task-activity] failed to persist retry: {}", journal_error);
                }
                let delay = RETRY_BASE_DELAY * 2u32.saturating_pow(attempts - 1);
                tokio::select! {
                    _ = cancel.cancelled() => return Err(DownloadError::Cancelled),
                    _ = tokio::time::sleep(delay) => {}
                }
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Single segment download (blocking FTP reader + async file writer)
// ---------------------------------------------------------------------------

/// Each FTP segment: blocking thread reads from FTP, sends chunks via channel;
/// async side handles file seek/write, speed limiting, and progress reporting.
#[allow(clippy::too_many_arguments)]
async fn ftp_do_segment(
    task_id: &str,
    seg_idx: i32,
    ftp_url: &FtpUrl,
    dest: &Path,
    seg_start: i64,
    actual_start: i64,
    seg_end: i64,
    cancel: &CancellationToken,
    total_downloaded: &AtomicI64,
    total_bytes: i64,
    db: &Db,
    progress_tx: &ProgressSender,
    seg_states: &Arc<StdMutex<Vec<SegmentProgressInfo>>>,
    speed_limiter: &SpeedLimiter,
    proxy_config: &ProxyConfig,
    tracker: &TransferTracker,
    spawn_gen: i64,
    parallelism: u32,
) -> Result<(), DownloadError> {
    let bytes_needed = (seg_end - actual_start + 1) as u64;
    if cancel.is_cancelled() {
        return Err(DownloadError::Cancelled);
    }
    let (interrupter, sockets) = interrupt_pair();

    // Channel for data chunks from blocking reader to async writer.
    let (chunk_tx, mut chunk_rx) = mpsc::channel::<Vec<u8>>(16);

    // Blocking FTP reader
    let ftp_reader = {
        let ftp_url = ftp_url.clone();
        let seg_bytes_needed = bytes_needed;
        let proxy = proxy_config.clone();
        let tracker_reader = tracker.clone();

        tokio::task::spawn_blocking(move || -> Result<(), DownloadError> {
            let proxy_opt = if proxy.is_active() {
                Some(&proxy)
            } else {
                None
            };
            let mut ftp = ftp_connect_sync_with_proxy(&ftp_url, proxy_opt, &sockets)?;

            ftp.resume_transfer(actual_start as usize)
                .map_err(|e| ftp_error(&format!("FTP REST error (seg {seg_idx})"), &e))?;

            let mut data_stream = open_data_with_epsv_fallback(
                &mut ftp,
                &ftp_url,
                proxy_opt,
                Some(actual_start as usize),
                &sockets,
                |f| f.retr_as_stream(&ftp_url.path),
            )
            .map_err(|e| ftp_error(&format!("FTP RETR error (seg {seg_idx})"), &e))?;
            prepare_data_socket(data_stream.get_ref(), &sockets)?;

            let mut buf = vec![0u8; 64 * 1024];
            let mut bytes_read: u64 = 0;
            let mut consecutive_timeouts: u32 = 0;

            while !sockets.is_interrupted() {
                let remaining = seg_bytes_needed - bytes_read;
                if remaining == 0 {
                    break;
                }
                let to_read = (remaining as usize).min(buf.len());

                let read = {
                    let _transfer = tracker_reader.start(seg_idx);
                    data_stream.read(&mut buf[..to_read])
                };
                match read {
                    Ok(0) => break,
                    Ok(n) => {
                        consecutive_timeouts = 0;
                        bytes_read += n as u64;
                        if chunk_tx.blocking_send(buf[..n].to_vec()).is_err() {
                            break;
                        }
                    }
                    Err(e)
                        if e.kind() == std::io::ErrorKind::TimedOut
                            || e.kind() == std::io::ErrorKind::WouldBlock =>
                    {
                        consecutive_timeouts += 1;
                        if consecutive_timeouts >= MAX_CONSECUTIVE_TIMEOUTS {
                            abort_transfer(&mut ftp, data_stream, &sockets);
                            return Err(DownloadError::Other(format!(
                                "FTP segment {} read timed out {} consecutive times",
                                seg_idx, consecutive_timeouts
                            )));
                        }
                    }
                    Err(e) => {
                        abort_transfer(&mut ftp, data_stream, &sockets);
                        return Err(crate::net_failure::socket_error(
                            "FTP data connection error",
                            &e,
                        ));
                    }
                }
            }

            sockets.ensure_active()?;
            // 短读校验：若未被取消却读到的字节数少于本段所需（服务器/网络在
            // 段中途提前关闭数据连接、chunked 提前 EOF 等），必须报错而非当成
            // 正常完成——否则该段会留下未下载的尾部（预分配区域恒为 0 字节），
            // 导致整任务在最终完整性校验处失败且无法重试。
            //
            // 此处返回 Err 后，writer 已在 reader_result? 之前完成 flush 与
            // update_segment_progress 落库，故 DB 偏移准确；
            // ftp_do_segment_with_retry 会以 seg_start+downloaded 重发 REST 续传
            // 本段，而不是让整任务失败。
            if bytes_read < seg_bytes_needed {
                abort_transfer(&mut ftp, data_stream, &sockets);
                return Err(DownloadError::Other(crate::net_failure::append_tag(
                    format!(
                        "FTP segment {seg_idx} closed early: got {bytes_read}/{seg_bytes_needed} bytes"
                    ),
                    Some(crate::net_failure::NetFailure::Interrupted),
                )));
            }

            sockets.release()?;
            // BUG-FTP-CONTROL-IDLE-421 修复：读取 226 前给控制连接设超时，
            // 防止服务器 421 断开后 finalize_retr_stream 无限阻塞。
            // 无法设置超时就停止本次传输，不能让 blocking reader 无界挂起。
            set_control_timeouts(ftp.get_ref())?;
            if let Err(error) = ftp.finalize_retr_stream(data_stream) {
                sockets.report_unless_interrupted(
                    "ftp-download",
                    "finalize known-size transfer",
                    &error,
                );
            }
            quit_session(&mut ftp, &sockets);
            Ok(())
        })
    };

    let mut seg_downloaded = actual_start - seg_start;
    let mut durable_downloaded = seg_downloaded;
    let writer_result = async {
        let raw_file = OpenOptions::new().write(true).open(dest).await?;
        let mut file = tokio::io::BufWriter::with_capacity(BUF_WRITER_CAPACITY, raw_file);
        file.seek(std::io::SeekFrom::Start(actual_start as u64)).await?;
        let mut last_report = std::time::Instant::now();
        let mut last_db_save = std::time::Instant::now();
        loop {
            let bytes = tokio::select! {
                // 同单流：取消优先于已就绪的数据。
                biased;
                _ = cancel.cancelled() => {
                    file.flush().await?;
                    crate::output::flush_data(file.get_ref()).await?;
                    durable_downloaded = seg_downloaded;
                    db.update_segment_progress_bounded(task_id, seg_idx, durable_downloaded, seg_start, spawn_gen).await?;
                    return Err(DownloadError::Cancelled);
                }
                chunk = chunk_rx.recv() => match chunk { Some(bytes) => bytes, None => break },
            };
            let mut offset = 0;
            while offset < bytes.len() {
                let allowed = tokio::select! {
                    biased;
                    _ = cancel.cancelled() => {
                        file.flush().await?;
                        crate::output::flush_data(file.get_ref()).await?;
                        durable_downloaded = seg_downloaded;
                        db.update_segment_progress_bounded(task_id, seg_idx, durable_downloaded, seg_start, spawn_gen).await?;
                        return Err(DownloadError::Cancelled);
                    }
                    allowed = speed_limiter.consume((bytes.len() - offset) as u64) => allowed,
                };
                let end = offset + allowed as usize;
                file.write_all(&bytes[offset..end]).await?;
                let written = (end - offset) as i64;
                seg_downloaded += written;
                total_downloaded.fetch_add(written, Ordering::Relaxed);
                offset = end;
            }
            if let Ok(mut states) = seg_states.lock()
                && let Some(s) = states.iter_mut().find(|s| s.index == seg_idx)
            { s.downloaded_bytes = seg_downloaded; }
            if last_report.elapsed().as_millis() >= 200 && !progress_tx.is_closed() {
                let (mut snapshot, sample_sequence) = {
                    let states = seg_states.lock().unwrap_or_else(|e| e.into_inner());
                    (states.clone(), crate::transfer_activity::next_sample_sequence())
                };
                let current_total = snapshot.iter().map(|s| s.downloaded_bytes).sum();
                for segment in &mut snapshot { segment.active = Some(tracker.is_active(segment.index)); }
                let runtime = ftp_runtime(task_id, total_bytes, parallelism, tracker, &snapshot, sample_sequence);
                if progress_tx.send(ProgressUpdate {
                    task_id: task_id.to_owned(), downloaded_bytes: current_total, total_bytes,
                    status: 1, segment_details: Some(snapshot), runtime: Some(runtime),
                    ..Default::default()
                }).await.is_err() { tracing::debug!("FTP progress receiver closed"); }
                last_report = std::time::Instant::now();
            }
            if last_db_save.elapsed().as_secs() >= DB_SAVE_INTERVAL_SECS {
                file.flush().await?;
                crate::output::flush_data(file.get_ref()).await?;
                durable_downloaded = seg_downloaded;
                db.update_segment_progress_bounded(task_id, seg_idx, durable_downloaded, seg_start, spawn_gen).await?;
                last_db_save = std::time::Instant::now();
            }
        }
        file.flush().await?;
        crate::output::flush_data(file.get_ref()).await?;
        durable_downloaded = seg_downloaded;
        db.update_segment_progress_bounded(task_id, seg_idx, durable_downloaded, seg_start, spawn_gen).await?;
        Ok::<(), DownloadError>(())
    }.await;
    if let Ok(mut states) = seg_states.lock()
        && let Some(s) = states.iter_mut().find(|s| s.index == seg_idx)
    {
        s.downloaded_bytes = durable_downloaded;
    }
    if writer_result.is_err() {
        interrupter.interrupt();
    }
    chunk_rx.close();
    let reader_result = interrupter.join_reader(ftp_reader, cancel).await;
    if let Err(error) = writer_result {
        if let Err(reader_error) = reader_result
            && !matches!(reader_error, DownloadError::Cancelled)
        {
            crate::logger::report_warning(
                "ftp-download",
                "stop segment reader after writer failure",
                &reader_error,
            );
        }
        return Err(error);
    }
    reader_result
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::{hex_nibble, parse_ftp_url, url_decode};
    use std::io::Read;
    use std::path::{Path, PathBuf};
    use std::time::Duration;

    use std::sync::Arc;
    use std::sync::atomic::Ordering;

    /// 单 IP 连接数超限：逐个收回名额，最后一个留给仍在下载的段。
    #[test]
    fn a_connection_limit_shrinks_slots_down_to_one() {
        use suppaftp::{FtpError, Status, types::Response};
        let refused = |code: u32| {
            let response = Response::new(Status::from(code), b"too many connections".to_vec());
            super::ftp_error("FTP login error", &FtpError::UnexpectedResponse(response))
        };
        assert!(super::is_connection_limit(&refused(421)));
        assert!(super::is_connection_limit(&refused(530)));
        assert!(!super::is_connection_limit(&refused(550)));

        let slots = super::FtpSlots::new(3);
        assert!(slots.shrink());
        assert!(slots.shrink());
        assert!(!slots.shrink());
    }

    /// 写盘失败后只保留确认落盘的前缀，续传才不会跳过空洞。
    #[tokio::test]
    async fn an_unsynced_tail_is_cut_off() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("a.fdownloading");
        std::fs::write(&path, b"durable-unsynced")?;
        super::truncate_partial(&path, 7).await?;
        assert_eq!(std::fs::read(&path)?, b"durable");
        Ok(())
    }

    // -----------------------------------------------------------------------
    // Bug #9: url_decode — custom implementation unsafe on invalid sequences
    // -----------------------------------------------------------------------

    #[test]
    fn url_decode_basic_ascii() {
        assert_eq!(url_decode("hello"), "hello");
    }

    #[test]
    fn url_decode_percent_encoded_space() {
        assert_eq!(url_decode("hello%20world"), "hello world");
    }

    #[test]
    fn url_decode_chinese_utf8() {
        // "文件" in UTF-8 = E6 96 87 E4 BB B6
        assert_eq!(url_decode("%E6%96%87%E4%BB%B6"), "文件");
    }

    #[test]
    fn url_decode_invalid_percent_sequence_passthrough() {
        // "%ZZ" is not valid hex — should pass through literally
        assert_eq!(url_decode("%ZZtest"), "%ZZtest");
    }

    #[test]
    fn url_decode_truncated_percent_at_end() {
        // "%" at end of string with fewer than 2 chars following
        assert_eq!(url_decode("test%"), "test%");
        assert_eq!(url_decode("test%2"), "test%2");
    }

    #[test]
    fn url_decode_undecodable_bytes_fall_back_to_windows_1252() {
        // 0xFF 0xFE 既不是合法 UTF-8 也不是合法 GBK/Big5/Shift_JIS 序列：旧式字节解码恒成功，
        // 末位兜底按 windows-1252 解码，不再回退成原始 `%FF%FE` 字符串。
        let result = url_decode("%FF%FE");
        assert_eq!(result, "ÿþ");
    }

    #[test]
    fn url_decode_gbk_chinese_path() {
        // GBK 编码的 “文件.txt”。UTF-8 解码必然失败，必须回退 GBK。
        let result = url_decode("/pub/%CE%C4%BC%FE.txt");
        assert_eq!(result, "/pub/文件.txt");
    }

    #[test]
    fn url_decode_mixed_encoded_and_plain() {
        assert_eq!(url_decode("my%20file%28copy%29.txt"), "my file(copy).txt");
    }

    // -----------------------------------------------------------------------
    // FX01: url_decode 不得在非 char 边界处 panic
    // -----------------------------------------------------------------------

    #[test]
    fn hex_nibble_parses_valid_and_rejects_invalid() {
        assert_eq!(hex_nibble(b'0'), Some(0));
        assert_eq!(hex_nibble(b'9'), Some(9));
        assert_eq!(hex_nibble(b'a'), Some(10));
        assert_eq!(hex_nibble(b'f'), Some(15));
        assert_eq!(hex_nibble(b'A'), Some(10));
        assert_eq!(hex_nibble(b'F'), Some(15));
        assert_eq!(hex_nibble(b'g'), None);
        assert_eq!(hex_nibble(b'%'), None);
        // 多字节 UTF-8 字符的首字节绝不能被当作合法 nibble。
        assert_eq!(hex_nibble("折".as_bytes()[0]), None);
    }

    #[test]
    fn url_decode_percent_followed_by_literal_multibyte_no_panic() {
        // `%` 后紧跟字面多字节 UTF-8 字符（如 "50%折扣.txt"）。旧实现用
        // &s[i+1..i+3] 切片会落在 "折" 字符内部触发 char-boundary panic。
        // 字节级解析下：`%` 后的字节不是合法 hex nibble，应原样保留。
        let input = "50%折扣.txt";
        let decoded = url_decode(input);
        assert_eq!(decoded, input);
    }

    #[test]
    fn url_decode_percent_one_hex_then_multibyte_no_panic() {
        // `%a折`：`%` 后第一个字节 'a' 是合法 nibble，但第二个字节是 "折" 的
        // 首字节（非 hex）。必须不 panic 且原样保留 '%'。
        let input = "x%a折y";
        let decoded = url_decode(input);
        assert_eq!(decoded, input);
    }

    #[test]
    fn url_decode_valid_encoding_still_works_after_byte_rewrite() {
        // 确认字节级重写后合法编码仍正确解码（回归保护）。
        assert_eq!(url_decode("%2F"), "/");
        assert_eq!(url_decode("a%2Bb"), "a+b");
    }

    // -----------------------------------------------------------------------
    // FTP URL parsing: parse_ftp_url
    // -----------------------------------------------------------------------

    #[test]
    fn parse_ftp_url_basic() {
        let u = parse_ftp_url("ftp://example.com/pub/file.iso");
        assert!(u.is_ok());
        let u = u.unwrap_or_else(|_| unreachable!());
        assert_eq!(u.host, "example.com");
        assert_eq!(u.port, 21);
        assert_eq!(u.username, "anonymous");
        assert_eq!(u.password, "anonymous@");
        assert_eq!(u.path, "/pub/file.iso");
    }

    #[test]
    fn parse_ftp_url_with_credentials() {
        let u = parse_ftp_url("ftp://user:pass@host.com/dir/file.txt");
        assert!(u.is_ok());
        let u = u.unwrap_or_else(|_| unreachable!());
        assert_eq!(u.username, "user");
        assert_eq!(u.password, "pass");
        assert_eq!(u.host, "host.com");
        assert_eq!(u.path, "/dir/file.txt");
    }

    #[test]
    fn parse_ftp_url_password_with_at_sign() {
        // password contains '@' — rfind('@') should handle this
        let u = parse_ftp_url("ftp://user:p%40ss@host.com/file.bin");
        assert!(u.is_ok());
        let u = u.unwrap_or_else(|_| unreachable!());
        assert_eq!(u.username, "user");
        assert_eq!(u.password, "p@ss"); // %40 decoded to @
        assert_eq!(u.host, "host.com");
    }

    #[test]
    fn parse_ftp_url_with_port() {
        let u = parse_ftp_url("ftp://host.com:2121/file.zip");
        assert!(u.is_ok());
        let u = u.unwrap_or_else(|_| unreachable!());
        assert_eq!(u.port, 2121);
    }

    #[test]
    fn parse_ftp_url_not_ftp_scheme() {
        let u = parse_ftp_url("http://example.com/file");
        assert!(u.is_err());
    }

    #[test]
    fn parse_ftp_url_empty_host() {
        let u = parse_ftp_url("ftp:///path/file");
        assert!(u.is_err());
    }

    #[test]
    fn parse_ftp_url_no_path() {
        let u = parse_ftp_url("ftp://host.com");
        assert!(u.is_ok());
        let u = u.unwrap_or_else(|_| unreachable!());
        assert_eq!(u.path, "/");
    }

    #[test]
    fn parse_ftp_url_encoded_path() {
        let u = parse_ftp_url("ftp://host.com/%E6%96%87%E4%BB%B6.txt");
        assert!(u.is_ok());
        let u = u.unwrap_or_else(|_| unreachable!());
        assert_eq!(u.path, "/文件.txt");
    }

    #[test]
    fn parse_ftp_url_at_in_path_is_not_userinfo() {
        let u = parse_ftp_url("ftp://ftp.example.com/pub/icon@2x.png")
            .unwrap_or_else(|_| unreachable!());
        assert_eq!(u.host, "ftp.example.com");
        assert_eq!(u.username, "anonymous");
        assert_eq!(u.path, "/pub/icon@2x.png");

        let u =
            parse_ftp_url("ftp://u:p@ss@host:2121/dir/a@b.txt").unwrap_or_else(|_| unreachable!());
        assert_eq!(u.host, "host");
        assert_eq!(u.port, 2121);
        assert_eq!(u.username, "u");
        assert_eq!(u.password, "p@ss");
        assert_eq!(u.path, "/dir/a@b.txt");
    }

    #[test]
    fn parse_ftp_url_rejects_control_chars() {
        assert!(parse_ftp_url("ftp://h/%0D%0ADELE%20x").is_err());
        assert!(parse_ftp_url("ftp://h/a%00b").is_err());
        assert!(parse_ftp_url("ftp://u%0D%0ASITE:p@h/f").is_err());
        assert!(parse_ftp_url("ftp://u:p%0Aq@h/f").is_err());
        assert!(parse_ftp_url("ftp://u:p@h/f%20g").is_ok());
    }

    #[test]
    fn no_proxy_matching() {
        use super::host_matches_no_proxy as m;
        assert!(m("nas.local", "*.local"));
        assert!(m("nas.local", ".local, other"));
        assert!(m("192.168.1.5", "192.168.0.0/16"));
        assert!(m("localhost", "localhost;x"));
        assert!(m("anything", "*"));
        assert!(!m("example.com", "*.local,192.168.0.0/16"));
        assert!(!m("notlocal", ".local"));
        assert!(!m("10.0.0.1", "192.168.0.0/16"));
    }

    #[test]
    fn passive_setup_failures_are_distinguished_from_rejected_retr() {
        use suppaftp::{FtpError, Status, types::Response};
        let reply =
            |code: u32| FtpError::UnexpectedResponse(Response::new(Status::from(code), vec![]));
        assert!(super::is_passive_setup_failure(&reply(502)));
        assert!(super::is_passive_setup_failure(&reply(500)));
        assert!(super::is_passive_setup_failure(&reply(425)));
        assert!(super::is_passive_setup_failure(&FtpError::ConnectionError(
            std::io::Error::from(std::io::ErrorKind::TimedOut)
        )));
        assert!(super::is_passive_setup_failure(&FtpError::BadResponse));
        // RETR 本身被拒（文件不存在/无权限）换 EPSV 也无济于事。
        assert!(!super::is_passive_setup_failure(&reply(550)));
        assert!(!super::is_passive_setup_failure(&reply(450)));
    }

    #[test]
    fn no_proxy_hit_counts_as_direct_connection() {
        use crate::proxy_config::{ProxyConfig, ProxyMode, ProxyType};
        let url = super::FtpUrl {
            host: "nas.local".to_string(),
            port: 21,
            username: String::new(),
            password: String::new(),
            path: "/f".to_string(),
        };
        let proxy = ProxyConfig {
            mode: ProxyMode::Manual,
            proxy_type: ProxyType::Socks5,
            host: "127.0.0.1".to_string(),
            port: 1080,
            username: String::new(),
            password: String::new(),
            no_proxy_list: "*.local".to_string(),
            rules: None,
        };
        assert!(!super::connects_via_proxy(&url, Some(&proxy)));
        let remote = super::FtpUrl {
            host: "ftp.example.com".to_string(),
            ..url
        };
        assert!(super::connects_via_proxy(&remote, Some(&proxy)));
        assert!(!super::connects_via_proxy(&remote, None));
    }

    /// 最小 FTP 服务器:`refuse_pasv` 时 PASV 回 502(只支持 EPSV);`reject_retr` 时
    /// RETR 回 550。返回 `(控制端口, 控制连接数, 收到的命令)`。
    #[allow(clippy::type_complexity)]
    fn spawn_fake_ftp(
        refuse_pasv: bool,
        reject_retr: bool,
        payload: &'static [u8],
    ) -> std::io::Result<(
        u16,
        Arc<std::sync::atomic::AtomicUsize>,
        Arc<std::sync::Mutex<Vec<String>>>,
    )> {
        spawn_fake_ftp_with_mdtm(refuse_pasv, reject_retr, payload, None)
    }

    /// 同 [`spawn_fake_ftp`]；`mdtm = Some("YYYYMMDDhhmmss")` 时 MDTM 回 213，否则 502。
    #[allow(clippy::type_complexity)]
    fn spawn_fake_ftp_with_mdtm(
        refuse_pasv: bool,
        reject_retr: bool,
        payload: &'static [u8],
        mdtm: Option<&'static str>,
    ) -> std::io::Result<(
        u16,
        Arc<std::sync::atomic::AtomicUsize>,
        Arc<std::sync::Mutex<Vec<String>>>,
    )> {
        spawn_fake_ftp_with_options(refuse_pasv, reject_retr, Rest::Ignore, payload, mdtm, None)
    }

    /// 假服务器怎样对待 REST。
    #[derive(Clone, Copy, PartialEq)]
    enum Rest {
        /// 回 350，却总是从头发送。
        Ignore,
        /// 回 502：不支持断点续传。
        Reject,
        /// 从给定位置发送。
        Honor,
    }

    /// 同 [`spawn_fake_ftp_with_mdtm`]，另指定 REST 的行为。
    #[allow(clippy::type_complexity)]
    fn spawn_fake_ftp_with_options(
        refuse_pasv: bool,
        reject_retr: bool,
        rest: Rest,
        payload: &'static [u8],
        mdtm: Option<&'static str>,
        late_collision: Option<PathBuf>,
    ) -> std::io::Result<(
        u16,
        Arc<std::sync::atomic::AtomicUsize>,
        Arc<std::sync::Mutex<Vec<String>>>,
    )> {
        use std::io::{BufRead, BufReader, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind(("127.0.0.1", 0))?;
        let port = listener.local_addr()?.port();
        let connections = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let commands = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let (conn_count, seen) = (Arc::clone(&connections), Arc::clone(&commands));
        std::thread::spawn(move || {
            for control in listener.incoming() {
                let Ok(control) = control else { return };
                conn_count.fetch_add(1, Ordering::SeqCst);
                let seen = Arc::clone(&seen);
                let late_collision = late_collision.clone();
                std::thread::spawn(move || {
                    let Ok(reader_half) = control.try_clone() else {
                        return;
                    };
                    let mut reader = BufReader::new(reader_half);
                    let mut control = control;
                    let mut data_listener: Option<TcpListener> = None;
                    let mut offset = 0_usize;
                    if let Err(error) = control.write_all(b"220 ready\r\n") {
                        tracing::debug!(%error, "test FTP client closed connection");
                        return;
                    }
                    let mut line = String::new();
                    loop {
                        line.clear();
                        match reader.read_line(&mut line) {
                            Ok(0) => return,
                            Ok(_) => {}
                            Err(error) => {
                                tracing::debug!(%error, "test FTP control connection closed");
                                return;
                            }
                        }
                        let command = line.trim().to_string();
                        if let Ok(mut seen) = seen.lock() {
                            seen.push(command.clone());
                        }
                        let verb = command.split_whitespace().next().unwrap_or("");
                        let reply: String = match verb {
                            "USER" => "331 need password\r\n".to_string(),
                            "PASS" => "230 logged in\r\n".to_string(),
                            "TYPE" => "200 binary\r\n".to_string(),
                            "SIZE" => format!("213 {}\r\n", payload.len()),
                            "REST" if rest == Rest::Reject => {
                                "502 REST not supported\r\n".to_string()
                            }
                            "REST" => {
                                if rest == Rest::Honor {
                                    offset = command
                                        .split_whitespace()
                                        .nth(1)
                                        .and_then(|value| value.parse().ok())
                                        .unwrap_or_default();
                                }
                                "350 restarting\r\n".to_string()
                            }
                            "MDTM" => match mdtm {
                                Some(time) => format!("213 {time}\r\n"),
                                None => "502 MDTM not implemented\r\n".to_string(),
                            },
                            "PASV" if refuse_pasv => "502 PASV not implemented\r\n".to_string(),
                            "PASV" | "EPSV" => {
                                let Ok(data) = TcpListener::bind(("127.0.0.1", 0)) else {
                                    return;
                                };
                                let data_port =
                                    data.local_addr().map(|a| a.port()).unwrap_or_default();
                                data_listener = Some(data);
                                if verb == "PASV" {
                                    format!(
                                        "227 Entering Passive Mode (127,0,0,1,{},{})\r\n",
                                        data_port >> 8,
                                        data_port & 0xff
                                    )
                                } else {
                                    format!(
                                        "229 Entering Extended Passive Mode (|||{data_port}|)\r\n"
                                    )
                                }
                            }
                            "RETR" if reject_retr => "550 no such file\r\n".to_string(),
                            "RETR" => {
                                if let Some(path) = &late_collision
                                    && let Err(error) = std::fs::write(path, b"existing output")
                                {
                                    tracing::error!(%error, "creating the late FTP name collision");
                                    return;
                                }
                                if let Err(error) =
                                    control.write_all(b"150 opening data connection\r\n")
                                {
                                    tracing::debug!(%error, "test FTP client closed connection");
                                    return;
                                }
                                let body = payload.get(std::mem::take(&mut offset)..);
                                if let Some(data) = data_listener.take()
                                    && let Ok((mut stream, _)) = data.accept()
                                    && let Err(error) = stream.write_all(body.unwrap_or_default())
                                {
                                    tracing::debug!(%error, "test FTP client closed connection");
                                    return;
                                }
                                "226 transfer complete\r\n".to_string()
                            }
                            "QUIT" => {
                                if let Err(error) = control.write_all(b"221 bye\r\n") {
                                    tracing::debug!(%error, "test FTP client closed connection");
                                    return;
                                }
                                return;
                            }
                            _ => "502 not implemented\r\n".to_string(),
                        };
                        if let Err(error) = control.write_all(reply.as_bytes()) {
                            tracing::debug!(%error, "test FTP client closed connection");
                            return;
                        }
                    }
                });
            }
        });
        Ok((port, connections, commands))
    }

    /// 多段写满后才发现服务器忽略 REST：这些字节已错位，须整份重下，不能当作已收完。
    #[tokio::test]
    async fn a_full_multi_segment_partial_is_not_trusted_after_downgrade()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_restarts_when_rest_is_ignored(true, 2).await
    }

    /// 降级单流下到一半暂停：恢复时不能再按偏移续传，否则整份内容会接在残片后面。
    #[tokio::test]
    async fn a_downgraded_single_stream_restarts_instead_of_resuming()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_restarts_when_rest_is_ignored(false, 2).await?;
        // 用户本来就只用一个线程。
        assert_restarts_when_rest_is_ignored(false, 1).await
    }

    async fn assert_restarts_when_rest_is_ignored(
        multi_segment: bool,
        threads: i32,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let replaced = stale_partial_is_replaced(Rest::Ignore, None, multi_segment, threads);
        assert!(replaced.await?, "the stale bytes must be replaced");
        Ok(())
    }

    /// 暂停期间服务器换上同样大小的新文件：修改时间变了就从头下载，没变照常续传。
    #[tokio::test]
    async fn a_same_size_replacement_is_not_spliced_onto_the_old_partial()
    -> Result<(), Box<dyn std::error::Error>> {
        for (multi_segment, threads) in [(false, 1), (true, 2)] {
            for (mdtm, replaced) in [("20260318122819", false), ("20260319122819", true)] {
                assert_eq!(
                    stale_partial_is_replaced(Rest::Honor, Some(mdtm), multi_segment, threads)
                        .await?,
                    replaced,
                    "multi_segment={multi_segment} mdtm={mdtm}"
                );
            }
        }
        Ok(())
    }

    /// 换成更大的文件而旧残片暂时删不掉：不能先记下新大小，否则下次会接在旧残片后面续写。
    #[tokio::test]
    async fn a_partial_that_cannot_be_removed_stays_recognised_as_stale()
    -> Result<(), Box<dyn std::error::Error>> {
        static PAYLOAD: [u8; 2 * 1024 * 1024] = [7; 2 * 1024 * 1024];
        let dir = tempfile::tempdir()?;
        let (port, _, _) =
            spawn_fake_ftp_with_options(false, false, Rest::Honor, &PAYLOAD, None, None)?;
        let mut engine = ftp_engine(dir.path()).await?;
        let url = format!("ftp://u:p@127.0.0.1:{port}/file.bin");
        let save_dir = dir.path().to_string_lossy().into_owned();
        let old_total = i64::try_from(PAYLOAD.len() / 2)?;
        engine
            .db
            .insert_task(
                "ftp", &url, "file.bin", &save_dir, 1, old_total, "", "", "", 0,
            )
            .await?;
        engine.db.update_task_status("ftp", 2, "").await?;
        engine.db.update_task_progress("ftp", old_total / 2).await?;
        // 目录不能当文件删，相当于残片被别的程序占用。
        let partial = dir.path().join(format!("file.bin{}", super::TEMP_EXT));
        std::fs::create_dir(&partial)?;

        engine.manager.resume_task("ftp").await;
        assert!(run_until_settled(&mut engine).await.is_err());
        let row = engine.db.load_task_by_id("ftp").await?.ok_or("task row")?;
        assert_eq!(row.total_bytes, old_total);

        std::fs::remove_dir(&partial)?;
        std::fs::write(&partial, vec![0_u8; PAYLOAD.len() / 4])?;
        engine.manager.resume_task("ftp").await;
        run_until_settled(&mut engine).await?;
        assert!(std::fs::read(dir.path().join("file.bin"))? == PAYLOAD);
        Ok(())
    }

    async fn ftp_engine(
        dir: &std::path::Path,
    ) -> Result<crate::Engine, Box<dyn std::error::Error>> {
        let save_dir = dir.to_string_lossy().into_owned();
        Ok(crate::Engine::new(
            crate::EngineConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: save_dir.clone(),
                app_data_dir: save_dir,
                bt_config: crate::bt_config::BtConfig::default(),
                proxy_config: crate::proxy_config::ProxyConfig::default(),
                user_agent: String::new(),
                data_dir_override: Some(dir.to_owned()),
                database_url: None,
            },
            Arc::new(crate::NoopSink),
            Arc::new(crate::NoopSelection),
        )
        .await?)
    }

    /// 驱动事件循环到任务 `ftp` 结束；失败时返回它的错误。
    async fn run_until_settled(
        engine: &mut crate::Engine,
    ) -> Result<(), Box<dyn std::error::Error>> {
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let signal = engine.next().await;
                if let Some(run) = engine.handle(signal).await.finished
                    && run.task_id == "ftp"
                {
                    break;
                }
            }
        })
        .await?;
        let task = engine.db.load_task_by_id("ftp").await?.ok_or("task row")?;
        if task.status == 3 {
            Ok(())
        } else {
            Err(task.error_message.into())
        }
    }

    /// 残片全是旧字节，库里记着 2026-03-18 12:28:19 的文件。返回成品是否已全部换成新字节。
    async fn stale_partial_is_replaced(
        rest: Rest,
        mdtm: Option<&'static str>,
        multi_segment: bool,
        threads: i32,
    ) -> Result<bool, Box<dyn std::error::Error>> {
        static PAYLOAD: [u8; 2 * 1024 * 1024] = [7; 2 * 1024 * 1024];
        let payload = PAYLOAD.as_slice();
        let dir = tempfile::tempdir()?;
        let total = i64::try_from(payload.len())?;
        let (port, _, _) = spawn_fake_ftp_with_options(false, false, rest, &PAYLOAD, mdtm, None)?;
        let save_dir = dir.path().to_string_lossy().into_owned();
        let mut engine = ftp_engine(dir.path()).await?;
        let url = format!("ftp://u:p@127.0.0.1:{port}/file.bin");
        engine
            .db
            .insert_task(
                "ftp", &url, "file.bin", &save_dir, threads, total, "", "", "", 0,
            )
            .await?;
        engine.db.update_task_status("ftp", 2, "").await?;
        engine
            .db
            .set_task_validator("ftp", "", "Wed, 18 Mar 2026 12:28:19 GMT")
            .await?;
        let half = total / 2;
        let stored = if multi_segment {
            for (index, start, end) in [(0, 0, half - 1), (1, half, total - 1)] {
                engine
                    .db
                    .upsert_segment("ftp", index, start, end, half)
                    .await?;
            }
            total
        } else {
            half
        };
        engine.db.update_task_progress("ftp", stored).await?;
        let partial = dir.path().join(format!("file.bin{}", super::TEMP_EXT));
        std::fs::write(&partial, vec![0_u8; usize::try_from(stored)?])?;

        engine.manager.resume_task("ftp").await;
        run_until_settled(&mut engine).await?;
        Ok(std::fs::read(dir.path().join("file.bin"))? == payload)
    }

    #[tokio::test]
    async fn completion_persistence_failure_publishes_error()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_ftp_persistence_failure(false).await
    }

    #[tokio::test]
    async fn ftp_late_rename_persistence_failure_restores_resumable_partial()
    -> Result<(), Box<dyn std::error::Error>> {
        assert_ftp_persistence_failure(true).await
    }

    async fn assert_ftp_persistence_failure(
        late_rename: bool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!(
            "fluxdown_ftp_completion_failure_{}",
            uuid::Uuid::new_v4()
        ));
        tokio::fs::create_dir_all(&dir).await?;
        let db_url = crate::db::sqlite_url(&dir.join("completion.db"));
        let occupied = dir.join("file.bin");
        let (port, _, _) = spawn_fake_ftp_with_options(
            false,
            false,
            Rest::Ignore,
            b"completed-file",
            None,
            late_rename.then(|| occupied.clone()),
        )?;
        let mut engine = crate::Engine::new(
            crate::EngineConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: dir.to_string_lossy().into_owned(),
                app_data_dir: dir.to_string_lossy().into_owned(),
                bt_config: crate::bt_config::BtConfig::default(),
                proxy_config: crate::proxy_config::ProxyConfig::default(),
                user_agent: String::new(),
                data_dir_override: Some(dir.clone()),
                database_url: Some(db_url.clone()),
            },
            Arc::new(crate::NoopSink),
            Arc::new(crate::NoopSelection),
        )
        .await?;
        let injector = sqlx::AnyPool::connect(&db_url).await?;
        let trigger = if late_rename {
            "CREATE TRIGGER reject_completion BEFORE UPDATE OF file_name ON tasks
             WHEN NEW.file_name <> OLD.file_name
             BEGIN SELECT RAISE(FAIL, 'completion write rejected'); END"
        } else {
            "CREATE TRIGGER reject_completion BEFORE UPDATE OF status ON tasks
             WHEN NEW.status = 3 BEGIN SELECT RAISE(FAIL, 'completion write rejected'); END"
        };
        sqlx::query(trigger).execute(&injector).await?;
        let mut done_rx = engine.manager.take_done_rx().expect("done receiver");
        let mut progress_rx = engine
            .manager
            .take_progress_rx()
            .expect("progress receiver");
        let id = engine
            .manager
            .create_task(crate::download_manager::NewTaskSpec {
                url: format!("ftp://u:p@127.0.0.1:{port}/file.bin"),
                save_dir: dir.to_string_lossy().into_owned(),
                file_name: "file.bin".to_owned(),
                segments: 1,
                ..Default::default()
            })
            .await
            .expect("create FTP task");
        let task = tokio::time::timeout(std::time::Duration::from_secs(20), async {
            loop {
                let done = done_rx.recv().await.expect("worker reports completion");
                assert_eq!(done.task_id, id);
                engine.manager.on_task_done(done).await;
                let task = engine.db.load_task_by_id(&id).await.expect("load task");
                // 写库被拒会先有限重试。
                if let Some(task) = task.filter(|task| task.status == 4) {
                    break task;
                }
            }
        })
        .await?;
        assert_eq!(task.status, 4, "worker exit must not leave a running row");
        assert!(task.error_message.contains("completion write rejected"));
        assert_eq!(task.file_name, "file.bin");
        if late_rename {
            assert_eq!(tokio::fs::read(&occupied).await?, b"existing output");
            let partial = dir.join(format!("file.bin{}", super::TEMP_EXT));
            assert_eq!(tokio::fs::read(partial).await?, b"completed-file");
            let mut outputs = tokio::fs::read_dir(&dir).await?;
            while let Some(output) = outputs.next_entry().await? {
                let path = output.path();
                assert!(
                    path == occupied || path.extension().is_none_or(|ext| ext != "bin"),
                    "download must not be stranded at {}",
                    path.display()
                );
            }
        } else {
            assert_eq!(tokio::fs::read(occupied).await?, b"completed-file");
        }
        let mut terminal_error = None;
        while let Ok(progress) = progress_rx.try_recv() {
            assert_ne!(
                progress.status, 3,
                "failed persistence must not publish success"
            );
            if progress.status == 4 {
                terminal_error = Some(progress);
            }
        }
        let terminal_error = terminal_error.expect("terminal error reaches the consumer");
        assert_eq!(terminal_error.task_id, id);
        assert!(
            terminal_error
                .error_message
                .contains("completion write rejected")
        );
        engine.manager.shutdown().await;
        injector.close().await;
        drop(engine);
        if let Err(error) = tokio::fs::remove_dir_all(&dir).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%error, "test directory cleanup failed");
        }
        Ok(())
    }

    /// 经完整引擎跑一个 FTP 任务，返回 `(临时目录, 下载文件, 服务器收到的命令)`。
    async fn run_ftp_task_with_server_time(
        use_server_time: bool,
        mdtm: Option<&'static str>,
        payload: &'static [u8],
        collide: bool,
    ) -> Result<(PathBuf, PathBuf, Vec<String>), Box<dyn std::error::Error>> {
        let dir =
            std::env::temp_dir().join(format!("fluxdown_ftp_server_time_{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&dir).await?;
        let db_url = crate::db::sqlite_url(&dir.join("server_time.db"));
        let occupied = dir.join("file.bin");
        let (port, _, commands) = spawn_fake_ftp_with_options(
            false,
            false,
            Rest::Ignore,
            payload,
            mdtm,
            collide.then(|| occupied.clone()),
        )?;
        let mut engine = crate::Engine::new(
            crate::EngineConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: dir.to_string_lossy().into_owned(),
                app_data_dir: dir.to_string_lossy().into_owned(),
                bt_config: crate::bt_config::BtConfig::default(),
                proxy_config: crate::proxy_config::ProxyConfig::default(),
                user_agent: String::new(),
                data_dir_override: Some(dir.clone()),
                database_url: Some(db_url),
            },
            Arc::new(crate::NoopSink),
            Arc::new(crate::NoopSelection),
        )
        .await?;
        engine.manager.set_use_server_time(use_server_time);
        let mut done_rx = engine.manager.take_done_rx().expect("done receiver");
        let mut progress_rx = engine
            .manager
            .take_progress_rx()
            .expect("progress receiver");
        let id = engine
            .manager
            .create_task(crate::download_manager::NewTaskSpec {
                url: format!("ftp://u:p@127.0.0.1:{port}/file.bin"),
                save_dir: dir.to_string_lossy().into_owned(),
                file_name: "file.bin".to_owned(),
                segments: 1,
                ..Default::default()
            })
            .await
            .expect("create FTP task");
        let done = tokio::time::timeout(std::time::Duration::from_secs(10), done_rx.recv())
            .await?
            .expect("worker reports completion");
        engine.manager.on_task_done(done).await;
        let task = engine.db.load_task_by_id(&id).await?.expect("task remains");
        assert_eq!(
            task.status, 3,
            "download must succeed: {}",
            task.error_message
        );
        engine.manager.shutdown().await;
        drop(engine);
        let seen = commands.lock().map(|c| c.clone()).unwrap_or_default();
        let file = dir.join(&task.file_name);
        if collide {
            assert_ne!(file, occupied, "a late collision must choose a new name");
            assert_eq!(tokio::fs::read(&occupied).await?, b"existing output");
            let terminal = std::iter::from_fn(|| progress_rx.try_recv().ok())
                .find(|progress| progress.status == 3)
                .expect("completion event");
            assert_eq!(terminal.file_name, task.file_name);
        }
        assert_eq!(tokio::fs::read(&file).await?, payload);
        Ok((dir, file, seen))
    }

    /// 校验和不符的文件不得发布，也不得留下：否则重试会反复核对同一份坏文件。
    #[tokio::test]
    async fn ftp_checksum_is_verified_before_publishing() -> Result<(), Box<dyn std::error::Error>>
    {
        use crate::path_guard::TEMP_EXT;
        use sha2::{Digest, Sha256};
        let payload: &'static [u8] = b"ftp payload";
        for matches in [true, false] {
            let dir = std::env::temp_dir()
                .join(format!("fluxdown_ftp_checksum_{}", uuid::Uuid::new_v4()));
            tokio::fs::create_dir_all(&dir).await?;
            let (port, _, _) = spawn_fake_ftp(false, false, payload)?;
            let mut engine = crate::Engine::new(
                crate::EngineConfig {
                    max_concurrent: 1,
                    speed_limit_bps: 0,
                    upload_limit_bps: 0,
                    default_save_dir: dir.to_string_lossy().into_owned(),
                    app_data_dir: dir.to_string_lossy().into_owned(),
                    bt_config: crate::bt_config::BtConfig::default(),
                    proxy_config: crate::proxy_config::ProxyConfig::default(),
                    user_agent: String::new(),
                    data_dir_override: Some(dir.clone()),
                    database_url: Some(crate::db::sqlite_url(&dir.join("checksum.db"))),
                },
                Arc::new(crate::NoopSink),
                Arc::new(crate::NoopSelection),
            )
            .await?;
            let mut done_rx = engine.manager.take_done_rx().ok_or("done receiver")?;
            let _progress = engine.manager.take_progress_rx();
            let digest = if matches {
                hex::encode(Sha256::digest(payload))
            } else {
                "0".repeat(64)
            };
            let id = engine
                .manager
                .create_task(crate::download_manager::NewTaskSpec {
                    url: format!("ftp://u:p@127.0.0.1:{port}/file.bin"),
                    save_dir: dir.to_string_lossy().into_owned(),
                    file_name: "file.bin".to_owned(),
                    segments: 1,
                    checksum: format!("sha256={digest}"),
                    ..Default::default()
                })
                .await
                .ok_or("task id")?;
            let done = tokio::time::timeout(Duration::from_secs(10), done_rx.recv())
                .await?
                .ok_or("receipt")?;
            engine.manager.on_task_done(done).await;
            let task = engine.db.load_task_by_id(&id).await?.ok_or("task row")?;
            assert_eq!(
                task.status,
                if matches { 3 } else { 4 },
                "{}",
                task.error_message
            );
            let output = dir.join("file.bin");
            assert_eq!(output.exists(), matches);
            assert!(!PathBuf::from(format!("{}{TEMP_EXT}", output.display())).exists());
            if !matches {
                assert_eq!(task.downloaded_bytes, 0);
            }
            engine.manager.shutdown().await;
            drop(engine);
            remove_test_dir(&dir).await;
        }
        Ok(())
    }

    #[tokio::test]
    async fn ftp_completion_reports_final_name_after_late_collision()
    -> Result<(), Box<dyn std::error::Error>> {
        let (dir, _, _) = run_ftp_task_with_server_time(false, None, b"new payload", true).await?;
        remove_test_dir(&dir).await;
        Ok(())
    }

    async fn remove_test_dir(dir: &Path) {
        if let Err(error) = tokio::fs::remove_dir_all(dir).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(%error, "test directory cleanup failed");
        }
    }

    #[tokio::test]
    async fn server_time_applies_mdtm_to_completed_file() -> Result<(), Box<dyn std::error::Error>>
    {
        let (dir, file, seen) =
            run_ftp_task_with_server_time(true, Some("20260318122819"), b"mdtm-payload", false)
                .await?;
        let mtime = std::fs::metadata(&file)?.modified()?;
        assert_eq!(
            mtime,
            std::time::UNIX_EPOCH + Duration::from_secs(1_773_836_899),
            "file mtime must equal the server MDTM time (UTC)"
        );
        assert!(seen.iter().any(|c| c == "MDTM /file.bin"), "{seen:?}");
        remove_test_dir(&dir).await;
        Ok(())
    }

    #[tokio::test]
    async fn server_time_without_mdtm_support_keeps_local_time()
    -> Result<(), Box<dyn std::error::Error>> {
        let before = std::time::SystemTime::now() - Duration::from_secs(5);
        let (dir, file, seen) =
            run_ftp_task_with_server_time(true, None, b"no-mdtm", false).await?;
        assert!(std::fs::metadata(&file)?.modified()? >= before);
        assert!(seen.iter().any(|c| c.starts_with("MDTM")), "{seen:?}");
        remove_test_dir(&dir).await;
        Ok(())
    }

    #[tokio::test]
    async fn server_time_disabled_keeps_local_time() -> Result<(), Box<dyn std::error::Error>> {
        let before = std::time::SystemTime::now() - Duration::from_secs(5);
        let (dir, file, _) =
            run_ftp_task_with_server_time(false, Some("20260318122819"), b"disabled", false)
                .await?;
        assert!(std::fs::metadata(&file)?.modified()? >= before);
        remove_test_dir(&dir).await;
        Ok(())
    }

    fn fake_ftp_url(port: u16) -> super::FtpUrl {
        super::FtpUrl {
            host: "127.0.0.1".to_string(),
            port,
            username: "u".to_string(),
            password: "p".to_string(),
            path: "/file.bin".to_string(),
        }
    }

    async fn serve_resumed_subscription(
        listener: tokio::net::TcpListener,
        replace: bool,
    ) -> std::io::Result<()> {
        use std::io::ErrorKind;
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

        let data = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = data.local_addr()?.port();
        let [hi, lo] = port.to_be_bytes();
        let mut transferred = false;
        loop {
            let (socket, _) = listener.accept().await?;
            let (reader, mut writer) = socket.into_split();
            let mut lines = BufReader::new(reader).lines();
            writer.write_all(b"220 Ready\r\n").await?;
            let mut offset = 0;
            let mut finished_rest_probe = false;
            loop {
                let command = match lines.next_line().await {
                    Ok(Some(command)) => command,
                    Ok(None) => break,
                    // The REST-at-EOF probe aborts without waiting for 226.
                    // Closing its control socket with that reply unread can
                    // reset the connection instead of delivering QUIT.
                    Err(error)
                        if finished_rest_probe && error.kind() == ErrorKind::ConnectionReset =>
                    {
                        break;
                    }
                    Err(error) => return Err(error),
                };
                let reply = match command.as_str() {
                    "USER anonymous" => "331 Password\r\n".into(),
                    "PASS anonymous@" => "230 OK\r\n".into(),
                    "TYPE I" => "200 OK\r\n".into(),
                    "SIZE /f.bin" => "213 8\r\n".into(),
                    "MDTM /f.bin" => "213 20261220121210\r\n".into(),
                    // 续传前先以最后一个字节核实服务器执行 REST。
                    "REST 3" | "REST 7" => {
                        offset = if command == "REST 3" { 3 } else { 7 };
                        "350 Restarting\r\n".into()
                    }
                    "EPSV" => format!("229 Passive (|||{port}|)\r\n"),
                    "PASV" => format!("227 Passive (127,0,0,1,{hi},{lo})\r\n"),
                    "MLSD /" | "RETR /f.bin" => {
                        writer.write_all(b"150 Opening\r\n").await?;
                        let (mut stream, _) = data.accept().await?;
                        if command.starts_with("MLSD") {
                            let second = u8::from(transferred && replace);
                            let row = format!(
                                "type=file;unique=id;size=8;modify=2026122012121{second}; f.bin\r\n"
                            );
                            stream.write_all(row.as_bytes()).await?;
                        } else {
                            assert_ne!(offset, 0, "expected RETR to append to the old prefix");
                            stream.write_all(&b"abc-tail"[offset..]).await?;
                            transferred |= offset == 3;
                        }
                        stream.shutdown().await?;
                        "226 Done\r\n".into()
                    }
                    "QUIT" => {
                        match writer.write_all(b"221 Bye\r\n").await {
                            Ok(()) => {}
                            Err(error)
                                if finished_rest_probe
                                    && matches!(
                                        error.kind(),
                                        ErrorKind::ConnectionReset | ErrorKind::BrokenPipe
                                    ) =>
                            {
                                // The aborting probe may read the pending 226
                                // as its QUIT response and close before 221.
                            }
                            Err(error) => return Err(error),
                        }
                        break;
                    }
                    _ => return Err(std::io::Error::other(command)),
                };
                writer.write_all(reply.as_bytes()).await?;
                finished_rest_probe = command == "RETR /f.bin" && offset == 7;
            }
        }
    }

    #[tokio::test]
    async fn resumed_subscription_rechecks_same_size_revision_before_publication()
    -> Result<(), Box<dyn std::error::Error>> {
        for replace in [true, false] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
            let directory = format!("ftp://{}/", listener.local_addr()?);
            let url = format!("{directory}f.bin");
            let mut p = crate::downloader::test_support::params_with_interceptor(
                &url,
                crate::intercept::noop(),
            )
            .await?;
            let version = super::ftp_version(&super::FtpEntry {
                name: "f.bin".into(),
                url: url.clone(),
                size: 8,
                revision: "20261220121210:8".into(),
                identity: "unique:id".into(),
                nested: false,
            });
            sqlx::query(
                "INSERT INTO subscription_tasks(task_id,credential_ref,original_url,directory_url,version_id)
                 VALUES($1,'',$2,$3,$4)",
            )
            .bind(&p.task_id)
            .bind(&url)
            .bind(directory)
            .bind(version)
            .execute(p.db.pool())
            .await?;
            let dir = new_test_dir("subscription_resume").await?;
            p.save_dir = dir.to_string_lossy().into_owned();
            p.segment_count = 1;
            p.is_resume = true;
            let partial = dir.join(format!("f.bin{}", super::TEMP_EXT));
            let output = dir.join("f.bin");
            tokio::fs::write(&partial, b"abc").await?;
            p.db.update_task_progress(&p.task_id, 3).await?;
            let outcome = tokio::select! {
                result = serve_resumed_subscription(listener, replace) => {
                    remove_test_dir(&dir).await;
                    result?;
                    return Err("FTP server stopped unexpectedly".into());
                }
                result = tokio::time::timeout(
                    Duration::from_secs(5),
                    super::run_ftp_download_inner(&p),
                ) => result,
            };
            let partial_exists = partial.try_exists();
            let published = tokio::fs::read(&output).await;
            remove_test_dir(&dir).await;
            let outcome = outcome?;
            assert!(!partial_exists?);
            if replace {
                assert!(matches!(outcome, Err(super::DownloadError::Other(message))
                    if message == super::FTP_VERSION_CHANGED));
                assert_eq!(stored_progress(&p.db, &p.task_id).await?, 0);
                assert_eq!(published.unwrap_err().kind(), std::io::ErrorKind::NotFound);
            } else {
                assert_eq!(outcome?.0, 8);
                assert_eq!(published?, b"abc-tail");
            }
        }
        Ok(())
    }

    #[tokio::test]
    async fn pause_interrupts_ftp_subscription_revalidation()
    -> Result<(), Box<dyn std::error::Error>> {
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0)).await?;
        let directory = format!("ftp://{}/", listener.local_addr()?);
        let url = format!("{directory}file.bin");
        let db = single_stream_db("revalidate", 1, 0).await?;
        sqlx::query(
            "INSERT INTO subscription_tasks(task_id,credential_ref,original_url,directory_url,version_id)
             VALUES('revalidate','',$1,$2,'version')",
        )
        .bind(&url)
        .bind(directory)
        .execute(db.pool())
        .await?;

        let token = super::CancellationToken::new();
        let proxy = super::ProxyConfig::default();
        let lookup = super::resolve_ftp_task_url(&db, "revalidate", &url, &proxy, &token);
        tokio::pin!(lookup);
        // Withhold the greeting until the task has returned, not just until cancellation.
        let (_control, _) = tokio::select! {
            result = tokio::time::timeout(Duration::from_secs(5), listener.accept()) => result??,
            _ = &mut lookup => panic!("lookup ended before the listing connected"),
        };
        token.cancel();
        let result = tokio::time::timeout(Duration::from_secs(1), lookup).await?;
        assert!(matches!(result, Err(super::DownloadError::Cancelled)));
        Ok(())
    }

    #[tokio::test]
    async fn bandwidth_probe_uses_resolved_ftp_credentials()
    -> Result<(), Box<dyn std::error::Error>> {
        let (port, _, commands) = spawn_fake_ftp(false, false, b"sample")?;
        let mut url = parse_ftp_url(&format!("ftp://127.0.0.1:{port}/file.bin"))?;
        url.username = "subscriber".into();
        url.password = "private@pass".into();
        let sample = super::probe_ftp_bandwidth_url(
            url,
            &super::CancellationToken::new(),
            &super::ProxyConfig::default(),
        )
        .await;
        assert!(sample.is_none(), "short sample cannot estimate bandwidth");
        let seen = commands.lock().expect("FTP command log");
        assert_eq!(&seen[..2], ["USER subscriber", "PASS private@pass"]);
        assert!(seen.iter().any(|cmd| cmd == "RETR /file.bin"));
        Ok(())
    }

    #[tokio::test]
    async fn failed_checkpoint_flush_does_not_advance_resume_progress()
    -> Result<(), Box<dyn std::error::Error>> {
        use tokio::io::AsyncWriteExt;
        let db = crate::db::Db::connect("sqlite::memory:").await?;
        db.insert_task(
            "checkpoint",
            "ftp://localhost/f",
            "f",
            "",
            1,
            6,
            "",
            "",
            "",
            1,
        )
        .await?;
        let path =
            std::env::temp_dir().join(format!("fluxdown_ftp_checkpoint_{}", uuid::Uuid::new_v4()));
        tokio::fs::write(&path, b"old").await?;
        let file = tokio::fs::File::open(&path).await?;
        let mut writer = tokio::io::BufWriter::with_capacity(1024, file);
        writer.write_all(b"new").await?;
        assert!(matches!(
            super::persist_ftp_single_checkpoint(Some(&mut writer), &db, "checkpoint", 6).await,
            Err(super::DownloadError::Io(_))
        ));
        assert_eq!(
            db.load_task_by_id("checkpoint")
                .await?
                .ok_or("missing task")?
                .downloaded_bytes,
            0
        );
        assert_eq!(tokio::fs::read(&path).await?, b"old");
        drop(writer);
        tokio::fs::remove_file(path).await?;
        Ok(())
    }

    #[tokio::test]
    async fn missing_ftp_partial_file_emits_zero_baseline_before_new_bytes()
    -> Result<(), Box<dyn std::error::Error>> {
        const PAYLOAD: &[u8] = b"ftp-baseline-payload";
        let db = crate::db::Db::connect("sqlite::memory:").await?;
        db.insert_task(
            "baseline-reset",
            "ftp://localhost/f",
            "f",
            "",
            1,
            PAYLOAD.len() as i64,
            "",
            "",
            "",
            1,
        )
        .await?;
        db.update_task_progress("baseline-reset", 8).await?;
        let dir =
            std::env::temp_dir().join(format!("fluxdown_ftp_baseline_{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&dir).await?;
        let dest = dir.join("missing-partial");
        let (port, _, _) = spawn_fake_ftp(false, false, PAYLOAD)?;
        let (tx, mut rx) = tokio::sync::mpsc::channel(8);
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            super::ftp_download_single(
                "baseline-reset",
                &fake_ftp_url(port),
                &dest,
                PAYLOAD.len() as i64,
                true,
                &db,
                &tx.clone().into(),
                &tokio_util::sync::CancellationToken::new(),
                &crate::speed_limiter::SpeedLimiter::new(0),
                &crate::proxy_config::ProxyConfig::default(),
                &crate::transfer_activity::TransferTracker::new(),
            ),
        )
        .await??;
        let baseline = rx
            .try_recv()
            .expect("actual baseline precedes body progress");
        assert_eq!(baseline.download_baseline, Some(0));
        assert_eq!(baseline.downloaded_bytes, 0);
        assert_eq!(tokio::fs::read(&dest).await?, PAYLOAD);
        remove_test_dir(&dir).await;
        Ok(())
    }

    #[tokio::test]
    async fn writer_failure_joins_reader_and_preserves_first_error()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::error::DownloadError;
        let db = crate::db::Db::connect("sqlite::memory:").await?;
        db.insert_task(
            "writer-error",
            "ftp://localhost/f",
            "f",
            "",
            1,
            7,
            "",
            "",
            "",
            1,
        )
        .await?;
        let dest = std::env::temp_dir().join(format!(
            "fluxdown_ftp_writer_error_{}",
            uuid::Uuid::new_v4()
        ));
        tokio::fs::create_dir_all(&dest).await?;
        // The local directory cannot be opened as an output file; the first body
        // chunk makes the writer fail while the reader is still streaming.
        let (port, _, _) = spawn_fake_ftp(false, false, b"payload")?;
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            super::ftp_download_single(
                "writer-error",
                &fake_ftp_url(port),
                &dest,
                7,
                false,
                &db,
                &tx.clone().into(),
                &tokio_util::sync::CancellationToken::new(),
                &crate::speed_limiter::SpeedLimiter::new(0),
                &crate::proxy_config::ProxyConfig::default(),
                &crate::transfer_activity::TransferTracker::new(),
            ),
        )
        .await?;
        assert!(
            matches!(result, Err(DownloadError::Io(_))),
            "writer I/O error must survive reader RETR failure: {result:?}"
        );
        assert_eq!(
            db.load_task_by_id("writer-error")
                .await?
                .ok_or("missing task")?
                .downloaded_bytes,
            0
        );
        tokio::fs::remove_dir(dest).await?;
        Ok(())
    }

    async fn new_test_dir(tag: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("fluxdown_ftp_{tag}_{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&dir).await?;
        Ok(dir)
    }

    async fn single_stream_db(
        task_id: &str,
        total: i64,
        downloaded: i64,
    ) -> Result<crate::db::Db, Box<dyn std::error::Error>> {
        let db = crate::db::Db::connect("sqlite::memory:").await?;
        db.insert_task(
            task_id,
            "ftp://localhost/f",
            "f",
            "",
            1,
            total,
            "",
            "",
            "",
            1,
        )
        .await?;
        db.update_task_progress(task_id, downloaded).await?;
        Ok(db)
    }

    async fn stored_progress(
        db: &crate::db::Db,
        task_id: &str,
    ) -> Result<i64, Box<dyn std::error::Error>> {
        Ok(db
            .load_task_by_id(task_id)
            .await?
            .ok_or("missing task")?
            .downloaded_bytes)
    }

    async fn run_single_stream(
        port: u16,
        task_id: &str,
        dest: &Path,
        total_bytes: i64,
        supports_range: bool,
        db: &crate::db::Db,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<(), crate::error::DownloadError> {
        let (tx, _rx) = tokio::sync::mpsc::channel(8);
        match tokio::time::timeout(
            Duration::from_secs(5),
            super::ftp_download_single(
                task_id,
                &fake_ftp_url(port),
                dest,
                total_bytes,
                supports_range,
                db,
                &tx.clone().into(),
                cancel,
                &crate::speed_limiter::SpeedLimiter::new(0),
                &crate::proxy_config::ProxyConfig::default(),
                &crate::transfer_activity::TransferTracker::new(),
            ),
        )
        .await
        {
            Ok(result) => result,
            Err(_) => Err(crate::error::DownloadError::Other(
                "single-stream FTP download timed out".to_string(),
            )),
        }
    }

    /// 全部字节已落盘时暂停，恢复不再重下；进度对不上（如多段预分配的残留）仍从头下载。
    #[tokio::test]
    async fn a_complete_partial_is_not_downloaded_again() -> Result<(), Box<dyn std::error::Error>>
    {
        let dir = new_test_dir("complete_partial").await?;
        let dest = dir.join("file.bin.fdownloading");
        for (stored, expected) in [(7, b"on-disk"), (0, b"payload")] {
            tokio::fs::write(&dest, b"on-disk").await?;
            let db = single_stream_db("complete", 7, stored).await?;
            let (port, _, _) = spawn_fake_ftp(false, false, b"payload")?;
            run_single_stream(
                port,
                "complete",
                &dest,
                7,
                true,
                &db,
                &tokio_util::sync::CancellationToken::new(),
            )
            .await?;
            assert_eq!(tokio::fs::read(&dest).await?, expected);
            assert_eq!(stored_progress(&db, "complete").await?, 7);
        }
        remove_test_dir(&dir).await;
        Ok(())
    }

    #[tokio::test]
    async fn refused_retr_leaves_no_temp_file() -> Result<(), Box<dyn std::error::Error>> {
        use crate::error::DownloadError;
        let dir = new_test_dir("refused_retr").await?;
        let dest = dir.join("file.bin.fdownloading");
        let db = single_stream_db("refused", 10, 0).await?;
        let (port, _, _) = spawn_fake_ftp(false, true, b"")?;
        let result = run_single_stream(
            port,
            "refused",
            &dest,
            10,
            true,
            &db,
            &tokio_util::sync::CancellationToken::new(),
        )
        .await;
        assert!(
            matches!(&result, Err(DownloadError::Other(m)) if m.contains("RETR")),
            "{result:?}"
        );
        assert!(
            !tokio::fs::try_exists(&dest).await?,
            "a refused RETR must not leave a temp file behind"
        );
        assert_eq!(stored_progress(&db, "refused").await?, 0);
        remove_test_dir(&dir).await;
        Ok(())
    }

    #[tokio::test]
    async fn refused_retr_never_touches_existing_files() -> Result<(), Box<dyn std::error::Error>> {
        let dir = new_test_dir("refused_existing").await?;
        let db = single_stream_db("existing", 10, 0).await?;
        let (port, _, commands) = spawn_fake_ftp(false, true, b"")?;

        // No range support: the old file is not ours to resume, but it must survive.
        let stale = dir.join("stale.fdownloading");
        tokio::fs::write(&stale, b"stale-content").await?;
        let result = run_single_stream(
            port,
            "existing",
            &stale,
            10,
            false,
            &db,
            &tokio_util::sync::CancellationToken::new(),
        )
        .await;
        assert!(result.is_err());
        assert_eq!(tokio::fs::read(&stale).await?, b"stale-content");

        // Resumable partial: REST is accepted, RETR is refused; the partial stays.
        let partial = dir.join("partial.fdownloading");
        tokio::fs::write(&partial, b"abc").await?;
        db.update_task_progress("existing", 3).await?;
        let result = run_single_stream(
            port,
            "existing",
            &partial,
            10,
            true,
            &db,
            &tokio_util::sync::CancellationToken::new(),
        )
        .await;
        assert!(result.is_err());
        assert_eq!(tokio::fs::read(&partial).await?, b"abc");
        assert_eq!(stored_progress(&db, "existing").await?, 3);
        let seen = commands.lock().map(|c| c.clone()).unwrap_or_default();
        assert!(seen.iter().any(|c| c == "REST 3"), "{seen:?}");
        remove_test_dir(&dir).await;
        Ok(())
    }

    #[tokio::test]
    async fn empty_body_with_declared_length_is_an_error_and_leaves_no_file()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::error::DownloadError;
        let dir = new_test_dir("empty_declared").await?;
        let db = single_stream_db("declared", 9, 0).await?;
        let (port, _, _) = spawn_fake_ftp(false, false, b"")?;

        let fresh = dir.join("fresh.fdownloading");
        let result = run_single_stream(
            port,
            "declared",
            &fresh,
            9,
            true,
            &db,
            &tokio_util::sync::CancellationToken::new(),
        )
        .await;
        assert!(
            matches!(&result, Err(DownloadError::Other(m)) if m.contains("no data")),
            "{result:?}"
        );
        assert!(!tokio::fs::try_exists(&fresh).await?);

        // An old file whose length equals the declared size must not be mistaken
        // for a finished download when the server sent nothing.
        let stale = dir.join("stale.fdownloading");
        tokio::fs::write(&stale, b"123456789").await?;
        let result = run_single_stream(
            port,
            "declared",
            &stale,
            9,
            false,
            &db,
            &tokio_util::sync::CancellationToken::new(),
        )
        .await;
        assert!(result.is_err());
        assert_eq!(tokio::fs::read(&stale).await?, b"123456789");
        remove_test_dir(&dir).await;
        Ok(())
    }

    #[tokio::test]
    async fn legitimate_empty_file_is_materialised() -> Result<(), Box<dyn std::error::Error>> {
        let dir = new_test_dir("empty_file").await?;
        let db = single_stream_db("empty", 0, 0).await?;
        let (port, _, _) = spawn_fake_ftp(false, false, b"")?;

        for supports_range in [false, true] {
            let dest = dir.join(format!("empty-{supports_range}.fdownloading"));
            run_single_stream(
                port,
                "empty",
                &dest,
                0,
                supports_range,
                &db,
                &tokio_util::sync::CancellationToken::new(),
            )
            .await?;
            assert_eq!(tokio::fs::metadata(&dest).await?.len(), 0);
        }

        // Resuming a partial at EOF with nothing left to send keeps the partial.
        let partial = dir.join("partial.fdownloading");
        tokio::fs::write(&partial, b"abc").await?;
        run_single_stream(
            port,
            "empty",
            &partial,
            0,
            true,
            &db,
            &tokio_util::sync::CancellationToken::new(),
        )
        .await?;
        assert_eq!(tokio::fs::read(&partial).await?, b"abc");
        remove_test_dir(&dir).await;
        Ok(())
    }

    #[tokio::test]
    async fn resume_appends_to_existing_partial() -> Result<(), Box<dyn std::error::Error>> {
        let dir = new_test_dir("resume_append").await?;
        let dest = dir.join("file.bin.fdownloading");
        tokio::fs::write(&dest, b"abc").await?;
        let db = single_stream_db("resume", 8, 3).await?;
        let (port, _, commands) = spawn_fake_ftp(false, false, b"-tail")?;
        run_single_stream(
            port,
            "resume",
            &dest,
            8,
            true,
            &db,
            &tokio_util::sync::CancellationToken::new(),
        )
        .await?;
        assert_eq!(tokio::fs::read(&dest).await?, b"abc-tail");
        assert_eq!(stored_progress(&db, "resume").await?, 8);
        let seen = commands.lock().map(|c| c.clone()).unwrap_or_default();
        assert!(seen.iter().any(|c| c == "REST 3"), "{seen:?}");
        remove_test_dir(&dir).await;
        Ok(())
    }

    #[tokio::test]
    async fn rejected_rest_resets_partial_and_next_attempt_restarts()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::error::DownloadError;
        const PAYLOAD: &[u8] = b"reset-payload";
        let dir = new_test_dir("rest_rejected").await?;
        let dest = dir.join("file.bin.fdownloading");
        tokio::fs::write(&dest, b"abc").await?;
        let db = single_stream_db("rest", PAYLOAD.len() as i64, 3).await?;
        let (port, _, _) =
            spawn_fake_ftp_with_options(false, false, Rest::Reject, PAYLOAD, None, None)?;
        let cancel = tokio_util::sync::CancellationToken::new();

        let first = run_single_stream(
            port,
            "rest",
            &dest,
            PAYLOAD.len() as i64,
            true,
            &db,
            &cancel,
        )
        .await;
        assert!(
            matches!(&first, Err(DownloadError::Other(m)) if m.starts_with(super::REST_REJECTED_MSG)),
            "{first:?}"
        );
        assert!(!tokio::fs::try_exists(&dest).await?);
        assert_eq!(stored_progress(&db, "rest").await?, 0);

        run_single_stream(
            port,
            "rest",
            &dest,
            PAYLOAD.len() as i64,
            true,
            &db,
            &cancel,
        )
        .await?;
        assert_eq!(tokio::fs::read(&dest).await?, PAYLOAD);
        remove_test_dir(&dir).await;
        Ok(())
    }

    #[tokio::test]
    async fn cancel_before_first_byte_creates_no_file_and_keeps_partial()
    -> Result<(), Box<dyn std::error::Error>> {
        use crate::error::DownloadError;
        const PAYLOAD: &[u8] = b"cancel-payload";
        let dir = new_test_dir("cancel_first_byte").await?;
        let db = single_stream_db("cancel", PAYLOAD.len() as i64, 0).await?;
        let (port, _, _) = spawn_fake_ftp(false, false, PAYLOAD)?;
        let cancel = tokio_util::sync::CancellationToken::new();
        cancel.cancel();

        let fresh = dir.join("fresh.fdownloading");
        let result = run_single_stream(
            port,
            "cancel",
            &fresh,
            PAYLOAD.len() as i64,
            true,
            &db,
            &cancel,
        )
        .await;
        assert!(
            matches!(result, Err(DownloadError::Cancelled)),
            "{result:?}"
        );
        assert!(!tokio::fs::try_exists(&fresh).await?);

        let partial = dir.join("partial.fdownloading");
        tokio::fs::write(&partial, b"abc").await?;
        let result = run_single_stream(
            port,
            "cancel",
            &partial,
            PAYLOAD.len() as i64,
            true,
            &db,
            &cancel,
        )
        .await;
        assert!(
            matches!(result, Err(DownloadError::Cancelled)),
            "{result:?}"
        );
        assert_eq!(tokio::fs::read(&partial).await?, b"abc");
        assert_eq!(stored_progress(&db, "cancel").await?, 3);
        remove_test_dir(&dir).await;
        Ok(())
    }

    #[test]
    fn retr_falls_back_to_epsv_when_pasv_is_refused() -> Result<(), Box<dyn std::error::Error>> {
        const PAYLOAD: &[u8] = b"epsv-fallback-payload";
        let (port, connections, commands) = spawn_fake_ftp(true, false, PAYLOAD)?;
        let url = fake_ftp_url(port);
        let (_interrupter, sockets) = super::interrupt_pair();
        let mut ftp = super::ftp_connect_sync_with_proxy(&url, None, &sockets)?;

        let mut stream =
            super::open_data_with_epsv_fallback(&mut ftp, &url, None, Some(5), &sockets, |f| {
                f.retr_as_stream(&url.path)
            })?;
        let mut received = Vec::new();
        stream.read_to_end(&mut received)?;

        assert_eq!(received, PAYLOAD);
        assert_eq!(connections.load(Ordering::SeqCst), 2);
        let seen = commands.lock().map(|c| c.clone()).unwrap_or_default();
        assert!(seen.iter().any(|c| c == "PASV"), "{seen:?}");
        assert!(seen.iter().any(|c| c == "EPSV"), "{seen:?}");
        // 新连接上要重新发 REST，断点偏移不能丢。
        assert!(seen.iter().any(|c| c == "REST 5"), "{seen:?}");
        Ok(())
    }

    #[test]
    fn retr_rejection_does_not_trigger_epsv_fallback() -> Result<(), Box<dyn std::error::Error>> {
        let (port, connections, commands) = spawn_fake_ftp(false, true, b"")?;
        let url = fake_ftp_url(port);
        let (_interrupter, sockets) = super::interrupt_pair();
        let mut ftp = super::ftp_connect_sync_with_proxy(&url, None, &sockets)?;

        let result =
            super::open_data_with_epsv_fallback(&mut ftp, &url, None, None, &sockets, |f| {
                f.retr_as_stream(&url.path)
            });

        assert!(result.is_err());
        assert_eq!(connections.load(Ordering::SeqCst), 1);
        let seen = commands.lock().map(|c| c.clone()).unwrap_or_default();
        assert!(!seen.iter().any(|c| c == "EPSV"), "{seen:?}");
        Ok(())
    }
}
