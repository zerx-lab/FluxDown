//! 只收 POST 的下载端点（OneDrive `*.svc.ms/transform/zip` 打包下载，#970）：
//!
//! - 浏览器 POST 接管的任务按原 method + body 下载完成，且表单只向服务端提交一次；
//! - 同一引擎内恢复 / 重试这类任务时按内存里的原请求事务重放，从 0 重下，不拼接上一次的残片；
//! - 引擎重启后请求体已不在（不落库），恢复必须明确失败，且不得改发 HEAD / GET；
//! - `.m3u8` 误判回退到 HTTP 时仍遵守 POST 重放契约；HTTP Prepare 可补齐正文或请求头；
//! - 无 checksum 的 `.m3u8` 误判任务从 HTTP 检查点续传时只请求缺口，不再探测 HLS；
//! - 换源后任务按新地址的 GET 续传，不再当作 POST 任务；
//! - 以 GET 建的任务撞上 `405 + Allow: OPTIONS, POST`，给出可读错误、不做无意义的重试。
//!
//! 运行：`cargo test -p fluxdown_engine --test engine post_only -- --ignored`

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use fluxdown_engine::bt_config::BtConfig;
use fluxdown_engine::download_manager::{FileExistsBehavior, NewTaskSpec};
use fluxdown_engine::downloader::{
    CapturedRequestBody, POST_ONLY_ENDPOINT_MESSAGE, POST_ONLY_RESUME_MESSAGE,
};
use fluxdown_engine::proxy_config::ProxyConfig;
use fluxdown_engine::{Engine, EngineConfig, NoopSelection, NoopSink};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const ZIP_BODY: &[u8] = b"PK\x03\x04 fake zip payload for the POST-only endpoint";
const FORM: &str = "zipFileName=OneDrive.zip&files=%7B%22items%22%3A%5B%5D%7D";
const ZIP_PATH: &str = "/transform/zip?cs=abc";
const RENEWED_ZIP_PATH: &str = "/transform/zip?cs=renewed";
const MISLEADING_HLS_PATH: &str = "/fallback.m3u8";
const RENEWED_HLS_FALLBACK_PATH: &str = "/fallback.m3u8?token=renewed";
const HTTP_CHECKPOINT_PREFIX: usize = 1024 * 1024;
const POST_ONLY_HLS_PATH: &str = "/post-only.m3u8";
const PREPARED_ZIP_PATH: &str = "/transform/zip?cs=prepared";
const PREPARED_FORM: &str = "zipFileName=Fresh.zip&token=prepared";
const PREPARED_HLS_FALLBACK_PATH: &str = "/fallback.m3u8?token=prepared";
/// 换源用的普通直链：GET 返回同一份内容。
const PLAIN_PATH: &str = "/plain/OneDrive.zip";
/// 表单端点：POST + 表单 → 303 到 [`SIGNED_PATH`]（服务端按表单签出直链的形态）。
const FORM_PATH: &str = "/form/download";
const SIGNED_PATH: &str = "/signed/OneDrive.zip";
const HTML_PATH: &str = "/share";
const DIRECT_HTML_PATH: &str = "/page.html";
const HTML_BODY: &[u8] = b"<!doctype html><p>Shared file</p>";
const CHECKSUM: &str = "sha256=0000000000000000000000000000000000000000000000000000000000000000";
const CHUNKED_FALLBACK_BODY: &[u8] = b"new";

/// Read the request line, complete body, and headers.
async fn read_request(stream: &mut TcpStream) -> Option<(String, String, String, String)> {
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 1024];
    let header_end = loop {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let head = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut request_line = head.split_whitespace();
    let method = request_line.next()?.to_string();
    let path = request_line.next()?.to_string();
    let content_length = head
        .split("\r\n")
        .filter_map(|line| line.split_once(':'))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    while buf.len() < header_end + content_length {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&tmp[..n]);
    }
    let body = String::from_utf8_lossy(&buf[header_end..]).to_string();
    Some((method, path, body, head))
}

fn zip_response(body: &[u8]) -> Vec<u8> {
    let mut head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/zip\r\n\
         Content-Disposition: attachment; filename=\"OneDrive.zip\"\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        ZIP_BODY.len()
    )
    .into_bytes();
    head.extend_from_slice(body);
    head
}

fn media_response(path: &str, method: &str, request_body: &str) -> Option<Vec<u8>> {
    let (content_type, body) = match path {
        "/stream.m3u8" => (
            "application/vnd.apple.mpegurl",
            "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:1\n\
             #EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:1,\nhls-video\n#EXT-X-ENDLIST\n",
        ),
        "/stream.mpd" => (
            "application/dash+xml",
            r#"<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static"
              mediaPresentationDuration="PT1S" minBufferTime="PT1S">
              <Period duration="PT1S"><AdaptationSet contentType="video" mimeType="video/mp4">
                <Representation id="v" bandwidth="100">
                  <SegmentList><SegmentURL media="dash-video"/></SegmentList>
                </Representation>
              </AdaptationSet></Period>
            </MPD>"#,
        ),
        "/init.mp4" => ("video/mp4", "init"),
        "/hls-video" => ("video/mp4", "hls video"),
        "/dash-video" => ("video/mp4", "dash video"),
        _ => return None,
    };
    if method != "GET" || !request_body.is_empty() {
        return None;
    }
    Some(
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\
             Connection: close\r\n\r\n{body}",
            body.len()
        )
        .into_bytes(),
    )
}

/// 模拟端点：打包地址只认 POST + 表单 → 200 zip，其余方法 → 405 `Allow: OPTIONS, POST`；
/// [`FORM_PATH`] 的 POST + 表单 → 303 到 [`SIGNED_PATH`]（GET → 200 zip）；[`PLAIN_PATH`]
/// 的 GET → 200 zip。`truncate_next_zip` 置位时下一个 zip 响应只发一半就断开。
async fn serve(mut stream: TcpStream, server: Arc<Server>) {
    let Some((method, path, body, head)) = read_request(&mut stream).await else {
        return;
    };
    server.log.lock().unwrap().push(format!("{method} {path}"));
    if let Some(response) = media_response(&path, &method, &body) {
        let _ignored = stream.write_all(&response).await;
        return;
    }
    let zip = || {
        if server.truncate_next_zip.swap(false, Ordering::SeqCst) {
            zip_response(&ZIP_BODY[..ZIP_BODY.len() / 2])
        } else {
            zip_response(ZIP_BODY)
        }
    };
    let response = if matches!(path.as_str(), HTML_PATH | DIRECT_HTML_PATH)
        && (matches!(method.as_str(), "HEAD" | "GET") || (method == "POST" && body == FORM))
        && head
            .lines()
            .any(|line| line.eq_ignore_ascii_case("cookie: session=fixture"))
        && head
            .lines()
            .any(|line| line.eq_ignore_ascii_case("authorization: Bearer fixture"))
    {
        let (status, headers, body) = server.share_response.lock().unwrap().unwrap_or((
            "200 OK",
            "Content-Type: Text/HTML; charset=utf-8\r\n",
            HTML_BODY,
        ));
        let mut response = format!(
            "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        if method != "HEAD" {
            response.extend_from_slice(body);
        }
        response
    } else if path == PLAIN_PATH && method == "GET" {
        zip_response(ZIP_BODY)
    } else if path == "/first.bin" && method == "GET" {
        zip()
    } else if matches!(path.as_str(), "/video.m3u8" | "/short.bin")
        && matches!(method.as_str(), "GET" | "HEAD")
    {
        let mut response = b"HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\n\
            Transfer-Encoding: chunked\r\nConnection: close\r\n\r\n"
            .to_vec();
        if method == "GET" {
            response.extend_from_slice(format!("{:x}\r\n", CHUNKED_FALLBACK_BODY.len()).as_bytes());
            response.extend_from_slice(CHUNKED_FALLBACK_BODY);
            response.extend_from_slice(b"\r\n0\r\n\r\n");
        }
        response
    } else if matches!(
        path.as_str(),
        MISLEADING_HLS_PATH | RENEWED_HLS_FALLBACK_PATH
    ) && (method == "GET" || (path == RENEWED_HLS_FALLBACK_PATH && method == "HEAD"))
        && body.is_empty()
    {
        let total = HTTP_CHECKPOINT_PREFIX + ZIP_BODY.len();
        let end = total - 1;
        let range = format!("range: bytes={HTTP_CHECKPOINT_PREFIX}-{end}");
        if method == "HEAD" && path == RENEWED_HLS_FALLBACK_PATH {
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/zip\r\n\
                 Content-Length: {total}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n"
            )
            .into_bytes()
        } else if path == RENEWED_HLS_FALLBACK_PATH
            && head
                .lines()
                .any(|line| line.eq_ignore_ascii_case("range: bytes=0-0"))
        {
            format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Type: application/zip\r\n\
                 Content-Range: bytes 0-0/{total}\r\nContent-Length: 1\r\nConnection: close\r\n\r\nx"
            )
            .into_bytes()
        } else if method == "GET" && head.lines().any(|line| line.eq_ignore_ascii_case(&range)) {
            let mut response = format!(
                "HTTP/1.1 206 Partial Content\r\nContent-Type: application/zip\r\n\
                 Content-Range: bytes {HTTP_CHECKPOINT_PREFIX}-{end}/{total}\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n",
                ZIP_BODY.len()
            )
            .into_bytes();
            response.extend_from_slice(ZIP_BODY);
            response
        } else {
            // 可以安全探测为 HLS 候选，但不能将其保存为 POST 结果。
            let body = "signed-out response, not an HLS playlist";
            format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\n\
                 Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .into_bytes()
        }
    } else if (matches!(
        path.as_str(),
        ZIP_PATH | RENEWED_ZIP_PATH | MISLEADING_HLS_PATH
    ) && method == "POST"
        && body == FORM)
        || (path == POST_ONLY_HLS_PATH && method == "POST" && body == FORM)
        || (path == PREPARED_ZIP_PATH && method == "POST" && body == PREPARED_FORM)
        || (path == SIGNED_PATH && method == "GET")
        || (path == PREPARED_HLS_FALLBACK_PATH
            && method == "POST"
            && matches!(body.as_str(), FORM | PREPARED_FORM)
            && head
                .lines()
                .any(|line| line.eq_ignore_ascii_case("x-prepared: fixture")))
    {
        zip()
    } else if path == FORM_PATH && method == "POST" && body == FORM {
        format!(
            "HTTP/1.1 303 See Other\r\nLocation: {SIGNED_PATH}\r\nContent-Length: 0\r\n\
             Connection: close\r\n\r\n"
        )
        .into_bytes()
    } else {
        b"HTTP/1.1 405 Method Not Allowed\r\nAllow: OPTIONS, POST\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            .to_vec()
    };
    #[cfg(feature = "plugins")]
    if matches!(
        path.as_str(),
        PREPARED_HLS_FALLBACK_PATH | PREPARED_ZIP_PATH
    ) && method == "POST"
    {
        let gate = server.prepared_zip_response_gate.lock().unwrap().take();
        if let Some(gate) = gate {
            let _release_result = gate.await;
        }
    }
    let _ignored = stream.write_all(&response).await;
}

type ShareResponse = (&'static str, &'static str, &'static [u8]);

#[derive(Default)]
struct Server {
    log: Mutex<Vec<String>>,
    truncate_next_zip: AtomicBool,
    share_response: Mutex<Option<ShareResponse>>,
    #[cfg(feature = "plugins")]
    prepared_zip_response_gate: Mutex<Option<tokio::sync::oneshot::Receiver<()>>>,
}

struct TestDir(std::path::PathBuf);

impl std::ops::Deref for TestDir {
    type Target = std::path::Path;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("cleanup {}: {error}", self.display());
        }
    }
}

struct Harness {
    engine: Engine,
    done_rx: tokio::sync::mpsc::Receiver<fluxdown_engine::download_manager::TaskDone>,
    addr: SocketAddr,
    server: Arc<Server>,
    work_dir: TestDir,
}

async fn open_engine(
    work_dir: &std::path::Path,
) -> (
    Engine,
    tokio::sync::mpsc::Receiver<fluxdown_engine::download_manager::TaskDone>,
) {
    let dir = work_dir.to_string_lossy().to_string();
    let config = EngineConfig {
        max_concurrent: 5,
        speed_limit_bps: 0,
        upload_limit_bps: 0,
        default_save_dir: dir.clone(),
        app_data_dir: dir,
        bt_config: BtConfig::default(),
        proxy_config: ProxyConfig::default(),
        user_agent: String::new(),
        data_dir_override: Some(work_dir.to_path_buf()),
        database_url: None,
    };
    let mut engine = Engine::new(config, Arc::new(NoopSink), Arc::new(NoopSelection))
        .await
        .expect("engine");
    if let Some(mut rx) = engine.manager.take_progress_rx() {
        tokio::spawn(async move { while rx.recv().await.is_some() {} });
    }
    let done_rx = engine.manager.take_done_rx().expect("done receiver");
    (engine, done_rx)
}

impl Harness {
    async fn new(name: &str) -> Self {
        let work_dir = std::env::temp_dir().join(format!(
            "fluxdown_post_only_{name}_{}",
            uuid::Uuid::new_v4().simple()
        ));
        tokio::fs::create_dir(&work_dir).await.unwrap();
        let work_dir = TestDir(work_dir);

        let server = Arc::new(Server::default());
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        {
            let server = server.clone();
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    tokio::spawn(serve(stream, server.clone()));
                }
            });
        }

        let (engine, done_rx) = open_engine(&work_dir).await;
        Self {
            engine,
            done_rx,
            addr,
            server,
            work_dir,
        }
    }

    /// 关掉引擎再在同一数据目录重开：只剩落库的任务事实，内存里的请求事务随之消失。
    /// 旧引擎必须先整体释放（含数据目录写入租约），新引擎才能打开。
    async fn restart_engine(self) -> Self {
        let Self {
            mut engine,
            done_rx,
            addr,
            server,
            work_dir,
        } = self;
        engine.manager.shutdown().await;
        drop(done_rx);
        drop(engine);
        let (engine, done_rx) = open_engine(&work_dir).await;
        Self {
            engine,
            done_rx,
            addr,
            server,
            work_dir,
        }
    }

    fn spec(&self, method: Option<&str>, start_paused: bool) -> NewTaskSpec {
        NewTaskSpec {
            url: format!("http://{}{ZIP_PATH}", self.addr),
            save_dir: self.work_dir.to_string_lossy().to_string(),
            file_name: "OneDrive.zip".to_string(),
            segments: 4,
            method: method.map(str::to_string),
            body: method.map(|_| CapturedRequestBody::Urlencoded {
                raw: FORM.to_string(),
            }),
            start_paused,
            ..Default::default()
        }
    }

    fn share_spec(&self, method: Option<&str>) -> NewTaskSpec {
        let mut spec = self.spec(method, false);
        spec.url = format!("http://{}{HTML_PATH}", self.addr);
        spec.cookies = "session=fixture".into();
        spec.extra_headers
            .insert("Authorization".into(), "Bearer fixture".into());
        spec.checksum = CHECKSUM.into();
        spec
    }

    async fn finish(&mut self, task_id: &str) -> fluxdown_engine::model::TaskInfo {
        let done = tokio::time::timeout(Duration::from_secs(30), self.done_rx.recv())
            .await
            .expect("download should settle")
            .expect("done channel open");
        self.engine.manager.on_task_done(&done).await;
        self.engine
            .db
            .load_task_by_id(task_id)
            .await
            .unwrap()
            .unwrap()
    }

    async fn output(&self, task: &fluxdown_engine::model::TaskInfo) -> Vec<u8> {
        tokio::fs::read(self.work_dir.join(&task.file_name))
            .await
            .unwrap()
    }

    /// 打包地址收到的请求（`METHOD path` 去掉主机）。
    fn requests(&self) -> Vec<String> {
        self.server.log.lock().unwrap().clone()
    }

    fn clear_requests(&self) {
        self.server.log.lock().unwrap().clear();
    }

    async fn cleanup(mut self) {
        self.engine.manager.shutdown().await;
    }
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn captured_post_downloads_with_a_single_submission() {
    let mut h = Harness::new("captured").await;
    let spec = h.spec(Some("POST"), false);
    let task_id = h.engine.manager.create_task(spec).await.expect("create");
    let task = h.finish(&task_id).await;
    assert_eq!(task.status, 3, "error={}", task.error_message);
    assert_eq!(h.output(&task).await, ZIP_BODY);
    // 探测发出的就是那唯一一次提交：服务端（OneDrive 会为每次提交重新打包）只处理一遍。
    assert_eq!(h.requests(), [format!("POST {ZIP_PATH}")]);
    h.cleanup().await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn redownloading_a_cleared_post_task_requires_a_new_browser_request() {
    let mut h = Harness::new("redownload_cleared").await;
    let spec = h.spec(Some("POST"), false);
    let task_id = h.engine.manager.create_task(spec).await.expect("create");
    let completed = h.finish(&task_id).await;
    assert_eq!(completed.status, 3, "error={}", completed.error_message);
    h.engine.manager.clear_task_file(&task_id).await.unwrap();
    assert!(!h.work_dir.join(&completed.file_name).exists());

    h.clear_requests();
    for restart_engine in [false, true] {
        if restart_engine {
            h = h.restart_engine().await;
        }
        let error = h
            .engine
            .manager
            .restart_missing_task_file(&task_id)
            .await
            .expect_err("a completed POST must not be replayed, even in the same engine");
        assert_eq!(error.to_string(), POST_ONLY_RESUME_MESSAGE);
        let retained = h
            .engine
            .db
            .load_task_by_id(&task_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(retained.status, 3);
        assert!(retained.file_missing);
        assert_eq!(retained.downloaded_bytes, completed.downloaded_bytes);
        assert_eq!(retained.completed_at, completed.completed_at);
        assert!(h.requests().is_empty());
    }
    h.cleanup().await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn retrying_a_post_task_replays_the_request_from_scratch() {
    let mut h = Harness::new("retry").await;
    h.server.truncate_next_zip.store(true, Ordering::SeqCst);
    let spec = h.spec(Some("POST"), false);
    let task_id = h.engine.manager.create_task(spec).await.expect("create");
    let first = h.finish(&task_id).await;
    assert_eq!(first.status, 4, "a truncated response must fail the run");

    h.engine.manager.resume_task(&task_id).await;
    let task = h.finish(&task_id).await;
    assert_eq!(task.status, 3, "error={}", task.error_message);
    // 从 0 重下：上一次的半截数据不得留在文件头部。
    assert_eq!(h.output(&task).await, ZIP_BODY);
    assert_eq!(
        h.requests(),
        [format!("POST {ZIP_PATH}"), format!("POST {ZIP_PATH}")],
        "the retry must replay the original POST, never HEAD/GET"
    );
    h.cleanup().await;
}

/// 表单 POST 被 303 带到签出的直链（数据来自 GET）：重试不能对上一跳的直链续传
/// （每次提交签出的地址 / 内容都可能不同），而是从表单起重放整条跳转链、从 0 重下。
#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn retrying_a_post_redirected_to_get_replays_the_whole_chain() {
    let mut h = Harness::new("redirect").await;
    h.server.truncate_next_zip.store(true, Ordering::SeqCst);
    let spec = NewTaskSpec {
        url: format!("http://{}{FORM_PATH}", h.addr),
        ..h.spec(Some("POST"), false)
    };
    let task_id = h.engine.manager.create_task(spec).await.expect("create");
    let first = h.finish(&task_id).await;
    assert_eq!(first.status, 4, "a truncated response must fail the run");

    h.engine.manager.resume_task(&task_id).await;
    let task = h.finish(&task_id).await;
    assert_eq!(task.status, 3, "error={}", task.error_message);
    assert_eq!(h.output(&task).await, ZIP_BODY);
    let hop = [format!("POST {FORM_PATH}"), format!("GET {SIGNED_PATH}")];
    assert_eq!(h.requests(), [hop.clone(), hop].concat());
    h.cleanup().await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn paused_post_task_resumes_in_the_same_engine() {
    let mut h = Harness::new("paused").await;
    let spec = h.spec(Some("POST"), true);
    let task_id = h.engine.manager.create_task(spec).await.expect("create");
    // 稍后下载会在后台探测一次元数据（HEAD，不提交表单）；等它结束再清空请求日志。
    tokio::time::sleep(Duration::from_millis(500)).await;
    h.clear_requests();

    h.engine.manager.resume_task(&task_id).await;
    let task = h.finish(&task_id).await;
    assert_eq!(task.status, 3, "error={}", task.error_message);
    assert_eq!(h.output(&task).await, ZIP_BODY);
    assert_eq!(h.requests(), [format!("POST {ZIP_PATH}")]);
    h.cleanup().await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn resuming_a_post_task_after_restart_fails_clearly_without_sending_get() {
    let mut h = Harness::new("restart").await;
    let spec = h.spec(Some("post"), true);
    let task_id = h.engine.manager.create_task(spec).await.expect("create");
    tokio::time::sleep(Duration::from_millis(500)).await;
    let mut h = h.restart_engine().await;
    h.clear_requests();

    h.engine.manager.resume_task(&task_id).await;
    let task = h
        .engine
        .db
        .load_task_by_id(&task_id)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(task.status, 4);
    assert_eq!(task.error_message, POST_ONLY_RESUME_MESSAGE);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        h.requests().is_empty(),
        "resume must not replay the request as GET/HEAD: {:?}",
        h.requests()
    );
    h.cleanup().await;
}

#[tokio::test(flavor = "current_thread")]
async fn hls_misclassification_replays_post_only_while_body_is_available() {
    for reboot in [false, true] {
        let mut h = Harness::new("post_hls_fallback").await;
        let mut spec = h.spec(Some("POST"), true);
        spec.url = format!("http://{}{MISLEADING_HLS_PATH}", h.addr);
        spec.file_name = "fallback.m3u8".into();
        spec.hint_file_size = -1; // 不要启动已暂停任务的后台元数据探测。
        let id = h.engine.manager.create_task(spec).await.unwrap();
        if reboot {
            h = h.restart_engine().await;
        }
        h.engine.manager.set_max_auto_retries(0);
        h.engine.manager.resume_task(&id).await;
        let row = h.finish(&id).await;

        let probe = format!("GET {MISLEADING_HLS_PATH}");
        if reboot {
            assert_eq!(
                (row.status, row.error_message.as_str()),
                (4, POST_ONLY_RESUME_MESSAGE)
            );
            assert_eq!(h.requests(), [probe], "only the HLS classification probe");
            assert!(!h.work_dir.join("fallback.m3u8").exists());
            assert!(!h.work_dir.join(&row.file_name).exists());
        } else {
            assert_eq!(row.status, 3, "{}", row.error_message);
            assert_eq!(h.output(&row).await, ZIP_BODY);
            assert_eq!(h.requests(), [probe, format!("POST {MISLEADING_HLS_PATH}")]);
        }
        h.cleanup().await;
    }
}

#[tokio::test(flavor = "current_thread")]
async fn post_only_hls_candidate_falls_back_after_get_is_not_allowed() {
    let mut h = Harness::new("post_hls_405").await;
    let mut spec = h.spec(Some("POST"), true);
    spec.url = format!("http://{}{POST_ONLY_HLS_PATH}", h.addr);
    spec.hint_file_size = -1;
    let id = h.engine.manager.create_task(spec).await.unwrap();

    h.engine.manager.set_max_auto_retries(0);
    h.engine.manager.resume_task(&id).await;
    let row = h.finish(&id).await;
    assert_eq!(row.status, 3, "{}", row.error_message);
    assert_eq!(h.output(&row).await, ZIP_BODY);
    assert_eq!(
        h.requests(),
        [
            format!("GET {POST_ONLY_HLS_PATH}"),
            format!("POST {POST_ONLY_HLS_PATH}"),
        ]
    );
    h.cleanup().await;
}

async fn seed_hls_http_gap(h: &mut Harness, checksum: bool) -> String {
    use fluxdown_engine::downloader::TEMP_EXT;
    use sha2::{Digest, Sha256};

    let prefix = HTTP_CHECKPOINT_PREFIX as i64;
    let size = prefix + ZIP_BODY.len() as i64;
    // 此前 HTTP 传输已预分配文件，并完成第一个分段。
    let checkpoint = vec![b'x'; size as usize];
    let mut spec = NewTaskSpec {
        url: format!("http://{}{MISLEADING_HLS_PATH}", h.addr),
        segments: 2,
        hint_file_size: -1,
        ..h.spec(None, true)
    };
    if checksum {
        let digest = Sha256::new()
            .chain_update(&checkpoint[..HTTP_CHECKPOINT_PREFIX])
            .chain_update(ZIP_BODY)
            .finalize();
        spec.checksum = format!("sha256={digest:x}");
    }
    let partial = h.work_dir.join(format!("{}{TEMP_EXT}", spec.file_name));
    let id = h.engine.manager.create_task(spec).await.unwrap();
    tokio::fs::write(partial, &checkpoint).await.unwrap();
    let db = &h.engine.db;
    db.update_task_total_bytes(&id, size).await.unwrap();
    db.insert_segments(&id, &[(0, 0, prefix - 1), (1, prefix, size - 1)])
        .await
        .unwrap();
    db.update_segment_progress(&id, 0, prefix).await.unwrap();
    db.update_task_progress(&id, prefix).await.unwrap();
    db.set_task_range_verified(&id, true).await.unwrap();
    id
}

#[tokio::test(flavor = "current_thread")]
async fn hls_fallback_resumes_a_persisted_http_gap_without_checksum_or_probe() {
    let mut h = Harness::new("hls_http_checkpoint").await;
    let id = seed_hls_http_gap(&mut h, false).await;

    let mut h = h.restart_engine().await;
    h.engine.manager.set_max_auto_retries(0);
    h.engine.manager.resume_task(&id).await;
    let row = h.finish(&id).await;
    assert_eq!(row.status, 3, "{}", row.error_message);
    let output = h.output(&row).await;
    assert_eq!(output.len(), HTTP_CHECKPOINT_PREFIX + ZIP_BODY.len());
    assert!(
        output[..HTTP_CHECKPOINT_PREFIX]
            .iter()
            .all(|&byte| byte == b'x')
    );
    assert_eq!(&output[HTTP_CHECKPOINT_PREFIX..], ZIP_BODY);
    assert_eq!(h.requests(), [format!("GET {MISLEADING_HLS_PATH}")]);
    h.cleanup().await;
}

#[tokio::test(flavor = "current_thread")]
async fn renewing_an_hls_shaped_http_url_rechecks_then_resumes_the_old_gap() {
    let mut h = Harness::new("renewed_hls_http_checkpoint").await;
    let id = seed_hls_http_gap(&mut h, true).await;
    h.engine
        .manager
        .change_task_url(
            &id,
            &format!("http://{}{RENEWED_HLS_FALLBACK_PATH}", h.addr),
        )
        .await
        .unwrap();

    let mut h = h.restart_engine().await;
    h.engine.manager.set_max_auto_retries(0);
    h.engine.manager.resume_task(&id).await;
    let row = h.finish(&id).await;
    assert_eq!(row.status, 3, "{}", row.error_message);
    let output = h.output(&row).await;
    assert_eq!(output.len(), HTTP_CHECKPOINT_PREFIX + ZIP_BODY.len());
    assert!(
        output[..HTTP_CHECKPOINT_PREFIX]
            .iter()
            .all(|&byte| byte == b'x')
    );
    assert_eq!(&output[HTTP_CHECKPOINT_PREFIX..], ZIP_BODY);
    let get = format!("GET {RENEWED_HLS_FALLBACK_PATH}");
    let requests = h.requests();
    assert_eq!(
        requests.first(),
        Some(&get),
        "classify the new source first"
    );
    assert!(requests.contains(&format!("HEAD {RENEWED_HLS_FALLBACK_PATH}")));
    assert!(requests.iter().filter(|request| *request == &get).count() >= 2);
    h.cleanup().await;
}

#[tokio::test(flavor = "current_thread")]
async fn changing_an_http_task_to_a_real_playlist_does_not_reuse_the_http_checkpoint() {
    use fluxdown_engine::downloader::TEMP_EXT;

    let mut h = Harness::new("changed_http_to_hls").await;
    let spec = NewTaskSpec {
        url: format!("http://{}{MISLEADING_HLS_PATH}", h.addr),
        // HLS 与 HTTP 共用此残片路径，HLS 下载必须替换原字节。
        file_name: "old.ts".into(),
        hint_file_size: -1,
        ..h.spec(None, true)
    };
    let partial = h.work_dir.join(format!("{}{TEMP_EXT}", spec.file_name));
    let id = h.engine.manager.create_task(spec).await.unwrap();
    let db = &h.engine.db;
    db.insert_segments(&id, &[(0, 0, 15)]).await.unwrap();
    db.update_segment_progress(&id, 0, 8).await.unwrap();
    db.update_task_total_bytes(&id, 16).await.unwrap();
    db.update_task_progress(&id, 8).await.unwrap();
    tokio::fs::write(&partial, b"old HTTP").await.unwrap();
    h.engine
        .manager
        .change_task_url(&id, &format!("http://{}/stream.m3u8", h.addr))
        .await
        .unwrap();

    let mut h = h.restart_engine().await;
    h.engine.manager.set_max_auto_retries(0);
    h.engine.manager.resume_task(&id).await;
    let row = h.finish(&id).await;
    assert_eq!(row.status, 3, "{}", row.error_message);
    assert_eq!(h.output(&row).await, b"inithls video");
    let requests = h.requests();
    assert_eq!(
        requests.first().map(String::as_str),
        Some("GET /stream.m3u8")
    );
    assert!(requests.iter().any(|request| request == "GET /hls-video"));
    h.cleanup().await;
}

#[cfg(feature = "plugins")]
#[tokio::test(flavor = "current_thread")]
async fn prepare_can_supply_a_new_post_body_after_restart() {
    let mut h = Harness::new("post_prepare_after_restart").await;
    let mut spec = h.spec(Some("POST"), true);
    spec.hint_file_size = -1;
    let id = h.engine.manager.create_task(spec).await.unwrap();
    let mut h = h.restart_engine().await;

    install_prepare(
        &h,
        &format!(
            r#"globalThis.intercept = () => ({{
                url: "http://{}{PREPARED_ZIP_PATH}",
                body: {{ kind: "urlencoded", raw: "{PREPARED_FORM}" }}
            }});"#,
            h.addr
        ),
    )
    .await;

    h.engine.manager.set_max_auto_retries(0);
    h.engine.manager.resume_task(&id).await;
    let row = h.finish(&id).await;
    assert_eq!(row.status, 3, "{}", row.error_message);
    assert_eq!(h.output(&row).await, ZIP_BODY);
    assert_eq!(h.requests(), [format!("POST {PREPARED_ZIP_PATH}")]);
    h.cleanup().await;
}

#[cfg(feature = "plugins")]
async fn install_prepare(h: &Harness, script: &str) {
    let dir = h.work_dir.join("plugin_src");
    tokio::fs::create_dir(&dir).await.unwrap();
    tokio::fs::write(
        dir.join("manifest.json"),
        r#"{
          "identity": "tester@post-prepare",
          "name": "POST Prepare Test",
          "version": "1.0.0",
          "permissions": ["intercept"],
          "interceptors": {
            "match": { "urls": ["http://127.0.0.1*"] },
            "entry": "intercept.js",
            "stages": ["prepare"],
            "onFailure": "fail"
          }
        }"#,
    )
    .await
    .unwrap();
    tokio::fs::write(dir.join("intercept.js"), script)
        .await
        .unwrap();
    let pm = h.engine.manager.plugin_manager().unwrap();
    let plugin = pm.install_dev(&dir).await.unwrap();
    pm.grant_consent(&plugin, &["intercept".into()], &[])
        .await
        .unwrap();
    pm.set_enabled(&plugin, true).await.unwrap();
}

#[cfg(feature = "plugins")]
async fn install_fixture_resolver(h: &Harness, identity: &str, result: serde_json::Value) {
    let src = h.work_dir.join(identity);
    tokio::fs::create_dir(&src).await.unwrap();
    let manifest = serde_json::json!({
        "identity": identity,
        "name": "Fixture resolver",
        "version": "1.0.0",
        "resolvers": [{ "match": { "urls": ["https://original.invalid/*"] }, "entry": "resolve.js" }],
    });
    tokio::fs::write(src.join("manifest.json"), manifest.to_string())
        .await
        .unwrap();
    tokio::fs::write(
        src.join("resolve.js"),
        format!("globalThis.resolve = () => ({result});"),
    )
    .await
    .unwrap();
    h.engine
        .manager
        .plugin_manager()
        .unwrap()
        .install_from_dir(&src)
        .await
        .unwrap();
}

#[cfg(feature = "plugins")]
async fn resume_with_fixture_resolver(
    h: &mut Harness,
    receiver: &mut tokio::sync::mpsc::UnboundedReceiver<
        fluxdown_engine::download_manager::ResolveOutcome,
    >,
    task_id: &str,
) {
    h.engine.manager.resume_task(task_id).await;
    let outcome = tokio::time::timeout(Duration::from_secs(5), receiver.recv())
        .await
        .expect("resolver deadline")
        .expect("resolver outcome");
    h.engine.manager.on_resolve_ready(outcome).await;
}

#[cfg(feature = "plugins")]
#[tokio::test(flavor = "current_thread")]
async fn changed_resolver_endpoint_classifies_real_hls_after_http_checkpoint() {
    let mut h = Harness::new("resolver_http_to_hls").await;
    let addr = h.addr;
    install_fixture_resolver(
        &h,
        "http@fixture",
        serde_json::json!({
            "url": format!("http://{addr}/first.bin"),
            "ephemeral": true,
            "totalBytes": ZIP_BODY.len(),
        }),
    )
    .await;
    let id = h
        .engine
        .manager
        .create_task(NewTaskSpec {
            url: "https://original.invalid/link".into(),
            file_name: "original.ts".into(),
            segments: 1,
            ..h.spec(None, true)
        })
        .await
        .unwrap();
    h.engine.manager.set_max_auto_retries(0);
    h.server.truncate_next_zip.store(true, Ordering::SeqCst);
    let mut resolver = h.engine.manager.take_resolve_rx().unwrap();
    resume_with_fixture_resolver(&mut h, &mut resolver, &id).await;
    let stopped = h.finish(&id).await;
    assert_eq!(stopped.status, 4);
    assert_eq!(h.requests(), ["GET /first.bin"]);
    assert!(
        h.work_dir
            .join(format!("{}.fdownloading", stopped.file_name))
            .is_file(),
        "first resolver must leave a real HTTP checkpoint"
    );

    install_fixture_resolver(
        &h,
        "hls@fixture",
        serde_json::json!({ "url": format!("http://{addr}/stream.m3u8") }),
    )
    .await;
    h.engine
        .db
        .set_task_resolver(&id, "hls@fixture")
        .await
        .unwrap();
    let mut h = h.restart_engine().await;
    h.engine.manager.set_max_auto_retries(0);
    let mut resolver = h.engine.manager.take_resolve_rx().unwrap();
    h.clear_requests();
    resume_with_fixture_resolver(&mut h, &mut resolver, &id).await;
    let complete = h.finish(&id).await;
    assert_eq!(complete.status, 3, "{}", complete.error_message);
    assert_eq!(h.output(&complete).await, b"inithls video");
    let requests = h.requests();
    assert!(
        requests.contains(&"GET /stream.m3u8".into()),
        "{requests:?}"
    );
    assert!(requests.contains(&"GET /hls-video".into()), "{requests:?}");
    h.cleanup().await;
}

#[cfg(feature = "plugins")]
#[tokio::test(flavor = "current_thread")]
async fn resolver_get_replaces_full_unpublished_post_checkpoint() {
    use fluxdown_engine::downloader::TEMP_EXT;

    let mut h = Harness::new("resolver_post_to_get").await;
    let addr = h.addr;
    install_fixture_resolver(
        &h,
        "bodyless@fixture",
        serde_json::json!({
            "url": format!("http://{addr}/short.bin"),
            "request": { "method": "GET", "ephemeral": true },
        }),
    )
    .await;
    let spec = NewTaskSpec {
        url: "https://original.invalid/link".into(),
        segments: 1,
        ..h.spec(Some("POST"), true)
    };
    let partial = h.work_dir.join(format!("{}{TEMP_EXT}", spec.file_name));
    let id = h.engine.manager.create_task(spec).await.unwrap();
    let size = ZIP_BODY.len() as i64;
    tokio::fs::write(&partial, ZIP_BODY).await.unwrap();
    h.engine
        .db
        .update_task_total_bytes(&id, size)
        .await
        .unwrap();
    h.engine.db.update_task_progress(&id, size).await.unwrap();
    let mut h = h.restart_engine().await;
    h.engine.manager.set_max_auto_retries(0);
    let mut resolver = h.engine.manager.take_resolve_rx().unwrap();
    resume_with_fixture_resolver(&mut h, &mut resolver, &id).await;
    let row = h.finish(&id).await;
    assert_eq!(row.status, 3, "{}", row.error_message);
    assert_eq!(h.requests(), ["GET /short.bin"]);
    assert_eq!(h.output(&row).await, CHUNKED_FALLBACK_BODY);
    assert!(!partial.exists());
    h.cleanup().await;
}

#[cfg(feature = "plugins")]
#[tokio::test(flavor = "current_thread")]
async fn hls_fallback_prepare_new_endpoint_drops_old_size_hint() {
    let mut h = Harness::new("hls_fallback_chunked").await;
    install_prepare(
        &h,
        r#"globalThis.intercept = ctx => ctx.task.protocol === "http"
            ? { url: ctx.request.url.replace("/video.m3u8", "/short.bin"), ephemeral: true }
            : null;"#,
    )
    .await;
    let spec = NewTaskSpec {
        url: format!("http://{}/video.m3u8", h.addr),
        file_name: "video.m3u8".into(),
        hint_file_size: 1024,
        segments: 1,
        ..h.spec(None, false)
    };
    let id = h.engine.manager.create_task(spec).await.unwrap();
    let row = h.finish(&id).await;
    assert_eq!(row.status, 3, "{}", row.error_message);
    assert_eq!(row.total_bytes, CHUNKED_FALLBACK_BODY.len() as i64);
    assert_eq!(h.output(&row).await, CHUNKED_FALLBACK_BODY);
    assert_eq!(h.requests(), ["GET /video.m3u8", "GET /short.bin"]);
    h.cleanup().await;
}

#[cfg(feature = "plugins")]
#[tokio::test(flavor = "current_thread")]
async fn hls_fallback_prepare_reuses_its_own_same_name_reservation() {
    let mut h = Harness::new("hls_fallback_same_reservation").await;
    install_prepare(
        &h,
        r#"globalThis.intercept = ctx => ctx.task.protocol === "http"
            ? { fileName: "video.ts" } : null;"#,
    )
    .await;
    let spec = NewTaskSpec {
        url: format!("http://{}/video.m3u8", h.addr),
        file_name: "video.m3u8".into(),
        hint_file_size: CHUNKED_FALLBACK_BODY.len() as i64,
        segments: 1,
        ..h.spec(None, false)
    };
    let id = h.engine.manager.create_task(spec).await.unwrap();
    let row = h.finish(&id).await;
    assert_eq!(row.status, 3, "{}", row.error_message);
    assert_eq!(row.file_name, "video.ts");
    assert_eq!(h.output(&row).await, CHUNKED_FALLBACK_BODY);
    assert!(!h.work_dir.join("video (1).ts").exists());
    h.cleanup().await;
}

#[cfg(feature = "plugins")]
#[tokio::test(flavor = "current_thread")]
async fn hls_fallback_applies_http_prepare_to_the_original_post() {
    for (case, path, reboot) in [
        ("replace_missing_body", MISLEADING_HLS_PATH, true),
        ("keep_captured_body", MISLEADING_HLS_PATH, false),
        ("genuine_hls", "/stream.m3u8", false),
    ] {
        let mut h = Harness::new(case).await;
        let mut spec = h.spec(Some("POST"), true);
        spec.url = format!("http://{}{path}", h.addr);
        spec.file_name = if path == MISLEADING_HLS_PATH {
            "fallback.m3u8"
        } else {
            "stream.mp4"
        }
        .into();
        spec.hint_file_size = -1;
        spec.unattended_selection = true;
        let id = h.engine.manager.create_task(spec).await.unwrap();
        if reboot {
            h = h.restart_engine().await;
        }
        let prepared_name = if reboot {
            "fallback.mp4"
        } else {
            "prepared.zip"
        };
        let body_patch = if reboot {
            format!(r#", body: {{ kind: "urlencoded", raw: "{PREPARED_FORM}" }}"#)
        } else {
            String::new()
        };
        install_prepare(
            &h,
            &format!(
                r#"globalThis.intercept = (ctx) => {{
                    if (ctx.task.protocol !== "http" || ctx.request.method !== "POST") return null;
                    return {{
                        url: ctx.request.url.replace("{MISLEADING_HLS_PATH}", "{PREPARED_HLS_FALLBACK_PATH}"),
                        fileName: "{prepared_name}",
                        setHeaders: {{ "X-Prepared": "fixture" }},
                        ephemeral: true,
                        totalBytes: {}{body_patch}
                    }};
                }};"#,
                ZIP_BODY.len(),
            ),
        )
        .await;

        h.engine.manager.set_max_auto_retries(0);
        let response_gate = if path == MISLEADING_HLS_PATH {
            let (release, gate) = tokio::sync::oneshot::channel();
            *h.server.prepared_zip_response_gate.lock().unwrap() = Some(gate);
            Some(release)
        } else {
            None
        };
        h.engine.manager.resume_task(&id).await;
        if let Some(release) = response_gate {
            let request = format!("POST {PREPARED_HLS_FALLBACK_PATH}");
            tokio::time::timeout(Duration::from_secs(5), async {
                while !h.requests().contains(&request) {
                    tokio::task::yield_now().await;
                }
            })
            .await
            .expect("the prepared POST reached the server");
            // 服务端尚未发送响应头，此时只有 ephemeral 提示
            // 能够初始化本次下载的大小。
            let started = h.engine.db.load_task_by_id(&id).await.unwrap().unwrap();
            assert_eq!(started.total_bytes, ZIP_BODY.len() as i64, "{case}");
            release.send(()).unwrap();
        }
        let row = h.finish(&id).await;
        assert_eq!(row.status, 3, "{case}: {}", row.error_message);
        let requests = h.requests();
        if path == MISLEADING_HLS_PATH {
            assert_eq!(row.file_name, prepared_name, "{case}");
            assert_eq!(h.output(&row).await, ZIP_BODY);
            assert_eq!(
                requests,
                [
                    format!("GET {path}"),
                    format!("POST {PREPARED_HLS_FALLBACK_PATH}")
                ],
                "{case}"
            );
        } else {
            assert_eq!(h.output(&row).await, b"inithls video");
            for path in [path, "/init.mp4", "/hls-video"] {
                assert!(requests.contains(&format!("GET {path}")), "{requests:?}");
            }
            assert!(requests.iter().all(|request| request.starts_with("GET ")));
        }
        h.cleanup().await;
    }
}

#[cfg(feature = "plugins")]
#[tokio::test(flavor = "current_thread")]
async fn prepare_rewrites_get_to_post_without_completing_from_the_old_file() {
    use fluxdown_engine::downloader::TEMP_EXT;
    use sha2::{Digest as _, Sha256};

    let size = ZIP_BODY.len() as i64;
    let sized_patch = format!(", ephemeral: true, totalBytes: {size}");
    let rejected_patch = format!(", ephemeral: true, totalBytes: {}", size + 1);
    for (case, hls, confirmed, hint_patch, before_headers) in [
        ("confirmed_no_hint", true, true, "", (5, size)),
        (
            "confirmed_unknown_size",
            true,
            true,
            ", ephemeral: true",
            (1, size),
        ),
        (
            "confirmed_known_size",
            true,
            true,
            sized_patch.as_str(),
            (1, size),
        ),
        (
            "confirmed_rejected",
            true,
            true,
            rejected_patch.as_str(),
            (1, size),
        ),
        (
            "probed_known_size",
            true,
            false,
            sized_patch.as_str(),
            (1, size),
        ),
        (
            "ordinary_http",
            false,
            false,
            sized_patch.as_str(),
            (1, size),
        ),
    ] {
        let mut h = Harness::new(case).await;
        let (path, prepared, name) = if hls {
            (
                MISLEADING_HLS_PATH,
                PREPARED_HLS_FALLBACK_PATH,
                "fallback.m3u8",
            )
        } else {
            (ZIP_PATH, PREPARED_ZIP_PATH, "fallback.zip")
        };
        let mut spec = h.spec(None, true);
        spec.url = format!("http://{}{path}", h.addr);
        spec.file_name = name.into();
        spec.hint_file_size = -1;
        if confirmed {
            // 当文件名形似 HLS 且任务带持久化校验和时，
            // 残片可证明此前已确认回退到 HTTP。
            spec.checksum = format!("sha256={:x}", Sha256::digest(ZIP_BODY));
        }
        let id = h.engine.manager.create_task(spec).await.unwrap();
        let partial = h.work_dir.join(format!("{name}{TEMP_EXT}"));
        tokio::fs::write(&partial, vec![b'x'; ZIP_BODY.len()])
            .await
            .unwrap();
        h.engine
            .db
            .update_task_total_bytes(&id, size)
            .await
            .unwrap();
        h.engine.db.update_task_progress(&id, size).await.unwrap();
        let rejected = case == "confirmed_rejected";
        let replaces_segments = rejected || case == "confirmed_known_size";
        if replaces_segments {
            h.engine
                .db
                .insert_segments(&id, &[(0, 0, size - 1)])
                .await
                .unwrap();
        }
        let form = if rejected { "invalid=1" } else { PREPARED_FORM };
        install_prepare(
            &h,
            &format!(
                r#"globalThis.intercept = (ctx) => {{
                    if (ctx.task.protocol !== "http" || ctx.request.method !== "GET") return null;
                    return {{
                        url: ctx.request.url.replace("{path}", "{prepared}"),
                        method: "POST",
                        body: {{ kind: "urlencoded", raw: "{form}" }},
                        setHeaders: {{ "X-Prepared": "fixture" }}{hint_patch}
                    }};
                }};"#
            ),
        )
        .await;

        h.engine.manager.set_max_auto_retries(0);
        let (release, gate) = tokio::sync::oneshot::channel();
        *h.server.prepared_zip_response_gate.lock().unwrap() = Some(gate);
        h.engine.manager.resume_task(&id).await;
        let post = format!("POST {prepared}");
        tokio::time::timeout(Duration::from_secs(5), async {
            while !h.requests().contains(&post) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{case}: the old full-size file must not skip the POST"));
        // 探测模式仍在等待响应头；ephemeral 模式
        // 已经初始化下载，但不沿用旧文件的大小。
        let started = h.engine.db.load_task_by_id(&id).await.unwrap().unwrap();
        assert_eq!(
            (started.status, started.total_bytes),
            before_headers,
            "{case}"
        );
        if replaces_segments {
            assert!(!h.engine.db.load_segments(&id).await.unwrap().is_empty());
            assert_eq!(
                tokio::fs::read(&partial).await.unwrap(),
                vec![b'x'; ZIP_BODY.len()]
            );
        }
        release.send(()).unwrap();

        let row = h.finish(&id).await;
        if rejected {
            assert_eq!(row.status, 4, "{case}: {}", row.error_message);
            assert_eq!(row.total_bytes, size, "{case}: old GET checkpoint size");
            assert_eq!(row.downloaded_bytes, size, "{case}: old GET progress");
            assert!(!h.engine.db.load_segments(&id).await.unwrap().is_empty());
            assert_eq!(
                tokio::fs::read(&partial).await.unwrap(),
                vec![b'x'; ZIP_BODY.len()]
            );
            h.cleanup().await;
            continue;
        }
        assert_eq!(row.status, 3, "{case}: {}", row.error_message);
        assert_eq!(h.output(&row).await, ZIP_BODY, "{case}");
        assert!(!partial.exists(), "{case}");
        if replaces_segments {
            assert!(h.engine.db.load_segments(&id).await.unwrap().is_empty());
        }
        let expected = if hls && !confirmed {
            vec![format!("GET {path}"), post]
        } else {
            vec![post]
        };
        assert_eq!(h.requests(), expected, "{case}");
        h.cleanup().await;
    }
}

#[cfg(feature = "plugins")]
#[tokio::test(flavor = "current_thread")]
async fn hls_fallback_does_not_forward_the_original_post_body_to_another_port() {
    let mut h = Harness::new("post_hls_cross_origin_prepare").await;
    let other_origin = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let other_addr = other_origin.local_addr().unwrap();
    assert_ne!(h.addr.port(), other_addr.port());

    let mut spec = h.spec(Some("POST"), true);
    spec.url = format!("http://{}{MISLEADING_HLS_PATH}", h.addr);
    spec.file_name = "fallback.m3u8".into();
    spec.hint_file_size = -1;
    let id = h.engine.manager.create_task(spec).await.unwrap();
    install_prepare(
        &h,
        &format!(
            r#"globalThis.intercept = (ctx) => {{
                if (ctx.task.protocol !== "http" || ctx.request.method !== "POST") return null;
                return {{ url: "http://{other_addr}{ZIP_PATH}" }};
            }};"#
        ),
    )
    .await;

    h.engine.manager.set_max_auto_retries(0);
    h.engine.manager.resume_task(&id).await;
    let row = tokio::select! {
        biased;
        conn = other_origin.accept() => {
            panic!("Prepare must reject the cross-origin replay before connecting: {conn:?}");
        }
        row = h.finish(&id) => row,
    };
    assert_eq!(row.status, 4, "{}", row.error_message);
    assert!(row.error_message.contains("body"), "{}", row.error_message);
    assert_eq!(h.requests(), [format!("GET {MISLEADING_HLS_PATH}")]);
    h.cleanup().await;
}

#[cfg(feature = "plugins")]
#[tokio::test(flavor = "current_thread")]
async fn browser_redirect_resolver_preserves_post_resume_contract() {
    for (case, result, expected_path, media) in [
        ("passthrough", "null".to_owned(), ZIP_PATH, None),
        (
            "post_method",
            r#"{ url: ctx.url, request: { method: "POST" } }"#.to_owned(),
            ZIP_PATH,
            None,
        ),
        (
            "same_origin",
            format!("{{ url: ctx.url.replace('{ZIP_PATH}', '{RENEWED_ZIP_PATH}') }}"),
            RENEWED_ZIP_PATH,
            None,
        ),
        (
            "same_origin_hls",
            format!("{{ url: ctx.url.replace('{ZIP_PATH}', '/stream.m3u8') }}"),
            "/stream.m3u8",
            Some((
                b"inithls video".as_slice(),
                &["/init.mp4", "/hls-video"][..],
            )),
        ),
        (
            "same_origin_dash",
            format!("{{ url: ctx.url.replace('{ZIP_PATH}', '/stream.mpd') }}"),
            "/stream.mpd",
            Some((b"dash video".as_slice(), &["/dash-video"][..])),
        ),
    ] {
        for reboot in [false, true] {
            let name = format!("redirect_{case}_reboot_{reboot}");
            let mut h = Harness::new(&name).await;
            let dir = h.work_dir.join("plugin_src");
            tokio::fs::create_dir(&dir).await.unwrap();
            tokio::fs::write(
                dir.join("manifest.json"),
                r#"{
                "identity":"tester@post-redirect", "name":"POST redirect", "version":"1.0.0",
                "resolvers":[{"entry":"resolve.js","match":{
                    "urls":["https://origin.example/*"],"browserOriginalUrl":true
                }}]
            }"#,
            )
            .await
            .unwrap();
            tokio::fs::write(
                dir.join("resolve.js"),
                format!(
                    r#"
                globalThis.resolve = ctx => {{
                    if (!ctx.browserOriginalUrl) throw new Error("missing redirect context");
                    return {result};
                }};
            "#
                ),
            )
            .await
            .unwrap();
            h.engine
                .manager
                .plugin_manager()
                .unwrap()
                .install_from_dir(&dir)
                .await
                .unwrap();
            let mut spec = h.spec(Some("POST"), true);
            spec.browser_original_url = Some("https://origin.example/form".into());
            if media.is_some() {
                spec.file_name = "stream.mp4".into();
                spec.unattended_selection = true;
            }
            let id = h.engine.manager.create_task(spec).await.expect("create");
            if reboot {
                h = h.restart_engine().await;
            }
            let mut resolver = h.engine.manager.take_resolve_rx().unwrap();
            h.engine.manager.resume_task(&id).await;
            let outcome = tokio::time::timeout(Duration::from_secs(5), resolver.recv())
                .await
                .expect("resolver deadline")
                .expect("resolver outcome");
            h.engine.manager.on_resolve_ready(outcome).await;
            if let Some((output, segments)) = media {
                let row = h.finish(&id).await;
                assert_eq!(row.status, 3, "{case}: {}", row.error_message);
                assert_eq!(h.output(&row).await, output, "{case}");
                let requests = h.requests();
                for path in std::iter::once(expected_path).chain(segments.iter().copied()) {
                    assert!(
                        requests.contains(&format!("GET {path}")),
                        "{case}: {requests:?}"
                    );
                }
                assert!(
                    requests
                        .iter()
                        .all(|request| request.starts_with("GET ") && !request.ends_with(ZIP_PATH)),
                    "{case}: {requests:?}"
                );
            } else if reboot {
                let row = h.engine.db.load_task_by_id(&id).await.unwrap().unwrap();
                assert_eq!(
                    (row.status, row.error_message.as_str()),
                    (4, POST_ONLY_RESUME_MESSAGE),
                    "{case}"
                );
                assert!(h.requests().is_empty(), "{case}: {:?}", h.requests());
            } else {
                let row = h.finish(&id).await;
                assert_eq!(row.status, 3, "{case}: {}", row.error_message);
                assert_eq!(h.output(&row).await, ZIP_BODY, "{case}");
                assert_eq!(h.requests(), [format!("POST {expected_path}")], "{case}");
            }
            h.cleanup().await;
        }
    }
}

#[cfg(feature = "plugins")]
#[tokio::test(flavor = "current_thread")]
async fn cross_origin_dash_resolver_uses_get_instead_of_the_captured_post() {
    let mut h = Harness::new("post_cross_origin_dash").await;
    let captured = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let captured_addr = captured.local_addr().unwrap();
    let dir = h.work_dir.join("plugin_src");
    tokio::fs::create_dir(&dir).await.unwrap();
    tokio::fs::write(
        dir.join("manifest.json"),
        format!(
            r#"{{
                "identity":"tester@post-dash", "name":"POST to DASH", "version":"1.0.0",
                "resolvers":[{{"entry":"resolve.js","match":{{"urls":["http://{captured_addr}/*"]}}}}]
            }}"#
        ),
    )
    .await
    .unwrap();
    tokio::fs::write(
        dir.join("resolve.js"),
        format!(
            r#"globalThis.resolve = () => ({{
                url: "http://{addr}/logical.mpd",
                request: {{ url: "http://{addr}/stream.mpd" }}
            }});"#,
            addr = h.addr
        ),
    )
    .await
    .unwrap();
    h.engine
        .manager
        .plugin_manager()
        .unwrap()
        .install_from_dir(&dir)
        .await
        .unwrap();
    h.engine.manager.set_max_auto_retries(0);
    let mut resolver = h.engine.manager.take_resolve_rx().unwrap();
    for start_paused in [false, true] {
        let mut spec = h.spec(Some("POST"), start_paused);
        spec.url = format!("http://{captured_addr}{ZIP_PATH}");
        spec.file_name = format!("stream-{start_paused}.mp4");
        spec.unattended_selection = true;
        let id = h.engine.manager.create_task(spec).await.unwrap();
        if start_paused {
            h.engine.manager.resume_task(&id).await;
        }
        let outcome = tokio::time::timeout(Duration::from_secs(5), resolver.recv())
            .await
            .expect("resolver deadline")
            .expect("resolver outcome");
        h.engine.manager.on_resolve_ready(outcome).await;
        let row = h.finish(&id).await;
        assert_eq!(
            row.status, 3,
            "start_paused={start_paused}: {}",
            row.error_message
        );
        assert_eq!(h.output(&row).await, b"dash video");
        let requests = h.requests();
        for path in ["GET /stream.mpd", "GET /dash-video"] {
            assert!(
                requests.iter().any(|request| request == path),
                "{requests:?}"
            );
        }
        assert!(
            requests.iter().all(|request| {
                matches!(request.as_str(), "GET /stream.mpd" | "GET /dash-video")
            }),
            "{requests:?}"
        );
        h.clear_requests();
    }
    h.cleanup().await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn changing_the_url_of_a_post_task_downloads_the_new_link_with_get() {
    let mut h = Harness::new("change_url").await;
    let spec = h.spec(Some("POST"), true);
    let task_id = h.engine.manager.create_task(spec).await.expect("create");
    tokio::time::sleep(Duration::from_millis(500)).await;
    h.engine
        .manager
        .change_task_url(&task_id, &format!("http://{}{PLAIN_PATH}", h.addr))
        .await
        .expect("change url");
    h.clear_requests();

    h.engine.manager.resume_task(&task_id).await;
    let task = h.finish(&task_id).await;
    assert_eq!(task.status, 3, "error={}", task.error_message);
    assert_eq!(h.output(&task).await, ZIP_BODY);
    let requests = h.requests();
    assert!(
        requests
            .iter()
            .all(|r| r.ends_with(PLAIN_PATH) && !r.starts_with("POST")),
        "the replaced link must be fetched with GET only: {requests:?}"
    );
    h.cleanup().await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn get_task_on_post_only_endpoint_reports_readable_error() {
    let mut h = Harness::new("get").await;
    let spec = h.spec(None, false);
    let task_id = h.engine.manager.create_task(spec).await.expect("create");
    let task = h.finish(&task_id).await;
    assert_eq!(task.status, 4);
    assert_eq!(task.error_message, POST_ONLY_ENDPOINT_MESSAGE);
    // 一轮探测（HEAD ∥ ranged GET，必要时 plain GET）即停，不按 405 反复重试。
    let requests = h.requests();
    assert!(
        requests.len() <= 3 && requests.iter().all(|r| !r.starts_with("POST")),
        "expected a single probe round: {requests:?}"
    );
    h.cleanup().await;
}

#[tokio::test(flavor = "current_thread")]
async fn save_html_keeps_original_and_existing_file_and_rejects_changed_response() {
    let mut h = Harness::new("save_html_get").await;
    let page_body = b"<!-- share page --><section><h2>Shared file</h2></section>";
    let headers = "Content-Type: application/octet-stream\r\n\
                   Content-Disposition: inline; filename=share.html\r\n";
    *h.server.share_response.lock().unwrap() = Some(("200 OK", headers, page_body));
    let mut spec = h.share_spec(None);
    spec.url = format!("http://{}{DIRECT_HTML_PATH}", h.addr);
    let original = h.engine.manager.create_task(spec).await.unwrap();
    let failed = h.finish(&original).await;
    assert_eq!(failed.status, 4);
    assert!(
        failed
            .error_message
            .contains("instead of the expected file")
    );
    assert!(!h.work_dir.join("OneDrive.zip").exists());
    let existing_page = h.work_dir.join("OneDrive.html");
    tokio::fs::write(&existing_page, b"keep").await.unwrap();
    h.engine
        .manager
        .set_file_exists_behavior(FileExistsBehavior::Overwrite);
    h.clear_requests();
    let saved = h
        .engine
        .manager
        .save_html_response(&original)
        .await
        .unwrap();
    let page = h.finish(&saved).await;
    assert_ne!(saved, original);
    assert_eq!(page.status, 3, "{}", page.error_message);
    assert!(page.file_name.ends_with(".html"));
    assert!(page.checksum.is_empty());
    assert_eq!(h.output(&page).await, page_body);
    assert_eq!(
        tokio::fs::read(&existing_page).await.unwrap().as_slice(),
        b"keep"
    );
    assert_eq!(h.requests(), [format!("GET {DIRECT_HTML_PATH}")]);
    assert_eq!(
        h.engine.db.load_task_by_id(&original).await.unwrap(),
        Some(failed)
    );

    assert!(h.engine.manager.save_html_response(&saved).await.is_err());
    let credential_key = format!("plugin.task-{saved}@fluxdown.auth.http://{}", h.addr);
    assert!(
        h.engine
            .db
            .get_config(&credential_key)
            .await
            .unwrap()
            .is_some()
    );
    h.engine.manager.delete_task(&saved, false).await.unwrap();
    assert!(
        h.engine
            .db
            .get_config(&credential_key)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(h.output(&page).await, page_body);

    *h.server.share_response.lock().unwrap() = Some(("200 OK", headers, ZIP_BODY));
    let changed = h
        .engine
        .manager
        .save_html_response(&original)
        .await
        .unwrap();
    let changed = h.finish(&changed).await;
    assert_ne!(changed.task_id, saved);
    assert_eq!(changed.status, 4);
    assert!(
        changed
            .error_message
            .contains("did not return a complete HTML page")
    );
    assert!(!h.work_dir.join(changed.file_name).exists());
    h.cleanup().await;
}

#[tokio::test(flavor = "current_thread")]
async fn unnamed_direct_html_and_html_attachments_download_normally() {
    let mut h = Harness::new("normal_html").await;
    for (path, headers, expected_name, hint) in [
        (
            DIRECT_HTML_PATH,
            "Content-Type: text/html\r\n",
            "page.html",
            0,
        ),
        (
            HTML_PATH,
            "Content-Type: application/octet-stream\r\n\
             Content-Disposition: attachment; filename=report.html\r\n",
            "report.html",
            0,
        ),
        (
            HTML_PATH,
            "Content-Type: text/html\r\n\
             Content-Disposition: Attachment; filename=hinted.html\r\n",
            "hinted.html",
            -1,
        ),
    ] {
        *h.server.share_response.lock().unwrap() = Some(("200 OK", headers, HTML_BODY));
        let mut spec = h.share_spec(None);
        spec.url = format!("http://{}{path}", h.addr);
        spec.file_name.clear();
        spec.checksum.clear();
        spec.hint_file_size = hint;
        let task = h.engine.manager.create_task(spec).await.unwrap();
        let page = h.finish(&task).await;
        assert_eq!(page.status, 3, "{}", page.error_message);
        assert_eq!(page.file_name, expected_name);
        assert_eq!(h.output(&page).await, HTML_BODY);
    }
    h.cleanup().await;
}

#[tokio::test(flavor = "current_thread")]
async fn html_url_suffix_does_not_override_explicit_binary_target() {
    let mut h = Harness::new("binary_at_html_url").await;
    *h.server.share_response.lock().unwrap() = Some((
        "200 OK",
        "Content-Type: application/octet-stream\r\n",
        ZIP_BODY,
    ));
    for (hint, file_name) in [(0, "probed.zip"), (-1, "unprobed.zip")] {
        let mut spec = h.share_spec(None);
        spec.url = format!("http://{}{DIRECT_HTML_PATH}", h.addr);
        spec.file_name = file_name.into();
        spec.hint_file_size = hint;
        spec.checksum.clear();
        let task = h.engine.manager.create_task(spec).await.unwrap();
        let task = h.finish(&task).await;
        assert_eq!(task.status, 3, "{}", task.error_message);
        assert_eq!(task.file_name, file_name);
        assert_eq!(h.output(&task).await, ZIP_BODY);
    }
    h.cleanup().await;
}

#[tokio::test(flavor = "current_thread")]
async fn html_response_name_is_evidence_not_download_intent() {
    let mut h = Harness::new("html_response_filename").await;
    for (headers, hint, filename) in [
        (
            "Content-Type: application/octet-stream\r\n\
             Content-Disposition: attachment; filename=login.html\r\n",
            0,
            "archive.zip",
        ),
        (
            "Content-Disposition: attachment; filename=login.html\r\n",
            -1,
            "archive.zip",
        ),
        (
            "Content-Disposition: inline; filename=login.html\r\n",
            0,
            "",
        ),
    ] {
        *h.server.share_response.lock().unwrap() = Some(("200 OK", headers, HTML_BODY));
        let mut spec = h.share_spec(None);
        spec.file_name = filename.into();
        spec.hint_file_size = hint;
        let original = h.engine.manager.create_task(spec).await.unwrap();
        let failed = h.finish(&original).await;
        assert_eq!(failed.status, 4);
        assert!(failed.error_message.contains("HTML response filename"));
        assert!(!h.work_dir.join("archive.zip").exists());
        assert!(!h.work_dir.join("login.html").exists());

        let saved = h
            .engine
            .manager
            .save_html_response(&original)
            .await
            .unwrap();
        let page = h.finish(&saved).await;
        assert_eq!(page.status, 3, "{}", page.error_message);
        assert_eq!(h.output(&page).await, HTML_BODY);
    }

    let mut spec = h.share_spec(None);
    spec.file_name = "explicit.html".into();
    spec.checksum.clear();
    let task = h.engine.manager.create_task(spec).await.unwrap();
    let page = h.finish(&task).await;
    assert_eq!(page.status, 3, "{}", page.error_message);
    assert_eq!(page.file_name, "explicit.html");
    assert_eq!(h.output(&page).await, HTML_BODY);
    h.cleanup().await;
}

#[tokio::test(flavor = "current_thread")]
async fn html_login_status_is_reported_but_cannot_be_saved() {
    const HTML_HEADERS: &str = "Content-Type: text/html\r\n";
    const CHALLENGE_HEADERS: &str = "Content-Type: text/html\r\ncf-mitigated: challenge\r\n";
    let mut h = Harness::new("html_login_status").await;
    for (status, method, hint, headers) in [
        ("403 Forbidden", None, 0, HTML_HEADERS),
        ("401 Unauthorized", Some("POST"), 0, HTML_HEADERS),
        ("403 Forbidden", None, -1, HTML_HEADERS),
        ("403 Forbidden", None, 0, CHALLENGE_HEADERS),
    ] {
        *h.server.share_response.lock().unwrap() = Some((status, headers, HTML_BODY));
        let mut spec = h.share_spec(method);
        spec.hint_file_size = hint;
        let original = h.engine.manager.create_task(spec).await.unwrap();
        let failed = h.finish(&original).await;
        assert_eq!(failed.status, 4);
        assert!(
            !failed
                .error_message
                .starts_with("server returned HTML page")
        );
        let (code, _) = status.split_once(' ').unwrap();
        assert!(failed.error_message.contains(code));
        if headers == CHALLENGE_HEADERS {
            assert!(failed.error_message.contains("bot-challenge"));
        }
        assert!(!h.work_dir.join(failed.file_name).exists());
        h.clear_requests();
        assert_eq!(
            h.engine.manager.save_html_response(&original).await,
            Err("not-an-html-failure".into())
        );
        assert!(h.requests().is_empty());
    }
    h.cleanup().await;
}

#[tokio::test(flavor = "current_thread")]
async fn unsuccessful_or_incomplete_html_replays_are_not_published() {
    const HTML_HEADERS: &str = "Content-Type: text/html\r\n";
    let mut h = Harness::new("incomplete_html").await;
    let spec = h.share_spec(None);
    let original = h.engine.manager.create_task(spec).await.unwrap();
    assert_eq!(h.finish(&original).await.status, 4);
    for (status, headers, body) in [
        ("403 Forbidden", HTML_HEADERS, HTML_BODY),
        ("200 OK", HTML_HEADERS, b"".as_slice()),
        (
            "206 Partial Content",
            "Content-Type: text/html\r\nContent-Range: bytes 0-3/100\r\n",
            b"<htm".as_slice(),
        ),
    ] {
        *h.server.share_response.lock().unwrap() = Some((status, headers, body));
        let saved = h
            .engine
            .manager
            .save_html_response(&original)
            .await
            .unwrap();
        let replay = h.finish(&saved).await;
        assert_eq!(replay.status, 4);
        if status == "403 Forbidden" {
            assert!(replay.error_message.contains("403"));
        } else {
            assert!(
                replay
                    .error_message
                    .contains("did not return a complete HTML page")
            );
        }
        assert!(!h.work_dir.join(replay.file_name).exists());
    }
    h.cleanup().await;
}

#[cfg(feature = "plugins")]
#[tokio::test(flavor = "current_thread")]
async fn save_html_after_restart_uses_stored_url_without_resolve_or_prepare() {
    let mut h = Harness::new("save_html_bound_resolver").await;
    let spec = h.share_spec(None);
    let original = h.engine.manager.create_task(spec).await.unwrap();
    let failed = h.finish(&original).await;
    assert_eq!(failed.status, 4);
    assert!(
        failed
            .error_message
            .starts_with("server returned HTML page")
    );

    let mut h = h.restart_engine().await;
    let dir = h.work_dir.join("plugin_src");
    tokio::fs::create_dir_all(&dir).await.unwrap();
    let manifest = r#"{
      "identity": "tester@html-replay",
      "name": "HTML Replay Test",
      "version": "1.0.0",
      "permissions": ["intercept"],
      "resolvers": [{ "match": { "urls": ["http://127.0.0.1*"] }, "entry": "resolve.js" }],
      "interceptors": {
        "match": { "urls": ["http://127.0.0.1*"] },
        "entry": "intercept.js",
        "stages": ["prepare"]
      }
    }"#;
    tokio::fs::write(dir.join("manifest.json"), manifest)
        .await
        .unwrap();
    let rewrite = format!(
        r#"async () => ({{ url: "http://{}{PLAIN_PATH}" }})"#,
        h.addr
    );
    tokio::fs::write(
        dir.join("resolve.js"),
        format!("globalThis.resolve = {rewrite};"),
    )
    .await
    .unwrap();
    tokio::fs::write(
        dir.join("intercept.js"),
        format!("globalThis.intercept = {rewrite};"),
    )
    .await
    .unwrap();
    let pm = h.engine.manager.plugin_manager().unwrap();
    let id = pm.install_dev(&dir).await.unwrap();
    pm.grant_consent(&id, &["intercept".to_string()], &[])
        .await
        .unwrap();
    pm.set_enabled(&id, true).await.unwrap();
    h.engine.db.set_task_resolver(&original, &id).await.unwrap();
    h.engine
        .db
        .set_task_resolver_item(&original, "fixture")
        .await
        .unwrap();

    let mut resolve_rx = h.engine.manager.take_resolve_rx().unwrap();
    h.clear_requests();
    let saved = h
        .engine
        .manager
        .save_html_response(&original)
        .await
        .unwrap();
    let page = tokio::select! {
        biased;
        _ = resolve_rx.recv() => Err("saving HTML entered resolve"),
        page = h.finish(&saved) => Ok(page),
    }
    .expect("HTML save must complete without resolving");
    assert_eq!(page.status, 3, "{}", page.error_message);
    assert_eq!(h.output(&page).await, HTML_BODY);
    assert_eq!(h.requests(), [format!("GET {HTML_PATH}")]);
    h.cleanup().await;
}

#[tokio::test(flavor = "current_thread")]
async fn save_html_replays_post_and_refuses_to_guess_after_restart() {
    let mut h = Harness::new("save_html_post").await;
    let mut spec = h.share_spec(Some("POST"));
    spec.hint_file_size = -1;
    let original = h.engine.manager.create_task(spec).await.unwrap();
    let failed = h.finish(&original).await;
    assert_eq!(failed.status, 4);
    assert!(failed.error_message.contains("for a non-HTML download"));
    assert_eq!(h.requests(), [format!("POST {HTML_PATH}")]);

    h.clear_requests();
    let saved = h
        .engine
        .manager
        .save_html_response(&original)
        .await
        .unwrap();
    let page = h.finish(&saved).await;
    assert_eq!(page.status, 3, "{}", page.error_message);
    assert_eq!(h.output(&page).await, HTML_BODY);
    assert_eq!(h.requests(), [format!("POST {HTML_PATH}")]);

    let mut h = h.restart_engine().await;
    h.clear_requests();
    assert_eq!(
        h.engine
            .manager
            .save_html_response(&original)
            .await
            .unwrap_err(),
        "browser-request-unavailable"
    );
    assert!(h.requests().is_empty());
    assert_eq!(h.engine.db.load_all_tasks().await.unwrap().len(), 2);
    h.cleanup().await;
}
