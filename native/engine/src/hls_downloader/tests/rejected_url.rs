use super::{GATED_PLAYLIST, HlsRequestCtx, refresh_calls, token_params};
use crate::hls_downloader::{DownloadSpec, ProtocolKind, Refresher, RequestFailure};
use crate::http_client::configure_download_client;
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[tokio::test]
async fn redirected_playlist_refresh_uses_rejected_url_and_site_ua_without_replacing_root()
-> TestResult {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let addr = listener.local_addr()?;
    let port = addr.port();
    let root = format!("http://master.hls.test:{port}/master.m3u8");
    let variant = format!("http://master.hls.test:{port}/variant.m3u8");
    let cdn = format!("http://cdn.hls.test:{port}");
    let target = "/signed.m3u8?sig=a%2Fb&part=3";
    let rejected = format!("{cdn}{target}");
    let patch = serde_json::json!({
        "originHeaders": [{"origin": cdn, "headers": {"X-CDN-Token": "fresh"}}]
    })
    .to_string();
    let dir = tempfile::tempdir()?;
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let (mut params, interceptor) =
        token_params("variant-refresh", &root, dir.path(), &db, Some(&patch))?;
    params.client = configure_download_client(
        reqwest::Client::builder()
            .no_proxy()
            .resolve("master.hls.test", addr)
            .resolve("cdn.hls.test", addr),
        false,
    )
    .build()?;
    params.spec.site_user_agent_rules = crate::site_user_agent::Rules::parse(
        r#"[{"domain":"master.hls.test","includeSubdomains":false,"userAgent":"Master-UA"},
            {"domain":"cdn.hls.test","includeSubdomains":false,"userAgent":"CDN-UA"}]"#,
    )?;
    let spec = DownloadSpec::for_hls(params.spec.clone())
        .with_refresher(Refresher::for_params(&params, ProtocolKind::Hls));
    let ctx = HlsRequestCtx {
        spec: &spec,
        header_origin_url: &root,
    };
    let serve = async {
        let redirect = format!("302 Found\r\nLocation: {rejected}#client-only");
        for (path, ua, token, status, body) in [
            ("/variant.m3u8", "Master-UA", None, redirect.as_str(), ""),
            (target, "CDN-UA", None, "403 Forbidden", ""),
            ("/variant.m3u8", "Master-UA", None, redirect.as_str(), ""),
            (target, "CDN-UA", Some("fresh"), "200 OK", GATED_PLAYLIST),
        ] {
            let (mut socket, _) = listener.accept().await?;
            let mut lines = BufReader::new(&mut socket).lines();
            let request = lines.next_line().await?.ok_or("missing request line")?;
            assert_eq!(request, format!("GET {path} HTTP/1.1"));
            let mut agents = Vec::new();
            let mut tokens = Vec::new();
            loop {
                let line = lines.next_line().await?.ok_or("incomplete headers")?;
                if line.is_empty() {
                    break;
                }
                let (name, value) = line.split_once(':').ok_or("invalid header")?;
                if name.eq_ignore_ascii_case("user-agent") {
                    agents.push(value.trim().to_owned());
                } else if name.eq_ignore_ascii_case("x-cdn-token") {
                    tokens.push(value.trim().to_owned());
                }
            }
            assert_eq!(agents, [ua], "{path}");
            assert_eq!(tokens, token.as_slice(), "{path}");
            let response = format!(
                "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket.write_all(response.as_bytes()).await?;
        }
        Ok::<_, Box<dyn std::error::Error>>(())
    };
    let fetch = async {
        let response = ctx
            .fetch_small(&params.client, &variant, &params.cancel_token)
            .await
            .map_err(RequestFailure::into_error)?;
        assert_eq!(response.playlist()?.raw.as_ref(), GATED_PLAYLIST.as_bytes());
        Ok::<_, Box<dyn std::error::Error>>(())
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        tokio::try_join!(serve, fetch)
    })
    .await??;
    let calls = refresh_calls(&interceptor)?;
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["status"], 403);
    assert_eq!(calls[0]["task"]["url"], root);
    assert_eq!(calls[0]["request"]["url"], rejected);
    assert_eq!(calls[0]["request"]["userAgent"], "CDN-UA");
    assert_eq!(spec.request_for(&root).0, root.as_str());
    Ok(())
}
