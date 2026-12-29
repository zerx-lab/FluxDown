//! 确定性真实下载测试床 —— 用一个**完全受控的本地 HTTP/1.1 服务器**驱动
//! FluxDown 引擎的真实代码路径（`run_coordinated_download` / `download_single` /
//! `resolve_file_info`），并能注入对抗行为：不支持 Range、Content-Length 撒谎、
//! ETag 中途变化、gzip、断流重试、每连接返回不同字节（CDN 不一致）等。
//!
//! 相比 `corruption_test.rs`（依赖阿里云镜像、不可控、慢），本模块：
//!   - 确定性：body 由固定种子生成，SHA 可预测，离线可跑（仅绑定 127.0.0.1）。
//!   - 可注入故障：精确复现 multi-thread 下载器的经典损坏场景。
//!   - 完整复用引擎真实代码（BufWriter / fallocate / 拆分协调 / 续传 / 重试）。
//!
//! 用法：
//!   cargo test -p fluxdown_engine --test engine realtest -- --ignored --nocapture --test-threads=1
//!
//! 多数场景默认 `#[ignore]`。Range 回退回归由默认 CI 执行，以守住深断点
//! 不被清盘的约束；持续返回 200 的场景须走完真实分段重试退避（约 30 秒）。

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use fluxdown_engine::db::Db;
use fluxdown_engine::downloader::resolve_file_info;
use fluxdown_engine::events::{EngineEvent, EventSink};
use fluxdown_engine::http_client::build_client;
use fluxdown_engine::job::ProgressUpdate;
use fluxdown_engine::proxy_config::ProxyConfig;
use fluxdown_engine::request_spec::RequestSpec;
use fluxdown_engine::segment_coordinator::run_coordinated_download;
use fluxdown_engine::speed_limiter::SpeedLimiter;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Mutex, mpsc};
use tokio_util::sync::CancellationToken;

/// 测试专用 no-op sink——仅关心下载产物字节是否正确。
struct NoopTestSink;
impl EventSink for NoopTestSink {
    fn emit(&self, _event: EngineEvent) {}
}

// ===========================================================================
// 测试用本地 HTTP/1.1 服务器
// ===========================================================================

/// 控制服务器对抗行为的可变状态（跨连接共享）。
struct ServerState {
    /// 当前 body（可被 swap 钩子替换以模拟“文件中途变化”）。
    body: Mutex<Arc<Vec<u8>>>,
    /// 当前 ETag（随 body 一起切换）。
    etag: Mutex<String>,
    /// 当前 Last-Modified（可随 swap 钩子一起切换，模拟文件变更后的新时间）。
    last_modified: Mutex<String>,
    content_type: String,

    /// false → 忽略所有 Range 请求，永远返回 200 全量，且不发 Accept-Ranges。
    support_range: bool,
    /// 即便支持 range 也可隐藏 Accept-Ranges 头（靠 206 证明 range 支持）。
    advertise_accept_ranges: bool,
    /// 200 全量响应里上报的 Content-Length（None = 诚实上报真实长度）。
    fake_full_content_length: Option<i64>,
    /// Override the total returned by HEAD and the bytes=0-0 probe only.
    probe_total: Option<i64>,

    // --- 故障注入钩子 ---
    /// 在累计第 N 个 *range* GET 完成后，把 body/etag 切换为 (新 body, 新 etag)。
    swap_after_range_gets: Option<(usize, Arc<Vec<u8>>, String)>,
    /// swap 钩子附加项：切换 body/etag 的同时把 Last-Modified 换成该值
    /// （None = 保持不变，既有测试零影响）。
    swap_last_modified: Option<String>,
    /// 对第 N 个 *range* GET（1-indexed），只写响应体前 K 字节然后强行关闭连接
    /// （模拟传输中途断流 → 触发引擎重试/续传）。仅生效一次。
    drop_range_get_nth: Option<(usize, usize)>,
    /// 对第 N 个 *range* GET（1-indexed），把响应体每个字节 XOR 0xFF 后发出
    /// （模拟 CDN 返回损坏/不一致字节）。
    corrupt_range_get_nth: Option<usize>,
    /// 全量 GET 返回 `Content-Encoding: gzip` + 该 gzip 字节（模拟服务器无视
    /// Accept-Encoding: identity 仍压缩）。设置时通常配合 support_range=false。
    gzip_body: Option<Arc<Vec<u8>>>,
    /// 覆盖全量 GET 的 Content-Encoding 头值（如 "gzip, gzip" 多层 / "compress" 未知）。
    /// 设置时优先于 gzip_body 自动添加的 "gzip"。仅影响头部，不改 body。
    content_encoding_override: Option<String>,
    compress_plain_get: bool,
    /// 全量 GET 不发 Content-Length（靠连接关闭定界），模拟 chunked/无 CL 服务器。
    omit_content_length_full: bool,
    /// 全量 GET 只发前 K 字节然后关闭（模拟传输中途断流/截断）。
    close_full_after: Option<usize>,
    /// 运行时关闭 close_full_after（续传第二程需要服务器恢复完整传输）。
    disable_close_full: std::sync::atomic::AtomicBool,
    /// 普通 GET 发出指定字节后保持连接打开，直到客户端取消。
    hold_plain_get_after: Option<usize>,
    /// 206 响应是否携带 ETag/Last-Modified。false=剥离（模拟 CDN 边缘节点行为）。
    emit_validators_on_range: bool,
    /// 钩子 A（永久型）：对所有「分段」range GET（区间长度 end-start+1 > 1）强制
    /// 返回 200 全量，保留 probe 的 `bytes=0-0`（长度 1）走 206——复现“服务器支持
    /// Range，但对分段请求持续返回 200”（alist 代理迅雷/光鸭云盘真实行为）。
    force_full_on_segment_range: bool,
    /// Ignore segment Range requests for the new tail after a 206 announced file growth.
    ignore_range_from: Option<i64>,
    /// 钩子 B（一次性）：置为 true 后，下一次「分段」range GET 强制返回一次 200
    /// 全量（消费后自动复位为 false，其余请求照常 206）——复现“瞬时 200”。
    force_full_range_get_once: std::sync::atomic::AtomicBool,
    html_error_on_segment_range: bool,
    mislabel_segment_range: bool,
    /// 206 `Content-Range` 分母（服务器自报总大小）注入序列：每个 206 依次弹出
    /// 一个值作为分母（body 照常按真实区间发送）；序列耗尽后回落为诚实的 body
    /// 长度。模拟【渐进上传中文件不断增长】/病态分母膨胀（BUG-HTTP-HINT-UNDERSIZED
    /// 的扩容配额路径）。注意：注入值必须 >= 请求区间末尾+1 才自洽。
    range_total_sequence: std::sync::Mutex<Vec<i64>>,
    /// 每个 range GET 响应体写出前 sleep 的毫秒数（0 = 不限速）。用于让下载
    /// 持续多个 ramp 评估窗口，以断言渐进启动的初始并发行为。
    throttle_range_ms: u64,
    slow_range_get: Option<(usize, u64)>,
    /// 每条连接的 range 响应体限速（字节/秒，0 = 不限）：按连接限速的 CDN。
    per_conn_bps: u64,
    /// fnOS multiple-download 式配额端点：任何带 Range 的请求（含 HEAD）一律
    /// 400 拒绝，仅裸 GET（无 Range 头）可用。
    reject_range_with_400: bool,
    /// 只拒分段 Range（区间长度 > 1），小范围探测照常返回 206。
    segment_range_rejection: Option<u16>,
    /// 一次性签名 CDN：任何携带 If-Range 的请求返回 403，并永久作废该 URL；
    /// 此后纯 Range 也返回 403。用于证明“403 后再降级”已经太晚。
    reject_if_range_with_403: bool,
    signature_invalid: std::sync::atomic::AtomicBool,
    /// 200 全量响应发 `Accept-Ranges: none`（明确拒绝 Range），即使
    /// support_range 为真。用于证明 hint 裁决见 none 直接判不支持、不探针。
    accept_ranges_none: bool,
    /// `bytes=0-0` 探针永不回响应（连接挂住）。用于证明首段 body 读取
    /// 不等探针裁决。
    hang_probe: bool,
    /// 206 响应改发这个 ETag（与 200 首响应不一致），模拟探针打到另一个
    /// 版本。用于证明探针后验比对 ETag、不误判升级。
    range_etag_override: Option<String>,
    /// 200 全量分支写 body 前 sleep 的毫秒数（0 = 不延迟）。用于让 hint 首枪
    /// plain GET 的流"在跑"，给 2s ramp tick 留出放出带 Range 并发段的窗口。
    throttle_full_ms: u64,
    /// 签名端点允许的最大 Range 区间长度；超出时返回 403，开放式区间按到
    /// 文件末尾计算。用于复现只接受小区间的下载服务。
    max_range_len: Option<i64>,
    /// Range 起点必须按该字节数对齐；非对齐请求返回 403。
    range_start_alignment: Option<i64>,
    /// 每客户端并发上限（Hetzner 测速站式）：同时在服务的「分段」range GET 达到
    /// 该值后，新的分段请求直接 429。
    max_concurrent_segment_gets: Option<usize>,
    segment_in_flight: AtomicUsize,
    segment_peak_in_flight: AtomicUsize,
    /// 指定偏移的分段先等其它连接收尾，再仅拒绝一次。
    isolated_429_offset: Option<i64>,
    isolated_429_sent: std::sync::atomic::AtomicBool,
    /// 拒绝小范围探测以外的 GET：先放行 N 次，再限流指定毫秒数并返回指定状态码。
    segment_rejection_window: Option<(usize, u64, u16)>,
    segment_accepted: AtomicUsize,
    segment_rejection_until: Mutex<Option<std::time::Instant>>,
    /// `/redirect` 签发的终点签名（`/file?sig=N`）；签名小于该值的终点请求 403，
    /// 模拟签名过期的 CDN 终点。
    valid_sig: AtomicUsize,
    /// 过期终点不回 403，而是对 Range 请求回一段 HTML 错误页（206）。
    expired_sig_serves_html: bool,
    redirect_hits: AtomicUsize,
    /// 前 N 条连接读完请求后不回任何字节直接断开（模拟代理链路 TLS/连接抖动）。
    drop_first_conns: AtomicUsize,

    // --- 计数器（断言用）---
    head_count: AtomicUsize,
    full_get_count: AtomicUsize,
    plain_get_count: AtomicUsize,
    range_get_count: AtomicUsize,
    /// 恰为 `Range: bytes=0-0` 的请求数（probe / hint 一次性探针），
    /// 不论最终被服务还是被拒绝。
    probe_range_count: AtomicUsize,
    swapped: AtomicUsize,
    rejected_range_count: AtomicUsize,
    rejected_if_range_count: AtomicUsize,
}

impl ServerState {
    fn new(body: Arc<Vec<u8>>, etag: &str) -> Self {
        Self {
            body: Mutex::new(body),
            etag: Mutex::new(etag.to_string()),
            last_modified: Mutex::new("Wed, 21 Oct 2025 07:28:00 GMT".to_string()),
            content_type: "application/octet-stream".to_string(),
            support_range: true,
            advertise_accept_ranges: true,
            fake_full_content_length: None,
            probe_total: None,
            swap_after_range_gets: None,
            swap_last_modified: None,
            drop_range_get_nth: None,
            corrupt_range_get_nth: None,
            gzip_body: None,
            content_encoding_override: None,
            compress_plain_get: false,
            omit_content_length_full: false,
            close_full_after: None,
            disable_close_full: std::sync::atomic::AtomicBool::new(false),
            hold_plain_get_after: None,
            emit_validators_on_range: true,
            force_full_on_segment_range: false,
            ignore_range_from: None,
            force_full_range_get_once: std::sync::atomic::AtomicBool::new(false),
            html_error_on_segment_range: false,
            mislabel_segment_range: false,
            range_total_sequence: std::sync::Mutex::new(Vec::new()),
            throttle_range_ms: 0,
            slow_range_get: None,
            per_conn_bps: 0,
            reject_range_with_400: false,
            segment_range_rejection: None,
            reject_if_range_with_403: false,
            signature_invalid: std::sync::atomic::AtomicBool::new(false),
            accept_ranges_none: false,
            hang_probe: false,
            range_etag_override: None,
            throttle_full_ms: 0,
            max_range_len: None,
            range_start_alignment: None,
            max_concurrent_segment_gets: None,
            segment_in_flight: AtomicUsize::new(0),
            segment_peak_in_flight: AtomicUsize::new(0),
            isolated_429_offset: None,
            isolated_429_sent: std::sync::atomic::AtomicBool::new(false),
            segment_rejection_window: None,
            segment_accepted: AtomicUsize::new(0),
            segment_rejection_until: Mutex::new(None),
            valid_sig: AtomicUsize::new(0),
            expired_sig_serves_html: false,
            redirect_hits: AtomicUsize::new(0),
            drop_first_conns: AtomicUsize::new(0),
            head_count: AtomicUsize::new(0),
            full_get_count: AtomicUsize::new(0),
            plain_get_count: AtomicUsize::new(0),
            range_get_count: AtomicUsize::new(0),
            probe_range_count: AtomicUsize::new(0),
            swapped: AtomicUsize::new(0),
            rejected_range_count: AtomicUsize::new(0),
            rejected_if_range_count: AtomicUsize::new(0),
        }
    }
}

/// 运行中的测试服务器句柄；drop 时停掉 accept 循环。
struct TestServer {
    addr: std::net::SocketAddr,
    /// 保持 `Arc<ServerState>` 存活并与 accept 循环共享所有权；测试用例
    /// 通过各自持有的 `Arc<ServerState>` clone 修改对抗行为标志,不经过
    /// 这个字段读取,但它是 `state` 生命周期与 `TestServer` 绑定的必要持有点。
    #[allow(dead_code)]
    state: Arc<ServerState>,
    accept_task: tokio::task::JoinHandle<()>,
}

impl TestServer {
    fn url(&self, path: &str) -> String {
        format!("http://{}{}", self.addr, path)
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.accept_task.abort();
    }
}

/// 启动本地服务器，返回句柄。监听 127.0.0.1:0（随机端口）。
async fn start_server(state: Arc<ServerState>) -> TestServer {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind 127.0.0.1:0");
    let addr = listener.local_addr().expect("local_addr");
    let st = state.clone();
    let accept_task = tokio::spawn(async move {
        while let Ok((stream, _peer)) = listener.accept().await {
            let st2 = st.clone();
            tokio::spawn(async move {
                if let Err(error) = handle_conn(stream, st2).await {
                    assert!(
                        matches!(
                            error.kind(),
                            std::io::ErrorKind::BrokenPipe
                                | std::io::ErrorKind::ConnectionReset
                                | std::io::ErrorKind::ConnectionAborted
                                | std::io::ErrorKind::UnexpectedEof
                        ),
                        "test server connection failed: {error}"
                    );
                }
            });
        }
    });
    TestServer {
        addr,
        state,
        accept_task,
    }
}

/// 解析出的请求要素。
struct ParsedReq {
    method: String,
    path: String,
    /// (start, end_inclusive_or_None) —— 来自 `Range: bytes=S-E` 或 `bytes=S-`。
    range: Option<(i64, Option<i64>)>,
    /// `If-Range` 头原始值（ETag 带引号 或 HTTP-date）。
    if_range: Option<String>,
}

/// 读取并解析一个 HTTP 请求（GET/HEAD 无 body，读到 \r\n\r\n 即可）。
async fn read_request(stream: &mut TcpStream) -> Option<ParsedReq> {
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 1024];
    // 读到头部结束符
    loop {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None; // 对端关闭
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
        if buf.len() > 64 * 1024 {
            return None; // 防御：头部过大
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.split("\r\n");
    let request_line = lines.next()?;
    let mut parts = request_line.split_whitespace();
    let method = parts.next()?.to_string();
    let path = parts.next()?.to_string();

    let mut range = None;
    let mut if_range = None;
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            let nm = name.trim();
            if nm.eq_ignore_ascii_case("range") {
                range = parse_range(value.trim());
            } else if nm.eq_ignore_ascii_case("if-range") {
                if_range = Some(value.trim().to_string());
            }
        }
    }
    Some(ParsedReq {
        method,
        path,
        range,
        if_range,
    })
}

/// 解析 `bytes=S-E` / `bytes=S-`。
fn parse_range(v: &str) -> Option<(i64, Option<i64>)> {
    let v = v.strip_prefix("bytes=")?;
    let (s, e) = v.split_once('-')?;
    let start: i64 = s.trim().parse().ok()?;
    let end = {
        let e = e.trim();
        if e.is_empty() {
            None
        } else {
            Some(e.parse::<i64>().ok()?)
        }
    };
    Some((start, end))
}

async fn write_all(stream: &mut TcpStream, data: &[u8]) -> std::io::Result<()> {
    stream.write_all(data).await
}

/// 处理单个连接：解析请求 → 按状态生成响应 → 关闭（Connection: close）。
async fn handle_conn(mut stream: TcpStream, st: Arc<ServerState>) -> std::io::Result<()> {
    let req = match read_request(&mut stream).await {
        Some(r) => r,
        None => return Ok(()),
    };
    if req.range == Some((0, Some(0))) {
        st.probe_range_count.fetch_add(1, Ordering::SeqCst);
        if st.hang_probe {
            // 接受连接但永不回响应头，直到客户端超时/断开。
            match stream.read(&mut [0; 1]).await {
                Ok(_) | Err(_) => {}
            }
            return Ok(());
        }
    }
    if st
        .drop_first_conns
        .try_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
        .is_ok()
    {
        return Ok(());
    }

    // 重定向钩子：/redirect → 302 到带签名的 /file?sig=N（N = 当前有效签名）
    if req.path == "/redirect" {
        st.redirect_hits.fetch_add(1, Ordering::SeqCst);
        let resp = format!(
            "HTTP/1.1 302 Found\r\nLocation: /file?sig={}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            st.valid_sig.load(Ordering::SeqCst)
        );
        write_all(&mut stream, resp.as_bytes()).await?;

        if let Err(error) = stream.shutdown().await
            && !matches!(
                error.kind(),
                std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::NotConnected
            )
        {
            return Err(error);
        }
        return Ok(());
    }
    if let Some(sig) = req
        .path
        .strip_prefix("/file?sig=")
        .and_then(|s| s.parse::<usize>().ok())
        && sig < st.valid_sig.load(Ordering::SeqCst)
    {
        st.rejected_range_count.fetch_add(1, Ordering::SeqCst);
        let resp = match req.range {
            Some((start, _)) if st.expired_sig_serves_html => format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Type: text/html\r\nContent-Range: bytes {start}-{}/{}\r\nContent-Length: 6\r\nConnection: close\r\n\r\n<html>",
                start + 5,
                start + 6
            ),
            _ => "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                .to_owned(),
        };
        write_all(&mut stream, resp.as_bytes()).await?;
        return Ok(());
    }

    let body = st.body.lock().await.clone();
    let etag = st.etag.lock().await.clone();
    let last_modified = st.last_modified.lock().await.clone();
    let total = body.len() as i64;

    if std::env::var("RT_TRACE").is_ok() {
        eprintln!(
            "[srv] {} {} range={:?} total={}",
            req.method, req.path, req.range, total
        );
    }

    // fnOS multiple-download 式配额端点：任何带 Range 的请求（含 HEAD probe）
    // 一律 400 拒绝——只有裸 GET 能拿到文件。
    if st.reject_range_with_400 && (req.method.eq_ignore_ascii_case("HEAD") || req.range.is_some())
    {
        st.rejected_range_count.fetch_add(1, Ordering::SeqCst);
        let resp = "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        write_all(&mut stream, resp.as_bytes()).await?;

        if let Err(error) = stream.shutdown().await
            && !matches!(
                error.kind(),
                std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::NotConnected
            )
        {
            return Err(error);
        }
        return Ok(());
    }
    let is_head = req.method.eq_ignore_ascii_case("HEAD");
    if is_head {
        st.head_count.fetch_add(1, Ordering::SeqCst);
        let mut h = String::new();
        h.push_str("HTTP/1.1 200 OK\r\n");
        // 真实 gzip 服务器：HEAD 报告【压缩后】Content-Length 并带 Content-Encoding。
        let cl = match (&st.gzip_body, st.fake_full_content_length) {
            (_, Some(f)) => f,
            (Some(g), None) => g.len() as i64,
            (None, None) => total,
        };
        h.push_str(&format!(
            "Content-Length: {}\r\n",
            st.probe_total.unwrap_or(cl)
        ));
        if let Some(ce) = &st.content_encoding_override {
            h.push_str(&format!("Content-Encoding: {}\r\n", ce));
        } else if st.gzip_body.is_some() {
            h.push_str("Content-Encoding: gzip\r\n");
        }
        if st.support_range && st.advertise_accept_ranges {
            h.push_str("Accept-Ranges: bytes\r\n");
        }
        h.push_str(&format!("ETag: \"{}\"\r\n", etag));
        h.push_str(&format!("Last-Modified: {}\r\n", last_modified));
        h.push_str(&format!("Content-Type: {}\r\n", st.content_type));
        h.push_str("Connection: close\r\n\r\n");
        write_all(&mut stream, h.as_bytes()).await?;

        if let Err(error) = stream.shutdown().await
            && !matches!(
                error.kind(),
                std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::NotConnected
            )
        {
            return Err(error);
        }
        return Ok(());
    }

    if st.signature_invalid.load(Ordering::SeqCst) {
        let resp = "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        write_all(&mut stream, resp.as_bytes()).await?;

        if let Err(error) = stream.shutdown().await
            && !matches!(
                error.kind(),
                std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::NotConnected
            )
        {
            return Err(error);
        }
        return Ok(());
    }

    if st.reject_if_range_with_403 && req.if_range.is_some() {
        st.rejected_if_range_count.fetch_add(1, Ordering::SeqCst);
        st.signature_invalid.store(true, Ordering::SeqCst);
        let resp = "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        write_all(&mut stream, resp.as_bytes()).await?;

        if let Err(error) = stream.shutdown().await
            && !matches!(
                error.kind(),
                std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::NotConnected
            )
        {
            return Err(error);
        }
        return Ok(());
    }

    // GET
    // If-Range 语义（真实服务器行为）：若客户端带了 If-Range 且 validator 与当前
    // 版本不一致（ETag 变化 或 Last-Modified 变化），服务器**忽略 Range，返回 200
    // 全量当前文件**。FluxDown 的续传/分段修复正是依赖这一点来检出"文件中途变化"。
    let if_range_matches = match &req.if_range {
        None => true, // 无 If-Range → 正常按 Range 处理
        Some(v) => v == &format!("\"{}\"", etag) || v == &last_modified,
    };
    let wants_range = req.range.is_some() && st.support_range && if_range_matches;
    if req.range.is_none() {
        st.plain_get_count.fetch_add(1, Ordering::SeqCst);
    }

    // 区间长度：probe 用 `bytes=0-0`（长度 1）；真实分段请求远大于 1。用这个
    // 区分，让下面两个故障注入钩子只作用于“分段” range GET，不影响 probe——
    // probe 仍需 206 才能让客户端判定“服务器支持 Range”从而选择多段下载。
    let is_segment_range_get = wants_range
        && req
            .range
            .map(|(s, e)| e.unwrap_or(total - 1).min(total - 1) - s + 1 > 1)
            .unwrap_or(false);
    if let Some((after, window_ms, status)) = st.segment_rejection_window
        && (is_segment_range_get || req.range.is_none())
    {
        let now = std::time::Instant::now();
        let reject = {
            let mut until = st.segment_rejection_until.lock().await;
            match *until {
                Some(deadline) => now < deadline,
                None if st.segment_accepted.fetch_add(1, Ordering::SeqCst) >= after => {
                    *until = Some(now + std::time::Duration::from_millis(window_ms));
                    true
                }
                None => false,
            }
        };
        if reject {
            st.rejected_range_count.fetch_add(1, Ordering::SeqCst);
            let resp = format!(
                "HTTP/1.1 {status} Limited\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            write_all(&mut stream, resp.as_bytes()).await?;
            return Ok(());
        }
    }
    if is_segment_range_get
        && let Some(offset) = st.isolated_429_offset
        && req.range.is_some_and(|(start, _)| start == offset)
        && !st.isolated_429_sent.swap(true, Ordering::SeqCst)
    {
        tokio::time::sleep(std::time::Duration::from_millis(1200)).await;
        assert_eq!(st.segment_in_flight.load(Ordering::SeqCst), 0);
        st.rejected_range_count.fetch_add(1, Ordering::SeqCst);
        write_all(
            &mut stream,
            b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
        )
        .await?;
        return Ok(());
    }
    let _segment_slot = match st.max_concurrent_segment_gets {
        Some(limit) if is_segment_range_get => {
            let previous = st.segment_in_flight.fetch_add(1, Ordering::SeqCst);
            if previous >= limit {
                st.segment_in_flight.fetch_sub(1, Ordering::SeqCst);
                st.rejected_range_count.fetch_add(1, Ordering::SeqCst);
                let resp = "HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                write_all(&mut stream, resp.as_bytes()).await?;
                return Ok(());
            }
            st.segment_peak_in_flight
                .fetch_max(previous + 1, Ordering::SeqCst);
            Some(InFlightSlot(&st.segment_in_flight))
        }
        _ => None,
    };
    if let Some(alignment) = st.range_start_alignment
        && is_segment_range_get
        && req
            .range
            .map(|(start, _)| start.rem_euclid(alignment) != 0)
            .unwrap_or(false)
    {
        st.rejected_range_count.fetch_add(1, Ordering::SeqCst);
        let resp = "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        write_all(&mut stream, resp.as_bytes()).await?;

        if let Err(error) = stream.shutdown().await
            && !matches!(
                error.kind(),
                std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::NotConnected
            )
        {
            return Err(error);
        }
        return Ok(());
    }
    if let Some(max_len) = st.max_range_len
        && is_segment_range_get
        && req
            .range
            .map(|(start, end)| end.unwrap_or(total - 1).min(total - 1) - start + 1 > max_len)
            .unwrap_or(false)
    {
        st.rejected_range_count.fetch_add(1, Ordering::SeqCst);
        let resp = "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
        write_all(&mut stream, resp.as_bytes()).await?;

        if let Err(error) = stream.shutdown().await
            && !matches!(
                error.kind(),
                std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::NotConnected
            )
        {
            return Err(error);
        }
        return Ok(());
    }
    // 只拒「分段」Range(probe 0-0 放行):全员被拒→单流回退的转换出口守护。
    if let Some(status) = st.segment_range_rejection
        && is_segment_range_get
    {
        st.rejected_range_count.fetch_add(1, Ordering::SeqCst);
        let resp =
            format!("HTTP/1.1 {status} Limited\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        write_all(&mut stream, resp.as_bytes()).await?;

        if let Err(error) = stream.shutdown().await
            && !matches!(
                error.kind(),
                std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::NotConnected
            )
        {
            return Err(error);
        }
        return Ok(());
    }
    if is_segment_range_get && st.html_error_on_segment_range {
        st.rejected_range_count.fetch_add(1, Ordering::SeqCst);
        return write_all(
            &mut stream,
            b"HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: 13\r\n\
              Connection: close\r\n\r\n<html></html>",
        )
        .await;
    }
    // 钩子 A（永久型）：所有分段 range GET 强制走 200 全量分支（保留 probe 走 206），
    // 复现“服务器支持 Range，但对分段请求偶发/持续返回 200”（alist 代理云盘行为）。
    // 钩子 B（一次性）：消费一次「武装」标志，让下一次分段 range GET 强制返回一次
    // 200（随后自动复位、恢复 206），模拟“瞬时 200”。
    let force_full = is_segment_range_get
        && (st.force_full_on_segment_range
            || req
                .range
                .zip(st.ignore_range_from)
                .is_some_and(|((start, _), from)| start >= from)
            || st.force_full_range_get_once.swap(false, Ordering::SeqCst));
    let wants_range = wants_range && !force_full;

    if !wants_range {
        // 200 全量
        st.full_get_count.fetch_add(1, Ordering::SeqCst);
        // gzip 模式：发压缩体，Content-Length=压缩长度，附 Content-Encoding: gzip。
        let compressed = st.compress_plain_get && req.range.is_none();
        let send_body: Vec<u8> = if compressed {
            use std::io::Write;
            let mut encoder =
                flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            encoder.write_all(body.as_slice()).unwrap();
            encoder.finish().unwrap()
        } else {
            match &st.gzip_body {
                Some(g) => g.as_ref().clone(),
                None => body.as_ref().clone(),
            }
        };
        let cl = st
            .fake_full_content_length
            .unwrap_or(send_body.len() as i64);
        let mut h = String::new();
        h.push_str("HTTP/1.1 200 OK\r\n");
        if !st.omit_content_length_full {
            h.push_str(&format!("Content-Length: {}\r\n", cl));
        }
        if let Some(ce) = &st.content_encoding_override {
            h.push_str(&format!("Content-Encoding: {}\r\n", ce));
        } else if compressed || st.gzip_body.is_some() {
            h.push_str("Content-Encoding: gzip\r\n");
        }
        if st.accept_ranges_none {
            h.push_str("Accept-Ranges: none\r\n");
        } else if st.support_range && st.advertise_accept_ranges {
            h.push_str("Accept-Ranges: bytes\r\n");
        }
        h.push_str(&format!("ETag: \"{}\"\r\n", etag));
        h.push_str(&format!("Last-Modified: {}\r\n", last_modified));
        h.push_str(&format!("Content-Type: {}\r\n", st.content_type));
        h.push_str("Connection: close\r\n\r\n");
        write_all(&mut stream, h.as_bytes()).await?;
        if let Some(k) = st.hold_plain_get_after
            && req.range.is_none()
        {
            write_all(&mut stream, &send_body[..k]).await?;
            let _ = stream.read(&mut [0; 1]).await?;
            return Ok(());
        }
        if let Some(k) = st.close_full_after
            && !st.disable_close_full.load(Ordering::SeqCst)
        {
            let k = k.min(send_body.len());

            write_all(&mut stream, &send_body[..k]).await?;

            if let Err(error) = stream.shutdown().await
                && !matches!(
                    error.kind(),
                    std::io::ErrorKind::BrokenPipe
                        | std::io::ErrorKind::ConnectionReset
                        | std::io::ErrorKind::ConnectionAborted
                        | std::io::ErrorKind::NotConnected
                )
            {
                return Err(error);
            }
            return Ok(());
        }
        if st.throttle_full_ms > 0 {
            tokio::time::sleep(std::time::Duration::from_millis(st.throttle_full_ms)).await;
        }
        write_all(&mut stream, &send_body).await?;

        if let Err(error) = stream.shutdown().await
            && !matches!(
                error.kind(),
                std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::NotConnected
            )
        {
            return Err(error);
        }
        return Ok(());
    }

    // 206 partial
    let (start, end_opt) = req.range.expect("range present");
    let end = end_opt.unwrap_or(total - 1).min(total - 1);
    if start < 0 || start > end || start >= total {
        // 416 Range Not Satisfiable
        let h = format!(
            "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            total
        );
        write_all(&mut stream, h.as_bytes()).await?;

        if let Err(error) = stream.shutdown().await
            && !matches!(
                error.kind(),
                std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::NotConnected
            )
        {
            return Err(error);
        }
        return Ok(());
    }

    let n = st.range_get_count.fetch_add(1, Ordering::SeqCst) + 1; // 1-indexed

    let slice_start = start as usize;
    let slice_end = (end + 1) as usize;
    let mut chunk = body[slice_start..slice_end].to_vec();

    // 损坏注入：第 N 个 range GET 的字节被篡改
    if let Some(corrupt_n) = st.corrupt_range_get_nth
        && n == corrupt_n
    {
        for b in chunk.iter_mut() {
            *b ^= 0xFF;
        }
    }

    let len = chunk.len() as i64;
    let mut h = String::new();
    h.push_str("HTTP/1.1 206 Partial Content\r\n");
    h.push_str(&format!("Content-Length: {}\r\n", len));
    // 分母注入：序列非空时弹出首个值伪造服务器自报总大小（模拟文件仍在增长）。
    let reported_total = if req.range == Some((0, Some(0)))
        && let Some(probe_total) = st.probe_total
    {
        probe_total
    } else {
        let mut seq = st
            .range_total_sequence
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if seq.is_empty() { total } else { seq.remove(0) }
    };
    h.push_str(&format!(
        "Content-Range: bytes {}-{}/{}\r\n",
        start, end, reported_total
    ));
    h.push_str("Accept-Ranges: bytes\r\n");
    if st.emit_validators_on_range {
        let range_etag = st.range_etag_override.as_deref().unwrap_or(&etag);
        h.push_str(&format!("ETag: \"{}\"\r\n", range_etag));
        h.push_str(&format!("Last-Modified: {}\r\n", last_modified));
    }
    if is_segment_range_get && st.mislabel_segment_range {
        h.push_str(
            "Content-Type: text/html\r\nContent-Disposition: attachment; filename=out.bin\r\n",
        );
    } else {
        h.push_str(&format!("Content-Type: {}\r\n", st.content_type));
    }
    h.push_str("Connection: close\r\n\r\n");
    write_all(&mut stream, h.as_bytes()).await?;

    // 节流注入：拉长每个分段响应的时长（渐进启动行为测试用）。
    let delay_ms = st
        .slow_range_get
        .filter(|&(index, _)| index == n)
        .map_or(st.throttle_range_ms, |(_, delay)| delay);
    if delay_ms > 0 {
        tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
    }

    // 断流注入：第 N 个 range GET 只写前 K 字节然后关闭
    if let Some((drop_n, k)) = st.drop_range_get_nth
        && n == drop_n
    {
        let k = k.min(chunk.len());

        write_all(&mut stream, &chunk[..k]).await?;
        // 直接关闭，制造不完整传输

        if let Err(error) = stream.shutdown().await
            && !matches!(
                error.kind(),
                std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::ConnectionReset
                    | std::io::ErrorKind::ConnectionAborted
                    | std::io::ErrorKind::NotConnected
            )
        {
            return Err(error);
        }
        return Ok(());
    }

    if st.per_conn_bps > 0 {
        // 64 KiB 一片，按目标速率把每片的发送时刻排到时间轴上。
        let started = std::time::Instant::now();
        let mut sent = 0usize;
        for piece in chunk.chunks(64 * 1024) {
            let due = std::time::Duration::from_secs_f64(sent as f64 / st.per_conn_bps as f64);
            tokio::time::sleep_until((started + due).into()).await;
            write_all(&mut stream, piece).await?;
            sent += piece.len();
        }
    } else {
        write_all(&mut stream, &chunk).await?;
    }
    if std::env::var("RT_TRACE").is_ok() {
        eprintln!(
            "[srv] sent 206 {}-{} ({} bytes), closing",
            start,
            end,
            chunk.len()
        );
    }

    if let Err(error) = stream.shutdown().await
        && !matches!(
            error.kind(),
            std::io::ErrorKind::BrokenPipe
                | std::io::ErrorKind::ConnectionReset
                | std::io::ErrorKind::ConnectionAborted
                | std::io::ErrorKind::NotConnected
        )
    {
        return Err(error);
    }

    // body 切换注入：达到阈值后替换 body+etag（+可选 Last-Modified），模拟下载中文件变化
    if let Some((after, ref new_body, ref new_etag)) = st.swap_after_range_gets
        && n >= after
        && st.swapped.swap(1, Ordering::SeqCst) == 0
    {
        *st.body.lock().await = new_body.clone();
        *st.etag.lock().await = new_etag.clone();
        if let Some(new_lm) = &st.swap_last_modified {
            *st.last_modified.lock().await = new_lm.clone();
        }
    }

    Ok(())
}

/// 服务结束（含提前返回 / 出错）时归还并发名额。
struct InFlightSlot<'a>(&'a AtomicUsize);

impl Drop for InFlightSlot<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

// ===========================================================================
// 测试工具
// ===========================================================================

/// 确定性伪随机 body（xorshift64*），保证内容非平凡（能暴露偏移/拼接错误）。
fn gen_body(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.max(1);
    let mut out = Vec::with_capacity(len);
    while out.len() < len {
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        let v = x.wrapping_mul(0x2545F4914F6CDD1D);
        out.extend_from_slice(&v.to_le_bytes());
    }
    out.truncate(len);
    out
}

fn sha256_bytes(b: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(b);
    hex_str(&hasher.finalize())
}

async fn sha256_file(path: &Path) -> String {
    use tokio::io::AsyncReadExt;
    let mut file = match tokio::fs::File::open(path).await {
        Ok(f) => f,
        Err(e) => return format!("<open-error: {e}>"),
    };
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        match file.read(&mut buf).await {
            Ok(0) => break,
            Ok(n) => hasher.update(&buf[..n]),
            Err(e) => return format!("<read-error: {e}>"),
        }
    }
    hex_str(&hasher.finalize())
}

fn hex_str(bytes: &[u8]) -> String {
    use std::fmt::Write;
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        write!(s, "{:02x}", b).expect("format into test string");
    }
    s
}

fn test_client() -> reqwest::Client {
    let proxy = ProxyConfig::default();
    build_client(&proxy, "FluxDownRealTest/1.0").expect("build_client")
}

fn unique_dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!(
        "fluxdown_realtest_{}_{}",
        tag,
        uuid::Uuid::new_v4().simple()
    ));
    std::fs::create_dir_all(&d).expect("create work dir");
    d
}

fn drain(rx: mpsc::Receiver<ProgressUpdate>) -> tokio::task::JoinHandle<()> {
    let mut rx = rx;
    tokio::spawn(async move { while rx.recv().await.is_some() {} })
}

/// 用引擎真实 coordinator 跑一次多段下载，返回 (Result, dest path)。
async fn run_coord(
    work_dir: &Path,
    task_id: &str,
    url: &str,
    total: i64,
    segments: i32,
    etag: &str,
    cancel: &CancellationToken,
) -> (
    Result<(), fluxdown_engine::error::DownloadError>,
    std::path::PathBuf,
) {
    let (result, dest, _) =
        run_coord_opts(work_dir, task_id, url, total, segments, etag, cancel, false).await;
    (result, dest)
}

/// 同 [`run_coord`]，`allow_uncap` = Auto 默认档（允许 hint / 任务内解封抬高天花板）。
/// 返回数据库句柄，供需要立即释放磁盘资源的用例显式关闭。
#[allow(clippy::too_many_arguments)]
async fn run_coord_opts(
    work_dir: &Path,
    task_id: &str,
    url: &str,
    total: i64,
    segments: i32,
    etag: &str,
    cancel: &CancellationToken,
    allow_uncap: bool,
) -> (
    Result<(), fluxdown_engine::error::DownloadError>,
    std::path::PathBuf,
    Db,
) {
    let dest = work_dir.join(format!("{task_id}.bin"));
    let client = test_client();
    let db = Db::open(work_dir).await.expect("Db::open");
    db.insert_task(
        task_id,
        url,
        &dest.file_name().unwrap().to_string_lossy(),
        &work_dir.to_string_lossy(),
        segments,
        total,
        "",
        "",
        "",
        0,
    )
    .await
    .expect("insert_task");

    let speed_limiter = SpeedLimiter::new(0);
    let (tx, rx) = mpsc::channel::<ProgressUpdate>(256);
    let dh = drain(rx);
    let spec = std::sync::Arc::new(fluxdown_engine::http_exchange::DownloadSpec::new(
        RequestSpec::empty_get(),
    ));
    let sink = NoopTestSink;

    let res = run_coordinated_download(
        task_id,
        url,
        &dest,
        total,
        false,
        segments,
        fluxdown_engine::cdn::NodePool::single(client.clone()),
        &db,
        &tx.clone().into(),
        cancel,
        &speed_limiter,
        &spec,
        &sink,
        etag,
        "",
        fluxdown_engine::segment_coordinator::ReportScope::whole_task(),
        0,
        allow_uncap,
        None,
        None,
        None,
    )
    .await;
    drop(tx);

    dh.await.expect("test background task must not panic");
    (res.map(|_| ()), dest, db)
}

/// 一次性签名 CDN 可能在看见 `If-Range` 时立即作废 URL，403 后再降级已经太晚。
/// 续传首枪必须直接使用 aria2 兼容的纯 Range，并校验响应 validator。
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn resume_uses_validated_plain_range_without_if_range() {
    let work_dir = unique_dir("if_range_403");

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    let body = Arc::new(gen_body(2 * 1024 * 1024 + 17, 0x403));
    let mut server_state = ServerState::new(body.clone(), "signed-etag");
    server_state.reject_if_range_with_403 = true;
    let state = Arc::new(server_state);
    let server = start_server(state.clone()).await;
    let cancel = CancellationToken::new();

    let (result, dest) = run_coord(
        &work_dir,
        "if-range-403",
        &server.url("/file"),
        body.len() as i64,
        4,
        "\"signed-etag\"",
        &cancel,
    )
    .await;

    result.expect("纯 Range 206 且 validator 一致时应完成续传");
    assert_eq!(
        state.rejected_if_range_count.load(Ordering::SeqCst),
        0,
        "一次性签名 URL 不得先被 If-Range 请求作废"
    );
    assert!(
        state.range_get_count.load(Ordering::SeqCst) > 0,
        "必须发出并完成普通 Range 请求"
    );
    assert_eq!(tokio::fs::read(&dest).await.unwrap(), *body);

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("best-effort test directory cleanup: {error}");
    }
}

/// 不发送 If-Range 后仍必须验证服务器返回的版本标识；validator 不一致时不得
/// 接受纯 Range 响应，否则会把旧任务进度与新文件分段静默拼接。
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn validated_plain_range_rejects_changed_version() {
    let work_dir = unique_dir("if_range_403_changed");

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    let body = Arc::new(gen_body(1024 * 1024 + 31, 0x404));
    let mut server_state = ServerState::new(body.clone(), "new-etag");
    server_state.reject_if_range_with_403 = true;
    let state = Arc::new(server_state);
    let server = start_server(state.clone()).await;
    let cancel = CancellationToken::new();

    let (result, _dest) = run_coord(
        &work_dir,
        "if-range-403-changed",
        &server.url("/file"),
        body.len() as i64,
        4,
        "\"old-etag\"",
        &cancel,
    )
    .await;

    let error = result.expect_err("validator 变化时不得接受纯 Range 续传");
    assert!(
        error.to_string().contains("validator mismatch"),
        "应明确报告版本不一致，实际为：{error}"
    );
    assert_eq!(
        state.rejected_if_range_count.load(Ordering::SeqCst),
        0,
        "版本校验不得以先发送 If-Range 为代价"
    );

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("best-effort test directory cleanup: {error}");
    }
}

/// 无既有 segment 行、已知大小且 `segments=1` 的真实恢复任务必须使用纯 Range，
/// 不能把单连接误判成不支持续传；大缺口拆成有界闭区间并在同一任务内串行续完。
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn single_stream_resume_uses_plain_range_without_if_range() {
    use fluxdown_engine::downloader::run_download;
    use fluxdown_engine::job::DownloadParams;
    use fluxdown_engine::path_guard::TEMP_EXT;

    let work_dir = unique_dir("single_if_range_403");

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    const MAX_RANGE_LEN: i64 = 16 * 1024 * 1024;
    let partial_len = (1024 + 128) * 1024;
    let body = Arc::new(gen_body(17 * 1024 * 1024 + 13, 0x405));
    let mut server_state = ServerState::new(body.clone(), "single-etag");
    server_state.reject_if_range_with_403 = true;
    server_state.max_range_len = Some(MAX_RANGE_LEN);
    server_state.range_start_alignment = Some(1024 * 1024);
    let state = Arc::new(server_state);
    let server = start_server(state.clone()).await;
    let url = server.url("/single.bin");
    let db = Db::open(&work_dir).await.expect("db");
    insert_simple_task(
        &db,
        &work_dir,
        "single-if-range-403",
        &url,
        "single.bin",
        1,
        body.len() as i64,
    )
    .await;
    db.set_task_validator("single-if-range-403", "\"single-etag\"", "")
        .await
        .expect("set validator");
    tokio::fs::write(
        work_dir.join(format!("single.bin{TEMP_EXT}")),
        &body[..partial_len],
    )
    .await
    .expect("seed partial temp");
    db.update_task_progress("single-if-range-403", partial_len as i64)
        .await
        .expect("seed persisted progress");

    let (tx, mut rx) = mpsc::channel::<ProgressUpdate>(64);
    let status = Arc::new(std::sync::atomic::AtomicI32::new(0));
    let observed = status.clone();
    let preparing_downloaded = Arc::new(std::sync::atomic::AtomicI64::new(-1));
    let observed_preparing = preparing_downloaded.clone();
    let collector = tokio::spawn(async move {
        while let Some(update) = rx.recv().await {
            if update.status == 5 {
                observed_preparing.store(update.downloaded_bytes, Ordering::SeqCst);
            }
            if update.status >= 3 {
                observed.store(update.status, Ordering::SeqCst);
            }
        }
    });
    run_download(DownloadParams {
        task_id: "single-if-range-403".to_string(),
        url,
        save_dir: work_dir.to_string_lossy().to_string(),
        file_name: "single.bin".to_string(),
        segment_count: 1,
        is_resume: true,
        range_verified: true,
        db,
        client: test_client(),
        progress_tx: tx.into(),
        cancel_token: CancellationToken::new(),
        speed_limiter: SpeedLimiter::new(0),
        cookies: String::new(),
        referrer: String::new(),
        hint_file_size: body.len() as i64,
        proxy_config: ProxyConfig::default(),
        sink: Arc::new(NoopTestSink),
        selector: Arc::new(fluxdown_engine::NoopSelection),
        checksum: String::new(),
        extra_headers: std::collections::HashMap::new(),
        spec: RequestSpec::empty_get(),
        audio_url: None,
        auto_max_connections: 0,
        use_server_time: false,
        overwrite: fluxdown_engine::file_exists::OverwritePolicy::Never,
        spawn_gen: 1,
        ffmpeg_path: None,
        cdn: fluxdown_engine::cdn::CdnTaskInput::default(),
        unattended: false,
        preprobed: None,
        interceptor: fluxdown_engine::intercept::noop(),
        connection_cap: 0,
        run_meta: fluxdown_engine::intercept_port::RunMeta::default(),
        auto_proxy: None,
        multi_nic: None,
        peer_source: None,
    })
    .await;

    collector
        .await
        .expect("test background task must not panic");

    assert_eq!(status.load(Ordering::SeqCst), 3, "单流续传应成功完成");
    assert_eq!(
        preparing_downloaded.load(Ordering::SeqCst),
        partial_len as i64,
        "恢复任务进入 preparing 时不得把已持久化进度显示为 0"
    );
    assert_eq!(
        tokio::fs::read(work_dir.join("single.bin")).await.unwrap(),
        *body
    );
    assert_eq!(
        state.rejected_if_range_count.load(Ordering::SeqCst),
        0,
        "单流续传不得发送 If-Range"
    );
    assert_eq!(
        state.rejected_range_count.load(Ordering::SeqCst),
        0,
        "单流续传不得发送超长或未按检查点对齐的 Range"
    );
    assert_eq!(
        state.full_get_count.load(Ordering::SeqCst),
        0,
        "已验证 Range 的单流恢复不得发送全量 GET 从零重下"
    );
    assert!(
        state.range_get_count.load(Ordering::SeqCst) >= 2,
        "大缺口应拆成至少两个串行 Range"
    );

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("best-effort test directory cleanup: {error}");
    }
}

// ===========================================================================
// 测试 1：多段正确性矩阵（多尺寸 × 多段数 × 多次）
// ===========================================================================

/// 在完全正常的服务器上，反复用真实 coordinator 多段下载，逐字节对比 SHA。
/// 覆盖各种 (文件大小, 段数) 组合 —— 直接暴露段边界 off-by-one / 拼接 / 偏移错误。
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn multi_segment_correctness_matrix() {
    let work_dir = unique_dir("matrix");

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    // (size, seed)
    let sizes: &[(usize, u64)] = &[
        (1, 1),
        (2, 2),
        (255, 3),
        (256, 4),
        (257, 5),
        (1023, 6),
        (1024, 7),
        (1025, 8),
        (65_535, 9),
        (65_537, 10),
        (1_000_003, 11), // 素数大小，最易暴露段切分错误
        (4_194_304, 12), // 4 MiB
        (5_000_000, 13),
    ];
    let segment_counts: &[i32] = &[1, 2, 3, 4, 8, 16, 32];

    let mut failures: Vec<String> = Vec::new();
    let mut total_runs = 0usize;

    for &(size, seed) in sizes {
        let body = Arc::new(gen_body(size, seed));
        let expected = sha256_bytes(&body);
        let st = Arc::new(ServerState::new(body.clone(), &format!("etag-{seed}")));
        let server = start_server(st).await;
        let url = server.url("/file");

        for &segs in segment_counts {
            // 仅测试 chunk >= 1 的合理组合（段数不超过文件字节数）。
            // 段数 > 文件大小属于退化输入，由 coordinator_handles_degenerate_segment_count 单独覆盖。
            if (segs as usize) > size {
                continue;
            }
            total_runs += 1;
            let task_id = format!("matrix-{size}-{segs}");
            eprintln!("[matrix] START size={size} segs={segs}");
            let cancel = CancellationToken::new();
            let run = tokio::time::timeout(
                std::time::Duration::from_secs(30),
                run_coord(&work_dir, &task_id, &url, size as i64, segs, "", &cancel),
            )
            .await;
            let (res, dest) = match run {
                Ok(v) => v,
                Err(_) => {
                    failures.push(format!("size={size} segs={segs}: 超时（疑似死循环/hang）"));
                    continue;
                }
            };

            match res {
                Ok(()) => {
                    let got_size = tokio::fs::metadata(&dest)
                        .await
                        .map(|m| m.len() as i64)
                        .unwrap_or(-1);
                    let got_sha = sha256_file(&dest).await;
                    if got_size != size as i64 {
                        failures.push(format!(
                            "size={size} segs={segs}: 大小不符 期望 {size} 实得 {got_size}"
                        ));
                    } else if got_sha != expected {
                        failures.push(format!(
                            "size={size} segs={segs}: SHA 损坏\n  期望 {expected}\n  实得 {got_sha}"
                        ));
                    }
                }
                Err(e) => {
                    failures.push(format!("size={size} segs={segs}: 下载错误 {e}"));
                }
            }

            if let Err(error) = tokio::fs::remove_file(&dest).await {
                assert_eq!(
                    error.kind(),
                    std::io::ErrorKind::NotFound,
                    "clean test path: {error}"
                );
            }
            // 清理 DB 段，避免下次复用脏状态（每个 task_id 唯一其实已隔离）
        }
        drop(server);
    }

    println!("\n=== 多段正确性矩阵：共 {total_runs} 次组合 ===");
    if failures.is_empty() {
        println!("✅ 全部逐字节一致");
    } else {
        println!("❌ {} 处失败：", failures.len());
        for f in &failures {
            println!("  - {f}");
        }
    }
    assert!(
        failures.is_empty(),
        "多段下载出现 {} 处损坏/错误",
        failures.len()
    );
}

// ===========================================================================
// 测试：渐进启动——固定段数不再瞬间打满并发
// ===========================================================================

/// 服务器对每个分段响应节流 1.2s，请求 8 段下载。旧实现启动瞬间背靠背发起
/// 8 个并发 Range 请求；渐进启动实现首窗口内只允许 RAMP_INITIAL_WORKERS(=4)
/// 条连接，后续按吞吐反馈扩容。断言：
///   1. 启动后 1s 内观察到的 range GET 数 <= 5（初始并发 4 + 时序容差 1）；
///   2. 下载最终逐字节正确；
///   3. 全部 8 个分段都被下载（range GET 总数 >= 8）。
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn ramp_up_starts_conservatively() {
    let work_dir = unique_dir("rampup");

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    let size = 4_194_304usize; // 4 MiB
    let body = Arc::new(gen_body(size, 42));
    let expected = sha256_bytes(&body);
    let mut st = ServerState::new(body.clone(), "etag-ramp");
    st.throttle_range_ms = 1200;
    let st = Arc::new(st);
    let server = start_server(st.clone()).await;
    let url = server.url("/file");

    let cancel = CancellationToken::new();
    let handle = {
        let work_dir = work_dir.clone();
        let url = url.clone();
        let cancel = cancel.clone();
        tokio::spawn(async move {
            run_coord(
                &work_dir,
                "task-rampup",
                &url,
                size as i64,
                8,
                "\"etag-ramp\"",
                &cancel,
            )
            .await
        })
    };

    tokio::time::sleep(std::time::Duration::from_millis(1000)).await;
    let early = st.range_get_count.load(Ordering::SeqCst);

    let (res, dest) = handle.await.expect("join download task");
    res.expect("ramp-up download should succeed");

    assert!(
        early <= 5,
        "渐进启动首秒并发过高：观察到 {early} 个 range GET（期望 <= 5）"
    );
    let got = std::fs::read(&dest).expect("read dest");
    assert_eq!(sha256_bytes(&got), expected, "内容必须逐字节一致");
    let total_gets = st.range_get_count.load(Ordering::SeqCst);
    assert!(
        total_gets >= 8,
        "8 个分段应至少产生 8 个 range GET（实际 {total_gets}）"
    );
    drop(server);

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("best-effort test directory cleanup: {error}");
    }
}

/// 每客户端并发上限型服务器（Hetzner 测速站：超过上限的连接一律 429）。
/// 扩容批次里的多条新连接几乎同时被拒，只能算一次「连接过多」证据：任务应
/// 降额继续多连接下载，绝不能被同一批 429 连续计两次拒绝而打成串行，并把
/// 主机写成 24h 单连接（后续所有任务都只剩 1 条连接）。
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn burst_429_from_one_ramp_step_does_not_pin_single_connection() {
    let work_dir = unique_dir("burst429");
    let size = 16 * 1024 * 1024usize;
    let body = Arc::new(gen_body(size, 7));
    let expected = sha256_bytes(&body);
    let mut st = ServerState::new(body.clone(), "etag-burst");
    st.throttle_range_ms = 3000;
    st.max_concurrent_segment_gets = Some(2);
    let st = Arc::new(st);
    let server = start_server(st.clone()).await;
    let url = server.url("/file");
    // 进程级域名连接缓存按 host:port 记录，与其它用例互不干扰。
    let host_key = server.addr.to_string();

    let cancel = CancellationToken::new();
    let (res, dest) = run_coord(
        &work_dir,
        "task-burst429",
        &url,
        size as i64,
        8,
        "\"etag-burst\"",
        &cancel,
    )
    .await;
    res.expect("download must survive the 429 burst");
    let got = std::fs::read(&dest).expect("read dest");
    assert_eq!(sha256_bytes(&got), expected, "内容必须逐字节一致");
    assert!(
        st.rejected_range_count.load(Ordering::SeqCst) >= 2,
        "场景必须真的产生同批多条 429"
    );

    // 落盘是异步的：给 persist 任务一点时间。
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let db = Db::open(&work_dir).await.expect("Db::open");
    let caps = db
        .get_config("domain_conn_caps")
        .await
        .expect("read caps")
        .unwrap_or_default();
    let cap = caps
        .lines()
        .find_map(|line| {
            let mut cols = line.split('\t');
            (cols.next() == Some(host_key.as_str()))
                .then(|| cols.next().and_then(|c| c.parse::<i32>().ok()))
                .flatten()
        })
        .expect("rejection must record a connection cap for the test host");
    assert!(cap >= 2, "同批 429 不得把主机钉成单连接，实际 cap={cap}");
    drop(server);

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("best-effort test directory cleanup: {error}");
    }
}

/// 按 IP 限流窗口式服务器（USTC 镜像式）：起步连接正常下了一部分后，后续所有新
/// 分段请求都被 429，直到限流窗口过去。最后一条在途连接也被拒时任务已有进度——
/// 必须退避后单连接复活续传完，不能直接把整个任务判失败（那会交给 manager 从头
/// 爬坡重试）。
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn all_connections_429_with_progress_revives_single_connection() {
    let work_dir = unique_dir("all429");
    let size = 16 * 1024 * 1024usize;
    let body = Arc::new(gen_body(size, 11));
    let expected = sha256_bytes(&body);
    let mut st = ServerState::new(body.clone(), "etag-all429");
    st.throttle_range_ms = 300;
    st.segment_rejection_window = Some((4, 2500, 429));
    let st = Arc::new(st);
    let server = start_server(st.clone()).await;
    let url = server.url("/file");

    let cancel = CancellationToken::new();
    let started = std::time::Instant::now();
    let (res, dest) = run_coord(
        &work_dir,
        "task-all429",
        &url,
        size as i64,
        8,
        "\"etag-all429\"",
        &cancel,
    )
    .await;
    res.expect("全员 429 但已有进度：必须单连接复活下完，而不是整任务失败");
    let got = std::fs::read(&dest).expect("read dest");
    assert_eq!(sha256_bytes(&got), expected, "内容必须逐字节一致");
    assert!(
        st.rejected_range_count.load(Ordering::SeqCst) >= 1,
        "场景必须真的产生 429"
    );
    assert!(
        started.elapsed() < std::time::Duration::from_secs(60),
        "复活退避必须有界，实际 {:?}",
        started.elapsed()
    );
    drop(server);

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("best-effort test directory cleanup: {error}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn automatic_connection_recovery_resumes_after_parallel_403() {
    assert_connection_recovery(403, 2, 1, false).await;
}

#[tokio::test(flavor = "current_thread")]
async fn automatic_connection_recovery_retries_first_segment_429_without_learning() {
    assert_connection_recovery(429, 0, 0, false).await;
}

#[tokio::test(flavor = "current_thread")]
async fn automatic_connection_recovery_keeps_learned_cap_after_isolated_429() {
    assert_connection_recovery(429, 3, 2, true).await;
}

async fn assert_connection_recovery(
    status: u16,
    after: usize,
    expected_cap: i32,
    isolated_tail: bool,
) {
    let work_dir = unique_dir(&format!("conn-recovery-{status}"));
    // 让最后一段小于尾部拆分门槛；等待它的 429 时不会再产生新分段。
    let size = if isolated_tail {
        512 * 1024
    } else {
        16 * 1024 * 1024
    };
    let body = Arc::new(gen_body(size, 31));
    let mut st = ServerState::new(body.clone(), "etag-conn-recovery");
    let window_ms = if isolated_tail { 0 } else { 2500 };
    st.segment_rejection_window = Some((after, window_ms, status));
    st.throttle_range_ms = 300;
    st.max_concurrent_segment_gets = Some(usize::MAX);
    if isolated_tail {
        st.isolated_429_offset = Some((body.len() * 15 / 16) as i64);
    }
    // 拒绝第三个请求时，第二个请求的响应仍活着；它在限流窗口结束前完成，
    // 最后只剩被拒绝的段，必须等退避后续传。
    if status == 403 {
        st.slow_range_get = Some((2, 1200));
    }
    let st = Arc::new(st);
    let server = start_server(st.clone()).await;
    let (result, dest) = tokio::time::timeout(
        std::time::Duration::from_secs(25),
        run_coord(
            &work_dir,
            "connection-recovery",
            &server.url("/file"),
            body.len() as i64,
            16,
            "\"etag-conn-recovery\"",
            &CancellationToken::new(),
        ),
    )
    .await
    .expect("serialized recovery must finish within its retry window");
    result.expect("recover without discarding the segment layout");
    assert_eq!(tokio::fs::read(dest).await.unwrap(), *body);
    assert!(st.rejected_range_count.load(Ordering::SeqCst) > 0);
    if isolated_tail {
        assert_eq!(st.rejected_range_count.load(Ordering::SeqCst), 2);
    } else if after == 0 {
        assert!(
            st.segment_peak_in_flight.load(Ordering::SeqCst) > 1,
            "an isolated 429 must not disable ramp-up"
        );
    }
    assert_eq!(st.full_get_count.load(Ordering::SeqCst), 0);

    let db = Db::open(&work_dir).await.unwrap();
    let host_key = server.addr.to_string();
    let read_cap = || async {
        let raw = db
            .get_config("domain_conn_caps")
            .await
            .unwrap()
            .unwrap_or_default();
        raw.lines()
            .find_map(|line| {
                let (host, rest) = line.split_once('\t')?;
                if host != host_key {
                    return None;
                }
                rest.split('\t').next()?.parse::<i32>().ok()
            })
            .unwrap_or(0)
    };
    if expected_cap != 0 {
        tokio::time::timeout(std::time::Duration::from_secs(3), async {
            while read_cap().await == 0 {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("confirmed pressure should persist a host cap");
    }
    assert_eq!(read_cap().await, expected_cap);
    drop(db);
    drop(server);
    if let Err(error) = tokio::fs::remove_dir_all(work_dir).await {
        eprintln!("best-effort test directory cleanup: {error}");
    }
}

#[tokio::test(flavor = "current_thread")]
async fn automatic_connection_recovery_retries_unverified_hint_as_plain_get() -> anyhow::Result<()>
{
    let work_dir = unique_dir("hint-first-429");
    let body = Arc::new(gen_body(4 * 1024 * 1024, 33));
    let mut st = ServerState::new(body.clone(), "etag-hint-429");
    st.segment_rejection_window = Some((0, 2500, 429));
    st.reject_range_with_400 = true;
    st.advertise_accept_ranges = false;
    let st = Arc::new(st);
    let server = start_server(st.clone()).await;
    let url = server.url("/file");
    let db = Db::open(&work_dir).await?;
    let size = body.len() as i64;
    insert_simple_task(&db, &work_dir, "hint-429", &url, "out.bin", 16, size).await;
    let (status, dest) = tokio::time::timeout(
        std::time::Duration::from_secs(15),
        run_full(
            &work_dir,
            &db,
            "hint-429",
            &url,
            "out.bin",
            16,
            size,
            false,
            "",
            &CancellationToken::new(),
        ),
    )
    .await?;
    assert_eq!(status, 3);
    assert_eq!(tokio::fs::read(dest).await?, *body);
    assert_eq!(st.rejected_range_count.load(Ordering::SeqCst), 1);
    assert_eq!(st.full_get_count.load(Ordering::SeqCst), 1);
    drop(db);
    drop(server);
    if let Err(error) = tokio::fs::remove_dir_all(work_dir).await {
        eprintln!("best-effort test directory cleanup: {error}");
    }
    Ok(())
}

#[tokio::test(flavor = "current_thread")]
async fn automatic_connection_recovery_does_not_retry_unproven_forbidden() {
    let work_dir = unique_dir("forbidden-without-pressure");
    let body = Arc::new(gen_body(2 * 1024 * 1024, 32));
    let mut st = ServerState::new(body.clone(), "etag-forbidden");
    st.max_range_len = Some(1);
    let st = Arc::new(st);
    let server = start_server(st.clone()).await;
    let (result, _, db) = tokio::time::timeout(
        std::time::Duration::from_secs(4),
        run_coord_opts(
            &work_dir,
            "forbidden",
            &server.url("/file"),
            body.len() as i64,
            16,
            "\"etag-forbidden\"",
            &CancellationToken::new(),
            false,
        ),
    )
    .await
    .expect("unproven 403 must not enter the cooldown");
    assert!(result.is_err());
    assert_eq!(st.rejected_range_count.load(Ordering::SeqCst), 1);
    drop(server);
    db.close().await;
    tokio::fs::remove_dir_all(work_dir).await.unwrap();
}

/// 按连接限速 + 每 IP 并发上限的 CDN：4→8 连接近线性增益触发任务内解封（8→16），
/// 越过上限的新连接被 429。这批拒绝是本任务自己越界造成的——必须回退到解封前的
/// 8 条继续，不算拒绝、不写域名连接上限（否则后续同主机任务被钉在更低的并发上，
/// 再来一次真实拒绝就直接打成串行）。
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn uncap_overshoot_rejection_reverts_without_learning_cap() {
    let work_dir = unique_dir("uncap-overshoot");
    let size = 128 * 1024 * 1024usize;
    let body = Arc::new(gen_body(size, 13));
    let expected = sha256_bytes(&body);
    let mut st = ServerState::new(body.clone(), "etag-overshoot");
    st.per_conn_bps = 2 * 1024 * 1024;
    // 比天花板 8 多留 4 条余量：测试服务器在关闭连接后才归还名额，8 条连接同时
    // 换段的瞬时重叠不能被当成真实拒绝；解封到 16 仍必然越界。
    st.max_concurrent_segment_gets = Some(12);
    let st = Arc::new(st);
    let server = start_server(st.clone()).await;
    let url = server.url("/file");
    let host_key = server.addr.to_string();

    let cancel = CancellationToken::new();
    let (res, dest, _) = run_coord_opts(
        &work_dir,
        "task-overshoot",
        &url,
        size as i64,
        8,
        "\"etag-overshoot\"",
        &cancel,
        true,
    )
    .await;
    res.expect("越界被拒后必须回退继续下完");
    let got = std::fs::read(&dest).expect("read dest");
    assert_eq!(sha256_bytes(&got), expected, "内容必须逐字节一致");
    assert!(
        st.rejected_range_count.load(Ordering::SeqCst) >= 1,
        "场景必须真的解封越界并产生 429"
    );

    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    let db = Db::open(&work_dir).await.expect("Db::open");
    let caps = db
        .get_config("domain_conn_caps")
        .await
        .expect("read caps")
        .unwrap_or_default();
    // 行格式 `host<TAB>cap<TAB>cap_ts<TAB>hint<TAB>hint_ts`，cap = 0 表示无负面上限；
    // 正面起步提示（实测证明有效的规模）允许记录。
    let negative_cap = caps
        .lines()
        .find_map(|line| {
            let mut cols = line.split('\t');
            (cols.next() == Some(host_key.as_str()))
                .then(|| cols.next().and_then(|c| c.parse::<i32>().ok()))
                .flatten()
        })
        .unwrap_or(0);
    assert_eq!(
        negative_cap, 0,
        "解封越界的拒绝不得学习域名连接上限，记录：{caps:?}"
    );
    drop(server);

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("best-effort test directory cleanup: {error}");
    }
}

/// 经 302 下载：返回 (源站跳转命中次数, 分段 range GET 次数, 被拒请求数)。
/// `expire_after` = 下载开始后多久让已签发的终点签名全部过期；`html` = 过期后回 HTML 的 206。
async fn redirect_scenario(
    tag: &str,
    expire_after: Option<u64>,
    html: bool,
) -> (usize, usize, usize) {
    let work_dir = unique_dir(tag);
    let size = 8 * 1024 * 1024usize;
    let body = Arc::new(gen_body(size, 11));
    let expected = sha256_bytes(&body);
    let mut st = ServerState::new(body.clone(), "etag-redirect");
    st.throttle_range_ms = 600;
    st.expired_sig_serves_html = html;
    let st = Arc::new(st);
    let server = start_server(st.clone()).await;
    let url = server.url("/redirect");
    let expiry = expire_after.map(|ms| {
        let st = st.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
            st.valid_sig.store(1, Ordering::SeqCst);
        })
    });

    let cancel = CancellationToken::new();
    let (res, dest) = run_coord(
        &work_dir,
        &format!("task-{tag}"),
        &url,
        size as i64,
        8,
        "\"etag-redirect\"",
        &cancel,
    )
    .await;
    res.expect("redirected download must succeed");
    if let Some(expiry) = expiry {
        expiry.await.expect("expiry task");
    }
    let got = std::fs::read(&dest).expect("read dest");
    assert_eq!(sha256_bytes(&got), expected, "内容必须逐字节一致");
    let counts = (
        st.redirect_hits.load(Ordering::SeqCst),
        st.range_get_count.load(Ordering::SeqCst),
        st.rejected_range_count.load(Ordering::SeqCst),
    );
    drop(server);
    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("best-effort test directory cleanup: {error}");
    }
    counts
}

/// 分段请求直连学到的跳转终点，不再每段重放源站 302（实测每跳热连接 +0.4~0.7s）。
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn segments_reuse_learned_redirect_target() {
    let (redirect_hits, range_gets, _) = redirect_scenario("redirect_reuse", None, false).await;
    assert!(range_gets >= 8, "场景必须产生多个分段请求（{range_gets}）");
    // probe 的 HEAD + Range 0-0 与首个分段各跳一次；其余分段直连终点。
    assert!(
        redirect_hits <= 4,
        "{range_gets} 个分段请求触发了 {redirect_hits} 次源站跳转"
    );
}

/// 终点签名中途过期：直连终点的 403 或 HTML 错误页不得被当成服务器拒绝或让任务失败，
/// 必须改回源站 URL 重新跳转并下完。
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn expired_redirect_target_falls_back_to_origin() {
    // 400ms：首批连接（起步 4 条，600ms 节流）已用上学到的终点，第二批请求必然
    // 撞上过期签名。
    for (tag, html) in [("redirect_expire", false), ("redirect_expire_html", true)] {
        let (redirect_hits, _, rejected) = redirect_scenario(tag, Some(400), html).await;
        assert!(rejected >= 1, "{tag}：场景必须真的命中过期终点");
        assert!(redirect_hits > 3, "{tag}：过期后必须回源重新跳转");
    }
}

/// 隔离复现：2 字节单段下载是否稳定 hang。
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn repro_small_single_segment() {
    for &size in &[1usize, 2, 3, 10, 100] {
        let work_dir = unique_dir(&format!("repro-{size}"));

        if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
            assert_eq!(
                error.kind(),
                std::io::ErrorKind::NotFound,
                "clean test path: {error}"
            );
        }
        tokio::fs::create_dir_all(&work_dir).await.unwrap();
        let body = Arc::new(gen_body(size, size as u64 + 7));
        let expected = sha256_bytes(&body);
        let st = Arc::new(ServerState::new(body.clone(), "et"));
        let server = start_server(st).await;
        let url = server.url("/file");
        let cancel = CancellationToken::new();
        eprintln!("[repro] START size={size} segs=1");
        let run = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            run_coord(
                &work_dir,
                &format!("r{size}"),
                &url,
                size as i64,
                1,
                "",
                &cancel,
            ),
        )
        .await;
        match run {
            Err(_) => eprintln!("[repro] size={size} segs=1: ❌ HANG"),
            Ok((Ok(()), dest)) => {
                let got = sha256_file(&dest).await;
                eprintln!(
                    "[repro] size={size} segs=1: {} (sha {})",
                    if got == expected {
                        "✅ OK"
                    } else {
                        "❌ CORRUPT"
                    },
                    &got[..8]
                );
            }
            Ok((Err(e), _)) => eprintln!("[repro] size={size} segs=1: ERR {e}"),
        }
        drop(server);
    }
}

// ===========================================================================
// 测试 1b：退化段数（段数 > 文件字节数）——绝不能 hang，应正确完成或报错
// ===========================================================================

/// `run_coordinated_download` 的防御检查只挡 total_bytes<=0 / segment_count<1，
/// 但未按文件大小钳制段数。当 segment_count > total_bytes 时，
/// build_fresh_segments 的 `chunk = total/count = 0` 会产生大量 start>end 的空段。
/// 本测试确保这种退化输入**不会 hang**，且最终结果要么是正确文件、要么是明确错误。
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn coordinator_handles_degenerate_segment_count() {
    let work_dir = unique_dir("degen");

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    let cases: &[(usize, i32)] = &[(1, 32), (2, 32), (5, 64), (10, 100), (3, 8)];
    let mut hangs: Vec<String> = Vec::new();
    let mut corruptions: Vec<String> = Vec::new();

    for &(size, segs) in cases {
        let body = Arc::new(gen_body(size, (size as u64) * 31 + segs as u64));
        let expected = sha256_bytes(&body);
        let st = Arc::new(ServerState::new(body.clone(), "et-degen"));
        let server = start_server(st).await;
        let url = server.url("/file");
        let task_id = format!("degen-{size}-{segs}");
        let cancel = CancellationToken::new();

        let run = tokio::time::timeout(
            std::time::Duration::from_secs(15),
            run_coord(&work_dir, &task_id, &url, size as i64, segs, "", &cancel),
        )
        .await;

        match run {
            Err(_) => {
                hangs.push(format!("size={size} segs={segs}: HANG（15s 超时）"));
            }
            Ok((Ok(()), dest)) => {
                let got = sha256_file(&dest).await;
                let got_size = tokio::fs::metadata(&dest)
                    .await
                    .map(|m| m.len())
                    .unwrap_or(0);
                if got != expected {
                    corruptions.push(format!(
                        "size={size} segs={segs}: 报告成功但 SHA 损坏 (size={got_size})"
                    ));
                } else {
                    println!("size={size} segs={segs}: ✅ 成功且正确");
                }
            }
            Ok((Err(e), _)) => {
                println!("size={size} segs={segs}: 明确报错（可接受）: {e}");
            }
        }
        drop(server);
    }

    println!("\n=== 退化段数测试 ===");
    if hangs.is_empty() && corruptions.is_empty() {
        println!("✅ 无 hang、无静默损坏");
    } else {
        for h in &hangs {
            println!("  ❌ {h}");
        }
        for c in &corruptions {
            println!("  ❌ {c}");
        }
    }
    assert!(hangs.is_empty(), "退化段数导致 hang：{:?}", hangs);
    assert!(
        corruptions.is_empty(),
        "退化段数导致静默损坏：{:?}",
        corruptions
    );
}

// ===========================================================================
// 测试 2：断点续传正确性（取消中途 → 续传 → 最终一致）
// ===========================================================================

/// 多段下载中途 cancel，制造部分完成的 DB 段 + 部分磁盘文件，
/// 再用同一 task_id 续传，最终 SHA 必须与完整下载一致。
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn resume_after_cancel_is_byte_exact() {
    let work_dir = unique_dir("resume");

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    let size = 8_000_003usize; // ~8MB 素数
    let body = Arc::new(gen_body(size, 42));
    let expected = sha256_bytes(&body);
    let st = Arc::new(ServerState::new(body.clone(), "etag-resume"));
    let server = start_server(st.clone()).await;
    let url = server.url("/file");

    let task_id = "resume-task";
    let dest = work_dir.join(format!("{task_id}.bin"));
    let client = test_client();
    let db = Db::open(&work_dir).await.expect("db");
    db.insert_task(
        task_id,
        &url,
        &dest.file_name().unwrap().to_string_lossy(),
        &work_dir.to_string_lossy(),
        8,
        size as i64,
        "",
        "",
        "",
        0,
    )
    .await
    .unwrap();

    // ---- 第一程：启动后短暂运行即 cancel ----
    let speed_limiter = SpeedLimiter::new(0);
    let (tx, rx) = mpsc::channel::<ProgressUpdate>(256);
    let dh = drain(rx);
    let spec = std::sync::Arc::new(fluxdown_engine::http_exchange::DownloadSpec::new(
        RequestSpec::empty_get(),
    ));
    let sink = NoopTestSink;
    let cancel = CancellationToken::new();
    let cancel2 = cancel.clone();
    // 在收到一定进度后取消（这里用定时器近似“中途”）
    let canceller = tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        cancel2.cancel();
    });

    let first = run_coordinated_download(
        task_id,
        &url,
        &dest,
        size as i64,
        false,
        8,
        fluxdown_engine::cdn::NodePool::single(client.clone()),
        &db,
        &tx.clone().into(),
        &cancel,
        &speed_limiter,
        &spec,
        &sink,
        "",
        "",
        fluxdown_engine::segment_coordinator::ReportScope::whole_task(),
        0,
        false,
        None,
        None,
        None,
    )
    .await;
    drop(tx);

    dh.await.expect("test background task must not panic");

    canceller
        .await
        .expect("test background task must not panic");
    println!("第一程结果: {:?}", first.as_ref().map(|_| "ok"));

    let partial_len = tokio::fs::metadata(&dest)
        .await
        .map(|m| m.len())
        .unwrap_or(0);
    let segs_in_db = db.load_segments(task_id).await.unwrap();
    let dl_in_db: i64 = segs_in_db.iter().map(|s| s.downloaded_bytes).sum();
    println!(
        "中断后：磁盘 {partial_len} 字节，DB 记录已下载 {dl_in_db} 字节，段数 {}",
        segs_in_db.len()
    );

    // ---- 第二程：续传到完成 ----
    let (tx2, rx2) = mpsc::channel::<ProgressUpdate>(256);
    let dh2 = drain(rx2);
    let cancel_done = CancellationToken::new();
    let second = run_coordinated_download(
        task_id,
        &url,
        &dest,
        size as i64,
        false,
        8,
        fluxdown_engine::cdn::NodePool::single(client.clone()),
        &db,
        &tx2.clone().into(),
        &cancel_done,
        &speed_limiter,
        &spec,
        &sink,
        "",
        "",
        fluxdown_engine::segment_coordinator::ReportScope::whole_task(),
        1,
        false,
        None,
        None,
        None,
    )
    .await;
    drop(tx2);

    dh2.await.expect("test background task must not panic");
    second.expect("续传应成功");

    let got_size = tokio::fs::metadata(&dest).await.unwrap().len() as i64;
    let got_sha = sha256_file(&dest).await;
    println!("续传后：大小 {got_size}，SHA {got_sha}");
    assert_eq!(got_size, size as i64, "续传后大小不符");
    assert_eq!(got_sha, expected, "续传后 SHA 损坏 —— 续传偏移错误");
    drop(server);
}

// ===========================================================================
// 测试 3：传输中途断流 → 引擎内重试/续传，最终一致
// ===========================================================================

/// 服务器对第 2 个 range GET 只发一半字节就断开，引擎应在 do_segment_with_retry
/// 内重试该段剩余部分，最终文件逐字节正确。
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn mid_transfer_drop_retries_and_completes() {
    let work_dir = unique_dir("drop");

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    let size = 4_000_037usize;
    let body = Arc::new(gen_body(size, 77));
    let expected = sha256_bytes(&body);
    let mut state = ServerState::new(body.clone(), "etag-drop");
    // 第 2 个 range GET 只写 1024 字节然后断开
    state.drop_range_get_nth = Some((2, 1024));
    let st = Arc::new(state);
    let server = start_server(st.clone()).await;
    let url = server.url("/file");

    let cancel = CancellationToken::new();
    let (res, dest) = run_coord(&work_dir, "drop-task", &url, size as i64, 4, "", &cancel).await;

    match res {
        Ok(()) => {
            let got_size = tokio::fs::metadata(&dest).await.unwrap().len() as i64;
            let got_sha = sha256_file(&dest).await;
            println!("断流重试后：大小 {got_size}，SHA {got_sha}");
            assert_eq!(got_size, size as i64, "断流重试后大小不符");
            assert_eq!(got_sha, expected, "断流重试后 SHA 损坏");
        }
        Err(e) => panic!("断流后引擎未能恢复: {e}"),
    }
    drop(server);
}

// ===========================================================================
// 测试 4：probe 正确性（range 支持 / 不支持 / 大小）
// ===========================================================================

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn probe_detects_range_support_and_size() {
    let size = 1_234_567usize;
    let body = Arc::new(gen_body(size, 99));

    // 支持 range
    {
        let st = Arc::new(ServerState::new(body.clone(), "et"));
        let server = start_server(st).await;
        let client = test_client();
        let info = resolve_file_info(&client, &server.url("/file"), &RequestSpec::empty_get())
            .await
            .expect("probe");
        println!(
            "支持range: total={} supports_range={}",
            info.total_bytes, info.supports_range
        );
        assert_eq!(info.total_bytes, size as i64);
        assert!(info.supports_range, "应检测到 range 支持");
        drop(server);
    }

    // 不支持 range（200 全量、无 Accept-Ranges）
    {
        let mut s = ServerState::new(body.clone(), "et2");
        s.support_range = false;
        let st = Arc::new(s);
        let server = start_server(st).await;
        let client = test_client();
        let info = resolve_file_info(&client, &server.url("/file"), &RequestSpec::empty_get())
            .await
            .expect("probe2");
        println!(
            "不支持range: total={} supports_range={}",
            info.total_bytes, info.supports_range
        );
        assert_eq!(info.total_bytes, size as i64);
        assert!(!info.supports_range, "应检测到不支持 range");
        drop(server);
    }
}

/// 两路探测都断在传输层（链路抖动，无任何 HTTP 响应）不是「不支持 Range」的证据：
/// 必须退避重探拿到 206，而不是立刻 plain GET 兜底把任务判成单连接。
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn probe_retries_transport_blip_instead_of_single_stream_fallback() {
    let size = 3_000_000usize;
    let body = Arc::new(gen_body(size, 5));
    let st = ServerState::new(body, "et-blip");
    // 首轮 HEAD 与 Range 0-0 两条连接读完请求后直接断开。
    st.drop_first_conns.store(2, Ordering::SeqCst);
    let server = start_server(Arc::new(st)).await;
    let client = test_client();
    let info = resolve_file_info(&client, &server.url("/file"), &RequestSpec::empty_get())
        .await
        .expect("probe must recover after the blip");
    assert_eq!(info.total_bytes, size as i64);
    assert!(info.supports_range, "链路抖动不得把任务降级为单连接");
    drop(server);
}

// ===========================================================================
// 测试 5：服务器中途更换文件内容（ETag 变化）—— 多段拼接应被检出而非静默损坏
// ===========================================================================

/// 服务器在第 2 个 range GET 后把 body 整体替换（并改 ETag），
/// 模拟 CDN 在下载途中换了文件。引擎要么检出不一致并报错，要么
/// 重新基于一致版本完成；**绝不能**产出一个“新旧字节混合”的损坏文件却报告成功。
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn file_changed_midway_must_not_silently_corrupt() {
    let work_dir = unique_dir("etagswap");

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    let size = 6_000_011usize;
    let body_v1 = Arc::new(gen_body(size, 100));
    let body_v2 = Arc::new(gen_body(size, 200)); // 完全不同内容、相同大小
    let sha_v1 = sha256_bytes(&body_v1);
    let sha_v2 = sha256_bytes(&body_v2);

    let mut state = ServerState::new(body_v1.clone(), "etag-v1");
    state.swap_after_range_gets = Some((2, body_v2.clone(), "etag-v2".to_string()));
    let st = Arc::new(state);
    let server = start_server(st.clone()).await;
    let url = server.url("/file");

    // 用 v1 的 etag 启动（模拟 probe 时看到的是 v1）
    let cancel = CancellationToken::new();
    let (res, dest) = run_coord(
        &work_dir,
        "swap-task",
        &url,
        size as i64,
        8,
        "\"etag-v1\"",
        &cancel,
    )
    .await;

    let got_sha = if dest.exists() {
        sha256_file(&dest).await
    } else {
        "<no file>".into()
    };
    println!("结果: {:?}", res.as_ref().map(|_| "ok"));
    println!("  最终 SHA: {got_sha}");
    println!("  v1 SHA  : {sha_v1}");
    println!("  v2 SHA  : {sha_v2}");

    // 可接受：报错；或最终等于 v1 或 v2 之一（自洽）。
    // 不可接受：报告成功且 SHA 既不等于 v1 也不等于 v2（混合损坏）。
    if res.is_ok() {
        let consistent = got_sha == sha_v1 || got_sha == sha_v2;
        assert!(
            consistent,
            "❌ 文件中途变化导致静默混合损坏：最终 SHA 既非 v1 也非 v2 —— 引擎报告成功但产出损坏文件"
        );
    }
    drop(server);
}

// ===========================================================================
// 完整 run_download 驱动（覆盖 probe → 单/多段决策 → 完整性校验 → checksum）
// ===========================================================================

/// 用 async-compression 把数据 gzip 压缩（构造“服务器无视 identity 仍压缩”场景）。
async fn gzip_bytes(data: &[u8]) -> Vec<u8> {
    use async_compression::tokio::write::GzipEncoder;
    use tokio::io::AsyncWriteExt;
    let mut enc = GzipEncoder::new(Vec::new());
    enc.write_all(data).await.expect("gzip write");
    enc.shutdown().await.expect("gzip shutdown");
    enc.into_inner()
}

/// 驱动 pub `run_download` 跑完整真实路径，返回 (最终状态码, dest 路径)。
/// 状态码：3=成功，4=失败（与 DB/UI 语义一致）。
#[allow(clippy::too_many_arguments)]
async fn run_full(
    work_dir: &Path,
    db: &Db,
    task_id: &str,
    url: &str,
    file_name: &str,
    segment_count: i32,
    hint_file_size: i64,
    is_resume: bool,
    checksum: &str,
    cancel: &CancellationToken,
) -> (i32, std::path::PathBuf) {
    let (status, dest, _) = run_full_with_spec(
        work_dir,
        db,
        task_id,
        url,
        file_name,
        segment_count,
        hint_file_size,
        is_resume,
        checksum,
        cancel,
        RequestSpec::empty_get(),
    )
    .await;
    (status, dest)
}

#[allow(clippy::too_many_arguments)]
async fn run_full_with_spec(
    work_dir: &Path,
    db: &Db,
    task_id: &str,
    url: &str,
    file_name: &str,
    segment_count: i32,
    hint_file_size: i64,
    is_resume: bool,
    checksum: &str,
    cancel: &CancellationToken,
    spec: RequestSpec,
) -> (i32, std::path::PathBuf, Option<i64>) {
    use fluxdown_engine::downloader::run_download;
    use fluxdown_engine::job::DownloadParams;

    let client = test_client();
    let speed_limiter = SpeedLimiter::new(0);
    let (tx, mut rx) = mpsc::channel::<ProgressUpdate>(256);
    let collector = tokio::spawn(async move {
        let mut status = 0;
        let mut staged_received = None;
        while let Some(u) = rx.recv().await {
            if matches!(u.status, 2..=4) {
                status = u.status;
            }
            if u.staged_download {
                staged_received = u.transfer_bytes;
            }
        }
        (status, staged_received)
    });

    let params = DownloadParams {
        spawn_gen: 1,
        unattended: false,
        preprobed: None,
        interceptor: fluxdown_engine::intercept::noop(),
        connection_cap: 0,
        run_meta: fluxdown_engine::intercept_port::RunMeta::default(),
        auto_proxy: None,
        multi_nic: None,
        peer_source: None,
        auto_max_connections: 0, // 测试不裁剪 advisor
        task_id: task_id.to_string(),
        url: url.to_string(),
        save_dir: work_dir.to_string_lossy().to_string(),
        file_name: file_name.to_string(),
        segment_count,
        is_resume,
        // 与 download_manager 浏览器扩展 hint 的真实入口一致：fresh 的 hint 任务
        // （hint_file_size != 0）Range 能力未经验证 → 保守启动（首枪 plain GET，
        // 由 RangeVerdict 裁决）；非 hint 任务由 probe 实测，恒 true。
        range_verified: hint_file_size == 0,
        db: db.clone(),
        client,
        progress_tx: tx.into(),
        cancel_token: cancel.clone(),
        speed_limiter,
        cookies: String::new(),
        referrer: String::new(),
        hint_file_size,
        proxy_config: ProxyConfig::default(),
        sink: std::sync::Arc::new(NoopTestSink),
        selector: std::sync::Arc::new(fluxdown_engine::NoopSelection),
        checksum: checksum.to_string(),
        extra_headers: std::collections::HashMap::new(),
        spec,
        audio_url: None,
        use_server_time: false,
        overwrite: fluxdown_engine::file_exists::OverwritePolicy::Never,
        ffmpeg_path: None,
        cdn: fluxdown_engine::cdn::CdnTaskInput::default(),
    };

    run_download(params).await;

    let (status, staged_received) = collector
        .await
        .expect("test background task must not panic");
    (status, work_dir.join(file_name), staged_received)
}

async fn insert_simple_task(
    db: &Db,
    work_dir: &Path,
    task_id: &str,
    url: &str,
    name: &str,
    segs: i32,
    total: i64,
) {
    db.insert_task(
        task_id,
        url,
        name,
        &work_dir.to_string_lossy(),
        segs,
        total,
        "",
        "",
        "",
        0,
    )
    .await
    .expect("insert_task");
}

/// 同 run_full 的精简版，额外暴露 `use_server_time` 开关（服务器 Last-Modified
/// 作为文件修改时间）。固定 4 分段驱动 coordinator 多段路径 + 共享 finalize。
async fn run_full_server_time(
    work_dir: &Path,
    db: &Db,
    task_id: &str,
    url: &str,
    file_name: &str,
    use_server_time: bool,
) -> (i32, std::path::PathBuf) {
    use fluxdown_engine::downloader::run_download;
    use fluxdown_engine::job::DownloadParams;

    let client = test_client();
    let speed_limiter = SpeedLimiter::new(0);
    let (tx, mut rx) = mpsc::channel::<ProgressUpdate>(256);
    let last_status = Arc::new(std::sync::atomic::AtomicI32::new(0));
    let ls = last_status.clone();
    let collector = tokio::spawn(async move {
        while let Some(u) = rx.recv().await {
            if u.status >= 3 {
                ls.store(u.status, std::sync::atomic::Ordering::SeqCst);
            }
        }
    });

    let params = DownloadParams {
        spawn_gen: 1,
        unattended: false,
        preprobed: None,
        interceptor: fluxdown_engine::intercept::noop(),
        connection_cap: 0,
        run_meta: fluxdown_engine::intercept_port::RunMeta::default(),
        auto_proxy: None,
        multi_nic: None,
        peer_source: None,
        auto_max_connections: 0,
        task_id: task_id.to_string(),
        url: url.to_string(),
        save_dir: work_dir.to_string_lossy().to_string(),
        file_name: file_name.to_string(),
        segment_count: 4,
        is_resume: false,
        range_verified: true,
        db: db.clone(),
        client,
        progress_tx: tx.into(),
        cancel_token: CancellationToken::new(),
        speed_limiter,
        cookies: String::new(),
        referrer: String::new(),
        hint_file_size: 0,
        proxy_config: ProxyConfig::default(),
        sink: std::sync::Arc::new(NoopTestSink),
        selector: std::sync::Arc::new(fluxdown_engine::NoopSelection),
        checksum: String::new(),
        extra_headers: std::collections::HashMap::new(),
        spec: RequestSpec::empty_get(),
        audio_url: None,
        use_server_time,
        overwrite: fluxdown_engine::file_exists::OverwritePolicy::Never,
        ffmpeg_path: None,
        cdn: fluxdown_engine::cdn::CdnTaskInput::default(),
    };

    run_download(params).await;

    collector
        .await
        .expect("test background task must not panic");
    let status = last_status.load(std::sync::atomic::Ordering::SeqCst);
    (status, work_dir.join(file_name))
}

// ---------------------------------------------------------------------------
// use_server_time：完成文件的 mtime 应采用服务器 Last-Modified；关闭时不采用
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn use_server_time_applies_last_modified_to_file_mtime() {
    let work_dir = unique_dir("servertime");

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    let body = gen_body(300_000, 777);
    let st = Arc::new(ServerState::new(Arc::new(body), "etm"));
    let server = start_server(st).await;

    // 服务器 Last-Modified = "Wed, 21 Oct 2025 07:28:00 GMT"（ServerState 默认值）
    // → 2025-10-21T07:28:00Z = 1761031680。该头的星期字段与日期不符（实为周二），
    // 顺带守护 parse_http_date 的「剥离星期」宽松语义在端到端路径上生效。
    let expected = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_761_031_680);

    let db = Db::open(&work_dir).await.expect("db");

    // 开启：mtime 必须等于服务器时间。
    let url = server.url("/on.bin");
    insert_simple_task(&db, &work_dir, "mt-on", &url, "on.bin", 4, 300_000).await;
    let (status, dest) = run_full_server_time(&work_dir, &db, "mt-on", &url, "on.bin", true).await;
    assert_eq!(status, 3, "❌ 下载未成功");
    let mtime = tokio::fs::metadata(&dest)
        .await
        .expect("metadata")
        .modified()
        .expect("mtime");
    assert_eq!(
        mtime, expected,
        "❌ 开启 use_server_time 后文件 mtime 应等于服务器 Last-Modified"
    );

    // 关闭：mtime 保持本地完成时间（晚于服务器时间，且不相等）。
    let url = server.url("/off.bin");
    insert_simple_task(&db, &work_dir, "mt-off", &url, "off.bin", 4, 300_000).await;
    let (status, dest) =
        run_full_server_time(&work_dir, &db, "mt-off", &url, "off.bin", false).await;
    assert_eq!(status, 3, "❌ 下载未成功");
    let mtime = tokio::fs::metadata(&dest)
        .await
        .expect("metadata")
        .modified()
        .expect("mtime");
    assert!(
        mtime > expected,
        "❌ 关闭 use_server_time 时文件 mtime 应为本地完成时间，而非服务器时间"
    );

    drop(server);
}

// ---------------------------------------------------------------------------
// use_server_time：暂停期间文件变更（续传纯 Range 的 206 validator 与 DB 旧基线不符
// → 丢弃旧前缀、不带 Range 全量重下新版本）时，mtime 必须采用【新版本】的
// Last-Modified，而非 DB 旧 validator 的时间
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn use_server_time_uses_new_last_modified_after_version_change() {
    use fluxdown_engine::downloader::run_download;
    use fluxdown_engine::job::DownloadParams;
    use fluxdown_engine::path_guard::TEMP_EXT;

    let work_dir = unique_dir("servertime_swap");

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    let size = 300_000usize;
    let body_v1 = gen_body(size, 111);
    let body_v2 = gen_body(size, 222);

    // 服务器上已是【新版本】：etag-v2 + 新 Last-Modified（2026-03-05T12:00:00Z）。
    let state = ServerState::new(Arc::new(body_v2.clone()), "etag-v2");
    *state.last_modified.lock().await = "Thu, 05 Mar 2026 12:00:00 GMT".to_string();
    let new_expected = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_772_712_000);
    let st = Arc::new(state);
    let server = start_server(st).await;
    let url = server.url("/swap.bin");

    // DB 里是【旧版本】的续传现场：validator = etag-v1 + 旧 Last-Modified，
    // 磁盘上留有 v1 的部分临时文件（单流、无 segment 行）。
    let db = Db::open(&work_dir).await.expect("db");
    insert_simple_task(&db, &work_dir, "mt-swap", &url, "swap.bin", 1, size as i64).await;
    db.set_task_validator("mt-swap", "\"etag-v1\"", "Wed, 21 Oct 2025 07:28:00 GMT")
        .await
        .expect("set validator");
    let temp_path = work_dir.join(format!("swap.bin{TEMP_EXT}"));
    tokio::fs::write(&temp_path, &body_v1[..100_000])
        .await
        .expect("seed partial temp");

    // 单流续传：纯 Range（不发 If-Range）的 206 带 etag-v2，与 DB 基线 etag-v1 不符 →
    // 引擎丢弃旧前缀、不带 Range 从 0 重下【新版本】。
    let client = test_client();
    let speed_limiter = SpeedLimiter::new(0);
    let (tx, mut rx) = mpsc::channel::<ProgressUpdate>(256);
    let last_status = Arc::new(std::sync::atomic::AtomicI32::new(0));
    let ls = last_status.clone();
    let collector = tokio::spawn(async move {
        while let Some(u) = rx.recv().await {
            if u.status >= 3 {
                ls.store(u.status, std::sync::atomic::Ordering::SeqCst);
            }
        }
    });
    let params = DownloadParams {
        spawn_gen: 1,
        unattended: false,
        preprobed: None,
        interceptor: fluxdown_engine::intercept::noop(),
        connection_cap: 0,
        run_meta: fluxdown_engine::intercept_port::RunMeta::default(),
        auto_proxy: None,
        multi_nic: None,
        peer_source: None,
        auto_max_connections: 0,
        task_id: "mt-swap".to_string(),
        url,
        save_dir: work_dir.to_string_lossy().to_string(),
        file_name: "swap.bin".to_string(),
        segment_count: 1,
        is_resume: true,
        range_verified: true,
        db: db.clone(),
        client,
        progress_tx: tx.into(),
        cancel_token: CancellationToken::new(),
        speed_limiter,
        cookies: String::new(),
        referrer: String::new(),
        hint_file_size: 0,
        proxy_config: ProxyConfig::default(),
        sink: std::sync::Arc::new(NoopTestSink),
        selector: std::sync::Arc::new(fluxdown_engine::NoopSelection),
        checksum: String::new(),
        extra_headers: std::collections::HashMap::new(),
        spec: RequestSpec::empty_get(),
        audio_url: None,
        use_server_time: true,
        overwrite: fluxdown_engine::file_exists::OverwritePolicy::Never,
        ffmpeg_path: None,
        cdn: fluxdown_engine::cdn::CdnTaskInput::default(),
    };
    run_download(params).await;

    collector
        .await
        .expect("test background task must not panic");
    let status = last_status.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(status, 3, "❌ 下载未成功");

    // 磁盘内容必须是新版本（If-Range 失配后全量重下的正确性前提）。
    let dest = work_dir.join("swap.bin");
    let on_disk = tokio::fs::read(&dest).await.expect("read dest");
    assert_eq!(on_disk, body_v2, "❌ 磁盘内容应为服务器上的新版本");

    let mtime = tokio::fs::metadata(&dest)
        .await
        .expect("metadata")
        .modified()
        .expect("mtime");
    assert_eq!(
        mtime, new_expected,
        "❌ 版本变更全量重下后，mtime 应为新版本的 Last-Modified（而非旧 validator 时间）"
    );

    drop(server);
}

// ---------------------------------------------------------------------------
// BUG-HTTP-DECOMPRESS-INTEGRITY：gzip 单流下载解压后被完整性校验误杀
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn gzip_single_stream_should_succeed() {
    let work_dir = unique_dir("gzip");

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    let plain = gen_body(300_000, 555);
    let expected = sha256_bytes(&plain);
    let gz = gzip_bytes(&plain).await;
    eprintln!("[gzip] plain={} gz={}", plain.len(), gz.len());

    let mut s = ServerState::new(Arc::new(plain.clone()), "etg");
    s.support_range = false; // 强制单流
    s.advertise_accept_ranges = false;
    s.gzip_body = Some(Arc::new(gz)); // 全量 GET 返回 gzip 体
    let st = Arc::new(s);
    let server = start_server(st).await;
    let url = server.url("/file");

    let db = Db::open(&work_dir).await.expect("db");
    insert_simple_task(&db, &work_dir, "gz", &url, "out.bin", 0, 0).await;
    let cancel = CancellationToken::new();
    let (status, dest) = run_full(
        &work_dir, &db, "gz", &url, "out.bin", 0, 0, false, "", &cancel,
    )
    .await;

    let got = if dest.exists() {
        sha256_file(&dest).await
    } else {
        "<missing>".into()
    };
    eprintln!(
        "[gzip] status={status} dest_exists={} sha={}",
        dest.exists(),
        got
    );
    // 正确行为：解压后写盘的明文应被接受为完成，且内容正确。
    assert_eq!(
        status, 3,
        "gzip 单流下载应成功（解压后正确文件不该被完整性校验拒绝）"
    );
    assert_eq!(got, expected, "解压内容应与原始明文一致");
    drop(server);
}

// ---------------------------------------------------------------------------
// BUG-HTTP-LAYERED-ENCODING：多层压缩（gzip, gzip）只能解一层 → 必须报错而非静默损坏
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn layered_content_encoding_must_error_not_corrupt() {
    let work_dir = unique_dir("layered");

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    let plain = gen_body(200_000, 4321);
    let gz = gzip_bytes(&plain).await; // body 仅单层；引擎应据【头部】"gzip, gzip" 判定多层并报错

    let mut s = ServerState::new(Arc::new(plain), "etl");
    s.support_range = false;
    s.advertise_accept_ranges = false;
    s.gzip_body = Some(Arc::new(gz));
    s.content_encoding_override = Some("gzip, gzip".to_string()); // 多层
    let st = Arc::new(s);
    let server = start_server(st).await;
    let url = server.url("/file");

    let db = Db::open(&work_dir).await.expect("db");
    insert_simple_task(&db, &work_dir, "ly", &url, "out.bin", 0, 0).await;
    let cancel = CancellationToken::new();
    let (status, dest) = run_full(
        &work_dir, &db, "ly", &url, "out.bin", 0, 0, false, "", &cancel,
    )
    .await;
    eprintln!("[layered] status={status} dest_exists={}", dest.exists());
    // 正确行为：无法完整解码的多层压缩必须报错（status=4），绝不静默落盘残留压缩字节。
    assert_eq!(
        status, 4,
        "❌ 多层 Content-Encoding 被静默接受——只解一层、内层压缩字节当成功落盘"
    );
    drop(server);
}

// ---------------------------------------------------------------------------
// 校验和校验通过 → 摘要记为任务的文件哈希（随后的完成写入保留它）
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn verified_checksum_is_recorded_as_file_hash() {
    use sha2::Digest;

    let work_dir = unique_dir("vhash");
    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    let body = gen_body(300_000, 2024);
    let hex = hex::encode(sha2::Sha256::digest(&body));
    let server = start_server(Arc::new(ServerState::new(Arc::new(body), "etv"))).await;
    let url = server.url("/file");

    let db = Db::open(&work_dir).await.expect("db");
    insert_simple_task(&db, &work_dir, "vh", &url, "out.bin", 2, 0).await;
    let cancel = CancellationToken::new();
    // 用户粘贴的大写 + 带连字符算法名：记录为规范化后的 `sha256=<小写>`。
    let checksum = format!("SHA-256={}", hex.to_uppercase());
    let (status, dest) = run_full(
        &work_dir, &db, "vh", &url, "out.bin", 2, 0, false, &checksum, &cancel,
    )
    .await;
    assert_eq!(status, 3, "matching checksum must complete");
    assert!(dest.exists());
    let task = db
        .load_task_by_id("vh")
        .await
        .expect("load")
        .expect("task exists");
    assert_eq!(task.status, 3);
    assert_eq!(task.file_hash, format!("sha256={hex}"));
    drop(server);
}

// ---------------------------------------------------------------------------
// BUG-HTTP-NO-CL-TRUNCATION：已知大小 + 无 Content-Length + 中途断流 → 截断文件被当成功
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "current_thread")]
async fn no_content_length_truncation_must_not_be_accepted() {
    let work_dir = unique_dir("nocl");

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    let full = gen_body(500_000, 888);
    let truncated_at = 123_456usize;

    let mut s = ServerState::new(Arc::new(full.clone()), "etn");
    s.support_range = false; // 单流
    s.advertise_accept_ranges = false;
    s.omit_content_length_full = true; // 下载响应不发 Content-Length
    s.close_full_after = Some(truncated_at); // 只发前 123456 字节就关闭
    let st = Arc::new(s);
    let server = start_server(st).await;
    let url = server.url("/file");

    let db = Db::open(&work_dir).await.expect("db");
    // 续传走 HEAD 探测（全新任务只发一次 GET，无从得知大小）：HEAD 报告可信的完整
    // 大小 N；下载响应却无 CL 且只收到 K<N 字节 → 必须判失败而非把截断文件当完成。
    insert_simple_task(&db, &work_dir, "nc", &url, "out.bin", 0, 0).await;
    let cancel = CancellationToken::new();
    let (status, dest) = run_full(
        &work_dir, &db, "nc", &url, "out.bin", 0, 0, true, "", &cancel,
    )
    .await;

    let dlen = if dest.exists() {
        tokio::fs::metadata(&dest)
            .await
            .map(|m| m.len())
            .unwrap_or(0)
    } else {
        0
    };
    eprintln!(
        "[nocl] status={status} dest_exists={} len={} (期望完整 {})",
        dest.exists(),
        dlen,
        full.len()
    );
    // 正确行为：已知完整大小却只收到部分字节且无 CL 兜底 → 必须判失败，绝不能把截断文件当完成。
    assert_ne!(
        status,
        3,
        "❌ 截断文件（{}/{}）被当作成功完成——静默数据丢失",
        dlen,
        full.len()
    );
    drop(server);
}

// ---------------------------------------------------------------------------
// BUG-HTTP-HINT-UNDERSIZED（真正根因）：扩展 hint 小于服务器真实大小 →
// 多段只请求 [0, hint) 区间，拿满即判完成 → 静默截断
// ---------------------------------------------------------------------------
//
// 这是用户实证「视频反复下载不完整」的**真实根因**（由 downloader 真实日志坐实，
// 推翻了最初的“无 CL 断流”猜测）。关键日志：
//   [ExtDownSvc] received request: ... size=2585179          ← 扩展抓到的大小
//   [download] using hint: size=2585179 (probe skipped, hint=2585179)
//   [download] static advice: segments=2, reason=file=2585179 bytes
//   [download] hint mode: skipping bandwidth probe
//   [download] mode=multi-segment, segments=2
//   [download] completed, total=2585179 bytes               ← 0.17s「完成」
// 文件真实大小是 4747867（次日、以及另一下载器同期都拿到完整文件，SHA 一致；
// 已下载的 2585179 字节经逐字节比对是完整文件的**干净前缀**，零损坏）。
//
// 因果链：这是一段仍在**渐进上传**的生成视频，扩展在 <video> Range 流式播放时
// 抓到的是**当时的部分大小** 2585179。downloader 的 hint 模式为「保护一次性签名
// URL」而**完全跳过 probe**，于是把这个偏小的 hint 当作权威总大小，多段只请求
// [0, hint) 区间，拿满即完成——**从不校验服务器自己在 206 响应
// `Content-Range: bytes X-Y/<total>` 分母里给出的真实总大小**。hint 偏小 → 静默
// 截断。两次都截在完全相同的 2585179，正因为那不是网络断流、而**就是 hint 本身**。
// 另一下载器免疫是因为它下载时自己 probe 拿到当时真实大小。
//
// 正确行为：hint 只应作为「跳过 probe 的乐观下限」；一旦下载响应（206 的
// Content-Range 分母、或 200 的 Content-Length）暴露出更大的真实总大小，必须据此
// 下满整文件，而不是停在 hint。
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn hint_smaller_than_true_server_size_must_not_truncate() {
    let work_dir = unique_dir("hintunder");

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    // 服务器真实文件 3_000_000；扩展 hint 只有 1_400_000（模拟渐进上传中途的部分大小）。
    let full = gen_body(3_000_000, 6063);
    let expected = sha256_bytes(&full);
    let hint = 1_400_000i64; // > 1MB → 触发多段（复现日志里的 segments=2 路径）

    // 诚实服务器：支持 Range，每个 206 都带 Content-Range .../3000000 暴露真实总大小。
    let st = Arc::new(ServerState::new(Arc::new(full.clone()), "etu"));
    let server = start_server(st).await;
    let url = server.url("/file");

    let db = Db::open(&work_dir).await.expect("db");
    insert_simple_task(&db, &work_dir, "hu", &url, "out.mp4", 2, hint).await;
    let cancel = CancellationToken::new();
    let (status, dest) = run_full(
        &work_dir, &db, "hu", &url, "out.mp4", 2, hint, false, "", &cancel,
    )
    .await;

    let dlen = if dest.exists() {
        tokio::fs::metadata(&dest)
            .await
            .map(|m| m.len())
            .unwrap_or(0)
    } else {
        0
    };
    let got = if dest.exists() {
        sha256_file(&dest).await
    } else {
        "<missing>".into()
    };
    eprintln!(
        "[hintunder] status={status} len={} (hint={}, 服务器真实={})",
        dlen,
        hint,
        full.len()
    );
    // 正确行为：即便扩展 hint 偏小，服务器在 206 里暴露了真实总大小 → 必须下满整文件。
    // 断言【无条件】：status 必须为 3（完成）。若回归成 fail-instead-of-complete
    // （status=4）本测试必须变红，绝不可因 `if status == 3` 的旧写法被静默跳过。
    assert_eq!(
        status,
        3,
        "❌ hint({}) < 真实({})：必须以真实大小下满整文件并完成，而非报错跳过（status={}）",
        hint,
        full.len(),
        status
    );
    assert_eq!(
        dlen as usize,
        full.len(),
        "❌ hint({}) < 真实({})：只下 {} 字节就判完成——静默截断（复现用户视频不完整）",
        hint,
        full.len(),
        dlen
    );
    assert_eq!(got, expected, "内容应与完整文件一致");
    // 就地扩容（而非清空重规划）的结构性证据：最终 DB 段行里存在起点恰为原 hint
    // 边界的尾段 [1_400_000, ...]。清空重下会以真实大小重建均匀切分
    // （3_000_000/2 → 边界 1_500_000），绝不会出现 1_400_000 这个边界——回归成
    // 清空版（丢弃已下数据整体重下）时本断言变红。
    let segs = db.load_segments("hu").await.expect("load segments");
    assert!(
        segs.iter().any(|s| s.start_byte == hint),
        "❌ 应就地扩容追加尾段 [hint={}, 真实)（保留已下数据），而非清空重规划；实际段边界: {:?}",
        hint,
        segs.iter()
            .map(|s| (s.start_byte, s.end_byte))
            .collect::<Vec<_>>()
    );
    drop(server);
}

// ---------------------------------------------------------------------------
// BUG-HTTP-HINT-UNDERSIZED 容差窗口回归：hint 偏小的缺口【落在旧的 1% 漂移容差内】
// ---------------------------------------------------------------------------
//
// 修复前，do_segment 对 Content-Range 分母（服务器自报真实大小）一律套用 resume 端
// 的 CDN 漂移容差（1%，上限 1MB），仅当 true_total > total_bytes + 容差 才触发扩容。
// 这为 hint 模式重新打开了一条静默截断窗口：若 hint 的缺口【小于】容差，尾部数据会
// 被静默丢弃。本例：真实 3_000_000、hint 2_985_000，缺口 15_000 < 1% 容差 29_850 →
// 修复前会停在 2_985_000 判完成（截掉尾部 15 KB），且字节数校验通过、无从察觉。
//
// 修复：fresh hint 模式（size_is_estimate=true）对权威的 Content-Range 分母采【零容
// 差】——true_total > total_bytes（精确）即扩容。本测试证明该窗口已关闭：必须下满
// 整 3_000_000 字节且 SHA 一致。（resume 路径仍保留漂移容差，不受影响。）
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn hint_undersized_within_old_drift_tolerance_must_not_truncate() {
    let work_dir = unique_dir("hintdrift");

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    // 服务器真实文件 3_000_000；hint 2_985_000：缺口 15_000 落在旧 1% 容差(29_850)【内】。
    let full = gen_body(3_000_000, 9271);
    let expected = sha256_bytes(&full);
    let hint = 2_985_000i64; // > 1MB → 多段路径；缺口 < 旧容差 → 修复前会静默截断

    // 诚实服务器：支持 Range，每个 206 都带 Content-Range .../3000000 暴露真实总大小。
    let st = Arc::new(ServerState::new(Arc::new(full.clone()), "etd"));
    let server = start_server(st).await;
    let url = server.url("/file");

    let db = Db::open(&work_dir).await.expect("db");
    insert_simple_task(&db, &work_dir, "hw", &url, "out.mp4", 2, hint).await;
    let cancel = CancellationToken::new();
    let (status, dest) = run_full(
        &work_dir, &db, "hw", &url, "out.mp4", 2, hint, false, "", &cancel,
    )
    .await;

    let dlen = if dest.exists() {
        tokio::fs::metadata(&dest)
            .await
            .map(|m| m.len())
            .unwrap_or(0)
    } else {
        0
    };
    let got = if dest.exists() {
        sha256_file(&dest).await
    } else {
        "<missing>".into()
    };
    eprintln!(
        "[hintdrift] status={status} len={} (hint={}, 服务器真实={})",
        dlen,
        hint,
        full.len()
    );
    // 断言【无条件】：缺口虽落在旧容差内，仍必须以真实大小下满整文件并完成。
    assert_eq!(
        status,
        3,
        "❌ hint({}) 缺口 {} 落在旧 1% 容差内：必须扩容下满整文件并完成，而非报错跳过（status={}）",
        hint,
        full.len() as i64 - hint,
        status
    );
    assert_eq!(
        dlen as usize,
        full.len(),
        "❌ 缺口({})落在旧 1% 容差内被静默丢弃：只下 {} 字节就判完成——尾部截断",
        full.len() as i64 - hint,
        dlen
    );
    assert_eq!(got, expected, "内容应与完整文件一致");
    // 同上：缺口 15_000 落在旧容差内也必须走就地扩容——尾段起点恰为 hint 边界。
    let segs = db.load_segments("hw").await.expect("load segments");
    assert!(
        segs.iter().any(|s| s.start_byte == hint),
        "❌ 应就地扩容追加尾段 [hint={}, 真实)，而非清空重规划；实际段边界: {:?}",
        hint,
        segs.iter()
            .map(|s| (s.start_byte, s.end_byte))
            .collect::<Vec<_>>()
    );
    drop(server);
}

// ---------------------------------------------------------------------------
// BUG-HTTP-HINT-UNDERSIZED 扩容配额：分母持续膨胀（文件不停增长/病态服务器）
// ---------------------------------------------------------------------------
//
// 保守启动（hint 首枪 plain GET）后的场景构造：200 的 Content-Length 与 hint
// 一致地【撒谎偏小】（fake_full_content_length=hint，模拟"渐进上传中抓到的
// 陈旧大小"），升级多段后每个 206 的 Content-Range 分母都比引擎当前规划更大
// （注入严格递增序列）。正确行为：
//   1. coordinator 就地扩容至多 MAX_SIZE_EXPANSIONS（3）次；
//   2. 仍在膨胀 → 以 TrueSizeLarger 显式失败（status=4），绝不静默把某一时刻的
//      前缀当完成（fail-loud）；
//   3. 失败时【不清数据】——DB 段行保留，用户重试时 resume 重新 probe 续下。
// 注：若 200 的 CL 诚实报真实大小，引擎会直接学到真值、正确下完全文件
// （见 hint_plain_first_upgrades_to_multi_segment_on_accept_ranges），
// 本测试守护的是"200 也撒谎"的病态残余路径。
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn hint_expansion_quota_exhausted_fails_loud_and_keeps_data() {
    let work_dir = unique_dir("hintquota");

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    // 真实 body 足够大，注入的分母序列全部 <= body 长度，服务器能自洽地服务
    // 任何落在注入分母之内的区间请求。
    let full = gen_body(4_000_000, 7177);
    let hint = 1_100_000i64; // > 1MB → 多段路径

    let mut s = ServerState::new(Arc::new(full.clone()), "etq");
    // 200 首响应与 hint 一致地报假 CL（陈旧偏小），真实大小只能经 206 分母暴露。
    s.fake_full_content_length = Some(hint);
    // 延迟首枪 plain GET 的 body：让 2s ramp tick 有机会在首段完成前放出
    // 带 Range 的分段（病态分母注入只作用于 206）。
    s.throttle_full_ms = 2600;
    // 严格递增的分母序列：每个 206 都自报比引擎当前规划更大的总大小 →
    // 每次都触发扩容检查；3 次配额烧完后第 4 次触发必须 fail-loud。
    // 序列长度给足（40 个），耗尽后回落诚实 body 长度（4_000_000）仍大于
    // 任何中间规划值，兜底保证触发。
    {
        let mut seq = s.range_total_sequence.lock().unwrap();
        let mut v = hint;
        for _ in 0..40 {
            v += 60_000;
            seq.push(v.min(full.len() as i64));
        }
    }
    let st = Arc::new(s);
    let server = start_server(st).await;
    let url = server.url("/file");

    let db = Db::open(&work_dir).await.expect("db");
    insert_simple_task(&db, &work_dir, "hq", &url, "out.mp4", 2, hint).await;
    let cancel = CancellationToken::new();
    let (status, dest) = run_full(
        &work_dir, &db, "hq", &url, "out.mp4", 2, hint, false, "", &cancel,
    )
    .await;

    eprintln!("[hintquota] status={status} dest_exists={}", dest.exists());
    // 1) fail-loud：绝不能把某个中间规划的前缀当完成。
    assert_eq!(
        status, 4,
        "❌ 分母持续膨胀应在扩容配额耗尽后显式失败（status=4），而非报完成/其它（status={status}）"
    );
    assert!(
        !dest.exists(),
        "❌ 失败任务绝不能产出最终成品文件（finalize 泄漏）"
    );
    // 2) 数据保留：DB 段行仍在（resume 重新 probe 后可续），绝不清空。
    let segs = db.load_segments("hq").await.expect("load segments");
    assert!(
        !segs.is_empty(),
        "❌ 配额耗尽失败时必须保留 DB 段行（进度可续），实际被清空"
    );
    drop(server);
}

// ---------------------------------------------------------------------------
// BUG-HTTP-HINT-NO-CL-TRUNCATION（相邻空子，非本次事故成因）：hint 模式下，下载
// 响应无 Content-Length + 中途断流 → 干净 EOF 的截断文件被 downloader.rs 的
//   resp_cl <= 0 && file_len > 0 && (file_len >= total || hint_file_size > 0)
// 中 `|| hint_file_size > 0` 分支当成完成。这是调查上面那个真实事故时**顺带发现**
// 的另一处静默截断入口——用户本次事故不是它造成的（本次下载响应带的是分段 206，
// 非无 CL 断流），但它同样能把截断文件判成功，值得单独留一道回归防线。
// 本测试用 segment_count=1 强制单流，精确命中该空子（无多段协调器干扰）。
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn hint_no_content_length_truncation_single_stream_must_not_be_accepted() {
    let work_dir = unique_dir("hintnocl");

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    let full = gen_body(500_000, 4041); // 模拟一段视频
    let truncated_at = 137_000usize; // CDN 中途断流处

    let mut s = ServerState::new(Arc::new(full.clone()), "etv");
    s.support_range = false; // 单流
    s.advertise_accept_ranges = false;
    s.omit_content_length_full = true; // 下载响应不发 Content-Length（连接关闭定界）
    s.close_full_after = Some(truncated_at); // 只发前 137000 字节就断
    let st = Arc::new(s);
    let server = start_server(st).await;
    let url = server.url("/file");

    let db = Db::open(&work_dir).await.expect("db");
    // hint_file_size = full.len()：扩展抓包看到的可信大小；segment_count=1 强制单流。
    insert_simple_task(&db, &work_dir, "hv", &url, "out.mp4", 1, full.len() as i64).await;
    let cancel = CancellationToken::new();
    let (status, dest) = run_full(
        &work_dir,
        &db,
        "hv",
        &url,
        "out.mp4",
        1,                 // segment_count=1 → 单流
        full.len() as i64, // hint_file_size > 0 → 跳过 probe，走 hint 旁路
        false,
        "",
        &cancel,
    )
    .await;

    let dlen = if dest.exists() {
        tokio::fs::metadata(&dest)
            .await
            .map(|m| m.len())
            .unwrap_or(0)
    } else {
        0
    };
    eprintln!(
        "[hintnocl-single] status={status} dest_exists={} len={} (hint/期望完整 {})",
        dest.exists(),
        dlen,
        full.len()
    );
    // 正确行为：hint 可信总大小 + 截断 + 无 CL → 必须判失败，绝不能把截断文件当完成。
    // 断言【无条件】：截断的无 CL 单流必须被拒绝（status=4 错误），绝不能报完成（status=3）。
    assert_ne!(
        status,
        3,
        "❌ hint 旁路截断视频（{}/{}）被当作成功完成——截断的无 CL 单流必须判失败而非完成",
        dlen,
        full.len()
    );
    // 失败任务绝不能产出最终成品文件（.fluxdown 临时文件允许残留）。
    assert!(
        !dest.exists(),
        "❌ 截断的无 CL 单流被 finalize 成了成品文件"
    );
    drop(server);
}

// ---------------------------------------------------------------------------
// BUG-HTTP-HINT-NO-CL-TRUNCATION（多段回退面）：扩展 hint + 自动多段，CDN 对
// 分段请求不回 206（无视 Range）→ 回退单流 → 无 CL + 断流 → 截断被当成功
// ---------------------------------------------------------------------------
//
// 更贴近用户真实链路：扩展给了 hint 大小，视频 > 1MB，downloader 乐观假设支持
// Range 并发起多段下载；但 CDN 对真实分段 GET 不回 206（返回 200 全量，
// alist/签名回源常见），触发 `RangeNotSupported` → 回退单流。回退后的单流 GET
// 无 Content-Length 且中途断流，最终仍命中同一 `|| hint_file_size > 0` 空子被
// 当成完成。验证该空子在「多段→单流回退」路径上同样存在，回退不该丢掉完整性兜底。
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn hint_no_content_length_truncation_via_range_fallback_must_not_be_accepted() {
    let work_dir = unique_dir("hintnoclms");

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    let full = gen_body(3_000_000, 5052); // > 1MB → 触发多段
    let truncated_at = 900_000usize;

    let mut s = ServerState::new(Arc::new(full.clone()), "etv2");
    s.support_range = false; // 对所有 Range 请求回 200 全量 → 触发 RangeNotSupported 回退单流
    s.advertise_accept_ranges = false;
    s.omit_content_length_full = true; // 下载响应无 Content-Length
    s.close_full_after = Some(truncated_at); // 中途断流
    let st = Arc::new(s);
    let server = start_server(st).await;
    let url = server.url("/file");

    let db = Db::open(&work_dir).await.expect("db");
    insert_simple_task(&db, &work_dir, "hm", &url, "out.mp4", 4, full.len() as i64).await;
    let cancel = CancellationToken::new();
    let (status, dest) = run_full(
        &work_dir,
        &db,
        "hm",
        &url,
        "out.mp4",
        4,                 // segment_count=4 → 乐观走多段（随后因 CDN 无视 Range 回退单流）
        full.len() as i64, // hint_file_size > 0 → 跳过 probe
        false,
        "",
        &cancel,
    )
    .await;

    let dlen = if dest.exists() {
        tokio::fs::metadata(&dest)
            .await
            .map(|m| m.len())
            .unwrap_or(0)
    } else {
        0
    };
    eprintln!(
        "[hintnocl-multi] status={status} dest_exists={} len={} (hint/期望完整 {})",
        dest.exists(),
        dlen,
        full.len()
    );
    // 正确行为：多段回退单流后，hint 可信大小 + 截断 + 无 CL → 必须判失败。
    // 断言【无条件】：截断的无 CL 流必须被拒绝（status=4 错误），绝不能报完成（status=3）。
    assert_ne!(
        status,
        3,
        "❌ 多段回退单流后截断视频（{}/{}）被当作成功完成——截断的无 CL 流必须判失败而非完成",
        dlen,
        full.len()
    );
    // 失败任务绝不能产出最终成品文件（.fluxdown 临时文件允许残留）。
    assert!(
        !dest.exists(),
        "❌ 多段回退单流后截断文件被 finalize 成了成品文件"
    );
    drop(server);
}

// ---------------------------------------------------------------------------
// BUG-HTTP-SINGLE-RESUME-SPLICE：单流续传不带 If-Range，文件中途变化 → 新旧拼接
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn single_stream_resume_must_not_splice_changed_file() {
    let work_dir = unique_dir("splice");

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    let size = 400_000usize;
    let build_a = Arc::new(gen_body(size, 1001));
    let build_b = Arc::new(gen_body(size, 2002)); // 同长度，不同内容
    let sha_a = sha256_bytes(&build_a);
    let sha_b = sha256_bytes(&build_b);
    let cut = 150_000usize;

    let mut s = ServerState::new(build_a.clone(), "vA");
    s.support_range = true; // 支持 range（续传发 Range）
    s.close_full_after = Some(cut); // 第一程：全量 GET 发到 cut 就断（留下部分文件）
    let st = Arc::new(s);
    let server = start_server(st.clone()).await;
    let url = server.url("/file");

    let db = Db::open(&work_dir).await.expect("db");
    insert_simple_task(&db, &work_dir, "sp", &url, "out.bin", 1, size as i64).await;

    // 第一程：segment_count=1 强制单流；hint=0 走 probe（probe 看到支持 range）
    let cancel = CancellationToken::new();
    let (st1, dest) = run_full(
        &work_dir, &db, "sp", &url, "out.bin", 1, 0, false, "", &cancel,
    )
    .await;
    let partial = if dest.with_extension("bin.fdownloading").exists() {
        tokio::fs::metadata(dest.with_extension("bin.fdownloading"))
            .await
            .map(|m| m.len())
            .unwrap_or(0)
    } else {
        0
    };
    eprintln!(
        "[splice] 第一程 status={st1} 部分文件? dest_exists={} partial_temp={}",
        dest.exists(),
        partial
    );

    // 服务器切换到 build B（新版本，新 etag），并恢复完整传输（关闭提前断流）
    {
        *st.body.lock().await = build_b.clone();
        *st.etag.lock().await = "vB".to_string();
        st.disable_close_full
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    // 第二程：is_resume=true 续传
    let cancel2 = CancellationToken::new();
    let (st2, _dest2) = run_full(
        &work_dir, &db, "sp", &url, "out.bin", 1, 0, true, "", &cancel2,
    )
    .await;
    let got = if dest.exists() {
        sha256_file(&dest).await
    } else {
        "<missing>".into()
    };
    eprintln!("[splice] 第二程 status={st2} sha={got}\n  A={sha_a}\n  B={sha_b}");

    // 正确行为：续传检测到文件变化（If-Range），应整文件按 B 重下或报错；
    // 绝不能产出 A 前缀 + B 尾部 的拼接（既非 A 也非 B）。
    if st2 == 3 {
        assert!(
            got == sha_b || got == sha_a,
            "❌ 单流续传把变化的文件静默拼接：最终 SHA 既非 A 也非 B"
        );
    }
    drop(server);
}

// ---------------------------------------------------------------------------
// BUG-COORD-XVERSION-NO-CONDITIONAL：多段下载，CDN 在 206 上剥离 etag，文件中途变化 → 拼接
// ---------------------------------------------------------------------------
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn multiseg_etag_stripped_must_not_silently_splice() {
    let work_dir = unique_dir("xver");

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    let size = 6_000_011usize;
    let v1 = Arc::new(gen_body(size, 31));
    let v2 = Arc::new(gen_body(size, 62));
    let sha1 = sha256_bytes(&v1);
    let sha2 = sha256_bytes(&v2);

    let mut s = ServerState::new(v1.clone(), "etag-1");
    s.emit_validators_on_range = false; // 206 不带 etag/last-modified（CDN 行为）
    s.swap_after_range_gets = Some((2, v2.clone(), "etag-2".to_string()));
    let st = Arc::new(s);
    let server = start_server(st).await;
    let url = server.url("/file");

    // 多段：传入 probe 看到的 etag（带引号），但 206 不回 etag → do_segment 的校验被短路
    let cancel = CancellationToken::new();
    let (res, dest) = run_coord(&work_dir, "xv", &url, size as i64, 8, "\"etag-1\"", &cancel).await;
    let got = if dest.exists() {
        sha256_file(&dest).await
    } else {
        "<missing>".into()
    };
    eprintln!(
        "[xver] result={:?} sha={got}\n  v1={sha1}\n  v2={sha2}",
        res.as_ref().map(|_| "ok")
    );

    if res.is_ok() {
        assert!(
            got == sha1 || got == sha2,
            "❌ 多段下载在 CDN 剥离 etag 且文件变化时静默拼接：最终 SHA 既非 v1 也非 v2"
        );
    }
    drop(server);
}

// ===========================================================================
// 回归测试：alist 代理迅雷/光鸭云盘——分段 Range 请求偶发/持续返回 200 而非 206
// （瞬时 200 卡住下载 + .fdownloading 变 0kb + 强制单线程，已在 src/ 修复）
// ===========================================================================

/// 服务器广播支持 Range（probe 的 `bytes=0-0` 正常 206），但每一个真实分段的
/// range GET 都被钩子 A 强制返回 200 全量。coordinator 因此从未拿到任何 206
/// 数据（total_downloaded 始终为 0），必须快速回退单流下载——且**必须用存活
/// 的主令牌**（而非被 Path B 误 cancel 的令牌）完成，产出字节完整的文件。
///
/// 修复前：coordinator 的 Path B 会 cancel 主令牌，run_download_inner 拿同一个
/// 已取消的令牌调用 download_single → 瞬间命中 cancelled()，一个字节都下不了；
/// 回退前的 remove_file 还会删掉预分配的临时文件。本测试的两个断言（status==3、
/// SHA 字节完整）在修复前都会失败（status 非 3，且文件缺失/为空）。
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn range_advertised_but_all_segments_get_200_falls_back_single_stream() {
    assert_non_partial_range_falls_back(false).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn range_html_falls_back_to_plain_get_byte_exact() {
    assert_non_partial_range_falls_back(true).await;
}

async fn assert_non_partial_range_falls_back(html_error: bool) {
    let work_dir = unique_dir(if html_error {
        "range-html-fallback"
    } else {
        "force200"
    });

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    let size = 5_000_011usize; // ~5MB 素数大小
    let body = Arc::new(gen_body(size, 200));
    let expected = sha256_bytes(&body);

    let mut s = ServerState::new(body.clone(), "etag-force200");
    // support_range 保持默认 true：probe（0-0）与 HEAD 都表现为“服务器支持 Range”。
    s.force_full_on_segment_range = !html_error;
    s.html_error_on_segment_range = html_error;
    let st = Arc::new(s);
    let server = start_server(st.clone()).await;
    let url = server.url("/file");

    let db = Db::open(&work_dir).await.expect("db");
    insert_simple_task(&db, &work_dir, "f200", &url, "out.bin", 8, size as i64).await;

    // Resume before any bytes are written: verify Range through a metadata probe
    // without giving the coordinator a held full GET that could win the race.
    let cancel = CancellationToken::new();
    let (status, dest) = run_full(
        &work_dir, &db, "f200", &url, "out.bin", 8, 0, true, "", &cancel,
    )
    .await;

    assert_eq!(status, 3, "download must complete");
    assert_eq!(
        sha256_file(&dest).await,
        expected,
        "output differs from source"
    );
    assert!(st.full_get_count.load(Ordering::SeqCst) > 0);
    if html_error {
        assert!(st.rejected_range_count.load(Ordering::SeqCst) > 0);
    }
    drop(server);
}

#[tokio::test(flavor = "current_thread")]
async fn ignored_range_at_99_percent_finishes_with_plain_get() {
    assert_ignored_range_restart(RangeRestartCase::Success).await;
}

#[tokio::test(flavor = "current_thread")]
async fn ignored_range_after_expansion_uses_the_new_total_for_plain_get() {
    assert_ignored_range_restart(RangeRestartCase::Expanded).await;
}

#[tokio::test(flavor = "current_thread")]
async fn ignored_range_at_99_percent_keeps_checkpoint_if_plain_get_is_truncated() {
    assert_ignored_range_restart(RangeRestartCase::Truncated).await;
}

#[tokio::test(flavor = "current_thread")]
async fn ignored_range_at_99_percent_keeps_checkpoint_if_checksum_fails() {
    assert_ignored_range_restart(RangeRestartCase::ChecksumMismatch).await;
}

#[tokio::test(flavor = "current_thread")]
async fn ignored_range_at_99_percent_cancellation_removes_only_staging() {
    assert_ignored_range_restart(RangeRestartCase::Cancelled).await;
}

#[tokio::test(flavor = "current_thread")]
async fn ignored_range_at_99_percent_with_window_cap_never_sends_plain_get() {
    assert_ignored_range_restart(RangeRestartCase::WindowCapped).await;
}

#[tokio::test(flavor = "current_thread")]
async fn ignored_range_at_99_percent_rejects_compressed_plain_get() {
    assert_ignored_range_restart(RangeRestartCase::Compressed).await;
}

#[tokio::test(flavor = "current_thread")]
async fn ignored_range_below_8_mib_restarts_without_staging() {
    assert_ignored_range_restart(RangeRestartCase::Shallow).await;
}

#[tokio::test(flavor = "current_thread")]
async fn ignored_range_at_8_mib_restarts_with_staging() {
    assert_ignored_range_restart(RangeRestartCase::Threshold).await;
}

#[tokio::test(flavor = "current_thread")]
async fn deep_checkpoint_does_not_stage_on_http_403() {
    assert_ignored_range_restart(RangeRestartCase::Rejected(403)).await;
}

#[tokio::test(flavor = "current_thread")]
async fn deep_checkpoint_does_not_stage_on_http_429() {
    assert_ignored_range_restart(RangeRestartCase::Rejected(429)).await;
}

#[derive(Clone, Copy)]
enum RangeRestartCase {
    Success,
    Expanded,
    Truncated,
    ChecksumMismatch,
    Cancelled,
    WindowCapped,
    Compressed,
    Shallow,
    Threshold,
    Rejected(u16),
}

async fn assert_ignored_range_restart(case: RangeRestartCase) {
    use std::time::Duration;

    use fluxdown_engine::path_guard::TEMP_EXT;

    let tag = match case {
        RangeRestartCase::Success => "range-restart",
        RangeRestartCase::Expanded => "range-restart-expanded",
        RangeRestartCase::Truncated => "range-restart-truncated",
        RangeRestartCase::ChecksumMismatch => "range-restart-bad-checksum",
        RangeRestartCase::Cancelled => "range-restart-cancelled",
        RangeRestartCase::WindowCapped => "range-restart-window-capped",
        RangeRestartCase::Compressed => "range-restart-compressed",
        RangeRestartCase::Shallow => "range-restart-shallow",
        RangeRestartCase::Threshold => "range-restart-threshold",
        RangeRestartCase::Rejected(403) => "range-restart-403",
        RangeRestartCase::Rejected(_) => "range-restart-429",
    };
    let work_dir = unique_dir(tag);
    struct WorkDirCleanup<'a>(&'a std::path::Path);
    impl Drop for WorkDirCleanup<'_> {
        fn drop(&mut self) {
            if let Err(error) = std::fs::remove_dir_all(self.0) {
                eprintln!("remove HTTP fallback test directory: {error}");
            }
        }
    }
    let _work_dir_cleanup = WorkDirCleanup(&work_dir);
    if matches!(case, RangeRestartCase::Success) {
        use sha2::{Digest, Sha256};
        let key = hex::encode(Sha256::digest(tag.as_bytes()));
        let stale = work_dir.join(format!(".fluxdown-restart-{key}"));
        tokio::fs::create_dir(&stale).await.unwrap();
        tokio::fs::write(stale.join("download"), b"interrupted replacement")
            .await
            .unwrap();
    }
    let occupied = matches!(case, RangeRestartCase::Rejected(403)).then(|| {
        use sha2::{Digest, Sha256};
        let key = hex::encode(Sha256::digest(tag.as_bytes()));
        work_dir.join(format!(".fluxdown-restart-{key}"))
    });
    if let Some(path) = &occupied {
        tokio::fs::write(path, b"unrelated file").await.unwrap();
    }
    let size = 16 * 1024 * 1024;
    let prefix = match case {
        RangeRestartCase::Shallow => 8 * 1024 * 1024 - 1,
        RangeRestartCase::Threshold => 8 * 1024 * 1024,
        _ => size * 99 / 100,
    };
    let expanded = matches!(case, RangeRestartCase::Expanded);
    let full_size = if expanded { size + 1024 * 1024 } else { size };
    let body = Arc::new(gen_body(full_size, 458));
    let mut server_state = ServerState::new(body.clone(), "range-restart");
    if expanded {
        // The first resumed segment's 206 reports more bytes than the
        // probe. Requests for the newly appended tail then ignore Range.
        server_state.probe_total = Some(size as i64);
        server_state.ignore_range_from = Some(size as i64);
    } else {
        server_state.force_full_on_segment_range = true;
    }
    if let RangeRestartCase::Rejected(status) = case {
        server_state.force_full_on_segment_range = false;
        server_state.segment_range_rejection = Some(status);
    }
    server_state.close_full_after =
        matches!(case, RangeRestartCase::Truncated).then_some(1024 * 1024);
    server_state.hold_plain_get_after =
        matches!(case, RangeRestartCase::Cancelled).then_some(1024 * 1024);
    server_state.compress_plain_get = matches!(case, RangeRestartCase::Compressed);
    let server_state = Arc::new(server_state);
    let server = start_server(server_state.clone()).await;
    let url = server.url("/file");
    let db = Db::open(&work_dir).await.unwrap();
    let name = "out.bin";
    let checkpoint = work_dir.join(format!("{name}{TEMP_EXT}"));
    insert_simple_task(&db, &work_dir, tag, &url, name, 1, size as i64).await;
    db.insert_segments(
        tag,
        &[
            (0, 0, prefix as i64 - 1),
            (1, prefix as i64, size as i64 - 1),
        ],
    )
    .await
    .unwrap();
    db.update_segment_progress(tag, 0, prefix as i64)
        .await
        .unwrap();
    db.update_task_progress(tag, prefix as i64).await.unwrap();
    let mut original = body[..prefix].to_vec();
    original.resize(size, 0);
    tokio::fs::write(&checkpoint, &original).await.unwrap();
    let checksum = if matches!(case, RangeRestartCase::ChecksumMismatch) {
        format!("sha256={}", sha256_bytes(&original))
    } else {
        String::new()
    };

    let cancel = CancellationToken::new();
    let capped = matches!(case, RangeRestartCase::WindowCapped);
    let spec = RequestSpec {
        max_range_bytes: capped.then_some(1024 * 1024),
        ..RequestSpec::empty_get()
    };
    let download = run_full_with_spec(
        &work_dir, &db, tag, &url, name, 1, 0, true, &checksum, &cancel, spec,
    );
    tokio::pin!(download);
    if matches!(case, RangeRestartCase::Cancelled) {
        // Wait for bytes to reach the staging file, not just for the GET to arrive.
        let staged = async {
            loop {
                if range_restart_dirs(&work_dir).any(|entry| {
                    entry
                        .path()
                        .join("download")
                        .metadata()
                        .is_ok_and(|meta| meta.len() > 0)
                }) {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        tokio::select! {
            outcome = &mut download => panic!("download ended before cancellation: {outcome:?}"),
            result = tokio::time::timeout(Duration::from_secs(60), staged) => {
                result.expect("plain GET did not write any staging bytes");
            }
        }
        cancel.cancel();
    }
    let (status, dest, staged_received) = if matches!(case, RangeRestartCase::Cancelled) {
        tokio::time::timeout(Duration::from_secs(5), &mut download)
            .await
            .expect("cancellation did not stop the staged GET")
    } else {
        download.await
    };

    assert_eq!(
        server_state.plain_get_count.load(Ordering::SeqCst),
        if capped || matches!(case, RangeRestartCase::Rejected(_)) {
            0
        } else {
            1
        }
    );
    match case {
        RangeRestartCase::Truncated => assert_eq!(staged_received, Some(1024 * 1024)),
        RangeRestartCase::Cancelled => {
            assert!((1..=1024 * 1024).contains(&staged_received.unwrap()));
        }
        RangeRestartCase::WindowCapped
        | RangeRestartCase::Compressed
        | RangeRestartCase::Shallow
        | RangeRestartCase::Rejected(_) => {
            assert_eq!(staged_received, None);
        }
        _ => assert_eq!(staged_received, Some(full_size as i64)),
    }
    if capped {
        // Only the rejected segment responses can contribute full responses here.
        assert!(server_state.full_get_count.load(Ordering::SeqCst) > 0);
    }
    let saved_segments = db.load_segments(tag).await.unwrap();
    if !matches!(
        case,
        RangeRestartCase::Success
            | RangeRestartCase::Expanded
            | RangeRestartCase::Shallow
            | RangeRestartCase::Threshold
    ) {
        assert_eq!(
            status,
            if matches!(case, RangeRestartCase::Cancelled) {
                0 // No terminal success or failure update on cancellation.
            } else {
                4
            }
        );
        assert!(!dest.exists());
        let row = db.load_task_by_id(tag).await.unwrap().unwrap();
        assert_eq!(row.downloaded_bytes, prefix as i64);
        if matches!(case, RangeRestartCase::Rejected(_)) {
            assert!(server_state.rejected_range_count.load(Ordering::SeqCst) > 0);
        }
        if matches!(case, RangeRestartCase::ChecksumMismatch) {
            assert!(
                row.error_message.contains("checksum mismatch"),
                "{}",
                row.error_message
            );
        }
        if matches!(case, RangeRestartCase::Compressed) {
            assert!(row.error_message.contains("requesting identity encoding"));
        }
        assert_eq!(sha256_file(&checkpoint).await, sha256_bytes(&original));
        assert_eq!(
            saved_segments
                .iter()
                .map(|seg| seg.downloaded_bytes)
                .sum::<i64>(),
            prefix as i64
        );
    } else {
        assert_eq!(status, 3);
        let row = db.load_task_by_id(tag).await.unwrap().unwrap();
        assert_eq!(row.total_bytes, full_size as i64);
        assert_eq!(sha256_file(&dest).await, sha256_bytes(&body));
        assert!(!checkpoint.exists());
        assert!(saved_segments.is_empty());
    }
    if let Some(path) = occupied {
        assert_eq!(tokio::fs::read(&path).await.unwrap(), b"unrelated file");
        tokio::fs::remove_file(path).await.unwrap();
    }
    assert!(range_restart_dirs(&work_dir).next().is_none());
}

fn range_restart_dirs(work_dir: &Path) -> impl Iterator<Item = std::fs::DirEntry> {
    std::fs::read_dir(work_dir)
        .unwrap()
        .map(|entry| entry.unwrap())
        .filter(|entry| {
            entry
                .file_name()
                .to_string_lossy()
                .starts_with(".fluxdown-restart-")
        })
}

/// fnOS multiple-download 式「Range 敌对」配额端点：任何带 Range 的请求一律
/// 400（且实测会【作废 token】——bounded Range 风暴之后连裸 GET 也 400），
/// 仅裸 GET 可用，且不发 Accept-Ranges。浏览器扩展提供 hint（跳过 probe）。
///
/// 期望（保守启动）：hint 任务首连接是【不带 Range 的 plain GET】，响应 200
/// 无 Accept-Ranges → 单流下完。很快就能下完的任务不探测，全程【零】
/// Range 请求（token 不会被作废）、恰好一次成功裸 GET、status=3 字节完整。
///
/// 修复前（乐观多段）：16 发 bounded Range 全 400 → token 已被作废 → 即使
/// 回退单流 plain GET 也 400 → 任务必死（真实 fnOS 两次实测）。
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn range_hostile_hint_first_shot_is_plain_get() {
    let work_dir = unique_dir("range400");

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    let size = 4_000_037usize; // ~4MB 素数大小，>1MB 满足多段门槛
    let body = Arc::new(gen_body(size, 400));
    let expected = sha256_bytes(&body);

    let mut s = ServerState::new(body.clone(), "etag-range400");
    s.reject_range_with_400 = true;
    // fnOS 不发 Accept-Ranges（发了反而会诱导 ramp 放出 Range 连接）。
    s.advertise_accept_ranges = false;
    let st = Arc::new(s);
    let server = start_server(st.clone()).await;
    let url = server.url("/file");

    let db = Db::open(&work_dir).await.expect("db");
    insert_simple_task(&db, &work_dir, "r400", &url, "out.bin", 8, size as i64).await;

    // hint_file_size=size：浏览器扩展 hint 旁路（跳过 probe、乐观假设 Range），
    // 正是 fnOS 场景的真实入口。
    let cancel = CancellationToken::new();
    let (status, dest) = run_full(
        &work_dir,
        &db,
        "r400",
        &url,
        "out.bin",
        8,
        size as i64,
        false,
        "",
        &cancel,
    )
    .await;

    assert_eq!(
        status, 3,
        "❌ Range 敌对端点上 hint 任务应以首枪 plain GET 单流完成（status=3），实得 {status}"
    );
    assert!(dest.exists(), "❌ 下载“成功”却没有产物文件");
    let got = sha256_file(&dest).await;
    assert_eq!(got, expected, "❌ 单流产出的文件不是字节完整的原文件");
    // 配额语义核心断言：全程零 Range 请求（bounded Range 会作废 token），
    // 恰好一次成功裸 GET。
    assert_eq!(
        st.rejected_range_count.load(Ordering::SeqCst),
        0,
        "❌ hint 任务在 Range 裁决前发出了带 Range 的请求（会作废配额型 token）"
    );
    assert_eq!(
        st.full_get_count.load(Ordering::SeqCst),
        1,
        "❌ 裸 GET 应恰好发生一次（token 配额只消耗一次）"
    );
    drop(server);
}

/// hint 偏小且源站拒绝 Range：扩容出的尾段由重发的那次普通 GET 一并下完，
/// 不得为它发出任何 Range 请求。
#[tokio::test(flavor = "current_thread")]
async fn undersized_hint_on_a_range_hostile_server_finishes_on_one_stream()
-> Result<(), Box<dyn std::error::Error>> {
    let work_dir = unique_dir("range400under");
    tokio::fs::create_dir_all(&work_dir).await?;
    let size = 3_000_017usize;
    let hint = 1_400_000i64;
    let body = Arc::new(gen_body(size, 411));
    let expected = sha256_bytes(&body);
    let mut state = ServerState::new(body, "etag-range400under");
    state.reject_range_with_400 = true;
    state.advertise_accept_ranges = false;
    let state = Arc::new(state);
    let server = start_server(state.clone()).await;
    let url = server.url("/file");
    let db = Db::open(&work_dir).await?;
    insert_simple_task(&db, &work_dir, "r400u", &url, "out.bin", 8, hint).await;
    let cancel = CancellationToken::new();
    let (status, dest) = run_full(
        &work_dir, &db, "r400u", &url, "out.bin", 8, hint, false, "", &cancel,
    )
    .await;
    assert_eq!(status, 3);
    assert_eq!(sha256_file(&dest).await, expected);
    assert_eq!(state.rejected_range_count.load(Ordering::SeqCst), 0);
    assert_eq!(state.full_get_count.load(Ordering::SeqCst), 2);
    drop(server);
    db.close().await;
    tokio::fs::remove_dir_all(&work_dir).await?;
    Ok(())
}

/// hint 偏小、下载慢到需要探测：不论探针被拒、迟迟不回还是判支持，扩容出的
/// 尾段都要下完，且首段流不为它重来。
#[tokio::test(flavor = "current_thread")]
async fn undersized_hint_finishes_whatever_the_probe_answers()
-> Result<(), Box<dyn std::error::Error>> {
    let size = 3_000_017usize;
    let hint = 1_400_000i64;
    for case in ["rejected", "hanging", "supported"] {
        let work_dir = unique_dir(&format!("undersized-{case}"));
        tokio::fs::create_dir_all(&work_dir).await?;
        let body = Arc::new(gen_body(size, 412));
        let expected = sha256_bytes(&body);
        let mut state = ServerState::new(body, "etag-undersized-probe");
        state.advertise_accept_ranges = false;
        state.reject_range_with_400 = case == "rejected";
        state.hang_probe = case == "hanging";
        state.throttle_full_ms = 4000;
        let state = Arc::new(state);
        let server = start_server(state.clone()).await;
        let url = server.url("/file");
        let db = Db::open(&work_dir).await?;
        insert_simple_task(&db, &work_dir, "undersized", &url, "out.bin", 8, hint).await;
        let cancel = CancellationToken::new();
        let (status, dest) = run_full(
            &work_dir,
            &db,
            "undersized",
            &url,
            "out.bin",
            8,
            hint,
            false,
            "",
            &cancel,
        )
        .await;
        assert_eq!(status, 3, "{case}");
        assert_eq!(sha256_file(&dest).await, expected, "{case}");
        assert_eq!(state.probe_range_count.load(Ordering::SeqCst), 1, "{case}");
        assert_eq!(state.full_get_count.load(Ordering::SeqCst), 2, "{case}");
        if case == "supported" {
            assert!(state.range_get_count.load(Ordering::SeqCst) >= 2, "{case}");
        }
        drop(server);
        db.close().await;
        tokio::fs::remove_dir_all(&work_dir).await?;
    }
    Ok(())
}

/// 服务器【真支持 Range】但 200 响应不主动宣告 `Accept-Ranges`（部分 CDN
/// 只在收到 Range 请求时才回显该头）。
/// hint 首响应 200 无宣告、下载又不会很快结束时补发恰好一次 `bytes=0-0`
/// 探针：探针得 206 → 判 SUPPORTED，ramp 放出多段连接，不再退化为单流。
#[tokio::test(flavor = "current_thread")]
async fn hint_on_non_advertising_range_server_probes_once_and_upgrades() {
    let work_dir = unique_dir("noadvertise");

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    let size = 3_000_017usize;
    let body = Arc::new(gen_body(size, 403));
    let expected = sha256_bytes(&body);

    let mut s = ServerState::new(body.clone(), "etag-noadv");
    // 真支持 Range（wants_range 走 206 分支），但 200 不带 Accept-Ranges。
    s.advertise_accept_ranges = false;
    // 延迟首枪 plain GET 的 body：探针要等首段流跑一会儿才发。
    s.throttle_full_ms = 4000;
    s.throttle_range_ms = 100;
    let st = Arc::new(s);
    let server = start_server(st.clone()).await;
    let url = server.url("/file");

    let db = Db::open(&work_dir).await.expect("db");
    insert_simple_task(&db, &work_dir, "noadv", &url, "out.bin", 8, size as i64).await;

    let cancel = CancellationToken::new();
    let (status, dest) = run_full(
        &work_dir,
        &db,
        "noadv",
        &url,
        "out.bin",
        8,
        size as i64,
        false,
        "",
        &cancel,
    )
    .await;

    assert_eq!(status, 3, "❌ 应完成（status=3），实得 {status}");
    let got = sha256_file(&dest).await;
    assert_eq!(got, expected, "❌ 产出的文件不是字节完整的原文件");
    assert_eq!(
        st.probe_range_count.load(Ordering::SeqCst),
        1,
        "❌ 未宣告 Accept-Ranges 时应恰好补发一次 bytes=0-0 探针"
    );
    assert!(
        st.range_get_count.load(Ordering::SeqCst) >= 2,
        "❌ 探针 206 后 ramp 应放出带 Range 的分段（range_get_count 含探针本身）"
    );
    assert_eq!(
        st.full_get_count.load(Ordering::SeqCst),
        1,
        "❌ 应恰好一次裸 GET"
    );
    drop(server);
}

/// 不宣告 Accept-Ranges 的一次性签名 CDN 见 `If-Range` 即作废 URL。hint
/// 探针必须发纯 Range（不带 If-Range），206 后照常升级多段，签名不被作废
/// （pause/resume 不受影响）。
#[tokio::test(flavor = "current_thread")]
async fn hint_probe_without_if_range_upgrades_on_signed_cdn() {
    let work_dir = unique_dir("probe-no-if-range");
    tokio::fs::create_dir_all(&work_dir).await.unwrap();
    let size = 3_000_017usize;
    let body = Arc::new(gen_body(size, 1503));
    let expected = sha256_bytes(&body);
    let mut state = ServerState::new(body, "etag-signed-probe");
    state.advertise_accept_ranges = false;
    state.reject_if_range_with_403 = true;
    state.throttle_full_ms = 4000;
    state.throttle_range_ms = 100;
    let state = Arc::new(state);
    let server = start_server(state.clone()).await;
    let url = server.url("/file");
    let db = Db::open(&work_dir).await.expect("db");
    insert_simple_task(
        &db,
        &work_dir,
        "signedprobe",
        &url,
        "out.bin",
        8,
        size as i64,
    )
    .await;
    let cancel = CancellationToken::new();
    let (status, dest) = run_full(
        &work_dir,
        &db,
        "signedprobe",
        &url,
        "out.bin",
        8,
        size as i64,
        false,
        "",
        &cancel,
    )
    .await;
    assert_eq!(status, 3, "探针纯 Range 后应升级并完成，实得 {status}");
    assert_eq!(sha256_file(&dest).await, expected);
    assert_eq!(state.probe_range_count.load(Ordering::SeqCst), 1);
    assert_eq!(
        state.rejected_if_range_count.load(Ordering::SeqCst),
        0,
        "探针不得携带 If-Range"
    );
    assert!(
        !state.signature_invalid.load(Ordering::SeqCst),
        "签名 URL 不得被探针作废"
    );
    assert!(
        state.range_get_count.load(Ordering::SeqCst) >= 2,
        "探针 206 后 ramp 应放出带 Range 的分段"
    );
    drop(server);
}

/// 探针被服务器晾着不回时，首段 plain GET 的 body 必须照常读完，下载不等
/// 探针超时（PROBE_TIMEOUT 15s）。
#[tokio::test(flavor = "current_thread")]
async fn hint_download_does_not_wait_for_hanging_probe() {
    let work_dir = unique_dir("hang-probe");
    tokio::fs::create_dir_all(&work_dir).await.unwrap();
    let size = 3_000_017usize;
    let body = Arc::new(gen_body(size, 1504));
    let expected = sha256_bytes(&body);
    let mut state = ServerState::new(body, "etag-hang-probe");
    state.advertise_accept_ranges = false;
    state.hang_probe = true;
    state.throttle_full_ms = 4000;
    let state = Arc::new(state);
    let server = start_server(state.clone()).await;
    let url = server.url("/file");
    let db = Db::open(&work_dir).await.expect("db");
    insert_simple_task(&db, &work_dir, "hangprobe", &url, "out.bin", 8, size as i64).await;
    let cancel = CancellationToken::new();
    let started = std::time::Instant::now();
    let (status, dest) = run_full(
        &work_dir,
        &db,
        "hangprobe",
        &url,
        "out.bin",
        8,
        size as i64,
        false,
        "",
        &cancel,
    )
    .await;
    let elapsed = started.elapsed();
    assert_eq!(status, 3, "探针挂住时单流也应完成，实得 {status}");
    assert_eq!(sha256_file(&dest).await, expected);
    assert_eq!(state.probe_range_count.load(Ordering::SeqCst), 1);
    assert!(
        elapsed < std::time::Duration::from_secs(10),
        "首流不得等探针裁决（探针超时 15s），实耗 {elapsed:?}"
    );
    drop(server);
}

/// `Accept-Ranges: none` 是明确拒绝：hint 裁决直接判不支持，
/// 不补发探针，单流下完。
#[tokio::test(flavor = "current_thread")]
async fn hint_accept_ranges_none_skips_probe() {
    let work_dir = unique_dir("accept-none");
    tokio::fs::create_dir_all(&work_dir).await.unwrap();
    let size = 3_000_017usize;
    let body = Arc::new(gen_body(size, 1505));
    let expected = sha256_bytes(&body);
    let mut state = ServerState::new(body, "etag-accept-none");
    state.advertise_accept_ranges = false;
    state.accept_ranges_none = true;
    state.throttle_full_ms = 4000;
    let state = Arc::new(state);
    let server = start_server(state.clone()).await;
    let url = server.url("/file");
    let db = Db::open(&work_dir).await.expect("db");
    insert_simple_task(
        &db,
        &work_dir,
        "acceptnone",
        &url,
        "out.bin",
        8,
        size as i64,
    )
    .await;
    let cancel = CancellationToken::new();
    let (status, dest) = run_full(
        &work_dir,
        &db,
        "acceptnone",
        &url,
        "out.bin",
        8,
        size as i64,
        false,
        "",
        &cancel,
    )
    .await;
    assert_eq!(status, 3);
    assert_eq!(sha256_file(&dest).await, expected);
    assert_eq!(
        state.probe_range_count.load(Ordering::SeqCst),
        0,
        "Accept-Ranges: none 时不得补发探针"
    );
    assert_eq!(state.range_get_count.load(Ordering::SeqCst), 0);
    drop(server);
}

/// 探针 206 的 ETag 与首响应不一致（探针打到另一个版本）时不得升级：
/// 后验比对判不支持，维持单流，只发过那一次探针。
#[tokio::test(flavor = "current_thread")]
async fn hint_probe_etag_mismatch_does_not_upgrade() {
    let work_dir = unique_dir("probe-etag-mismatch");
    tokio::fs::create_dir_all(&work_dir).await.unwrap();
    let size = 3_000_017usize;
    let body = Arc::new(gen_body(size, 1506));
    let expected = sha256_bytes(&body);
    let mut state = ServerState::new(body, "etag-first");
    state.advertise_accept_ranges = false;
    state.range_etag_override = Some("etag-other-version".to_string());
    state.throttle_full_ms = 4000;
    let state = Arc::new(state);
    let server = start_server(state.clone()).await;
    let url = server.url("/file");
    let db = Db::open(&work_dir).await.expect("db");
    insert_simple_task(&db, &work_dir, "probeatag", &url, "out.bin", 8, size as i64).await;
    let cancel = CancellationToken::new();
    let (status, dest) = run_full(
        &work_dir,
        &db,
        "probeatag",
        &url,
        "out.bin",
        8,
        size as i64,
        false,
        "",
        &cancel,
    )
    .await;
    assert_eq!(status, 3);
    assert_eq!(sha256_file(&dest).await, expected);
    assert_eq!(state.probe_range_count.load(Ordering::SeqCst), 1);
    assert_eq!(
        state.range_get_count.load(Ordering::SeqCst),
        1,
        "ETag 不一致时除探针外不得再发 Range 分段"
    );
    drop(server);
}

/// F2 守护：resume 一个【Range 未验证】的 hint 任务（tasks.range_verified==0，
/// download_manager 以 DB total 作 hint 传入）必须延续保守启动——跳过 probe
/// （probe 的 HEAD/Range 会作废配额型 token）、首连接 plain GET、全程零
/// Range 请求。修复前：resume 恒 hint=0 → 完整 probe（HEAD+ranged GET）→
/// fnOS token 被作废。
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn resume_of_unverified_hint_task_stays_plain_get() {
    use fluxdown_engine::downloader::run_download;
    use fluxdown_engine::job::DownloadParams;

    let work_dir = unique_dir("resumeplain");

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    let size = 3_000_017usize;
    let body = Arc::new(gen_body(size, 404));
    let expected = sha256_bytes(&body);

    let mut s = ServerState::new(body.clone(), "etag-resumeplain");
    s.reject_range_with_400 = true; // 含 HEAD:probe 一旦发生必然可见地失败
    s.advertise_accept_ranges = false;
    let st = Arc::new(s);
    let server = start_server(st.clone()).await;
    let url = server.url("/file");

    let db = Db::open(&work_dir).await.expect("db");
    insert_simple_task(&db, &work_dir, "rp", &url, "out.bin", 16, size as i64).await;
    // 模拟首次 hint 运行留下的状态:未验证标记 + 单段规划的 DB 段行(零进度)。
    db.set_task_range_verified("rp", false).await.unwrap();
    db.insert_segments("rp", &[(0, 0, size as i64 - 1)])
        .await
        .unwrap();

    // 按 download_manager 的 resume 语义构造:hint = DB total,range_verified=false。
    let client = build_client(&ProxyConfig::default(), "").expect("client");
    let speed_limiter = SpeedLimiter::new(0);
    let (tx, mut rx) = mpsc::channel::<ProgressUpdate>(256);
    let last_status = Arc::new(std::sync::atomic::AtomicI32::new(0));
    let ls = last_status.clone();
    let collector = tokio::spawn(async move {
        while let Some(u) = rx.recv().await {
            if u.status >= 3 {
                ls.store(u.status, std::sync::atomic::Ordering::SeqCst);
            }
        }
    });
    let cancel = CancellationToken::new();
    let params = DownloadParams {
        spawn_gen: 1,
        unattended: false,
        preprobed: None,
        interceptor: fluxdown_engine::intercept::noop(),
        connection_cap: 0,
        run_meta: fluxdown_engine::intercept_port::RunMeta::default(),
        auto_proxy: None,
        multi_nic: None,
        peer_source: None,
        auto_max_connections: 16,
        task_id: "rp".to_string(),
        url,
        save_dir: work_dir.to_string_lossy().to_string(),
        file_name: "out.bin".to_string(),
        segment_count: 0,
        is_resume: true,
        range_verified: false,
        db: db.clone(),
        client,
        progress_tx: tx.into(),
        cancel_token: cancel.clone(),
        speed_limiter,
        cookies: String::new(),
        referrer: String::new(),
        hint_file_size: size as i64,
        proxy_config: ProxyConfig::default(),
        sink: std::sync::Arc::new(NoopTestSink),
        selector: std::sync::Arc::new(fluxdown_engine::NoopSelection),
        checksum: String::new(),
        extra_headers: std::collections::HashMap::new(),
        spec: RequestSpec::empty_get(),
        audio_url: None,
        use_server_time: false,
        overwrite: fluxdown_engine::file_exists::OverwritePolicy::Never,
        ffmpeg_path: None,
        cdn: fluxdown_engine::cdn::CdnTaskInput::default(),
    };
    run_download(params).await;

    collector
        .await
        .expect("test background task must not panic");
    let status = last_status.load(std::sync::atomic::Ordering::SeqCst);

    assert_eq!(
        status, 3,
        "❌ 未验证 hint 任务的 resume 应保守启动并成功，实得 {status}"
    );
    let got = sha256_file(&work_dir.join("out.bin")).await;
    assert_eq!(got, expected, "❌ 产出文件字节不完整");
    assert_eq!(
        st.head_count.load(Ordering::SeqCst),
        0,
        "❌ resume 不应发出 probe HEAD（会作废配额型 token）"
    );
    assert_eq!(
        st.rejected_range_count.load(Ordering::SeqCst),
        0,
        "❌ resume 全程不应发出任何带 Range 的请求"
    );
    assert_eq!(
        st.full_get_count.load(Ordering::SeqCst),
        1,
        "❌ 应恰好一次裸 GET"
    );
    drop(server);
}

/// 守护「全员被拒 → RangeNotSupported 转换」出口（probed 路径）：probe 的
/// `bytes=0-0` 正常 206（判定支持 Range），但所有「分段」Range 请求（含
/// 开放式 bytes=0-）被 400 拒且从未服务一个字节。
///
/// 期望：coordinator 在「全员被拒 + any_data==0」时把致命错误归一为
/// RangeNotSupported，run_download_inner 清盘回退单流 plain GET → status=3
/// 字节完整。修复前：Request(400)/Other 冒泡，任务 status=4。
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn probed_all_segments_rejected_falls_back_to_plain_get() {
    let work_dir = unique_dir("segreject400");

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    let size = 4_000_037usize;
    let body = Arc::new(gen_body(size, 401));
    let expected = sha256_bytes(&body);

    let mut s = ServerState::new(body.clone(), "etag-segreject");
    s.segment_range_rejection = Some(400); // probe 0-0 放行，分段全拒
    let st = Arc::new(s);
    let server = start_server(st.clone()).await;
    let url = server.url("/file");

    let db = Db::open(&work_dir).await.expect("db");
    insert_simple_task(&db, &work_dir, "sr400", &url, "out.bin", 8, size as i64).await;

    // 已验证任务恢复时走 HEAD + Range 探测；新任务会复用裸 GET 探测响应，
    // 直接下完就无法覆盖下面的分段拒绝回退。
    let cancel = CancellationToken::new();
    let (status, dest) = run_full(
        &work_dir, &db, "sr400", &url, "out.bin", 8, 0, true, "", &cancel,
    )
    .await;

    assert_eq!(
        status, 3,
        "❌ 分段全被 400 拒时应归一 RangeNotSupported 回退单流并成功（status=3），实得 {status}"
    );
    let got = sha256_file(&dest).await;
    assert_eq!(got, expected, "❌ 单流回退产出的文件不是字节完整的原文件");
    assert!(
        st.rejected_range_count.load(Ordering::SeqCst) >= 1,
        "❌ 应先尝试过带 Range 的分段连接（本测试前提）"
    );
    assert_eq!(
        st.full_get_count.load(Ordering::SeqCst),
        1,
        "❌ 单流回退的裸 GET 应恰好发生一次"
    );
    drop(server);
}

#[tokio::test(flavor = "current_thread")]
async fn automatic_connection_recovery_falls_back_when_only_ranges_are_rate_limited()
-> anyhow::Result<()> {
    let work_dir = unique_dir("range-only-429");
    let body = Arc::new(gen_body(4 * 1024 * 1024, 422));
    let mut st = ServerState::new(body.clone(), "etag-range-429");
    st.segment_range_rejection = Some(429);
    let st = Arc::new(st);
    let server = start_server(st.clone()).await;
    let url = server.url("/file");
    let db = Db::open(&work_dir).await?;
    insert_simple_task(
        &db,
        &work_dir,
        "range-429",
        &url,
        "out.bin",
        8,
        body.len() as i64,
    )
    .await;
    let (status, dest) = tokio::time::timeout(
        std::time::Duration::from_secs(50),
        run_full(
            &work_dir,
            &db,
            "range-429",
            &url,
            "out.bin",
            8,
            0,
            true,
            "",
            &CancellationToken::new(),
        ),
    )
    .await?;
    assert_eq!(status, 3);
    assert_eq!(tokio::fs::read(dest).await?, *body);
    assert_eq!(st.rejected_range_count.load(Ordering::SeqCst), 4);
    assert_eq!(st.full_get_count.load(Ordering::SeqCst), 1);
    drop(db);
    drop(server);
    if let Err(error) = tokio::fs::remove_dir_all(work_dir).await {
        eprintln!("best-effort test directory cleanup: {error}");
    }
    Ok(())
}

/// hint 任务在【正常支持 Range 的服务器】上的保守启动不牺牲多段吞吐：
/// 首枪 plain GET 200 携带 `Accept-Ranges: bytes` → RangeVerdict 判支持 →
/// ramp 照常放出带 Range 的并发段。
///
/// 期望：status=3 字节完整；发生过 ≥1 次 Range 分段请求（多段确实启用），
/// 首段吞吐照常（不做时序断言，只验证机制接通）。
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn hint_plain_first_upgrades_to_multi_segment_on_accept_ranges() {
    let work_dir = unique_dir("hintupgrade");

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    let size = 8_000_003usize; // ~8MB
    let body = Arc::new(gen_body(size, 402));
    let expected = sha256_bytes(&body);

    let mut s = ServerState::new(body.clone(), "etag-hintup");
    // 延迟首枪 plain GET 的 body（响应头立即到达 → RangeVerdict 立即判定），
    // 确保 2s ramp tick 到来时任务仍在进行、有机会放出带 Range 的补充 worker。
    s.throttle_full_ms = 2600;
    s.throttle_range_ms = 100;
    let st = Arc::new(s);
    let server = start_server(st.clone()).await;
    let url = server.url("/file");

    let db = Db::open(&work_dir).await.expect("db");
    insert_simple_task(&db, &work_dir, "hup", &url, "out.bin", 8, size as i64).await;

    let cancel = CancellationToken::new();
    let (status, dest) = run_full(
        &work_dir,
        &db,
        "hup",
        &url,
        "out.bin",
        8,
        size as i64,
        false,
        "",
        &cancel,
    )
    .await;

    assert_eq!(
        status, 3,
        "❌ hint 任务在正常服务器上应成功（status=3），实得 {status}"
    );
    let got = sha256_file(&dest).await;
    assert_eq!(got, expected, "❌ 产出文件字节不完整");
    // 机制断言：首枪必为裸 GET（≥1 次 200 全量），且 Accept-Ranges 放行后
    // 确实发出过带 Range 的分段请求（多段没有被保守启动一刀切禁掉）。
    assert!(
        st.full_get_count.load(Ordering::SeqCst) >= 1,
        "❌ 首枪应是不带 Range 的 plain GET"
    );
    assert!(
        st.range_get_count.load(Ordering::SeqCst) >= 1,
        "❌ Accept-Ranges: bytes 后 ramp 应放出带 Range 的并发段（多段被误禁）"
    );
    assert_eq!(
        st.probe_range_count.load(Ordering::SeqCst),
        0,
        "❌ 首响应已宣告 Accept-Ranges: bytes 时不得补发 bytes=0-0 探针"
    );
    drop(server);
}

/// 手动真实端点验证（默认跳过，须显式传 env）。对一个真实 URL 跑完整的
/// 浏览器扩展 hint 流程：跳过 probe → 乐观多段 → （若服务器 Range 敌对）
/// 全员被拒归一 RangeNotSupported → 单流 plain GET 回退 → 完成。
///
/// 用法（fnOS multiple-download 实测）：
/// ```text
/// FLUXDOWN_RT_URL="http://nas:1080/multiple-download?token=..." \
/// FLUXDOWN_RT_SIZE=32583874 \
/// FLUXDOWN_RT_COOKIES="fnos-token=..." \
/// cargo test -p fluxdown_engine --test engine realtest manual_real_url -- --ignored --nocapture
/// ```
#[tokio::test(flavor = "current_thread")]
#[ignore = "manual: requires FLUXDOWN_RT_URL pointing at a live endpoint"]
async fn manual_real_url_hint_download() {
    use fluxdown_engine::downloader::run_download;
    use fluxdown_engine::job::DownloadParams;

    let Ok(url) = std::env::var("FLUXDOWN_RT_URL") else {
        eprintln!("FLUXDOWN_RT_URL 未设置 — 跳过");
        return;
    };
    let size: i64 = std::env::var("FLUXDOWN_RT_SIZE")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(-1); // -1 = 大小未知但确认可下载（同扩展 webRequest 嗅探语义）
    let cookies = std::env::var("FLUXDOWN_RT_COOKIES").unwrap_or_default();

    let work_dir = unique_dir("manual-real");

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();
    let db = Db::open(&work_dir).await.expect("db");
    insert_simple_task(
        &db,
        &work_dir,
        "manual",
        &url,
        "manual.bin",
        16,
        size.max(0),
    )
    .await;

    // UA 与桌面 App 一致：FLUXDOWN_RT_UA 显式覆盖，空 = build_client 内置
    // Chrome UA（fnOS 等端点对非浏览器 UA 直接 400，test_client 的
    // "FluxDownRealTest/1.0" 会被拒）。
    let ua = std::env::var("FLUXDOWN_RT_UA").unwrap_or_default();
    let client = build_client(&ProxyConfig::default(), &ua).expect("build_client");
    let speed_limiter = SpeedLimiter::new(0);
    let (tx, mut rx) = mpsc::channel::<ProgressUpdate>(256);
    let last_status = Arc::new(std::sync::atomic::AtomicI32::new(0));
    let ls = last_status.clone();
    let collector = tokio::spawn(async move {
        while let Some(u) = rx.recv().await {
            if u.status >= 3 {
                ls.store(u.status, std::sync::atomic::Ordering::SeqCst);
            }
            if !u.error_message.is_empty() {
                eprintln!("[manual] error_message: {}", u.error_message);
            }
        }
    });
    let cancel = CancellationToken::new();
    let params = DownloadParams {
        spawn_gen: 1,
        unattended: false,
        preprobed: None,
        interceptor: fluxdown_engine::intercept::noop(),
        connection_cap: 0,
        run_meta: fluxdown_engine::intercept_port::RunMeta::default(),
        auto_proxy: None,
        multi_nic: None,
        peer_source: None,
        auto_max_connections: 16, // 与桌面 App 默认 user_cap 一致
        task_id: "manual".to_string(),
        url,
        save_dir: work_dir.to_string_lossy().to_string(),
        file_name: "manual.bin".to_string(),
        segment_count: 0,
        is_resume: false,
        range_verified: false, // 真实 hint 场景:Range 未验证
        db: db.clone(),
        client,
        progress_tx: tx.into(),
        cancel_token: cancel.clone(),
        speed_limiter,
        cookies,
        referrer: String::new(),
        hint_file_size: size,
        proxy_config: ProxyConfig::default(),
        sink: std::sync::Arc::new(NoopTestSink),
        selector: std::sync::Arc::new(fluxdown_engine::NoopSelection),
        checksum: String::new(),
        extra_headers: std::collections::HashMap::new(),
        spec: RequestSpec::empty_get(),
        audio_url: None,
        use_server_time: false,
        overwrite: fluxdown_engine::file_exists::OverwritePolicy::Never,
        ffmpeg_path: None,
        cdn: fluxdown_engine::cdn::CdnTaskInput::default(),
    };
    run_download(params).await;

    collector
        .await
        .expect("test background task must not panic");
    let status = last_status.load(std::sync::atomic::Ordering::SeqCst);
    let dest = work_dir.join("manual.bin");
    let disk = tokio::fs::metadata(&dest)
        .await
        .map(|m| m.len() as i64)
        .unwrap_or(-1);
    eprintln!(
        "[manual] status={status}, dest={}, size_on_disk={disk}",
        dest.display()
    );
    assert_eq!(status, 3, "❌ 真实端点下载未成功");
    if size > 0 {
        assert_eq!(disk, size, "❌ 落盘大小与预期不符");
    }
}

/// 复现“下载过半后瞬时 200”：直接构造一个“已下载过半”的续传起点——按引擎真实的
/// 均匀切分方案手写 DB 段行（1 个段已过半完成、其余段全新未开始）+ 预写磁盘上
/// 对应字节，而不是靠真实网络下载 + 短延时 cancel 来竞速产生部分进度（本地回环
/// 服务器 write_all 到内核 socket buffer 几乎瞬时完成，与客户端限速下的实际写盘
/// 速度不同步，短延时 cancel 无法可靠留下部分状态）。
///
/// 单程 `run_coordinated_download`（模拟续传）时，钩子 B 对其中一个分段的
/// range GET 强制返回一次 200（随后自动恢复 206）。根据 do_segment_with_retry
/// 的两义性处理，total_downloaded>0（段 0 已有过半进度）时收到的
/// RangeNotSupported 不会立即失败，而是像普通瞬时错误一样带退避重试——换一次
/// 请求即恢复 206，最终文件字节完整，coordinator 返回 Ok（证明修复 3：瞬时 200
/// 不再被灾难化处理、不丢数据）。
///
/// 注意：命中退避的首次等待为 RETRY_BASE_DELAY（2s），本测试因此至少耗时 ~2s，
/// 属预期行为。
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn transient_200_on_resume_is_absorbed_byte_exact() {
    assert_coordinated_resume_byte_exact("transient200", false).await;
}

#[tokio::test(flavor = "current_thread")]
async fn mislabelled_partial_content_downloads_byte_exact() {
    assert_coordinated_resume_byte_exact("range-mislabelled-206", true).await;
}

/// 链接失效后跳到支持 Range 的错误页：206 的起点对得上，但不是同一个文件。
/// 不得写进分段，也不得当成「文件已更新」清掉已有进度。
#[tokio::test(flavor = "current_thread")]
async fn an_html_error_page_range_keeps_the_checkpoint() -> Result<(), Box<dyn std::error::Error>> {
    let size = 1_000_000i64;
    let half = size / 2;
    // 错误页可能是 206，也可能无视 Range 直接回 200。
    for (expected_etag, whole_page) in [("", false), ("original", false), ("original", true)] {
        let work_dir = unique_dir("html-error-range");
        tokio::fs::create_dir_all(&work_dir).await?;
        let mut state = ServerState::new(Arc::new(gen_body(5_000, 77)), "etag-login");
        state.content_type = "text/html".to_owned();
        state.force_full_on_segment_range = whole_page;
        let st = Arc::new(state);
        let server = start_server(st.clone()).await;
        let url = server.url("/file");

        let task_id = "expired";
        let dest = work_dir.join("file.bin");
        let db = Db::open(&work_dir).await?;
        db.insert_task(
            task_id,
            &url,
            "file.bin",
            &work_dir.to_string_lossy(),
            2,
            size,
            "",
            "",
            "",
            0,
        )
        .await?;
        db.insert_segments(task_id, &[(0, 0, half - 1), (1, half, size - 1)])
            .await?;
        db.update_segment_progress(task_id, 1, size - half).await?;
        let mut on_disk = vec![0u8; half as usize];
        on_disk.extend(gen_body(half as usize, 78));
        tokio::fs::write(&dest, &on_disk).await?;

        let (tx, rx) = mpsc::channel::<ProgressUpdate>(256);
        let dh = drain(rx);
        let result = run_coordinated_download(
            task_id,
            &url,
            &dest,
            size,
            false,
            2,
            fluxdown_engine::cdn::NodePool::single(test_client()),
            &db,
            &tx.clone().into(),
            &CancellationToken::new(),
            &SpeedLimiter::new(0),
            &Arc::new(fluxdown_engine::http_exchange::DownloadSpec::new(
                RequestSpec::empty_get(),
            )),
            &NoopTestSink,
            expected_etag,
            "",
            fluxdown_engine::segment_coordinator::ReportScope::whole_task(),
            0,
            false,
            None,
            None,
            None,
        )
        .await;
        drop(tx);
        dh.await?;

        use fluxdown_engine::error::DownloadError;
        assert!(
            if whole_page {
                matches!(result, Err(DownloadError::RangeNotSupported(_)))
            } else {
                matches!(result, Err(DownloadError::UnexpectedHtml(_)))
            },
            "etag={expected_etag:?} whole_page={whole_page}: {result:?}"
        );
        let served = if whole_page {
            &st.full_get_count
        } else {
            &st.range_get_count
        };
        assert!(served.load(Ordering::SeqCst) > 0);
        let progress: Vec<i64> = db
            .load_segments(task_id)
            .await?
            .iter()
            .map(|segment| segment.downloaded_bytes)
            .collect();
        assert_eq!(progress, [0, size - half]);
        assert_eq!(tokio::fs::read(&dest).await?, on_disk);
        drop(server);
        db.close().await;
        tokio::fs::remove_dir_all(&work_dir).await?;
    }
    Ok(())
}

async fn assert_coordinated_resume_byte_exact(tag: &str, mislabelled: bool) {
    let work_dir = unique_dir(tag);

    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    let segs_count = 8i32;
    let size = 8_000_003i64; // ~8MB 素数
    let body = Arc::new(gen_body(size as usize, 909));
    let expected = sha256_bytes(&body);
    let mut state = ServerState::new(body.clone(), "etag-transient");
    state.mislabel_segment_range = mislabelled;
    let st = Arc::new(state);
    let server = start_server(st.clone()).await;
    let url = server.url("/file");

    let task_id = "transient-task";
    let dest = work_dir.join(format!("{task_id}.bin"));
    let client = test_client();
    let db = Db::open(&work_dir).await.expect("db");
    db.insert_task(
        task_id,
        &url,
        &dest.file_name().unwrap().to_string_lossy(),
        &work_dir.to_string_lossy(),
        segs_count,
        size,
        "",
        "",
        "",
        0,
    )
    .await
    .unwrap();

    // ---- 直接构造"下载过半"的续传起点：DB 段进度 + 预写磁盘内容 ----
    // 与 coordinator 的 build_fresh_segments 完全相同的均匀切分方案
    // （chunk = total/count，末段兜底余数），确保与 run_coordinated_download
    // 对已存在 DB 段的 resume 分支假设一致。
    let chunk = size / segs_count as i64;
    let mut db_segs = Vec::with_capacity(segs_count as usize);
    for i in 0..segs_count {
        let start = i as i64 * chunk;
        let end = if i == segs_count - 1 {
            size - 1
        } else {
            (i as i64 + 1) * chunk - 1
        };
        db_segs.push((i, start, end));
    }
    db.insert_segments(task_id, &db_segs).await.unwrap();

    // 段 0 已下载过半（模拟真实下载进行到一半）；其余段全新未开始。
    let seg0_done = chunk / 2;
    db.update_segment_progress(task_id, 0, seg0_done)
        .await
        .unwrap();

    // 预写磁盘：段 0 的 [0, seg0_done) 写入真实字节；文件其余部分按引擎真实
    // 预分配行为延伸到完整大小（sparse tail，与 fallocate/set_len 语义一致，
    // coordinator 自身的预分配步骤 truncate(false) 不会破坏这里预写的内容）。
    {
        let mut f = tokio::fs::File::create(&dest).await.unwrap();
        f.write_all(&body[0..seg0_done as usize]).await.unwrap();
        f.set_len(size as u64).await.unwrap();
    }

    if !mislabelled {
        // Inject one non-206 into an otherwise healthy resumed download.
        st.force_full_range_get_once.store(true, Ordering::SeqCst);
    }

    let speed_limiter = SpeedLimiter::new(0);
    let (tx, rx) = mpsc::channel::<ProgressUpdate>(256);
    let dh = drain(rx);
    let spec = std::sync::Arc::new(fluxdown_engine::http_exchange::DownloadSpec::new(
        RequestSpec::empty_get(),
    ));
    let sink = NoopTestSink;
    let cancel = CancellationToken::new();
    let result = run_coordinated_download(
        task_id,
        &url,
        &dest,
        size,
        false,
        segs_count,
        fluxdown_engine::cdn::NodePool::single(client.clone()),
        &db,
        &tx.clone().into(),
        &cancel,
        &speed_limiter,
        &spec,
        &sink,
        "",
        "",
        fluxdown_engine::segment_coordinator::ReportScope::whole_task(),
        0,
        false,
        None,
        None,
        None,
    )
    .await;
    drop(tx);

    dh.await.expect("test background task must not panic");

    result.expect("coordinated resume should succeed");
    if mislabelled {
        assert!(st.range_get_count.load(Ordering::SeqCst) > 0);
        assert_eq!(st.full_get_count.load(Ordering::SeqCst), 0);
    }

    let got_sha = sha256_file(&dest).await;
    assert_eq!(got_sha, expected, "resumed output differs from source");
    drop(server);
}
