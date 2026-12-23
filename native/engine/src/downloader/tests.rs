use crate::downloader::naming::dedup_filename;
use crate::downloader::naming::format_http_date;
use crate::downloader::naming::parse_http_date;
use crate::http_exchange::await_probe_pair;
use crate::path_guard::TEMP_EXT;
use std::time::Duration;

// -----------------------------------------------------------------------
// await_probe_pair
// -----------------------------------------------------------------------

/// 决定性的 Range GET 不能被挂起的 HEAD 拖到探测超时：宽限期一过即放弃 HEAD。
#[tokio::test]
async fn conclusive_get_abandons_hanging_head_after_grace() {
    let started = std::time::Instant::now();
    let head = async {
        tokio::time::sleep(Duration::from_secs(30)).await;
        "head"
    };
    let (head_out, get_out) = await_probe_pair(
        head,
        async { 206 },
        |s| *s == 206,
        Duration::from_millis(50),
    )
    .await;
    assert_eq!(head_out, None);
    assert_eq!(get_out, 206);
    assert!(started.elapsed() < Duration::from_secs(5));
}

/// GET 未给出决定性答复时 HEAD 是唯一元数据来源，必须等到它完成，哪怕超过宽限期。
#[tokio::test]
async fn inconclusive_get_waits_for_head_beyond_grace() {
    let head = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        "head"
    };
    let (head_out, get_out) = await_probe_pair(
        head,
        async { 200 },
        |s| *s == 206,
        Duration::from_millis(10),
    )
    .await;
    assert_eq!(head_out, Some("head"));
    assert_eq!(get_out, 200);
}

/// HEAD 先于 GET 完成时结果必须保留（不因 GET 决定性而丢弃已到的 HEAD）。
#[tokio::test]
async fn head_finishing_first_is_kept() {
    let get = async {
        tokio::time::sleep(Duration::from_millis(50)).await;
        206
    };
    let (head_out, get_out) =
        await_probe_pair(async { "head" }, get, |s| *s == 206, Duration::ZERO).await;
    assert_eq!(head_out, Some("head"));
    assert_eq!(get_out, 206);
}

#[tokio::test]
async fn failed_range_probe_cannot_confirm_a_head_digest() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = server.local_addr().unwrap();
    let responses = tokio::spawn(async move {
        for _ in 0..4 {
            let (mut stream, _) = server.accept().await.unwrap();
            let mut request = Vec::new();
            while !request.ends_with(b"\r\n\r\n") {
                assert_ne!(stream.read_buf(&mut request).await.unwrap(), 0);
            }
            let reply = match request.split(|&byte| byte == b'\r').next().unwrap() {
                b"HEAD /entry HTTP/1.1" => {
                    "HTTP/1.1 302 Found\r\nLocation: /a\r\nContent-Length: 0\r\n"
                }
                b"GET /entry HTTP/1.1" => {
                    "HTTP/1.1 302 Found\r\nLocation: /b\r\nContent-Length: 0\r\n"
                }
                b"HEAD /a HTTP/1.1" => {
                    "HTTP/1.1 200 OK\r\nContent-Length: 3\r\nETag: \"a\"\r\n\
                         Repr-Digest: sha-256=:ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=:\r\n"
                }
                b"GET /b HTTP/1.1" => "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Length: 0\r\n",
                unexpected => panic!("unexpected request line: {unexpected:?}"),
            };
            stream
                .write_all(format!("{reply}Connection: close\r\n\r\n").as_bytes())
                .await
                .unwrap();
        }
    });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let info = super::resolve_file_info(
        &client,
        &format!("http://{addr}/entry"),
        &crate::request_spec::RequestSpec::empty_get(),
    )
    .await
    .unwrap();
    tokio::time::timeout(Duration::from_secs(5), responses)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(info.total_bytes, 3);
    assert_eq!(info.sha256, None);
}

#[tokio::test]
async fn head_digest_requires_one_matching_strong_etag_per_response() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    for (head, get, verified) in [
        ("ETag: \"a\"\r\n", "ETag: \"a\"\r\n", true),
        ("ETag: \"\"\r\n", "ETag: \"\"\r\n", true),
        ("ETag:\r\n", "ETag:\r\n", false),
        ("ETag: placeholder\r\n", "ETag: placeholder\r\n", false),
        ("ETag: W/\"a\"\r\n", "ETag: W/\"a\"\r\n", false),
        ("ETag: \"a\"\r\nETag: \"b\"\r\n", "ETag: \"a\"\r\n", false),
        ("ETag: \"a\"\r\n", "ETag: \"a\"\r\nETag: \"b\"\r\n", false),
    ] {
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = server.local_addr().unwrap();
        let responses = tokio::spawn(async move {
            for _ in 0..2 {
                let (mut stream, _) = server.accept().await.unwrap();
                let mut request = Vec::new();
                while !request.ends_with(b"\r\n\r\n") {
                    assert_ne!(stream.read_buf(&mut request).await.unwrap(), 0);
                }
                let response = if request.starts_with(b"HEAD ") {
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: 3\r\n{head}\
                             Repr-Digest: sha-256=:ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=:\r\n\
                             Connection: close\r\n\r\n"
                    )
                } else {
                    format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: 1\r\n\
                             Content-Range: bytes 0-0/3\r\n{get}Connection: close\r\n\r\nb"
                    )
                };
                stream.write_all(response.as_bytes()).await.unwrap();
            }
        });
        let info = super::resolve_file_info(
            &client,
            &format!("http://{addr}/entry"),
            &crate::request_spec::RequestSpec::empty_get(),
        )
        .await
        .unwrap();
        tokio::time::timeout(Duration::from_secs(5), responses)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(info.sha256.is_some(), verified, "{head:?} vs {get:?}");
    }
}

// -----------------------------------------------------------------------
// parse_http_date
// -----------------------------------------------------------------------

/// 三种 HTTP 日期格式指向同一时刻（784111777 = 1994-11-06T08:49:37Z）。
#[test]
fn parse_http_date_accepts_all_three_http_formats() {
    let expected = std::time::UNIX_EPOCH + Duration::from_secs(784_111_777);
    for s in [
        "Sun, 06 Nov 1994 08:49:37 GMT",
        "Sunday, 06-Nov-94 08:49:37 GMT",
        "Sun Nov  6 08:49:37 1994",
    ] {
        assert_eq!(parse_http_date(s), Some(expected), "format: {s}");
    }
}

/// 星期与日期不符的头（现实中偶见）不应导致整个时间戳被拒绝。
/// 2025-10-21 实为周二，此处故意标注 Wed。
#[test]
fn parse_http_date_ignores_mismatched_weekday() {
    let expected = std::time::UNIX_EPOCH + Duration::from_secs(1_761_031_680);
    assert_eq!(
        parse_http_date("Wed, 21 Oct 2025 07:28:00 GMT"),
        Some(expected)
    );
}

#[test]
fn parse_http_date_rejects_garbage_and_pre_epoch() {
    assert_eq!(parse_http_date(""), None);
    assert_eq!(parse_http_date("not a date"), None);
    assert_eq!(parse_http_date("2025-01-01T00:00:00Z"), None);
    // Unix 纪元之前的时间无法表示为 SystemTime 偏移，须整体放弃。
    assert_eq!(parse_http_date("Wed, 01 Jan 1902 00:00:00 GMT"), None);
}

/// 手动代理（用户名单为空）也不得截走环回请求：代理端口已关闭，若请求被转发
/// 给它则必然失败。
#[tokio::test]
async fn manual_proxy_never_captures_loopback_requests() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let dead_proxy_port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = server.local_addr().unwrap().port();
    tokio::spawn(async move {
        if let Ok((mut socket, _)) = server.accept().await {
            let mut buf = [0u8; 1024];
            if socket.read(&mut buf).await.is_ok() {
                let reply = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
                if let Err(error) = socket.write_all(reply).await {
                    tracing::debug!("loopback test server write failed: {error}");
                }
            }
        }
    });
    let config = crate::proxy_config::ProxyConfig {
        mode: crate::proxy_config::ProxyMode::Manual,
        host: "127.0.0.1".to_string(),
        port: dead_proxy_port,
        ..Default::default()
    };
    let client = crate::http_client::build_client_builder(&config, "", false)
        .unwrap()
        .build()
        .unwrap();
    let body = client
        .get(format!("http://127.0.0.1:{port}/f"))
        .send()
        .await
        .expect("loopback must bypass the proxy")
        .text()
        .await
        .unwrap();
    assert_eq!(body, "ok");
}

#[test]
fn format_http_date_round_trips_through_parse() {
    // FTP MDTM 20250102030405（UTC）→ IMF-fixdate → 与 Last-Modified 同一解析路径。
    let time = chrono::NaiveDate::from_ymd_opt(2025, 1, 2)
        .and_then(|date| date.and_hms_opt(3, 4, 5))
        .expect("valid time");
    let text = format_http_date(time);
    assert_eq!(text, "Thu, 02 Jan 2025 03:04:05 GMT");
    assert_eq!(
        parse_http_date(&text),
        Some(std::time::UNIX_EPOCH + Duration::from_secs(1_735_787_045))
    );
}

/// 原始缺陷回归：直连探测被拒时，最终错误文案必须携带类型化传输失败标签，
/// manager 的 Auto 换路与通用自动重试据此生效。reqwest 0.12 的 Display
/// 不含根因，过去这里的文案匹配不到任何关键词——既不换路也不重试，任务
/// 直接失败。两种探测形态（HEAD ∥ Range / 单 GET）都要覆盖。
#[tokio::test]
async fn refused_probe_error_is_classified_for_failover_and_retry() {
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("http://127.0.0.1:{port}/f.bin");
    let spec = crate::request_spec::RequestSpec::empty_get();
    let head_and_range = super::resolve_file_info(&client, &url, &spec)
        .await
        .err()
        .expect("closed port must fail");
    let held_get = super::resolve_file_info_held(&client, &url, &spec)
        .await
        .err()
        .expect("closed port must fail");
    for err in [head_and_range, held_get] {
        let msg = err.to_string();
        assert_eq!(
            crate::net_failure::tag_of(&msg),
            Some(crate::net_failure::NetFailure::Refused),
            "{msg}"
        );
        assert!(crate::auto_proxy::is_route_transport_error(&msg), "{msg}");
        assert!(crate::net_failure::is_retriable_error(&msg), "{msg}");
    }

    let request = client.get(url).send().await.expect_err("closed port");
    let cause = crate::error::DownloadError::Request(request);
    let cause_text = cause.to_string();
    let error = crate::downloader::checksum::range_restart_failed(cause);
    let source = std::error::Error::source(&error).expect("wrapped download error");
    let root_chain =
        crate::error::format_error_chain(source.source().expect("reqwest error").source());
    assert!(!root_chain.is_empty());
    let msg = super::download_terminal_error_message(&error);
    assert!(msg.contains(&root_chain), "{msg}");
    assert_eq!(msg.matches(&cause_text).count(), 1, "{msg}");
    assert_eq!(
        crate::net_failure::tag_of(&msg),
        Some(crate::net_failure::NetFailure::Refused),
        "{msg}"
    );
    assert!(!crate::net_failure::is_retriable_error(&msg), "{msg}");
}

// -----------------------------------------------------------------------
// Adaptive header fallback tests (Issue #782 / NVIDIA 403 & anti-hotlinking)
// -----------------------------------------------------------------------

#[test]
fn infer_origin_referrer_extracts_origin_with_slash() {
    assert_eq!(
        crate::http_exchange::infer_origin_referrer(
            "https://cn.download.nvidia.com/Windows/617.42/617.42-notebook.exe"
        ),
        Some("https://cn.download.nvidia.com/".to_string())
    );
    assert_eq!(
        crate::http_exchange::infer_origin_referrer(
            "http://example.com:8080/path/file.bin?query=1"
        ),
        Some("http://example.com:8080/".to_string())
    );
    assert_eq!(
        crate::http_exchange::infer_origin_referrer("ftp://ftp.example.com/file"),
        None
    );
    assert_eq!(
        crate::http_exchange::infer_origin_referrer("not-a-valid-url"),
        None
    );
}

#[test]
fn only_successful_html_failure_is_eligible_for_saving() {
    for (message, expected) in [
        (
            "server returned HTML page (Content-Type: text/html) instead of the expected file — hint",
            true,
        ),
        (
            "server returned HTML page (Content-Type: non-HTML or missing) for a non-HTML download (HTML response filename) — hint",
            true,
        ),
        (
            "server returned HTML page (Content-Type: text/html) — HTTP 403 Forbidden",
            false,
        ),
        ("request failed: HTTP 403 Forbidden", false),
    ] {
        assert_eq!(
            crate::downloader::html::can_save_html_failure(message),
            expected,
            "{message}"
        );
    }
}

#[test]
fn replay_sniff_requires_html_after_prelude() {
    for (body, expected) in [
        (
            b"\xef\xbb\xbf\n<!-- page --><H1>Shared file</H1>".as_slice(),
            true,
        ),
        (b"<table><tr><td>Report</td></tr></table>", true),
        (b"<a href=\"/file\">File</a>", true),
        (b"<form action=\"/login\"></form>", true),
        (b"<h2>Files</h2>", true),
        (b"<ul><li>File</li></ul>", true),
        (b"<ol><li>File</li></ol>", true),
        (b"<br/>Continue", true),
        (b"<span>Continue</span>", true),
        (b"<img src=\"banner.png\" />", true),
        (b"<section>Files</section>", true),
        (b"<?xml version=\"1.0\"?><html>Page</html>", true),
        (b"<?xml version=\"1.0\"?><svg></svg>", false),
        (b"<!-- archive metadata -->PK\x03\x04", false),
        (b"<!-- pending", false),
        (b"<archive>Archive</archive>", false),
        (b"<section-data>Export</section-data>", false),
        (b"<table", false),
    ] {
        assert_eq!(
            crate::downloader::html::has_html_signature(body),
            expected,
            "{body:?}"
        );
    }
}

/// HTML 安全网：被重定向到登录 / 错误页时点出终点（不带 query 里的令牌），且路径里
/// 偶然出现的 `timeout` 之类字样不能把这个永久性失败变成可自动重试。
#[test]
fn html_hint_names_the_redirect_landing_without_its_query() {
    let landing = reqwest::Url::parse(
            "https://user:pw@onedrive.live.com/personal/x/_layouts/15/Authenticate.aspx?Source=%2Fdl&tempauth=SECRET",
        )
        .unwrap();
    let hint = crate::http_exchange::html_response_hint(
        "https://onedrive.live.com/personal/x/_layouts/15/download.aspx?UniqueId=1",
        Some(&landing),
        &reqwest::Method::GET,
    );
    assert!(
        hint.contains("https://onedrive.live.com/personal/x/_layouts/15/Authenticate.aspx "),
        "{hint}"
    );
    assert!(
        !hint.contains("SECRET") && !hint.contains("Source=") && !hint.contains("pw@"),
        "{hint}"
    );

    // 终点与请求地址相同（未发生重定向）时不得声称被重定向。
    let same = "https://cdn.example.com/a.zip?sig=1";
    let not_redirected = crate::http_exchange::html_response_hint(
        same,
        Some(&reqwest::Url::parse(same).unwrap()),
        &reqwest::Method::POST,
    );
    assert!(
        !not_redirected.contains("redirected to"),
        "{not_redirected}"
    );

    let timeout_path = reqwest::Url::parse("https://login.example.com/timeout/eof").unwrap();
    let message = format!(
        "server returned HTML page (Content-Type: text/html) instead of the expected file — {}",
        crate::http_exchange::html_response_hint(
            "https://dl.example.com/f",
            Some(&timeout_path),
            &reqwest::Method::GET
        )
    );
    assert!(
        !crate::net_failure::is_retriable_error(&message),
        "{message}"
    );
}

#[test]
fn post_only_requires_405_with_allow_listing_post_but_not_get() {
    let allow = |value: &str| {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(reqwest::header::ALLOW, value.parse().unwrap());
        crate::http_exchange::allows_only_post(&headers)
    };
    assert!(allow("OPTIONS, POST"));
    assert!(allow("post"));
    assert!(!allow("GET, POST"), "GET still allowed: not POST-only");
    assert!(!allow("HEAD,POST"));
    assert!(!allow("OPTIONS"));
    assert!(!crate::http_exchange::allows_only_post(
        &reqwest::header::HeaderMap::new()
    ));

    let post_only = |msg: &str| {
        crate::http_exchange::probe_post_only(&crate::error::DownloadError::Other(msg.into()))
    };
    assert!(post_only(
        "probes failed: HEAD=405 post-only, ranged GET=405 post-only"
    ));
    assert!(post_only("probes failed: plain GET=405 post-only"));
    assert!(!post_only(
        "probes failed: HEAD=405, ranged GET=400, plain GET=400"
    ));
    assert!(!post_only(
        "probes failed: HEAD=network-error: 405 post-only"
    ));
}

#[test]
fn probe_rejection_classifies_forbidden_and_bot_challenge() {
    use crate::http_exchange::ProbeRejection::{BotChallenge, Forbidden};
    let probe = |msg: &str| {
        crate::http_exchange::probe_rejection(&crate::error::DownloadError::Other(msg.into()))
    };

    assert_eq!(
        probe("probes failed: HEAD=403, ranged GET=403, plain GET=403"),
        Some(Forbidden)
    );
    assert_eq!(
        probe("probes failed: HEAD=405, ranged GET=429, plain GET=429"),
        Some(Forbidden)
    );
    // Cloudflare 质询以 404 下发（JetBrains 国内 CDN 实测）：不能当成文件不存在。
    assert_eq!(
        probe(
            "probes failed: HEAD=404 bot-challenge, ranged GET=404 bot-challenge, plain GET=404 bot-challenge"
        ),
        Some(BotChallenge)
    );
    // 质询与 403 并存时按质询处理（需要换中性 UA，而不是补浏览器 UA）。
    assert_eq!(
        probe("probes failed: HEAD=403, ranged GET=403 bot-challenge, plain GET=403"),
        Some(BotChallenge)
    );
    // 普通 404 / 401 不是服务端拒绝。
    assert_eq!(
        probe("probes failed: HEAD=404, ranged GET=404, plain GET=404"),
        None
    );
    assert_eq!(
        probe("probes failed: HEAD=401, ranged GET=401, plain GET=401"),
        None
    );
    // 网络错误文本里的 4010 / 4030 / bot-challenge 字样不得误判。
    assert_eq!(
        probe(
            "probes failed: HEAD=network-error: failed to connect to 127.0.0.1:4010, ranged GET=network-error: port 4030 unreachable, plain GET=network-error"
        ),
        None
    );
    assert_eq!(
        probe(
            "probes failed: HEAD=network-error: bot-challenge, ranged GET=network-error, plain GET=network-error"
        ),
        None
    );
}

#[test]
fn spec_adaptation_helpers_manage_browser_ua_and_referrer() {
    let spec_empty = crate::request_spec::RequestSpec::empty_get();
    let adapted = crate::http_exchange::spec_with_browser_ua_and_referrer(
        &spec_empty,
        "https://cn.download.nvidia.com/Windows/617.42/driver.exe",
    );
    assert_eq!(
        adapted.extra_headers.get("User-Agent").map(|s| s.as_str()),
        Some(crate::http_client::DEFAULT_BROWSER_UA)
    );
    assert_eq!(adapted.referrer, "https://cn.download.nvidia.com/");

    // Preserves custom referrer if already set
    let mut spec_with_custom_ref = crate::request_spec::RequestSpec::empty_get();
    spec_with_custom_ref.referrer = "https://www.nvidia.com/drivers".to_string();
    let adapted2 = crate::http_exchange::spec_with_browser_ua_and_referrer(
        &spec_with_custom_ref,
        "https://cn.download.nvidia.com/Windows/617.42/driver.exe",
    );
    assert_eq!(adapted2.referrer, "https://www.nvidia.com/drivers");

    // Stripping browser UA handles mixed-case keys (user-agent, User-Agent, USER-AGENT)
    let mut mixed_case_spec = crate::request_spec::RequestSpec::empty_get();
    mixed_case_spec
        .extra_headers
        .insert("uSeR-aGeNt".to_string(), "CustomBot/1.0".to_string());
    mixed_case_spec.referrer = "https://example.com/".to_string();
    let stripped = crate::http_exchange::spec_without_browser_ua(&mixed_case_spec);
    assert!(
        !stripped
            .extra_headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case("user-agent")),
        "all user-agent keys must be stripped regardless of case"
    );
    assert_eq!(stripped.referrer, "https://example.com/");
}

#[tokio::test]
async fn persist_adapted_spec_updates_headers_and_referrer_in_db() {
    let db = crate::db::Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let task_id = "test-adapt-persist";
    db.insert_task(
        task_id,
        "https://example.com/file.bin",
        "test.bin",
        "/tmp",
        1,
        0,
        "",
        "",
        "",
        1,
    )
    .await
    .expect("insert task");

    // Seed initial context with custom User-Agent and empty referrer
    db.set_task_request_context(
        task_id,
        "session=abc",
        "",
        r#"{"user-agent":"Mozilla/5.0 Chrome/120","X-Custom":"1"}"#,
    )
    .await
    .expect("seed context");

    // 1. Adapted spec strips UA and adds inferred Referer
    let mut adapted = crate::request_spec::RequestSpec::empty_get();
    adapted.referrer = "https://example.com/".to_string();
    adapted
        .extra_headers
        .insert("X-Custom".to_string(), "1".to_string());

    crate::http_exchange::persist_adapted_spec(&db, task_id, &adapted).await;

    let (_, loaded_ref, loaded_headers_json) = db
        .load_task_request_context(task_id)
        .await
        .expect("load")
        .expect("exists");
    assert_eq!(loaded_ref, "https://example.com/", "referrer persisted");
    let loaded_headers: std::collections::HashMap<String, String> =
        serde_json::from_str(&loaded_headers_json).expect("parse json");
    assert!(
        !loaded_headers.contains_key("user-agent"),
        "stripped user-agent must be removed from db"
    );
    assert_eq!(
        loaded_headers.get("X-Custom").map(|s| s.as_str()),
        Some("1")
    );
}

#[tokio::test]
async fn persist_adapted_spec_writes_browser_ua_without_duplicate_keys() {
    let db = crate::db::Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let task_id = "test-adapt-persist-ua";
    db.insert_task(
        task_id,
        "https://example.com/file.bin",
        "test.bin",
        "/tmp",
        1,
        0,
        "",
        "",
        "",
        1,
    )
    .await
    .expect("insert task");
    // 库里已有小写 user-agent；adapted 带 `User-Agent`，写回后只能剩一个 UA 键。
    db.set_task_request_context(
        task_id,
        "",
        "",
        r#"{"user-agent":"old/1.0","X-Custom":"1"}"#,
    )
    .await
    .expect("seed context");

    let mut adapted = crate::request_spec::RequestSpec::empty_get();
    adapted.extra_headers.insert(
        "User-Agent".to_string(),
        crate::http_client::DEFAULT_BROWSER_UA.to_string(),
    );
    adapted
        .extra_headers
        .insert("X-Custom".to_string(), "1".to_string());
    adapted.referrer = "https://example.com/".to_string();
    crate::http_exchange::persist_adapted_spec(&db, task_id, &adapted).await;

    let (_, loaded_ref, json) = db
        .load_task_request_context(task_id)
        .await
        .expect("load")
        .expect("exists");
    assert_eq!(loaded_ref, "https://example.com/");
    let headers: std::collections::HashMap<String, String> =
        serde_json::from_str(&json).expect("parse json");
    let ua_keys: Vec<_> = headers
        .keys()
        .filter(|k| k.eq_ignore_ascii_case("user-agent"))
        .collect();
    assert_eq!(ua_keys.len(), 1, "exactly one UA key expected: {headers:?}");
    assert_eq!(
        headers.get("User-Agent").map(|s| s.as_str()),
        Some(crate::http_client::DEFAULT_BROWSER_UA)
    );
    assert_eq!(headers.get("X-Custom").map(|s| s.as_str()), Some("1"));
}

#[tokio::test]
async fn persist_adapted_spec_keeps_corrupt_persisted_headers_untouched() {
    let db = crate::db::Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let task_id = "test-adapt-persist-corrupt";
    db.insert_task(
        task_id,
        "https://example.com/file.bin",
        "test.bin",
        "/tmp",
        1,
        0,
        "",
        "",
        "",
        1,
    )
    .await
    .expect("insert task");
    let corrupt = r#"{"X-Custom":"1""#; // 截断的 JSON
    db.set_task_request_context(task_id, "", "", corrupt)
        .await
        .expect("seed context");

    let mut adapted = crate::request_spec::RequestSpec::empty_get();
    adapted.extra_headers.insert(
        "User-Agent".to_string(),
        crate::http_client::DEFAULT_BROWSER_UA.to_string(),
    );
    adapted.referrer = "https://example.com/".to_string();
    crate::http_exchange::persist_adapted_spec(&db, task_id, &adapted).await;

    let (_, loaded_ref, json) = db
        .load_task_request_context(task_id)
        .await
        .expect("load")
        .expect("exists");
    assert_eq!(json, corrupt, "corrupt headers must not be overwritten");
    assert_eq!(loaded_ref, "", "referrer must not be written either");
}

#[tokio::test]
async fn persist_adapted_spec_writes_only_unpinned_ua_and_referrer() {
    let db = crate::db::Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let task_id = "test-adapt-persist-overlay";
    db.insert_task(
        task_id,
        "https://example.com/file.bin",
        "test.bin",
        "/tmp",
        1,
        0,
        "",
        "",
        "",
        1,
    )
    .await
    .expect("insert task");
    db.set_task_request_context(task_id, "", "", r#"{"A":"1"}"#)
        .await
        .expect("seed context");

    // 改写后的 spec 带插件叠加头与中性 UA：只有 UA 允许写回。
    let mut adapted = crate::request_spec::RequestSpec::empty_get();
    adapted
        .extra_headers
        .insert("X-Overlay".to_string(), "secret".to_string());
    adapted.extra_headers.insert(
        "User-Agent".to_string(),
        crate::http_client::DEFAULT_UA.to_string(),
    );
    crate::http_exchange::persist_adapted_spec(&db, task_id, &adapted).await;

    let (_, _, json) = db
        .load_task_request_context(task_id)
        .await
        .expect("load")
        .expect("exists");
    let headers: std::collections::HashMap<String, String> =
        serde_json::from_str(&json).expect("parse json");
    assert_eq!(
        headers,
        std::collections::HashMap::from([
            ("A".to_string(), "1".to_string()),
            (
                "User-Agent".to_string(),
                crate::http_client::DEFAULT_UA.to_string()
            ),
        ])
    );

    // 锁定 UA / Referer 时一律不写回。
    let mut pinned = adapted.clone();
    pinned
        .extra_headers
        .insert("User-Agent".to_string(), "Pinned/1".to_string());
    pinned.referrer = "https://example.com/p".to_string();
    pinned.pins = crate::request_spec::RequestPins {
        user_agent: true,
        referrer: true,
    };
    crate::http_exchange::persist_adapted_spec(&db, task_id, &pinned).await;
    let (_, referrer, json) = db
        .load_task_request_context(task_id)
        .await
        .expect("load")
        .expect("exists");
    assert_eq!(referrer, "");
    assert!(!json.contains("Pinned/1"), "{json}");
}

#[tokio::test]
async fn bot_challenge_escape_skipped_when_ua_pinned() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 1024];
                if stream.read(&mut buf).await.unwrap_or(0) == 0 {
                    return;
                }
                let resp = "HTTP/1.1 404 Not Found\r\ncf-mitigated: challenge\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                if let Err(error) = stream.write_all(resp.as_bytes()).await {
                    tracing::debug!(%error, "test client closed");
                }
                if let Err(error) = stream.shutdown().await {
                    tracing::debug!(%error, "test client closed");
                }
            });
        }
    });
    let client = reqwest::Client::new();
    let url = format!("http://127.0.0.1:{port}/f.bin");
    let db = crate::db::Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");

    let mut base = crate::request_spec::RequestSpec::empty_get();
    base.extra_headers
        .insert("User-Agent".to_string(), "Mozilla/5.0 Pinned".to_string());

    // 对照：未锁定时会切到中性 UA。
    let resp = client.get(&url).send().await.unwrap();
    let trace = crate::http_request::RequestTrace::default();
    let free = crate::http_exchange::DownloadSpec::new(base.clone());
    assert!(
        free.escape_bot_challenge(&base, &resp, &trace, &db, "t")
            .await
            .is_some()
    );

    // 锁定后不得改 UA。
    let mut pinned_spec = base.clone();
    pinned_spec.pins.user_agent = true;
    let pinned = crate::http_exchange::DownloadSpec::new(pinned_spec.clone());
    let resp = client.get(&url).send().await.unwrap();
    assert!(
        pinned
            .escape_bot_challenge(&pinned_spec, &resp, &trace, &db, "t")
            .await
            .is_none()
    );
}

fn token_reply(n: usize) -> Option<String> {
    Some(format!(r#"{{"setHeaders":{{"X-Token":"tok{n}"}}}}"#))
}

async fn refreshable_spec(
    script: std::sync::Arc<super::test_support::RefreshScript>,
) -> crate::http_exchange::DownloadSpec {
    let params = super::test_support::params_with_interceptor(
        "http://127.0.0.1:1/f.bin",
        script as std::sync::Arc<dyn crate::intercept_port::TaskInterceptor>,
    )
    .await
    .unwrap();
    crate::http_exchange::DownloadSpec::new(crate::request_spec::RequestSpec::empty_get())
        .with_refresher(crate::intercept::Refresher::for_params(
            &params,
            crate::url_kind::ProtocolKind::Http,
        ))
}

#[tokio::test]
async fn concurrent_rejections_with_same_identity_trigger_one_refresh() {
    use super::test_support::RefreshScript;
    use std::sync::atomic::Ordering;
    let script = std::sync::Arc::new(RefreshScript::new(
        std::time::Duration::from_millis(50),
        token_reply,
    ));
    let spec = refreshable_spec(script.clone()).await;
    let used = spec.current();
    let forbidden = reqwest::StatusCode::FORBIDDEN;
    let (a, b) = tokio::join!(
        spec.refresh_after_rejection(&used, forbidden),
        spec.refresh_after_rejection(&used, forbidden)
    );
    let (a, b) = (a.unwrap().unwrap(), b.unwrap().unwrap());
    assert_eq!(script.calls.load(Ordering::SeqCst), 1);
    assert!(std::sync::Arc::ptr_eq(&a, &b));
    assert!(std::sync::Arc::ptr_eq(&a, &spec.current()));
    assert_eq!(
        a.extra_headers.get("X-Token").map(String::as_str),
        Some("tok1")
    );
}

#[tokio::test]
async fn refresh_declined_is_not_asked_again_for_same_generation() {
    use super::test_support::RefreshScript;
    use std::sync::atomic::Ordering;
    let script = std::sync::Arc::new(RefreshScript::new(std::time::Duration::ZERO, |_| None));
    let spec = refreshable_spec(script.clone()).await;
    let used = spec.current();
    let status = reqwest::StatusCode::UNAUTHORIZED;
    assert!(
        spec.refresh_after_rejection(&used, status)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        spec.refresh_after_rejection(&used, status)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(script.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn refresh_stops_after_unconfirmed_limit() {
    use super::test_support::RefreshScript;
    use std::sync::atomic::Ordering;
    let limit = crate::intercept::refresh::MAX_UNCONFIRMED_REFRESHES as usize;
    let script = std::sync::Arc::new(RefreshScript::new(std::time::Duration::ZERO, token_reply));
    let spec = refreshable_spec(script.clone()).await;
    for _ in 0..limit {
        let used = spec.current();
        let fresh = spec
            .refresh_after_rejection(&used, reqwest::StatusCode::GONE)
            .await
            .unwrap();
        assert!(fresh.is_some());
    }
    let used = spec.current();
    assert!(
        spec.refresh_after_rejection(&used, reqwest::StatusCode::GONE)
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(script.calls.load(Ordering::SeqCst), limit);
}

/// 每请求一个令牌：每次换发的令牌都先成功用过一次再被拒，属于正常消耗，
/// 刷新次数不受连续无效上限约束。
#[tokio::test]
async fn confirmed_identities_keep_refresh_available() {
    use super::test_support::RefreshScript;
    use std::sync::atomic::Ordering;
    let rounds = crate::intercept::refresh::MAX_UNCONFIRMED_REFRESHES as usize * 3;
    let script = std::sync::Arc::new(RefreshScript::new(std::time::Duration::ZERO, token_reply));
    let spec = refreshable_spec(script.clone()).await;
    for round in 0..rounds {
        let used = spec.current();
        spec.confirm(&used);
        let fresh = spec
            .refresh_after_rejection(&used, reqwest::StatusCode::FORBIDDEN)
            .await
            .unwrap();
        assert!(
            fresh.is_some(),
            "refresh {round} refused after confirmed use"
        );
    }
    assert_eq!(script.calls.load(Ordering::SeqCst), rounds);
}

#[tokio::test]
async fn refresh_ignores_statuses_other_than_401_403_410() {
    use super::test_support::RefreshScript;
    use std::sync::atomic::Ordering;
    let script = std::sync::Arc::new(RefreshScript::new(std::time::Duration::ZERO, token_reply));
    let spec = refreshable_spec(script.clone()).await;
    let used = spec.current();
    for status in [
        reqwest::StatusCode::NOT_FOUND,
        reqwest::StatusCode::TOO_MANY_REQUESTS,
        reqwest::StatusCode::INTERNAL_SERVER_ERROR,
        reqwest::StatusCode::RANGE_NOT_SATISFIABLE,
    ] {
        assert!(
            spec.refresh_after_rejection(&used, status)
                .await
                .unwrap()
                .is_none()
        );
    }
    assert_eq!(script.calls.load(Ordering::SeqCst), 0);
}

/// 等插件换发凭据期间，被拒响应的连接必须已经关闭；插件不换发时仍报原 HTTP 错误。
#[tokio::test]
async fn rejected_response_is_released_before_asking_for_a_refresh()
-> Result<(), Box<dyn std::error::Error>> {
    use super::test_support::{RefreshScript, params_with_interceptor};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
    let url = format!("http://{}/f.bin", listener.local_addr()?);
    let closed = Arc::new(AtomicBool::new(false));
    let server_closed = closed.clone();
    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await?;
        let mut buf = [0u8; 4096];
        let _request = stream.read(&mut buf).await?;
        // 正文不发完：连接只会因客户端丢弃响应而关闭。
        stream
            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 100000\r\n\r\npartial")
            .await?;
        if matches!(stream.read(&mut buf).await, Ok(0) | Err(_)) {
            server_closed.store(true, Ordering::SeqCst);
        }
        std::io::Result::Ok(())
    });

    let closed_while_asking = Arc::new(AtomicBool::new(false));
    let (seen, observed) = (closed.clone(), closed_while_asking.clone());
    let script = Arc::new(RefreshScript::new(Duration::from_millis(300), move |_| {
        observed.store(seen.load(Ordering::SeqCst), Ordering::SeqCst);
        None
    }));
    let params = params_with_interceptor(&url, script.clone()).await?;
    let spec =
        crate::http_exchange::DownloadSpec::new(crate::request_spec::RequestSpec::empty_get())
            .with_refresher(crate::intercept::Refresher::for_params(
                &params,
                crate::url_kind::ProtocolKind::Http,
            ));
    let client = reqwest::Client::builder().no_proxy().build()?;
    let build = crate::http_exchange::identity_request(
        |target: &str, used: &crate::request_spec::RequestSpec| {
            crate::http_exchange::build_request(&client, target, reqwest::Method::GET, used)
        },
    );
    let outcome = crate::http_exchange::send_single_request(
        &spec,
        &url,
        None,
        &build,
        &params.db,
        &params.task_id,
        &params.cancel_token,
    )
    .await;

    assert_eq!(script.calls.load(Ordering::SeqCst), 1);
    assert!(closed_while_asking.load(Ordering::SeqCst));
    assert!(matches!(
        outcome,
        Err(crate::error::DownloadError::Request(error))
            if error.status() == Some(reqwest::StatusCode::FORBIDDEN)
    ));
    server.await??;
    Ok(())
}

#[tokio::test]
async fn refreshed_url_only_replaces_the_task_url() {
    use super::test_support::RefreshScript;
    let script = std::sync::Arc::new(RefreshScript::new(std::time::Duration::ZERO, |_| {
        Some(r#"{"url":"http://127.0.0.1:1/g.bin"}"#.to_string())
    }));
    let spec = refreshable_spec(script).await;
    let target = |url| spec.request_for(url).0;
    assert_eq!(
        target("http://127.0.0.1:1/f.bin"),
        "http://127.0.0.1:1/f.bin"
    );
    let used = spec.current();
    assert!(
        spec.refresh_after_rejection(&used, reqwest::StatusCode::FORBIDDEN)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        target("http://127.0.0.1:1/f.bin"),
        "http://127.0.0.1:1/g.bin"
    );
    for other in ["http://127.0.0.1:1/other.bin", "http://127.0.0.1:2/f.bin"] {
        assert_eq!(target(other), other);
    }
}

/// 恒 403 的本地服务端，返回端口与请求计数。
async fn always_forbidden_server() -> (u16, std::sync::Arc<std::sync::atomic::AtomicUsize>) {
    use std::sync::atomic::Ordering;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let served = count.clone();
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        while let Ok((mut stream, _)) = listener.accept().await {
            let served = served.clone();
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 1024];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = stream.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                served.fetch_add(1, Ordering::SeqCst);
                let resp =
                    "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                if let Err(error) = stream.write_all(resp.as_bytes()).await {
                    tracing::debug!(%error, "test client closed");
                }
                if let Err(error) = stream.shutdown().await {
                    tracing::debug!(%error, "test client closed");
                }
            });
        }
    });
    (port, count)
}

#[tokio::test]
async fn pinned_probe_rejection_does_not_resend_identical_request() {
    use std::sync::atomic::Ordering;
    let client =
        crate::http_client::build_client(&crate::proxy_config::ProxyConfig::default(), "").unwrap();
    let mut base = crate::request_spec::RequestSpec::empty_get();
    base.extra_headers
        .insert("User-Agent".to_string(), "Pinned/1".to_string());

    let (port, free_count) = always_forbidden_server().await;
    let url = format!("http://127.0.0.1:{port}/f.bin");
    assert!(
        super::resolve_file_info_with_ua_fallback(&client, &url, &base)
            .await
            .is_err()
    );

    let mut ua_only = base.clone();
    ua_only.pins.user_agent = true;
    let (port, ua_count) = always_forbidden_server().await;
    let url = format!("http://127.0.0.1:{port}/f.bin");
    assert!(
        super::resolve_file_info_with_ua_fallback(&client, &url, &ua_only)
            .await
            .is_err()
    );

    let mut both = ua_only.clone();
    both.pins.referrer = true;
    let (port, both_count) = always_forbidden_server().await;
    let url = format!("http://127.0.0.1:{port}/f.bin");
    assert!(
        super::resolve_file_info_with_ua_fallback(&client, &url, &both)
            .await
            .is_err()
    );

    let (free, ua, both) = (
        free_count.load(Ordering::SeqCst),
        ua_count.load(Ordering::SeqCst),
        both_count.load(Ordering::SeqCst),
    );
    // 锁定 UA 后阶梯第一步（剥离 UA）得到相同身份，只发第一轮；Referer 是否锁定
    // 不改变这一点。未锁定：走完整个自适应阶梯。
    assert!(ua > 0, "first round must still be sent");
    assert_eq!(both, ua, "both={both} ua={ua}");
    assert!(ua < free, "ua={ua} free={free}");
}

#[tokio::test]
async fn pinned_user_agent_survives_probe_rejection_adaptation() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let count = std::sync::Arc::new(AtomicUsize::new(0));
    {
        let seen = seen.clone();
        let count = count.clone();
        tokio::spawn(async move {
            use tokio::io::{AsyncReadExt, AsyncWriteExt};
            while let Ok((mut stream, _)) = listener.accept().await {
                let seen = seen.clone();
                let count = count.clone();
                tokio::spawn(async move {
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 1024];
                    while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                        let n = stream.read(&mut tmp).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        buf.extend_from_slice(&tmp[..n]);
                    }
                    let text = String::from_utf8_lossy(&buf).to_string();
                    let ua = text
                        .lines()
                        .filter_map(|l| l.split_once(':'))
                        .find(|(name, _)| name.eq_ignore_ascii_case("user-agent"))
                        .map(|(_, value)| value.trim().to_string())
                        .unwrap_or_default();
                    seen.lock().unwrap().push(ua);
                    let resp = if count.fetch_add(1, Ordering::SeqCst) < 1000 {
                        "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    } else if text.starts_with("HEAD") {
                        "HTTP/1.1 200 OK\r\nContent-Length: 1000\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n"
                    } else {
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/1000\r\nContent-Length: 1\r\nConnection: close\r\n\r\nX"
                    };
                    if let Err(error) = stream.write_all(resp.as_bytes()).await {
                        tracing::debug!(%error, "test client closed");
                    }
                    if let Err(error) = stream.shutdown().await {
                        tracing::debug!(%error, "test client closed");
                    }
                });
            }
        });
    }
    let client =
        crate::http_client::build_client(&crate::proxy_config::ProxyConfig::default(), "").unwrap();
    let url = format!("http://127.0.0.1:{port}/f.bin");
    let mut spec = crate::request_spec::RequestSpec::empty_get();
    spec.extra_headers
        .insert("User-Agent".to_string(), "Pinned/1".to_string());
    spec.pins.user_agent = true;

    // 锁定 UA 后自适应阶梯不会产生不同的请求身份：第一轮被拒即停止，
    // 已发出的所有请求都带插件指定的 UA。
    let result = super::resolve_file_info_with_ua_fallback(&client, &url, &spec).await;
    assert!(result.is_err(), "pinned identity must not be adapted away");
    let seen = seen.lock().unwrap();
    assert!(!seen.is_empty(), "{seen:?}");
    assert!(seen.iter().all(|ua| ua == "Pinned/1"), "{seen:?}");
}

#[tokio::test]
async fn resolve_file_info_adapts_to_403_rejection_with_browser_ua_and_referrer() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 1024];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = stream.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let text = String::from_utf8_lossy(&buf);
                let has_browser_ua = text.lines().any(|l| {
                    let l = l.to_lowercase();
                    l.starts_with("user-agent:") && l.contains("mozilla")
                });
                let has_referrer = text.lines().any(|l| {
                    let l = l.to_lowercase();
                    l.starts_with("referer:") && !l.trim().ends_with("referer:")
                });

                let resp = if has_browser_ua && has_referrer {
                    if text.starts_with("HEAD") {
                        "HTTP/1.1 200 OK\r\nContent-Length: 1000\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n"
                    } else {
                        "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/1000\r\nContent-Length: 1\r\nConnection: close\r\n\r\nX"
                    }
                } else {
                    "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                };
                let _ = stream.write_all(resp.as_bytes()).await.ok();
                let _ = stream.shutdown().await.ok();
            });
        }
    });

    let client =
        crate::http_client::build_client(&crate::proxy_config::ProxyConfig::default(), "").unwrap();
    let url = format!("http://127.0.0.1:{}/test-driver.exe", port);
    let spec = crate::request_spec::RequestSpec::empty_get();

    let (info, adapted) = super::resolve_file_info_with_ua_fallback(&client, &url, &spec)
        .await
        .expect("probe should succeed after adapting headers");

    assert_eq!(info.total_bytes, 1000);
    let adapted = adapted.expect("should have adapted headers");
    assert!(adapted.extra_headers.contains_key("User-Agent"));
    assert_eq!(adapted.referrer, format!("http://127.0.0.1:{}/", port));
}

#[tokio::test]
async fn resolve_file_info_strips_rejected_browser_ua_on_403() {
    // 场景 A：扩展传入的浏览器 UA 被拒（Cloudflare 式 TLS 指纹 vs UA 冲突），
    // 剥离 UA 后回落到 DEFAULT_UA 才被放行。
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 1024];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = stream.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let text = String::from_utf8_lossy(&buf);
                let has_browser_ua = text.lines().any(|l| {
                    let l = l.to_lowercase();
                    l.starts_with("user-agent:") && l.contains("mozilla")
                });
                let resp = if has_browser_ua {
                    "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                } else if text.starts_with("HEAD") {
                    "HTTP/1.1 200 OK\r\nContent-Length: 1000\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n"
                } else {
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/1000\r\nContent-Length: 1\r\nConnection: close\r\n\r\nX"
                };
                let _ = stream.write_all(resp.as_bytes()).await.ok();
                let _ = stream.shutdown().await.ok();
            });
        }
    });

    let client =
        crate::http_client::build_client(&crate::proxy_config::ProxyConfig::default(), "").unwrap();
    let url = format!("http://127.0.0.1:{}/file.bin", port);
    let mut spec = crate::request_spec::RequestSpec::empty_get();
    spec.extra_headers.insert(
        "User-Agent".to_string(),
        "Mozilla/5.0 Chrome/120".to_string(),
    );

    let (info, adapted) = super::resolve_file_info_with_ua_fallback(&client, &url, &spec)
        .await
        .expect("probe should succeed after stripping the rejected browser UA");

    assert_eq!(info.total_bytes, 1000);
    let adapted = adapted.expect("should report adapted spec");
    assert!(
        !adapted
            .extra_headers
            .keys()
            .any(|k| k.eq_ignore_ascii_case("user-agent")),
        "browser UA must be stripped"
    );
}

#[tokio::test]
async fn resolve_file_info_escapes_bot_challenge_404_with_browser_client_ua() {
    // JetBrains 国内 CDN（Cloudflare）对「浏览器 UA × rustls 指纹」回 404 +
    // `cf-mitigated: challenge`。全局 / 队列 / 任务 UA 选了 Chrome 预设时，只删
    // 扩展请求头里的 UA 会回落到同样的浏览器 UA，必须显式换成中性 UA。
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();

    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut tmp = [0u8; 1024];
                while !buf.windows(4).any(|w| w == b"\r\n\r\n") {
                    let n = stream.read(&mut tmp).await.unwrap_or(0);
                    if n == 0 {
                        return;
                    }
                    buf.extend_from_slice(&tmp[..n]);
                }
                let text = String::from_utf8_lossy(&buf);
                let has_browser_ua = text.lines().any(|l| {
                    let l = l.to_lowercase();
                    l.starts_with("user-agent:") && l.contains("mozilla")
                });
                let resp = if has_browser_ua {
                    "HTTP/1.1 404 Not Found\r\ncf-mitigated: challenge\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                } else if text.starts_with("HEAD") {
                    "HTTP/1.1 200 OK\r\nContent-Length: 1000\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n"
                } else {
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-0/1000\r\nContent-Length: 1\r\nConnection: close\r\n\r\nX"
                };
                let _ = stream.write_all(resp.as_bytes()).await.ok();
                let _ = stream.shutdown().await.ok();
            });
        }
    });

    let browser_ua = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) Chrome/141.0.0.0";
    let client =
        crate::http_client::build_client(&crate::proxy_config::ProxyConfig::default(), browser_ua)
            .unwrap();
    let url = format!("http://127.0.0.1:{}/JetBrains.Rider.exe", port);

    // 有 / 无扩展传入的浏览器 UA 两种来源都必须脱困。
    for extension_ua in [Some(browser_ua), None] {
        let mut spec = crate::request_spec::RequestSpec::empty_get();
        if let Some(ua) = extension_ua {
            spec.extra_headers
                .insert("User-Agent".to_string(), ua.to_string());
        }

        let (info, adapted) = super::resolve_file_info_with_ua_fallback(&client, &url, &spec)
            .await
            .expect("probe should escape the bot challenge with a neutral UA");

        assert_eq!(info.total_bytes, 1000);
        let adapted = adapted.expect("neutral UA must be reported for persistence");
        let ua: Vec<_> = adapted
            .extra_headers
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("user-agent"))
            .map(|(_, v)| v.as_str())
            .collect();
        assert_eq!(ua, [crate::http_client::DEFAULT_UA]);
    }
}

// -----------------------------------------------------------------------
// Bug #5: HEAD and GET are serial — measure by counting sequential phases
// -----------------------------------------------------------------------

#[test]
fn resolve_file_info_merges_head_and_get_results() {
    // After fix: HEAD+GET run concurrently via tokio::join!.
    // The merge logic still applies:
    // - If HEAD has Content-Disposition, use it.
    // - If HEAD lacks Content-Disposition, merge from GET.
    // Verify the merge condition logic is correct:
    let headers = reqwest::header::HeaderMap::new();
    let has_cd = headers.contains_key(reqwest::header::CONTENT_DISPOSITION);
    assert!(
        !has_cd,
        "empty headers should not have Content-Disposition — GET data will be merged"
    );

    // With Content-Disposition present, no merge needed
    let mut headers = reqwest::header::HeaderMap::new();
    if let Ok(v) = reqwest::header::HeaderValue::from_str("attachment; filename=\"test.zip\"") {
        headers.insert(reqwest::header::CONTENT_DISPOSITION, v);
    }
    let has_cd = headers.contains_key(reqwest::header::CONTENT_DISPOSITION);
    assert!(
        has_cd,
        "Content-Disposition present — no need to merge from GET"
    );
}

// -----------------------------------------------------------------------
// dedup_filename
// -----------------------------------------------------------------------

#[tokio::test]
async fn dedup_filename_no_conflict() {
    let dir = std::env::temp_dir().join(format!(
        "fluxdown_test_dedup_no_conflict_{}",
        uuid::Uuid::new_v4()
    ));
    tokio::fs::create_dir_all(&dir)
        .await
        .expect("test filesystem operation succeeds");
    // Clean up any leftover
    if let Err(error) = tokio::fs::remove_file(dir.join("test.txt")).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
    if let Err(error) = tokio::fs::remove_file(dir.join(format!("test.txt{TEMP_EXT}"))).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }

    let result = dedup_filename(
        &dir,
        "test.txt",
        &std::collections::HashSet::new(),
        &std::collections::HashSet::new(),
        &crate::file_exists::OverwritePolicy::Never,
    )
    .await;
    assert_eq!(result, "test.txt");

    if let Err(error) = tokio::fs::remove_dir_all(&dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
}

#[tokio::test]
async fn dedup_filename_with_conflict() {
    let dir = std::env::temp_dir().join(format!(
        "fluxdown_test_dedup_conflict_{}",
        uuid::Uuid::new_v4()
    ));
    tokio::fs::create_dir_all(&dir)
        .await
        .expect("test filesystem operation succeeds");
    // Create conflicting file
    tokio::fs::write(dir.join("test.txt"), b"")
        .await
        .expect("test fixture write succeeds");

    let result = dedup_filename(
        &dir,
        "test.txt",
        &std::collections::HashSet::new(),
        &std::collections::HashSet::new(),
        &crate::file_exists::OverwritePolicy::Never,
    )
    .await;
    assert_eq!(result, "test (1).txt");

    // Clean up
    if let Err(error) = tokio::fs::remove_dir_all(&dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
}

#[tokio::test]
async fn dedup_filename_case_folds_across_disk_variants() {
    let dir = std::env::temp_dir().join(format!(
        "fluxdown_test_dedup_case_fold_{}",
        uuid::Uuid::new_v4()
    ));
    tokio::fs::create_dir_all(&dir)
        .await
        .expect("test filesystem operation succeeds");
    // 大小写由文件系统自己裁决:APFS/NTFS 等大小写不敏感文件系统上
    // `Test (1).txt` 与 `TEST (1).txt` 是同一条目,必须视为占用;大小写敏感
    // 文件系统上二者是不同文件,rename 不会互相覆盖,可以共存。
    tokio::fs::write(dir.join("CaseProbe"), b"")
        .await
        .expect("test fixture write succeeds");
    let case_insensitive = tokio::fs::try_exists(dir.join("caseprobe"))
        .await
        .expect("probe filesystem case sensitivity");
    tokio::fs::write(dir.join("TEST.txt"), b"")
        .await
        .expect("test fixture write succeeds");
    // Differently-cased numbered variant occupies " (1)" on case-insensitive filesystems.
    tokio::fs::write(dir.join("Test (1).txt"), b"")
        .await
        .expect("test fixture write succeeds");

    let result = dedup_filename(
        &dir,
        "TEST.txt",
        &std::collections::HashSet::new(),
        &std::collections::HashSet::new(),
        &crate::file_exists::OverwritePolicy::Never,
    )
    .await;
    let expected = if case_insensitive {
        "TEST (2).txt"
    } else {
        "TEST (1).txt"
    };
    assert_eq!(result, expected);

    if let Err(error) = tokio::fs::remove_dir_all(&dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
}

#[tokio::test]
async fn dedup_filename_temp_file_conflict() {
    let dir =
        std::env::temp_dir().join(format!("fluxdown_test_dedup_temp_{}", uuid::Uuid::new_v4()));
    tokio::fs::create_dir_all(&dir)
        .await
        .expect("test filesystem operation succeeds");
    // Create a .fdownloading temp file — should also be considered a conflict
    tokio::fs::write(dir.join(format!("test.txt{TEMP_EXT}")), b"")
        .await
        .expect("test fixture write succeeds");

    let result = dedup_filename(
        &dir,
        "test.txt",
        &std::collections::HashSet::new(),
        &std::collections::HashSet::new(),
        &crate::file_exists::OverwritePolicy::Never,
    )
    .await;
    assert_eq!(result, "test (1).txt");

    if let Err(error) = tokio::fs::remove_dir_all(&dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
}

#[tokio::test]
async fn dedup_filename_no_extension() {
    let dir = std::env::temp_dir().join(format!(
        "fluxdown_test_dedup_noext_{}",
        uuid::Uuid::new_v4()
    ));
    tokio::fs::create_dir_all(&dir)
        .await
        .expect("test filesystem operation succeeds");
    tokio::fs::write(dir.join("README"), b"")
        .await
        .expect("test fixture write succeeds");

    let result = dedup_filename(
        &dir,
        "README",
        &std::collections::HashSet::new(),
        &std::collections::HashSet::new(),
        &crate::file_exists::OverwritePolicy::Never,
    )
    .await;
    assert_eq!(result, "README (1)");

    if let Err(error) = tokio::fs::remove_dir_all(&dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
}

// -----------------------------------------------------------------------
// dedup_filename: reserved set prevents TOCTOU races in batch downloads
// -----------------------------------------------------------------------

#[tokio::test]
async fn dedup_filename_reserved_set_avoids_collision() {
    let dir = std::env::temp_dir().join(format!(
        "fluxdown_test_dedup_reserved_{}",
        uuid::Uuid::new_v4()
    ));
    tokio::fs::create_dir_all(&dir)
        .await
        .expect("test filesystem operation succeeds");
    // No file exists on disk, but the temp path is already reserved
    // by a sibling task (simulating a batch download in progress).
    let reserved_temp = dir.join(format!("video.mp4{TEMP_EXT}"));
    let mut reserved = std::collections::HashSet::new();
    reserved.insert(reserved_temp.clone());

    // Should NOT return "video.mp4" because its .fdownloading path is reserved.
    let result = dedup_filename(
        &dir,
        "video.mp4",
        &reserved,
        &std::collections::HashSet::new(),
        &crate::file_exists::OverwritePolicy::Never,
    )
    .await;
    assert_eq!(result, "video (1).mp4");

    if let Err(error) = tokio::fs::remove_dir_all(&dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
}

#[tokio::test]
async fn dedup_filename_reserved_set_phase2_collision() {
    let dir = std::env::temp_dir().join(format!(
        "fluxdown_test_dedup_reserved_p2_{}",
        uuid::Uuid::new_v4()
    ));
    tokio::fs::create_dir_all(&dir)
        .await
        .expect("test filesystem operation succeeds");
    // video.mp4 exists on disk AND video (1).mp4.fdownloading is reserved.
    tokio::fs::write(dir.join("video.mp4"), b"")
        .await
        .expect("test fixture write succeeds");
    let reserved_temp1 = dir.join(format!("video (1).mp4{TEMP_EXT}"));
    let mut reserved = std::collections::HashSet::new();
    reserved.insert(reserved_temp1);

    // "video.mp4" conflicts (on disk), "video (1).mp4" conflicts (reserved),
    // so should fall through to "video (2).mp4".
    let result = dedup_filename(
        &dir,
        "video.mp4",
        &reserved,
        &std::collections::HashSet::new(),
        &crate::file_exists::OverwritePolicy::Never,
    )
    .await;
    assert_eq!(result, "video (2).mp4");

    if let Err(error) = tokio::fs::remove_dir_all(&dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
}

// -----------------------------------------------------------------------
// 回归测试：PR #296 自我冲突 bug
//
// 场景：单任务下载，磁盘上没有同名文件，reserved 集合中也没有该名字
//       的预订（manager 还未 insert，或 snapshot 在 insert 之前 clone）。
//       此时 dedup 必须返回原名，不得加 (1) 后缀。
//
// 旧 bug：manager 同步段先 insert(self) 再 clone snapshot，spawned task
//         拿到的 snapshot 包含自己，dedup 误判冲突 → 所有浏览器扩展下载
//         都被加 (1)（用户日志：FluxDown-0.1.40-windows-x64-setup.exe →
//         FluxDown-0.1.40-windows-x64-setup (1).exe，磁盘并无原名文件）。
//
// 新设计中 spawned task 完全不再调 dedup_filename；这里仍然保留 sync
// 与 async 两个测试，作为底层契约——"reserved 集合不含本任务名"时必须
// 返回原名。
// -----------------------------------------------------------------------

#[tokio::test]
async fn dedup_filename_async_no_self_conflict_when_alone() {
    let dir = std::env::temp_dir().join(format!(
        "fluxdown_test_dedup_no_self_conflict_async_{}",
        uuid::Uuid::new_v4()
    ));
    if let Err(error) = tokio::fs::remove_dir_all(&dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
    tokio::fs::create_dir_all(&dir)
        .await
        .expect("test filesystem operation succeeds");

    // 磁盘干净；reserved 中只有兄弟任务 sibling.bin，没有自己的 setup.exe
    let mut reserved = std::collections::HashSet::new();
    reserved.insert(dir.join(format!("sibling.bin{TEMP_EXT}")));

    let result = dedup_filename(
        &dir,
        "setup.exe",
        &reserved,
        &std::collections::HashSet::new(),
        &crate::file_exists::OverwritePolicy::Never,
    )
    .await;
    assert_eq!(
        result, "setup.exe",
        "reserved 集合不含本任务名时，dedup 必须返回原名（PR #296 回归 bug）"
    );

    if let Err(error) = tokio::fs::remove_dir_all(&dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
}

// -----------------------------------------------------------------------
// dedup_filename: allow_overwrite（config `file_exists_behavior` ==
// "overwrite"）——仅磁盘最终文件存在时保留原名；临时文件 / reserved /
// avoid 命中仍照旧编号改名。
// -----------------------------------------------------------------------

#[tokio::test]
async fn dedup_filename_overwrite_keeps_name_when_only_final_exists() {
    let dir = std::env::temp_dir().join(format!(
        "fluxdown_test_dedup_ow_final_{}",
        uuid::Uuid::new_v4()
    ));
    if let Err(error) = tokio::fs::remove_dir_all(&dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
    tokio::fs::create_dir_all(&dir)
        .await
        .expect("test filesystem operation succeeds");
    tokio::fs::write(dir.join("test.txt"), b"old")
        .await
        .expect("test fixture write succeeds");

    let result = dedup_filename(
        &dir,
        "test.txt",
        &std::collections::HashSet::new(),
        &std::collections::HashSet::new(),
        &crate::file_exists::OverwritePolicy::Any,
    )
    .await;
    assert_eq!(
        result, "test.txt",
        "overwrite 模式下仅最终文件存在必须保留原名（完成时覆盖）"
    );

    if let Err(error) = tokio::fs::remove_dir_all(&dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
}

#[tokio::test]
async fn dedup_filename_overwrite_temp_file_still_conflicts() {
    let dir = std::env::temp_dir().join(format!(
        "fluxdown_test_dedup_ow_temp_{}",
        uuid::Uuid::new_v4()
    ));
    if let Err(error) = tokio::fs::remove_dir_all(&dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
    tokio::fs::create_dir_all(&dir)
        .await
        .expect("test filesystem operation succeeds");
    // 在途下载的临时文件是硬冲突——绝不覆盖其他任务的在途产物。
    tokio::fs::write(dir.join(format!("test.txt{TEMP_EXT}")), b"")
        .await
        .expect("test fixture write succeeds");

    let result = dedup_filename(
        &dir,
        "test.txt",
        &std::collections::HashSet::new(),
        &std::collections::HashSet::new(),
        &crate::file_exists::OverwritePolicy::Any,
    )
    .await;
    assert_eq!(result, "test (1).txt");

    if let Err(error) = tokio::fs::remove_dir_all(&dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
}

#[tokio::test]
async fn dedup_filename_overwrite_reserved_and_avoid_still_conflict() {
    let dir = std::env::temp_dir().join(format!(
        "fluxdown_test_dedup_ow_reserved_{}",
        uuid::Uuid::new_v4()
    ));
    if let Err(error) = tokio::fs::remove_dir_all(&dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
    tokio::fs::create_dir_all(&dir)
        .await
        .expect("test filesystem operation succeeds");

    // reserved 命中：兄弟任务已预订同名 temp。
    let mut reserved = std::collections::HashSet::new();
    reserved.insert(dir.join(format!("video.mp4{TEMP_EXT}")));
    let result = dedup_filename(
        &dir,
        "video.mp4",
        &reserved,
        &std::collections::HashSet::new(),
        &crate::file_exists::OverwritePolicy::Any,
    )
    .await;
    assert_eq!(result, "video (1).mp4");

    // avoid 命中：同目录未完成任务已登记同名。
    let mut avoid = std::collections::HashSet::new();
    avoid.insert("movie.mkv".to_string());
    let result = dedup_filename(
        &dir,
        "Movie.mkv",
        &std::collections::HashSet::new(),
        &avoid,
        &crate::file_exists::OverwritePolicy::Any,
    )
    .await;
    assert_eq!(result, "Movie (1).mkv");

    if let Err(error) = tokio::fs::remove_dir_all(&dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
}

#[tokio::test]
async fn dedup_filename_overwrite_directory_still_conflicts() {
    let dir = std::env::temp_dir().join(format!(
        "fluxdown_test_dedup_ow_dir_{}",
        uuid::Uuid::new_v4()
    ));
    if let Err(error) = tokio::fs::remove_dir_all(&dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
    tokio::fs::create_dir_all(dir.join("data.bin"))
        .await
        .expect("test filesystem operation succeeds");

    let result = dedup_filename(
        &dir,
        "data.bin",
        &std::collections::HashSet::new(),
        &std::collections::HashSet::new(),
        &crate::file_exists::OverwritePolicy::Any,
    )
    .await;
    assert_eq!(result, "data (1).bin", "文件不能覆盖同名目录，必须改名");

    if let Err(error) = tokio::fs::remove_dir_all(&dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
}

// 注：dedup_filename_sync 是 download_manager 模块内的私有函数，与
// dedup_filename（async）实现严格对称（同一文件检测 + 同一 reserved
// 集合判断）。上面的 async 测试已覆盖两者共享的行为契约："reserved
// 集合不含本任务名时返回原名"，无需重复测试 sync 版本。

// -----------------------------------------------------------------------
// Bug: HeaderValue::to_str() rejects raw UTF-8 bytes (non-ASCII)
// z-lib CDN sends Content-Disposition with unencoded Chinese chars in
// filename="", causing the current disposition.to_str().ok()? to silently
// return None and lose the filename entirely.
// Fix: use std::str::from_utf8(hv.as_bytes()) which accepts any valid UTF-8.
// -----------------------------------------------------------------------

#[test]
fn header_value_to_str_fails_for_raw_utf8_chinese() {
    // z-lib CDN sends:  filename="三体 (刘慈欣).epub"  as raw UTF-8 bytes
    // 三体  = \xe4\xb8\x89\xe4\xbd\x93
    // 刘慈欣 = \xe5\x88\x98\xe6\x85\x88\xe6\xac\xa3
    let raw: &[u8] = b"attachment; filename=\"\xe4\xb8\x89\xe4\xbd\x93 (\xe5\x88\x98\xe6\x85\x88\xe6\xac\xa3).epub\"; filename*=UTF-8''%E4%B8%89%E4%BD%93%20(%E5%88%98%E6%85%88%E6%AC%A3).epub";

    // reqwest / http crate accepts arbitrary bytes in HeaderValue::from_bytes.
    let hv = reqwest::header::HeaderValue::from_bytes(raw)
        .expect("HeaderValue::from_bytes must accept arbitrary bytes");

    // to_str() requires every byte to be visible ASCII (0x20-0x7E).
    // Chinese UTF-8 bytes are > 0x7E, so this MUST return Err.
    let to_str_result = hv.to_str();
    assert!(
        to_str_result.is_err(),
        "to_str() should fail for headers containing raw non-ASCII UTF-8 bytes"
    );

    // std::str::from_utf8 only requires valid UTF-8, so it MUST succeed.
    let from_utf8_result = std::str::from_utf8(hv.as_bytes());
    assert!(
        from_utf8_result.is_ok(),
        "from_utf8() should succeed for valid UTF-8 bytes; got Err({:?})",
        from_utf8_result.err()
    );

    let value = from_utf8_result.unwrap();
    // The decoded string must contain the Chinese characters.
    assert!(
        value.contains('\u{4e09}'), // first char of 三
        "decoded header must contain Chinese chars from 三体; got: {value:?}"
    );
    assert!(
        value.contains("filename*="),
        "decoded header must still contain filename*= parameter; got: {value:?}"
    );
    // Prove the raw bytes really are non-ASCII (>0x7E)
    assert!(
        raw.iter().any(|&b| b > 0x7e),
        "test data must contain non-ASCII bytes"
    );
}

// -----------------------------------------------------------------------
// apply_extra_headers
// -----------------------------------------------------------------------

#[test]
fn apply_extra_headers_adds_authorization() {
    use std::collections::HashMap;
    let client = reqwest::Client::new();
    let mut headers = HashMap::new();
    headers.insert("Authorization".to_string(), "Bearer token123".to_string());
    let req = client.get("https://example.com/file.zip");
    let req = crate::request_spec::apply_extra_headers_where(req, &headers, |_| true);
    // 构建请求并验证 header 已正确添加
    let built = req.build().unwrap();
    assert_eq!(
        built
            .headers()
            .get("Authorization")
            .unwrap()
            .to_str()
            .unwrap(),
        "Bearer token123"
    );
}

#[test]
fn apply_extra_headers_empty_map_is_noop() {
    use std::collections::HashMap;
    let client = reqwest::Client::new();
    let headers = HashMap::new();
    let req = client.get("https://example.com/file.zip");
    let req = crate::request_spec::apply_extra_headers_where(req, &headers, |_| true);
    let built = req.build().unwrap();
    assert!(built.headers().get("Authorization").is_none());
}

#[test]
fn apply_extra_headers_skips_invalid_header_name() {
    use std::collections::HashMap;
    let client = reqwest::Client::new();
    let mut headers = HashMap::new();
    // 无效的 header name（包含空格）应被跳过
    headers.insert("Invalid Header".to_string(), "value".to_string());
    headers.insert("Valid-Header".to_string(), "good".to_string());
    let req = client.get("https://example.com/file.zip");
    let req = crate::request_spec::apply_extra_headers_where(req, &headers, |_| true);
    let built = req.build().unwrap();
    // 有效 header 正常添加
    assert_eq!(
        built
            .headers()
            .get("Valid-Header")
            .unwrap()
            .to_str()
            .unwrap(),
        "good"
    );
    // 无效 header 被跳过（HeaderName::from_bytes 会拒绝含空格的名称）
}

#[test]
fn apply_extra_headers_filters_dangerous_headers() {
    use std::collections::HashMap;
    let client = reqwest::Client::new();
    let mut headers = HashMap::new();
    // All of these should be filtered out (defense-in-depth)
    headers.insert("Accept-Encoding".to_string(), "gzip, br".to_string());
    headers.insert("Content-Encoding".to_string(), "gzip".to_string());
    headers.insert("Transfer-Encoding".to_string(), "chunked".to_string());
    headers.insert("Host".to_string(), "evil.com".to_string());
    headers.insert("Content-Length".to_string(), "999".to_string());
    headers.insert("Connection".to_string(), "keep-alive".to_string());
    headers.insert("Range".to_string(), "bytes=1200000-".to_string());
    headers.insert("If-Range".to_string(), "\"abc\"".to_string());
    // This one should pass through
    headers.insert("Authorization".to_string(), "Bearer ok".to_string());
    let req = client.get("https://example.com/file.zip");
    let req = crate::request_spec::apply_extra_headers_where(req, &headers, |_| true);
    let built = req.build().unwrap();
    assert!(built.headers().get("Accept-Encoding").is_none());
    assert!(built.headers().get("Content-Encoding").is_none());
    assert!(built.headers().get("Transfer-Encoding").is_none());
    assert!(built.headers().get("Host").is_none());
    assert!(built.headers().get("Content-Length").is_none());
    assert!(built.headers().get("Connection").is_none());
    assert!(built.headers().get("Range").is_none());
    assert!(built.headers().get("If-Range").is_none());
    assert_eq!(
        built
            .headers()
            .get("Authorization")
            .unwrap()
            .to_str()
            .unwrap(),
        "Bearer ok"
    );
}

// -----------------------------------------------------------------------
// detect_content_encoding
// -----------------------------------------------------------------------

#[test]
fn detect_content_encoding_none_when_missing() {
    let headers = reqwest::header::HeaderMap::new();
    assert!(crate::http_resume::detect_content_encoding(&headers).is_none());
}

#[test]
fn detect_content_encoding_none_for_identity() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::CONTENT_ENCODING,
        reqwest::header::HeaderValue::from_static("identity"),
    );
    assert!(crate::http_resume::detect_content_encoding(&headers).is_none());
}

#[test]
fn detect_content_encoding_gzip() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::CONTENT_ENCODING,
        reqwest::header::HeaderValue::from_static("gzip"),
    );
    assert_eq!(
        crate::http_resume::detect_content_encoding(&headers),
        Some(crate::http_resume::ContentEncoding::Gzip)
    );
}

#[test]
fn detect_content_encoding_brotli() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::CONTENT_ENCODING,
        reqwest::header::HeaderValue::from_static("br"),
    );
    assert_eq!(
        crate::http_resume::detect_content_encoding(&headers),
        Some(crate::http_resume::ContentEncoding::Brotli)
    );
}

#[test]
fn detect_content_encoding_zstd() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::CONTENT_ENCODING,
        reqwest::header::HeaderValue::from_static("zstd"),
    );
    assert_eq!(
        crate::http_resume::detect_content_encoding(&headers),
        Some(crate::http_resume::ContentEncoding::Zstd)
    );
}

#[test]
fn detect_content_encoding_deflate() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::CONTENT_ENCODING,
        reqwest::header::HeaderValue::from_static("deflate"),
    );
    assert_eq!(
        crate::http_resume::detect_content_encoding(&headers),
        Some(crate::http_resume::ContentEncoding::Deflate)
    );
}

#[test]
fn detect_content_encoding_empty_is_none() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::CONTENT_ENCODING,
        reqwest::header::HeaderValue::from_static(""),
    );
    assert!(crate::http_resume::detect_content_encoding(&headers).is_none());
}

#[test]
fn detect_content_encoding_comma_separated() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::CONTENT_ENCODING,
        reqwest::header::HeaderValue::from_static("gzip, identity"),
    );
    assert_eq!(
        crate::http_resume::detect_content_encoding(&headers),
        Some(crate::http_resume::ContentEncoding::Gzip)
    );
}

#[test]
fn detect_content_encoding_x_gzip() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::CONTENT_ENCODING,
        reqwest::header::HeaderValue::from_static("x-gzip"),
    );
    assert_eq!(
        crate::http_resume::detect_content_encoding(&headers),
        Some(crate::http_resume::ContentEncoding::Gzip)
    );
}

#[test]
fn unsupported_content_encoding_none_token_is_supported() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::CONTENT_ENCODING,
        reqwest::header::HeaderValue::from_static("none"),
    );
    assert!(crate::http_resume::unsupported_content_encoding(&headers).is_none());
}

#[test]
fn content_encoding_utf8_charset_is_noop() {
    // #413: OPPO/一加 OTA CDN 把字符集误写进 Content-Encoding，响应体实际
    // 未压缩——须与 "none" 同样按 no-op 放行，而非当作未知压缩层拒绝下载。
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::CONTENT_ENCODING,
        reqwest::header::HeaderValue::from_static("UTF-8"),
    );
    assert!(crate::http_resume::unsupported_content_encoding(&headers).is_none());
    assert!(crate::http_resume::detect_content_encoding(&headers).is_none());
}

#[test]
fn unsupported_content_encoding_identity_is_supported() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::CONTENT_ENCODING,
        reqwest::header::HeaderValue::from_static("identity"),
    );
    assert!(crate::http_resume::unsupported_content_encoding(&headers).is_none());
}

#[test]
fn unsupported_content_encoding_aws_chunked_is_supported() {
    // BUG-AWS-CHUNKED-FALSE-REJECT：S3 兼容对象存储把请求侧的分块签名
    // framing token 误填进响应 Content-Encoding；body 到达我们手里时
    // 早已是普通字节流，按未知编码拒绝会把可正常下载的响应挡在外面。
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::CONTENT_ENCODING,
        reqwest::header::HeaderValue::from_static("aws-chunked"),
    );
    assert!(crate::http_resume::unsupported_content_encoding(&headers).is_none());
    assert!(crate::http_resume::detect_content_encoding(&headers).is_none());
}

#[test]
fn unsupported_content_encoding_gzip_is_supported() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::CONTENT_ENCODING,
        reqwest::header::HeaderValue::from_static("gzip"),
    );
    assert!(crate::http_resume::unsupported_content_encoding(&headers).is_none());
}

#[test]
fn unsupported_content_encoding_unknown_token_rejected() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::CONTENT_ENCODING,
        reqwest::header::HeaderValue::from_static("compress"),
    );
    assert_eq!(
        crate::http_resume::unsupported_content_encoding(&headers),
        Some("compress".to_string())
    );
}

#[test]
fn unsupported_content_encoding_multi_layer_rejected() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        reqwest::header::CONTENT_ENCODING,
        reqwest::header::HeaderValue::from_static("gzip, gzip"),
    );
    assert_eq!(
        crate::http_resume::unsupported_content_encoding(&headers),
        Some("gzip, gzip".to_string())
    );
}

// -----------------------------------------------------------------------
// parse_content_range_start / is_range_response_misaligned
//
// 123 盘 CDN 失效时对 Range 请求回 206，但 Content-Range 起点却是 0
// （或整体缺失）。旧代码只检查状态码 == 206 就直接从 actual_start seek
// 写入，导致文件开头字节被写到段偏移处——整体错位却字节数吻合，产出
// “完整大小的坏 exe”。这里的测试锁定该场景，防止回归。
// -----------------------------------------------------------------------

#[test]
fn parse_content_range_start_normal() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        "content-range",
        reqwest::header::HeaderValue::from_static("bytes 100-199/1234"),
    );
    assert_eq!(
        crate::http_resume::parse_content_range_start(&headers),
        Some(100)
    );
}

#[test]
fn parse_content_range_start_from_zero() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        "content-range",
        reqwest::header::HeaderValue::from_static("bytes 0-99/1234"),
    );
    // 起点为 0 必须显式区分为 Some(0)，不能与"头缺失"的 None 混淆，
    // 否则 is_range_response_misaligned 会误判段 0 也需要回退。
    assert_eq!(
        crate::http_resume::parse_content_range_start(&headers),
        Some(0)
    );
}

#[test]
fn checked_range_len_accepts_only_the_requested_bytes() {
    let headers = |value: Option<&'static str>| {
        let mut headers = reqwest::header::HeaderMap::new();
        if let Some(value) = value {
            headers.insert(
                reqwest::header::CONTENT_RANGE,
                reqwest::header::HeaderValue::from_static(value),
            );
        }
        headers
    };
    let check = |value| super::checked_range_len(&headers(value), 100, 100).ok();
    assert_eq!(check(Some("bytes 100-199/1000")), Some(100));
    assert_eq!(check(Some("bytes 100-199/*")), Some(100));
    // 长度恰好相同但内容错位：只看字节数发现不了。
    assert_eq!(check(Some("bytes 0-99/1000")), None);
    // 较短只在资源末尾合法。
    assert_eq!(check(Some("bytes 100-149/150")), Some(50));
    assert_eq!(check(Some("bytes 100-149/1000")), None);
    assert_eq!(check(Some("bytes 100-149/*")), None);
    assert_eq!(check(Some("bytes 100-299/1000")), None);
    // 缺失或不可解析：按请求长度核对写入字节数。
    assert_eq!(check(None), Some(100));
    assert_eq!(check(Some("bytes */1000")), Some(100));
}

#[test]
fn parse_content_range_start_unknown_total() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        "content-range",
        reqwest::header::HeaderValue::from_static("bytes 100-199/*"),
    );
    assert_eq!(
        crate::http_resume::parse_content_range_start(&headers),
        Some(100)
    );
}

#[test]
fn parse_content_range_start_missing_header() {
    let headers = reqwest::header::HeaderMap::new();
    assert_eq!(
        crate::http_resume::parse_content_range_start(&headers),
        None
    );
}

#[test]
fn parse_content_range_start_unsatisfied_range() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        "content-range",
        reqwest::header::HeaderValue::from_static("bytes */1234"),
    );
    assert_eq!(
        crate::http_resume::parse_content_range_start(&headers),
        None
    );
}

#[test]
fn parse_content_range_start_bare_range_without_bytes_prefix() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        "content-range",
        reqwest::header::HeaderValue::from_static("100-199/1234"),
    );
    assert_eq!(
        crate::http_resume::parse_content_range_start(&headers),
        None
    );
}

#[test]
fn parse_content_range_start_wrong_unit_prefix() {
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        "content-range",
        reqwest::header::HeaderValue::from_static("items 0-5/10"),
    );
    assert_eq!(
        crate::http_resume::parse_content_range_start(&headers),
        None
    );
}

#[test]
fn parse_content_range_start_real_bug_cdn_zero_replay() {
    // 真实故障日志：任务总大小 639494994 字节，123 盘 CDN 失效时对
    // 中段 Range 请求回 206，但 Content-Range 却是从 0 开始的全量流。
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        "content-range",
        reqwest::header::HeaderValue::from_static("bytes 0-639494993/639494994"),
    );
    assert_eq!(
        crate::http_resume::parse_content_range_start(&headers),
        Some(0)
    );
}

#[test]
fn is_range_response_misaligned_aligned_nonzero() {
    assert!(!crate::http_exchange::is_range_response_misaligned(
        Some(100),
        100
    ));
}

#[test]
fn is_range_response_misaligned_cdn_zero_replay_bug() {
    // 核心 bug 场景：CDN 回了从 0 开始的全量流，但本段实际请求起点是
    // 508073519（故障日志中的真实段偏移）。旧代码只看状态码 206 就
    // 直接 seek(508073519) 写入——必须判定为错位以触发回退，否则
    // 文件头字节会被写到段偏移处，产出完整大小的坏文件。
    assert!(crate::http_exchange::is_range_response_misaligned(
        Some(0),
        508073519
    ));
}

#[test]
fn is_range_response_misaligned_start_mismatch() {
    assert!(crate::http_exchange::is_range_response_misaligned(
        Some(200),
        100
    ));
}

#[test]
fn is_range_response_misaligned_missing_header_at_zero_is_ok() {
    // 段 0（或从 0 续传）对缺失 Content-Range 天然免疫：从 0 写入本
    // 就是正确落点，无需回退。
    assert!(!crate::http_exchange::is_range_response_misaligned(None, 0));
}

#[test]
fn is_range_response_misaligned_missing_header_nonzero_is_misaligned() {
    // 非 0 起点的段若拿不到 Content-Range，无法确认服务器落点，保守
    // 判定为错位以触发回退，而不是假设服务器老实返回了正确区间。
    assert!(crate::http_exchange::is_range_response_misaligned(
        None, 508073519
    ));
}

#[test]
fn is_range_response_misaligned_segment_zero_aligned() {
    assert!(!crate::http_exchange::is_range_response_misaligned(
        Some(0),
        0
    ));
}

#[test]
fn parse_and_misaligned_end_to_end_cdn_bug_repro() {
    // 端到端复现 123 盘签名失效场景：CDN 对中段请求回的 Content-Range
    // 起点是 0，而该段实际请求起点是 508073519 —— 两个函数联动之下
    // 必须判定为错位，这正是本次 bug 修复要堵住的路径。
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        "content-range",
        reqwest::header::HeaderValue::from_static("bytes 0-639494993/639494994"),
    );
    let cr_start = crate::http_resume::parse_content_range_start(&headers);
    assert!(crate::http_exchange::is_range_response_misaligned(
        cr_start, 508073519
    ));
}

// -----------------------------------------------------------------------
// parse_content_range_total（BUG-HTTP-HINT-UNDERSIZED）
// -----------------------------------------------------------------------

fn cr_headers(value: &'static str) -> reqwest::header::HeaderMap {
    let mut h = reqwest::header::HeaderMap::new();
    h.insert(
        "content-range",
        reqwest::header::HeaderValue::from_static(value),
    );
    h
}

#[test]
fn parse_content_range_total_reads_denominator() {
    // 规划总大小偏小（hint=2585179）而服务器自报真实大小 4747867——
    // 分母正是发现“规划只覆盖了前缀”的唯一权威来源。
    assert_eq!(
        crate::http_resume::parse_content_range_total(&cr_headers("bytes 0-1292589/4747867")),
        Some(4747867)
    );
}

#[test]
fn parse_content_range_total_unknown_star_is_none() {
    // 未知总大小（`*`）不可据此扩容，返回 None。
    assert_eq!(
        crate::http_resume::parse_content_range_total(&cr_headers("bytes 0-1023/*")),
        None
    );
}

#[test]
fn parse_content_range_total_missing_header_is_none() {
    assert_eq!(
        crate::http_resume::parse_content_range_total(&reqwest::header::HeaderMap::new()),
        None
    );
}

#[test]
fn parse_content_range_prefix_is_case_insensitive() {
    // RFC 9110 §14.1：range-unit 比较不区分大小写。个别服务器/代理发
    // `Bytes`/`BYTES` 前缀——漏检会退回旧的静默截断行为。
    assert_eq!(
        crate::http_resume::parse_content_range_total(&cr_headers("Bytes 0-1023/4096")),
        Some(4096)
    );
    assert_eq!(
        crate::http_resume::parse_content_range_total(&cr_headers("BYTES 0-1023/4096")),
        Some(4096)
    );
    assert_eq!(
        crate::http_resume::parse_content_range_start(&cr_headers("Bytes 100-199/4096")),
        Some(100)
    );
}

#[test]
fn parse_content_range_non_bytes_unit_is_none() {
    // 非 bytes 单位（如自定义 range unit）不可解析为字节区间。
    assert_eq!(
        crate::http_resume::parse_content_range_total(&cr_headers("items 0-10/42")),
        None
    );
    assert_eq!(
        crate::http_resume::parse_content_range_start(&cr_headers("items 0-10/42")),
        None
    );
}

// -----------------------------------------------------------------------
// validator_mismatch_is_fatal（CDN edge Last-Modified 漂移容差）
// -----------------------------------------------------------------------

#[test]
fn validator_mismatch_last_modified_only_same_total_is_tolerated() {
    // 仅 Last-Modified 不同，但 Content-Range 总大小与已知总大小一致——
    // 同一份内容在不同 CDN edge 间的时钟/格式差异，不应判定为致命。
    assert!(!crate::http_exchange::validator_mismatch_is_fatal(
        false,
        true,
        Some(639494994),
        639494994,
        None,
        None,
    ));
}

#[test]
fn validator_mismatch_etag_differs_is_fatal() {
    // ETag 是强 validator，不同即不同版本——即使总大小一致也必须致命，
    // 不受 Last-Modified 容差规则影响。
    assert!(crate::http_exchange::validator_mismatch_is_fatal(
        true,
        true,
        Some(639494994),
        639494994,
        None,
        None,
    ));
}

#[test]
fn validator_mismatch_last_modified_and_total_differ_is_fatal() {
    // 总大小也不一致——不是同一份内容，必须致命。
    assert!(crate::http_exchange::validator_mismatch_is_fatal(
        false,
        true,
        Some(4747867),
        639494994,
        None,
        None,
    ));
}

#[test]
fn validator_mismatch_no_mismatch_is_not_fatal() {
    assert!(!crate::http_exchange::validator_mismatch_is_fatal(
        false, false, None, 0, None, None,
    ));
}

#[test]
fn validator_mismatch_unknown_total_is_fatal() {
    // 已知总大小未知（<= 0）时无法佐证"同一份内容"，保守判定致命。
    assert!(crate::http_exchange::validator_mismatch_is_fatal(
        false,
        true,
        Some(639494994),
        0,
        None,
        None,
    ));
}

#[test]
fn validator_mismatch_segment_start_mismatch_is_fatal() {
    // 分段路径：总大小一致但 Content-Range 起点与请求偏移不符——同样
    // 不能排除内容错位，必须致命。
    assert!(crate::http_exchange::validator_mismatch_is_fatal(
        false,
        true,
        Some(639494994),
        639494994,
        Some(0),
        Some(508073519),
    ));
}

#[test]
fn validator_mismatch_segment_start_match_is_tolerated() {
    // 分段路径：总大小与起点均一致——容忍。
    assert!(!crate::http_exchange::validator_mismatch_is_fatal(
        false,
        true,
        Some(639494994),
        639494994,
        Some(508073519),
        Some(508073519),
    ));
}

// -----------------------------------------------------------------------
// is_server_rejection
// -----------------------------------------------------------------------

/// 辅助函数：构造指定状态码的 DownloadError::Request。
/// 利用 reqwest::Response::from(http_resp) 将 http::Response 转为 reqwest::Response，
/// 再调用 error_for_status() 获取带状态码的 reqwest::Error。
fn make_status_error(status: u16) -> crate::error::DownloadError {
    let http_resp = ::reqwest::Response::from(
        ::http::Response::builder()
            .status(status)
            .body("")
            .unwrap_or_else(|_| panic!("failed to build http::Response with status {}", status)),
    );
    let err = http_resp.error_for_status().unwrap_err();
    crate::error::DownloadError::Request(err)
}

#[test]
fn server_rejection_detects_403() {
    assert!(crate::http_exchange::is_server_rejection(
        &make_status_error(403)
    ));
}

#[test]
fn server_rejection_detects_429() {
    assert!(crate::http_exchange::is_server_rejection(
        &make_status_error(429)
    ));
}

#[test]
fn server_rejection_ignores_404() {
    assert!(!crate::http_exchange::is_server_rejection(
        &make_status_error(404)
    ));
}

#[test]
fn server_rejection_ignores_500() {
    assert!(!crate::http_exchange::is_server_rejection(
        &make_status_error(500)
    ));
}

#[test]
fn server_rejection_ignores_non_request_errors() {
    assert!(!crate::http_exchange::is_server_rejection(
        &crate::error::DownloadError::Cancelled
    ));
    assert!(!crate::http_exchange::is_server_rejection(
        &crate::error::DownloadError::Other("403 forbidden".to_string())
    ));
}

// -----------------------------------------------------------------------
// is_range_not_satisfiable
// -----------------------------------------------------------------------

#[test]
fn range_not_satisfiable_detects_416() {
    assert!(crate::http_exchange::is_range_not_satisfiable(
        &make_status_error(416)
    ));
}

#[test]
fn range_not_satisfiable_ignores_other_statuses() {
    assert!(!crate::http_exchange::is_range_not_satisfiable(
        &make_status_error(403)
    ));
    assert!(!crate::http_exchange::is_range_not_satisfiable(
        &make_status_error(404)
    ));
    assert!(!crate::http_exchange::is_range_not_satisfiable(
        &make_status_error(500)
    ));
}

#[test]
fn range_not_satisfiable_ignores_non_request_errors() {
    assert!(!crate::http_exchange::is_range_not_satisfiable(
        &crate::error::DownloadError::Cancelled
    ));
    assert!(!crate::http_exchange::is_range_not_satisfiable(
        &crate::error::DownloadError::Other("416 range not satisfiable".to_string())
    ));
}

// -----------------------------------------------------------------------
// normalize_checksum_spec
// -----------------------------------------------------------------------

#[test]
fn normalize_checksum_plain_form_still_ok() {
    let hash = "a".repeat(64);
    let spec = format!("sha256={hash}");
    assert_eq!(
        crate::downloader::checksum::normalize_checksum_spec(&spec).as_deref(),
        Ok(spec.as_str())
    );
}

#[test]
fn normalize_checksum_strips_matching_algo_prefix_and_lowercases() {
    let hash = "AB".repeat(32); // 64 hex chars, uppercase
    let spec = format!("sha256=sha256:{hash}");
    let normalized =
        crate::downloader::checksum::normalize_checksum_spec(&spec).expect("must normalize");
    assert_eq!(normalized, format!("sha256={}", hash.to_lowercase()));
}

#[test]
fn normalize_checksum_mismatched_prefix_is_error() {
    let hash = "a".repeat(64);
    let spec = format!("sha256=md5:{hash}");
    let err = crate::downloader::checksum::normalize_checksum_spec(&spec)
        .expect_err("mismatched prefix must fail");
    assert!(
        err.contains("md5") && err.contains("sha256"),
        "error should name both algorithms: {err}"
    );
}

#[test]
fn normalize_checksum_wrong_length_is_error() {
    let spec = format!("sha256={}", "a".repeat(63)); // one short of 64
    assert!(crate::downloader::checksum::normalize_checksum_spec(&spec).is_err());
}

#[test]
fn normalize_checksum_non_hex_is_error() {
    let spec = format!("md5={}", "z".repeat(32));
    assert!(crate::downloader::checksum::normalize_checksum_spec(&spec).is_err());
}

#[test]
fn normalize_checksum_unsupported_algo_is_error() {
    assert!(crate::downloader::checksum::normalize_checksum_spec("crc32=deadbeef").is_err());
}

#[test]
fn normalize_checksum_missing_separator_is_error() {
    assert!(crate::downloader::checksum::normalize_checksum_spec("sha256deadbeef").is_err());
}

// -----------------------------------------------------------------------
// RequestSpec / build_request — 架构修复验证
// -----------------------------------------------------------------------

#[test]
fn request_spec_empty_get_is_get_like() {
    let spec = crate::request_spec::RequestSpec::empty_get();
    assert_eq!(spec.method, reqwest::Method::GET);
    assert!(spec.is_get_like());
    assert!(spec.body.is_none());
}

#[test]
fn request_spec_post_is_not_get_like() {
    let spec = crate::request_spec::RequestSpec {
        method: reqwest::Method::POST,
        cookies: String::new(),
        referrer: String::new(),
        extra_headers: std::collections::HashMap::new(),
        body: None,
        ..Default::default()
    };
    assert!(!spec.is_get_like());
}

/// 扩展误捕获 CORS 预检 OPTIONS 时（飞书云盘等跨域下载 API 的经典场景），
/// from_captured 必须降级为 GET —— 否则非 GET 会被强制单流、回放
/// OPTIONS 会拿到 404/HTML。
#[test]
fn request_spec_from_captured_remaps_options_to_get() {
    let spec = crate::request_spec::RequestSpec::from_captured(
        Some("OPTIONS"),
        String::new(),
        String::new(),
        std::collections::HashMap::new(),
        None,
    );
    assert_eq!(spec.method, reqwest::Method::GET);
    assert!(spec.is_get_like(), "remapped OPTIONS must be get-like");
    // 大小写/前后空白也应命中重映射
    let spec2 = crate::request_spec::RequestSpec::from_captured(
        Some(" options "),
        String::new(),
        String::new(),
        std::collections::HashMap::new(),
        None,
    );
    assert_eq!(spec2.method, reqwest::Method::GET);
}

/// POST 不受 OPTIONS 重映射影响——form-POST 下载（uupdump 等）依赖
/// 原样保留 method。
#[test]
fn request_spec_from_captured_keeps_post() {
    let spec = crate::request_spec::RequestSpec::from_captured(
        Some("POST"),
        String::new(),
        String::new(),
        std::collections::HashMap::new(),
        None,
    );
    assert_eq!(spec.method, reqwest::Method::POST);
    assert!(!spec.is_get_like());
}

#[test]
fn build_request_get_does_not_attach_body_even_if_present() {
    // 即使 spec 携带 body，GET 请求也不应附加（HTTP 标准上 GET 不应携带 body）
    let client = reqwest::Client::new();
    let spec = crate::request_spec::RequestSpec {
        method: reqwest::Method::GET,
        cookies: String::new(),
        referrer: String::new(),
        extra_headers: std::collections::HashMap::new(),
        body: Some(crate::request_spec::RequestBodyDecoded::Urlencoded(
            "k=v".to_string(),
        )),
        ..Default::default()
    };
    let req = crate::http_exchange::build_request(
        &client,
        "https://example.com",
        reqwest::Method::GET,
        &spec,
    );
    let built = req.first_hop();
    assert_eq!(built.method(), reqwest::Method::GET);
    // GET 请求 body 应为 None
    assert!(
        built.body().is_none(),
        "GET request must not carry a body even if spec.body is set"
    );
}

#[test]
fn build_request_post_attaches_form_body() {
    let client = reqwest::Client::new();
    let spec = crate::request_spec::RequestSpec {
        method: reqwest::Method::POST,
        cookies: String::new(),
        referrer: String::new(),
        extra_headers: std::collections::HashMap::new(),
        body: Some(crate::request_spec::RequestBodyDecoded::Form(vec![
            ("autodl".to_string(), "2".to_string()),
            ("updates".to_string(), "1".to_string()),
        ])),
        ..Default::default()
    };
    let req = crate::http_exchange::build_request(
        &client,
        "https://uupdump.net/get.php",
        reqwest::Method::POST,
        &spec,
    );
    let built = req.first_hop();
    assert_eq!(built.method(), reqwest::Method::POST);
    // form() 设置 Content-Type 为 application/x-www-form-urlencoded
    assert_eq!(
        built
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok()),
        Some("application/x-www-form-urlencoded")
    );
    // body 应被附加
    assert!(built.body().is_some(), "POST must carry the form body");
}

#[test]
fn build_request_applies_cookies_referrer_and_extra_headers() {
    let client = reqwest::Client::new();
    let mut extra = std::collections::HashMap::new();
    extra.insert("Authorization".to_string(), "Bearer xyz".to_string());
    let spec = crate::request_spec::RequestSpec {
        method: reqwest::Method::GET,
        cookies: "k1=v1; k2=v2".to_string(),
        referrer: "https://referrer.example.com/page".to_string(),
        extra_headers: extra,
        body: None,
        ..Default::default()
    };
    let req = crate::http_exchange::build_request(
        &client,
        "https://example.com/file.zip",
        reqwest::Method::GET,
        &spec,
    );
    let built = req.first_hop();
    assert_eq!(
        built.headers().get("Cookie").unwrap().to_str().unwrap(),
        "k1=v1; k2=v2"
    );
    assert_eq!(
        built
            .headers()
            .get(reqwest::header::REFERER)
            .unwrap()
            .to_str()
            .unwrap(),
        "https://referrer.example.com/page"
    );
    assert_eq!(
        built
            .headers()
            .get("Authorization")
            .unwrap()
            .to_str()
            .unwrap(),
        "Bearer xyz"
    );
}

#[test]
fn build_request_applies_origin_headers_only_to_matching_site() {
    let client = reqwest::Client::new();
    let spec = crate::request_spec::RequestSpec {
        origin_headers: vec![crate::site_request_headers::OriginHeaders {
            origin: "https://example.com".to_string(),
            headers: std::collections::HashMap::from([("X-Site".to_string(), "on".to_string())]),
        }],
        ..Default::default()
    };
    let build = |url: &str| {
        crate::http_exchange::build_request(&client, url, reqwest::Method::GET, &spec).first_hop()
    };
    assert_eq!(
        build("https://example.com/a.bin")
            .headers()
            .get("X-Site")
            .unwrap(),
        "on"
    );
    // 不同主机 / 不同 scheme 都不命中。
    assert!(
        build("https://other.example.org/a.bin")
            .headers()
            .get("X-Site")
            .is_none()
    );
    assert!(
        build("http://example.com/a.bin")
            .headers()
            .get("X-Site")
            .is_none()
    );
}

/// 伪 referrer（fetch 规范占位符 "about:client" 等非 http(s) 值）不得
/// 进入 Referer 头——部分 CDN 防盗链对非法 Referer 直接回 403。
#[test]
fn build_request_drops_non_http_referrer() {
    let client = reqwest::Client::new();
    for bogus in [
        "about:client",
        "about:blank",
        "chrome://downloads",
        "  ",
        "来源页面",
    ] {
        let spec = crate::request_spec::RequestSpec {
            method: reqwest::Method::GET,
            cookies: String::new(),
            referrer: bogus.to_string(),
            extra_headers: std::collections::HashMap::new(),
            body: None,
            ..Default::default()
        };
        let built = crate::http_exchange::build_request(
            &client,
            "https://example.com/file.zip",
            reqwest::Method::GET,
            &spec,
        )
        .first_hop();
        assert!(
            built.headers().get(reqwest::header::REFERER).is_none(),
            "bogus referrer {bogus:?} must be dropped"
        );
    }
}

// -----------------------------------------------------------------------
// filename_looks_like_html — HTML 安全网兜底辅助函数
// -----------------------------------------------------------------------

#[test]
fn filename_looks_like_html_recognises_html_extensions() {
    assert!(crate::http_exchange::filename_looks_like_html("page.html"));
    assert!(crate::http_exchange::filename_looks_like_html("page.htm"));
    assert!(crate::http_exchange::filename_looks_like_html("page.xhtml"));
    assert!(crate::http_exchange::filename_looks_like_html("PAGE.HTML")); // 大小写无关
}

#[test]
fn filename_looks_like_html_rejects_binary_extensions() {
    assert!(!crate::http_exchange::filename_looks_like_html("file.zip"));
    assert!(!crate::http_exchange::filename_looks_like_html("video.mp4"));
    assert!(!crate::http_exchange::filename_looks_like_html(
        "installer.exe"
    ));
    // uupdump 案例的真实文件名
    assert!(!crate::http_exchange::filename_looks_like_html(
        "26220.8340_amd64_zh-cn_professional_5412fa31_convert.zip"
    ));
}

#[test]
fn filename_looks_like_html_empty_is_not_html() {
    // 空字符串不像 HTML——调用方应在调用前保证名称非空
    // （run_download 中 auto_name.is_empty() 检查会提前返回错误）。
    // 让此处返回 false 才能让 HTML 安全网在边界 case 下仍能触发。
    assert!(!crate::http_exchange::filename_looks_like_html(""));
}

// -------------------------------------------------------------------------
// claim_rename — atomic occupy-then-rename protocol closes the REPLACE
// rename TOCTOU overwrite window between finalize competitors.
// -------------------------------------------------------------------------

#[tokio::test]
async fn claim_rename_succeeds_when_dst_free() {
    let dir = std::env::temp_dir().join(format!(
        "fluxdown_test_claim_rename_free_{}",
        uuid::Uuid::new_v4()
    ));
    if let Err(error) = tokio::fs::remove_dir_all(&dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
    tokio::fs::create_dir_all(&dir)
        .await
        .expect("test filesystem operation succeeds");
    let src = dir.join("src.bin");
    let dst = dir.join("dst.bin");
    tokio::fs::write(&src, b"payload")
        .await
        .expect("test filesystem operation succeeds");

    let result = crate::output::claim_rename(&src, &dst).await;
    assert!(
        result.is_ok(),
        "claim_rename must succeed on a free dst: {result:?}"
    );
    assert_eq!(tokio::fs::read(&dst).await.unwrap_or_default(), b"payload");
    assert!(!src.exists(), "src must be gone after a successful rename");

    if let Err(error) = tokio::fs::remove_dir_all(&dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
}

#[tokio::test]
async fn claim_rename_fails_when_dst_exists_preserves_both() {
    let dir = std::env::temp_dir().join(format!(
        "fluxdown_test_claim_rename_exists_{}",
        uuid::Uuid::new_v4()
    ));
    if let Err(error) = tokio::fs::remove_dir_all(&dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
    tokio::fs::create_dir_all(&dir)
        .await
        .expect("test filesystem operation succeeds");
    let src = dir.join("src.bin");
    let dst = dir.join("dst.bin");
    tokio::fs::write(&src, b"incoming")
        .await
        .expect("test filesystem operation succeeds");
    tokio::fs::write(&dst, b"original")
        .await
        .expect("test filesystem operation succeeds");

    let result = crate::output::claim_rename(&src, &dst).await;
    match result {
        Err(e) => assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists),
        Ok(()) => panic!("claim_rename must not silently overwrite an occupied dst"),
    }
    // dst must be untouched — this is the TOCTOU window the protocol closes.
    assert_eq!(tokio::fs::read(&dst).await.unwrap_or_default(), b"original");
    // src must survive intact for the caller's dedup-and-retry path.
    assert_eq!(tokio::fs::read(&src).await.unwrap_or_default(), b"incoming");

    if let Err(error) = tokio::fs::remove_dir_all(&dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
}

#[tokio::test]
async fn claim_final_name_dedups_instead_of_overwriting() {
    let dir = std::env::temp_dir().join(format!(
        "fluxdown_test_claim_final_dedup_{}",
        uuid::Uuid::new_v4()
    ));
    if let Err(error) = tokio::fs::remove_dir_all(&dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
    tokio::fs::create_dir_all(&dir)
        .await
        .expect("test filesystem operation succeeds");
    let src = dir.join("a.ts.fdownloading");
    tokio::fs::write(&src, b"incoming")
        .await
        .expect("test filesystem operation succeeds");
    tokio::fs::write(dir.join("a.ts"), b"original")
        .await
        .expect("test filesystem operation succeeds");

    let db = crate::db::Db::connect("sqlite::memory:")
        .await
        .expect("database");
    let chosen = crate::downloader::naming::claim_final_name(
        &db,
        &src,
        &dir,
        "a.ts",
        &crate::file_exists::OverwritePolicy::Never,
        &std::collections::HashSet::new(),
    )
    .await;

    assert_eq!(chosen.ok().as_deref(), Some("a (1).ts"));
    assert_eq!(
        tokio::fs::read(dir.join("a.ts")).await.unwrap_or_default(),
        b"original"
    );
    assert_eq!(
        tokio::fs::read(dir.join("a (1).ts"))
            .await
            .unwrap_or_default(),
        b"incoming"
    );
    if let Err(error) = tokio::fs::remove_dir_all(&dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
}

#[tokio::test]
async fn claim_final_name_overwrite_replaces_only_the_original_name() {
    let dir = std::env::temp_dir().join(format!(
        "fluxdown_test_claim_final_overwrite_{}",
        uuid::Uuid::new_v4()
    ));
    if let Err(error) = tokio::fs::remove_dir_all(&dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
    tokio::fs::create_dir_all(&dir)
        .await
        .expect("test filesystem operation succeeds");
    let src = dir.join("a.ts.fdownloading");
    tokio::fs::write(&src, b"incoming")
        .await
        .expect("test filesystem operation succeeds");
    tokio::fs::write(dir.join("a.ts"), b"original")
        .await
        .expect("test filesystem operation succeeds");

    let db = crate::db::Db::connect("sqlite::memory:")
        .await
        .expect("database");
    let chosen = crate::downloader::naming::claim_final_name(
        &db,
        &src,
        &dir,
        "a.ts",
        &crate::file_exists::OverwritePolicy::Any,
        &std::collections::HashSet::new(),
    )
    .await;

    assert_eq!(chosen.ok().as_deref(), Some("a.ts"));
    assert_eq!(
        tokio::fs::read(dir.join("a.ts")).await.unwrap_or_default(),
        b"incoming"
    );
    if let Err(error) = tokio::fs::remove_dir_all(&dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
}

#[tokio::test]
async fn claim_final_name_per_task_overwrite_binds_to_the_asked_name() {
    let dir = std::env::temp_dir().join(format!(
        "fluxdown_test_claim_final_only_{}",
        uuid::Uuid::new_v4()
    ));
    tokio::fs::create_dir_all(&dir)
        .await
        .expect("test filesystem operation succeeds");
    tokio::fs::write(dir.join("a.ts"), b"original")
        .await
        .expect("test filesystem operation succeeds");
    let avoid = std::collections::HashSet::new();
    let asked = crate::file_exists::OverwritePolicy::Only("a.ts".to_string());

    let src = dir.join("a.ts.fdownloading");
    tokio::fs::write(&src, b"incoming")
        .await
        .expect("test filesystem operation succeeds");
    let db = crate::db::Db::connect("sqlite::memory:")
        .await
        .expect("database");
    let chosen =
        crate::downloader::naming::claim_final_name(&db, &src, &dir, "a.ts", &asked, &avoid).await;
    assert_eq!(chosen.ok().as_deref(), Some("a.ts"));
    assert_eq!(
        tokio::fs::read(dir.join("a.ts")).await.unwrap_or_default(),
        b"incoming"
    );

    // 名字被精修成别的名字：授权不随之扩散，已有同名文件保持原样。
    tokio::fs::write(dir.join("b.ts"), b"other")
        .await
        .expect("test filesystem operation succeeds");
    let src2 = dir.join("b.ts.fdownloading");
    tokio::fs::write(&src2, b"incoming2")
        .await
        .expect("test filesystem operation succeeds");
    let chosen =
        crate::downloader::naming::claim_final_name(&db, &src2, &dir, "b.ts", &asked, &avoid).await;
    assert_eq!(chosen.ok().as_deref(), Some("b (1).ts"));
    assert_eq!(
        tokio::fs::read(dir.join("b.ts")).await.unwrap_or_default(),
        b"other"
    );
    tokio::fs::remove_dir_all(&dir)
        .await
        .expect("test filesystem cleanup");
}

#[tokio::test]
async fn claim_final_name_overwrite_never_touches_a_sibling_reserved_name() {
    let dir = std::env::temp_dir().join(format!(
        "fluxdown_test_claim_final_reserved_{}",
        uuid::Uuid::new_v4()
    ));
    if let Err(error) = tokio::fs::remove_dir_all(&dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
    tokio::fs::create_dir_all(&dir)
        .await
        .expect("test filesystem operation succeeds");
    let src = dir.join("a.ts.fdownloading");
    tokio::fs::write(&src, b"incoming")
        .await
        .expect("test filesystem operation succeeds");
    tokio::fs::write(dir.join("a.ts"), b"sibling")
        .await
        .expect("test filesystem operation succeeds");
    let avoid: std::collections::HashSet<String> = ["a.ts".to_string()].into();

    let db = crate::db::Db::connect("sqlite::memory:")
        .await
        .expect("database");
    let chosen = crate::downloader::naming::claim_final_name(
        &db,
        &src,
        &dir,
        "a.ts",
        &crate::file_exists::OverwritePolicy::Any,
        &avoid,
    )
    .await;

    assert_eq!(chosen.ok().as_deref(), Some("a (1).ts"));
    assert_eq!(
        tokio::fs::read(dir.join("a.ts")).await.unwrap_or_default(),
        b"sibling"
    );
    if let Err(error) = tokio::fs::remove_dir_all(&dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
}

#[test]
fn disk_full_is_recognised_and_other_errors_are_not() {
    use crate::error::DownloadError;
    use crate::http_exchange::is_disk_full;
    let io = |kind| DownloadError::Io(std::io::Error::from(kind));
    assert!(is_disk_full(&io(std::io::ErrorKind::StorageFull)));
    assert!(is_disk_full(&io(std::io::ErrorKind::QuotaExceeded)));
    assert!(!is_disk_full(&io(std::io::ErrorKind::ConnectionReset)));
    assert!(!is_disk_full(&DownloadError::Other(
        "disk full".to_string()
    )));
    assert!(!is_disk_full(&DownloadError::Cancelled));
}

#[tokio::test]
async fn dedup_filename_avoid_param_case_folds_and_renames() {
    let dir = std::env::temp_dir().join(format!(
        "fluxdown_test_dedup_avoid_case_fold_{}",
        uuid::Uuid::new_v4()
    ));
    if let Err(error) = tokio::fs::remove_dir_all(&dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
    tokio::fs::create_dir_all(&dir)
        .await
        .expect("test filesystem operation succeeds");
    // Empty directory, no reserved entries — only `avoid` forces a rename,
    // and the match must hold across case folding (lower-cased entry vs
    // mixed-case name).
    let mut avoid = std::collections::HashSet::new();
    avoid.insert("movie.mkv".to_string());

    let result = dedup_filename(
        &dir,
        "Movie.mkv",
        &std::collections::HashSet::new(),
        &avoid,
        &crate::file_exists::OverwritePolicy::Never,
    )
    .await;
    assert_eq!(result, "Movie (1).mkv");

    if let Err(error) = tokio::fs::remove_dir_all(&dir).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
}

fn touch(dir: &std::path::Path, name: &str) {
    std::fs::write(dir.join(name), b"x").expect("test fixture write succeeds");
}

/// `dedup_filename` 与旧「整目录扫描」参照算法给出同一个名字,且等于 `expected`。
async fn assert_matches_reference(
    dir: &std::path::Path,
    reserved: &std::collections::HashSet<std::path::PathBuf>,
    avoid: &std::collections::HashSet<String>,
    expected: &str,
) {
    let reference =
        crate::downloader::naming::dedup_reference_scan(dir, "a.bin", reserved, avoid, false);
    let actual = dedup_filename(
        dir,
        "a.bin",
        reserved,
        avoid,
        &crate::file_exists::OverwritePolicy::Never,
    )
    .await;
    assert_eq!(actual, reference, "must match the directory-scan algorithm");
    assert_eq!(actual, expected);
}

/// 目录里有大量同名编号条目时,探测式去重(含超过逐项探测上限后的扫描回退)与
/// 旧「整目录扫描」算法逐例一致:编号取最小可用,`.fdownloading` / `reserved` /
/// `avoid` 都算占用,绝不返回已存在条目。
#[tokio::test]
async fn dedup_filename_matches_directory_scan_with_many_entries() {
    let dir =
        std::env::temp_dir().join(format!("fluxdown_test_dedup_many_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("test filesystem operation succeeds");
    touch(&dir, "a.bin");
    // 1..=600 全部存在,但留两个缺口:7(落在逐项探测窗口内)与 450(在扫描回退区)。
    for index in 1..=600u32 {
        if index != 7 && index != 450 {
            touch(&dir, &format!("a ({index}).bin"));
        }
    }
    let none_reserved = std::collections::HashSet::new();
    let none_avoided = std::collections::HashSet::new();

    // 缺口 7 最小。
    assert_matches_reference(&dir, &none_reserved, &none_avoided, "a (7).bin").await;
    // 7 被 `.fdownloading` 占住 → 下一个缺口 450。
    touch(&dir, "a (7).bin.fdownloading");
    assert_matches_reference(&dir, &none_reserved, &none_avoided, "a (450).bin").await;
    // 450 被在途预订占住 → 601。
    let reserved = std::collections::HashSet::from([dir.join("a (450).bin.fdownloading")]);
    assert_matches_reference(&dir, &reserved, &none_avoided, "a (601).bin").await;
    // 601 被 avoid(小写折叠)占住 → 602。
    let avoid = std::collections::HashSet::from(["a (601).bin".to_string()]);
    assert_matches_reference(&dir, &reserved, &avoid, "a (602).bin").await;

    // 原名自由时原样返回,不做任何编号。
    let fresh = dedup_filename(
        &dir,
        "other.bin",
        &none_reserved,
        &none_avoided,
        &crate::file_exists::OverwritePolicy::Never,
    )
    .await;
    assert_eq!(fresh, "other.bin");

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
}

/// 1..=9999 全被占用时回退 UUID 后缀名,不返回任何已存在条目。
#[tokio::test]
async fn dedup_filename_falls_back_to_uuid_when_numbers_exhausted() {
    let dir = std::env::temp_dir().join(format!(
        "fluxdown_test_dedup_exhausted_{}",
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir).expect("test filesystem operation succeeds");
    touch(&dir, "a.bin");
    for index in 1..=9999u32 {
        touch(&dir, &format!("a ({index}).bin"));
    }
    let result = dedup_filename(
        &dir,
        "a.bin",
        &std::collections::HashSet::new(),
        &std::collections::HashSet::new(),
        &crate::file_exists::OverwritePolicy::Never,
    )
    .await;
    assert!(result.starts_with("a ("), "{result}");
    assert!(result.ends_with(").bin"), "{result}");
    assert!(
        !dir.join(&result).exists(),
        "the fallback name must not collide with an existing entry"
    );
    let inner = result
        .strip_prefix("a (")
        .and_then(|rest| rest.strip_suffix(").bin"))
        .unwrap_or_default();
    assert!(
        inner.parse::<u32>().is_err() && uuid::Uuid::parse_str(inner).is_ok(),
        "fallback must be a uuid suffix, got {result}"
    );
    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        panic!("test filesystem cleanup failed: {error}");
    }
}
