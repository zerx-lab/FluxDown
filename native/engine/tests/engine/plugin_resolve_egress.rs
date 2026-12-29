//! 插件解析出口 e2e：解析（`flux.fetch`）与随后的下载必须同出口，并遵循代理设定。
//!
//! 源站主机都在 `.invalid` 下（直连 DNS 必然失败），只有假代理能「访问」它们：假代理是本地
//! raw-tokio HTTP/1.1 服务，按 absolute-form 请求的路径直接应答并记录请求行。
//!
//! 覆盖：
//! - Auto：直连解析断在网络层 → 换手动代理重跑成功 → 下载钉在同一代理（单路径、无换路）；
//! - 站点规则：页面链接命中规则、解析出的媒体链接未命中 → 下载沿用页面规则的出口；
//! - 任务自带代理：解析的 `flux.fetch` 与下载都走任务代理。
//! - 仅请求头携带的 UA：首次与恢复解析、下载均沿用捕获值，不被插件的空白 UA 覆盖。
//! - 插件整表替换掉 UA：媒体拒绝客户端默认的捕获 UA 后改用中性 UA，恢复沿用成功值。
//! - 解析上下文和页面请求取同一 UA：捕获值 > 精确来源 > 域名 > 全局，不公开站点私有头。

#![cfg(feature = "plugins")]
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::sync::{Arc, Mutex};
use std::time::Duration;

use fluxdown_engine::bt_config::BtConfig;
use fluxdown_engine::download_manager::NewTaskSpec;
use fluxdown_engine::proxy_config::rules::ProxyRuleSet;
use fluxdown_engine::proxy_config::{ProxyConfig, ProxyMode, ProxyType};
use fluxdown_engine::{Engine, EngineConfig, NoopSelection, NoopSink};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

use crate::driver::next_finished;

const FILE_BODY: &[u8] =
    b"fluxdown plugin resolve egress payload: same exit for resolve and download\n";

const GLOBAL_UA: &str = "TestClient/9";
const ORIGIN_UA: &str = "PageOrigin/42";
const CAPTURED_UA: &str = "CapturedBrowser/123";
const NEUTRAL_UA: &str = if cfg!(debug_assertions) {
    "FluxDown/1.0"
} else {
    concat!("FluxDown/", env!("FLUXDOWN_APP_VERSION"))
};

#[derive(Clone, Copy)]
enum Headers {
    Default,
    Origin,
    Captured,
    Replaced,
}

impl Headers {
    fn page_ua(self) -> &'static str {
        match self {
            Self::Default => GLOBAL_UA,
            Self::Origin => ORIGIN_UA,
            Self::Captured | Self::Replaced => CAPTURED_UA,
        }
    }
}

struct Request {
    line: String,
    valid: bool,
    neutral: bool,
}

type RequestLog = Arc<Mutex<Vec<Request>>>;

/// 假代理：`/watch` 应答 `media` 链接文本，`/file.bin` 应答 [`FILE_BODY`]，其余 404。
struct FakeProxy {
    port: u16,
    log: RequestLog,
    task: tokio::task::JoinHandle<()>,
}

impl FakeProxy {
    async fn start(media_url: &str) -> Self {
        Self::with_headers(media_url, Headers::Default).await
    }

    async fn with_headers(media_url: &str, headers: Headers) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind proxy");
        let port = listener.local_addr().expect("proxy addr").port();
        let log = Arc::new(Mutex::new(Vec::new()));
        let shared = log.clone();
        let media_url = media_url.to_string();
        let task = tokio::spawn(async move {
            loop {
                let Ok((stream, _)) = listener.accept().await else {
                    break;
                };
                let (log, media_url) = (shared.clone(), media_url.clone());
                tokio::spawn(async move {
                    if let Err(error) = serve(stream, &media_url, log, headers).await {
                        assert!(
                            matches!(
                                error.kind(),
                                std::io::ErrorKind::BrokenPipe
                                    | std::io::ErrorKind::ConnectionReset
                                    | std::io::ErrorKind::ConnectionAborted
                                    | std::io::ErrorKind::UnexpectedEof
                            ),
                            "fake proxy connection failed: {error}"
                        );
                    }
                });
            }
        });
        Self { port, log, task }
    }

    fn url(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    fn count(&self, needle: &str) -> usize {
        let log = self.log.lock().expect("log lock");
        for request in log.iter() {
            assert!(
                request.valid,
                "unexpected request headers: {}",
                request.line
            );
        }
        log.iter()
            .filter(|request| request.line.contains(needle))
            .count()
    }
}

impl Drop for FakeProxy {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn serve(
    mut stream: TcpStream,
    media_url: &str,
    log: RequestLog,
    headers: Headers,
) -> std::io::Result<()> {
    let mut head = Vec::with_capacity(1024);
    let mut chunk = [0u8; 1024];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = stream.read(&mut chunk).await?;
        if n == 0 {
            return Ok(());
        }
        head.extend_from_slice(&chunk[..n]);
    }
    let head = String::from_utf8_lossy(&head).into_owned();
    let line = head.lines().next().unwrap_or_default();
    let expected_ua = if line.contains("/file.bin") && matches!(headers, Headers::Origin) {
        // 媒体与页面不同源，页面的精确 UA 不应被固化为任务 UA。
        GLOBAL_UA
    } else {
        headers.page_ua()
    };
    let mut agents = head.lines().filter_map(|line| {
        let (name, value) = line.split_once(':')?;
        name.eq_ignore_ascii_case("user-agent")
            .then(|| value.trim())
    });
    let agent = agents.next();
    let replaced = matches!(headers, Headers::Replaced);
    let neutral = agent == Some(NEUTRAL_UA);
    let valid = (agent == Some(expected_ua) || (replaced && neutral))
        && agents.next().is_none()
        && !head.lines().any(|header| {
            header
                .split_once(':')
                .is_some_and(|(name, _)| name.eq_ignore_ascii_case("x-site-private"))
        })
        && !(replaced
            && line.contains("/file.bin")
            && head.lines().any(|header| {
                header
                    .split_once(':')
                    .is_some_and(|(key, _)| key.eq_ignore_ascii_case("x-captured"))
            }))
        && (!matches!(headers, Headers::Captured | Headers::Replaced)
            || !line.contains("/file.bin")
            || head.lines().any(|header| {
                header.split_once(':').is_some_and(|(key, value)| {
                    key.eq_ignore_ascii_case("x-resolved") && value.trim() == "yes"
                })
            }));
    log.lock().expect("log lock").push(Request {
        line: line.to_owned(),
        valid,
        neutral,
    });
    if !valid {
        stream
            .write_all(
                b"HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .await?;
        return stream.flush().await;
    }
    if replaced && line.contains("/file.bin") && !neutral {
        stream
            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await?;
        return stream.flush().await;
    }
    let is_head = line.starts_with("HEAD ");
    let body: &[u8] = if line.contains("/watch") {
        media_url.as_bytes()
    } else if line.contains("/file.bin") {
        FILE_BODY
    } else {
        stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await?;
        return stream.flush().await;
    };
    let status = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/octet-stream\r\nConnection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(status.as_bytes()).await?;
    if !is_head {
        stream.write_all(body).await?;
    }
    stream.flush().await
}

/// resolver：`flux.fetch` 源链接，把应答体当作媒体直链。
async fn write_plugin(dir: &std::path::Path, page_host: &str, headers: Headers) {
    tokio::fs::create_dir_all(dir).await.expect("mkdir plugin");
    let manifest = format!(
        r#"{{
      "identity": "test@egress",
      "name": "Egress Test",
      "version": "1.0.0",
      "resolvers": [{{ "match": {{ "urls": ["*://{page_host}/*"] }}, "entry": "resolve.js", "timeoutMs": 8000 }}]
    }}"#
    );
    tokio::fs::write(dir.join("manifest.json"), manifest)
        .await
        .expect("write manifest");
    let extra = match headers {
        Headers::Default | Headers::Origin => "",
        Headers::Captured => r#", extraHeaders: { "User-Agent": "   ", "X-Resolved": "yes" }"#,
        Headers::Replaced => r#", extraHeaders: { "X-Resolved": "yes" }"#,
    };
    let page_ua = headers.page_ua();
    let resumed_ua = if matches!(headers, Headers::Replaced) {
        NEUTRAL_UA
    } else {
        page_ua
    };
    let resolve_js = format!(
        r#"
       globalThis.resolve = async (ctx) => {{
         if (ctx.userAgent !== "{page_ua}" && ctx.userAgent !== "{resumed_ua}") throw new Error('wrong page context UA');
         if (/x-site-private|private-marker|other-origin-agent/i.test(JSON.stringify(ctx))) {{
           throw new Error('host-only site settings exposed to resolver');
         }}
         const r = await flux.fetch({{ url: ctx.url }});
         if (r.status !== 200) throw new Error('page status ' + r.status);
         return {{ url: r.body.trim(){extra} }};
       }};
     "#
    );
    tokio::fs::write(dir.join("resolve.js"), resolve_js)
        .await
        .expect("write resolve.js");
}

fn engine_config(work: &std::path::Path, proxy_config: ProxyConfig) -> EngineConfig {
    EngineConfig {
        max_concurrent: 4,
        speed_limit_bps: 0,
        upload_limit_bps: 0,
        default_save_dir: work.to_string_lossy().into_owned(),
        app_data_dir: work.to_string_lossy().into_owned(),
        bt_config: BtConfig::default(),
        proxy_config,
        user_agent: GLOBAL_UA.to_string(),
        data_dir_override: Some(work.to_path_buf()),
        database_url: None,
    }
}

fn manual_fields(mode: ProxyMode, port: u16) -> ProxyConfig {
    ProxyConfig {
        mode,
        proxy_type: ProxyType::Http,
        host: "127.0.0.1".to_string(),
        port,
        ..ProxyConfig::default()
    }
}

struct Run {
    work: std::path::PathBuf,
    engine: Engine,
    task_id: String,
}

/// 装插件、建任务，驱动 resolve 回流直到下载结束；返回结束时的任务行。
async fn run_task(
    tag: &str,
    page_host: &str,
    proxy_config: ProxyConfig,
    task_proxy_url: &str,
) -> (Run, fluxdown_engine::model::TaskInfo) {
    run_with_headers(
        tag,
        page_host,
        proxy_config,
        task_proxy_url,
        Headers::Default,
    )
    .await
}

async fn run_with_headers(
    tag: &str,
    page_host: &str,
    proxy_config: ProxyConfig,
    task_proxy_url: &str,
    headers: Headers,
) -> (Run, fluxdown_engine::model::TaskInfo) {
    let work = std::env::temp_dir().join(format!(
        "fluxdown-resolve-egress-{tag}-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default()
    ));
    tokio::fs::create_dir_all(&work).await.expect("mkdir work");
    let plugin_src = work.join("plugin_src");
    write_plugin(&plugin_src, page_host, headers).await;
    let mut config = engine_config(&work, proxy_config);
    if matches!(headers, Headers::Replaced) {
        // 捕获值被拒后先用全局 UA；清空它才会走到中性 UA。
        config.user_agent.clear();
    }
    let mut engine = Engine::new(config, Arc::new(NoopSink), Arc::new(NoopSelection))
        .await
        .expect("engine");
    let pm = engine.manager.plugin_manager().expect("pm installed");
    pm.install_from_dir(&plugin_src).await.expect("install");
    if !matches!(headers, Headers::Default) {
        let domain = serde_json::json!([{
            "domain": page_host, "includeSubdomains": false, "userAgent": "Domain/7"
        }]);
        let sites = serde_json::json!([
            {
                "origin": format!("https://{page_host}"),
                "headers": {"User-Agent": "Other-Origin-Agent/1", "X-Site-Private": "private-marker-other"}
            },
            {
                "origin": format!("http://{page_host}"),
                "headers": {"User-Agent": ORIGIN_UA, "X-Site-Private": "private-marker-page"}
            }
        ]);
        engine.manager.set_site_user_agent_rules(
            fluxdown_engine::site_user_agent::Rules::parse(&domain.to_string()).expect("domain UA"),
        );
        engine.manager.set_site_request_headers(
            fluxdown_engine::site_request_headers::SiteRequestHeaders::parse(&sites.to_string())
                .expect("origin headers"),
        );
    }

    let task_id = engine
        .manager
        .create_task(NewTaskSpec {
            url: format!("http://{page_host}/watch?v=1"),
            save_dir: work.to_string_lossy().into_owned(),
            file_name: "out.bin".to_string(),
            segments: 1,
            proxy_url: task_proxy_url.to_string(),
            extra_headers: match headers {
                Headers::Default | Headers::Origin => Default::default(),
                Headers::Captured => [("uSeR-aGeNt".to_string(), CAPTURED_UA.to_string())].into(),
                Headers::Replaced => [
                    ("uSeR-aGeNt".to_string(), CAPTURED_UA.to_string()),
                    ("X-Captured".to_string(), "original".to_string()),
                ]
                .into(),
            },
            ..Default::default()
        })
        .await
        .expect("create task");
    next_finished(&mut engine, Duration::from_secs(30)).await;
    let row = engine
        .db
        .load_task_by_id(&task_id)
        .await
        .expect("load task")
        .expect("task row");
    (
        Run {
            work,
            engine,
            task_id,
        },
        row,
    )
}

async fn assert_downloaded(run: &Run, row: &fluxdown_engine::model::TaskInfo) {
    assert_eq!(row.status, 3, "task must complete: {}", row.error_message);
    let bytes = tokio::fs::read(run.work.join("out.bin"))
        .await
        .expect("read downloaded file");
    assert_eq!(bytes, FILE_BODY);
}

async fn cleanup(run: Run) {
    drop(run.engine);
    if let Err(error) = tokio::fs::remove_dir_all(&run.work).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("best-effort test directory cleanup: {error}");
    }
}

/// Auto：直连解析断在网络层 → 改经手动代理重跑；下载钉在同一代理（单路径起飞即成功，
/// 不经直连、不再换路），路由标签如实标为「直连失败转移到手动代理」。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn auto_resolve_fails_over_to_proxy_and_download_stays_on_it() {
    let page_host = "page-auto.fluxdown-test.invalid";
    let proxy = FakeProxy::start("http://media-auto.fluxdown-test.invalid/file.bin").await;
    let (run, row) = run_task(
        "auto",
        page_host,
        manual_fields(ProxyMode::Auto, proxy.port),
        "",
    )
    .await;
    assert_downloaded(&run, &row).await;
    assert_eq!(
        proxy.count("http://page-auto.fluxdown-test.invalid/watch"),
        1
    );
    assert!(proxy.count("http://media-auto.fluxdown-test.invalid/file.bin") >= 1);
    assert_eq!(
        row.auto_route, "proxy:failover:manual",
        "task {}: download must take off on the resolve's proxy",
        run.task_id
    );
    cleanup(run).await;
}

/// 站点规则：页面链接命中 custom 规则、媒体链接未命中 → 解析与下载都经规则代理
/// （解析产物视同重定向，沿用源链接出口）。全局为直连模式，若下载按媒体链接走全局
/// 出口，`.invalid` 直连必然失败。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unmatched_media_url_inherits_the_page_rule_egress() {
    let page_host = "page-rule.fluxdown-test.invalid";
    let proxy = FakeProxy::start("http://media-rule.fluxdown-test.invalid/file.bin").await;
    let rules = format!(
        r#"[{{"id":"r","match":"domain","pattern":"{page_host}","action":"custom","proxy":"{}"}}]"#,
        proxy.url()
    );
    let global = ProxyConfig {
        rules: Some(Arc::new(ProxyRuleSet::compile(
            &rules,
            &ProxyConfig::default(),
        ))),
        ..ProxyConfig::default()
    };
    let (run, row) = run_task("rule", page_host, global, "").await;
    assert_downloaded(&run, &row).await;
    assert_eq!(
        proxy.count("http://page-rule.fluxdown-test.invalid/watch"),
        1
    );
    assert!(proxy.count("http://media-rule.fluxdown-test.invalid/file.bin") >= 1);
    assert_eq!(row.auto_route, "rule:custom");
    cleanup(run).await;
}

/// 任务自带代理：插件解析的 `flux.fetch` 与下载都走任务代理（不看全局与规则）。
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn task_proxy_routes_the_resolve_and_the_download() {
    let page_host = "page-task.fluxdown-test.invalid";
    let proxy = FakeProxy::start("http://media-task.fluxdown-test.invalid/file.bin").await;
    let (run, row) = run_task("task", page_host, ProxyConfig::default(), &proxy.url()).await;
    assert_downloaded(&run, &row).await;
    assert_eq!(
        proxy.count("http://page-task.fluxdown-test.invalid/watch"),
        1
    );
    assert!(proxy.count("http://media-task.fluxdown-test.invalid/file.bin") >= 1);
    cleanup(run).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn captured_header_ua_survives_blank_resolver_ua_on_start_and_resume() {
    assert_resolver_ua_on_start_and_resume("captured-ua", Headers::Captured).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn exact_origin_ua_beats_domain_and_global_on_start_and_resume() {
    assert_resolver_ua_on_start_and_resume("origin-ua", Headers::Origin).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replaced_headers_allow_neutral_ua_after_plain_403_and_reuse_it_on_resume() {
    assert_resolver_ua_on_start_and_resume("replaced-ua", Headers::Replaced).await;
}

async fn assert_persisted_neutral_ua(run: &Run) {
    let (_, _, json) = run
        .engine
        .db
        .load_task_request_context(&run.task_id)
        .await
        .expect("load request context")
        .expect("request context");
    let headers: std::collections::HashMap<String, String> =
        serde_json::from_str(&json).expect("parse persisted headers");
    // 仅成功的 UA 写回；不把插件本次的整表替换持久化。
    assert_eq!(headers.len(), 2, "{headers:?}");
    assert!(
        headers
            .iter()
            .any(|(key, value)| key.eq_ignore_ascii_case("user-agent") && value == NEUTRAL_UA)
    );
    assert!(
        headers
            .iter()
            .any(|(key, value)| key.eq_ignore_ascii_case("x-captured") && value == "original")
    );
}

async fn assert_resolver_ua_on_start_and_resume(tag: &str, headers: Headers) {
    let page_host = "page-ua.fluxdown-test.invalid";
    let media_url = "http://media-ua.fluxdown-test.invalid/file.bin";
    let proxy = FakeProxy::with_headers(media_url, headers).await;
    let (mut run, row) = run_with_headers(
        tag,
        page_host,
        ProxyConfig::default(),
        &proxy.url(),
        headers,
    )
    .await;
    assert_downloaded(&run, &row).await;
    assert_eq!(proxy.count("/watch"), 1);
    let downloads = proxy.count(media_url);
    assert!(downloads > 0);
    if matches!(headers, Headers::Replaced) {
        assert_persisted_neutral_ua(&run).await;
        let log = proxy.log.lock().expect("log lock");
        assert!(!log[0].neutral && log[0].line.contains("/watch"));
        let mut media = log
            .iter()
            .filter(|request| request.line.contains(media_url));
        assert!(!media.next().expect("captured client UA rejected").neutral);
        // 同一轮探测可能先发 HEAD 再发 GET；成功切换之后不得再退回捕获值。
        assert!(media.any(|request| request.neutral), "no neutral retry");
        assert!(media.all(|request| request.neutral));
    }

    // 模拟直链过期，移除成品以确保恢复必须重新解析并实际下载。
    run.engine
        .db
        .update_task_status(&run.task_id, 4, "simulated expiry")
        .await
        .expect("mark task expired");
    tokio::fs::remove_file(run.work.join("out.bin"))
        .await
        .expect("remove first download");
    run.engine.manager.resume_task(&run.task_id).await;
    next_finished(&mut run.engine, Duration::from_secs(30)).await;
    let resumed = run
        .engine
        .db
        .load_task_by_id(&run.task_id)
        .await
        .expect("load resumed task")
        .expect("resumed task row");
    assert_downloaded(&run, &resumed).await;
    assert_eq!(proxy.count("/watch"), 2);
    assert!(proxy.count(media_url) > downloads);
    if matches!(headers, Headers::Replaced) {
        assert_persisted_neutral_ua(&run).await;
        let log = proxy.log.lock().expect("log lock");
        let resumed_page = log
            .iter()
            .rposition(|request| request.line.contains("/watch"))
            .expect("resume page");
        assert!(
            log[resumed_page..].iter().all(|request| request.neutral),
            "resume must reuse the persisted neutral UA for both page and media"
        );
    }
    cleanup(run).await;
}
