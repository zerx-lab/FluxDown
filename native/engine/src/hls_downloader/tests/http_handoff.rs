use super::token_params;
use crate::hls_downloader::{CancellationToken, RootRequest, run_hls_download};
use crate::http_client::{VERIFIED_COOKIE_JAR, configure_download_client};
use crate::http_exchange::build_request;
use reqwest::cookie::CookieStore;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct GlobalSeed(reqwest::Url);

impl Drop for GlobalSeed {
    fn drop(&mut self) {
        for name in ["global", "sid", "file"] {
            VERIFIED_COOKIE_JAR.add_cookie_str(&format!("{name}=; Max-Age=0; Path=/"), &self.0);
        }
    }
}

const FILE_BODY: &str = "%PDF-1.7\n";

async fn serve(listener: TcpListener, root_cookie: &str, expected: &[&str]) -> TestResult {
    for (cookies, set_cookie) in [
        (&["sid=captured"][..], root_cookie),
        (expected, "file=private; Path=/"),
    ] {
        let (mut socket, _) = listener.accept().await?;
        let mut lines = BufReader::new(&mut socket).lines();
        assert_eq!(
            lines.next_line().await?.as_deref(),
            Some("GET /v.m3u8 HTTP/1.1")
        );
        let mut received = Vec::new();
        loop {
            let line = lines
                .next_line()
                .await?
                .ok_or("incomplete request headers")?;
            if line.is_empty() {
                break;
            }
            let (name, value) = line.split_once(':').ok_or("invalid header")?;
            if name.eq_ignore_ascii_case("cookie") {
                received.extend(value.split(';').map(|pair| pair.trim().to_owned()));
            }
        }
        assert_eq!(received, cookies);
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nSet-Cookie: {set_cookie}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{FILE_BODY}",
            FILE_BODY.len()
        );
        socket.write_all(response.as_bytes()).await?;
    }
    Ok(())
}

async fn check_handoff(host: &str, replacing: bool) -> TestResult {
    let dir = tempfile::tempdir()?;
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    for (id, root_cookie, expected) in [
        ("rotate", "sid=rotated; Path=/", &["sid=rotated"][..]),
        ("delete", "sid=; Max-Age=0; Path=/", &[][..]),
    ] {
        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
        let addr = listener.local_addr()?;
        let url = format!("http://{host}:{}/v.m3u8", addr.port());
        let seed = GlobalSeed(url.parse()?);
        VERIFIED_COOKIE_JAR.add_cookie_str("global=unrelated; Path=/", &seed.0);
        db.insert_task(
            id,
            &url,
            "v.ts",
            &dir.path().to_string_lossy(),
            0,
            0,
            "",
            "",
            "",
            0,
        )
        .await?;
        let (mut params, _) = token_params(id, &url, dir.path(), &db, None)?;
        params.client = configure_download_client(
            reqwest::Client::builder().no_proxy().resolve(host, addr),
            false,
        )
        .build()?;
        params.spec.cookies = "sid=captured".into();
        params.sync_request_mirrors();
        let download = async {
            if replacing {
                assert!(RootRequest::replacement(&mut params, None).await?.is_none());
                assert!(matches!(params.preprobed, Some(Ok(_))));
            } else {
                params = run_hls_download(params, &CancellationToken::new())
                    .await
                    .ok_or("expected plain HTTP fallback")?;
            }
            // 首次 HTTP 重取（例如续传）必须沿用根响应的会话，删除后也不能补入全局 Cookie。
            let response = build_request(
                &params.client,
                &params.url,
                reqwest::Method::GET,
                &params.spec,
            )
            .send()
            .await?;
            assert_eq!(response.bytes().await?.as_ref(), FILE_BODY.as_bytes());
            Ok::<_, Box<dyn std::error::Error>>(())
        };
        tokio::time::timeout(Duration::from_secs(10), async {
            tokio::try_join!(serve(listener, root_cookie, expected), download)
        })
        .await??;
        assert_eq!(
            VERIFIED_COOKIE_JAR.cookies(&seed.0),
            Some(reqwest::header::HeaderValue::from_static(
                "global=unrelated"
            ))
        );
    }
    Ok(())
}

#[tokio::test]
async fn misclassified_file_hands_root_cookies_to_http() -> TestResult {
    check_handoff("hls-misclassified.test", false).await
}

#[tokio::test]
async fn replacement_file_hands_root_cookies_to_http() -> TestResult {
    check_handoff("hls-replacement.test", true).await
}
