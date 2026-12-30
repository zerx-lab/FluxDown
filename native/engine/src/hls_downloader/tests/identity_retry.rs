use super::{GATED_PLAYLIST, HlsRequestCtx, M3u8Content, refresh_calls, token_params};
use crate::hls_downloader::{
    Control, DownloadSpec, ProtocolKind, Refresher, RequestFailure, RootRequest, parse_m3u8,
    recheck_playlist, run_hls_download_inner,
};
use std::time::Duration;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpListener;

const REFRESH: &str = r#"{"setHeaders":{"X-Token":"new"}}"#;
const LIVE: &str =
    "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:17\n#EXTINF:2,\ns17.ts\n";
type TestResult = Result<(), Box<dyn std::error::Error>>;

// 头两次拒绝清单，第三次只放行刷新后的身份。每步校验线上请求，不给额外重取留响应。
async fn serve(listener: TcpListener, playlist: &str, segments: &[(&str, &str)]) -> TestResult {
    let requests = [("/v.m3u8", ""), ("/v.m3u8", ""), ("/v.m3u8", playlist)];
    let requests = requests.into_iter().chain(segments.iter().copied());
    for (index, (path, body)) in requests.enumerate() {
        let (socket, _) = listener.accept().await?;
        let mut socket = BufReader::new(socket);
        let mut line = String::new();
        socket.read_line(&mut line).await?;
        assert_eq!(line.split_whitespace().nth(1), Some(path));
        let mut tokens = Vec::new();
        let mut original_client = false;
        let mut cookie = None;
        loop {
            line.clear();
            if socket.read_line(&mut line).await? == 0 {
                return Err("incomplete request headers".into());
            }
            if line == "\r\n" {
                break;
            }
            let (name, value) = line.split_once(':').ok_or("invalid request header")?;
            if name.eq_ignore_ascii_case("x-token") {
                tokens.push(value.trim().to_owned());
            }
            if name.eq_ignore_ascii_case("cookie") {
                cookie = Some(value.trim().to_owned());
            }
            original_client |= name.eq_ignore_ascii_case("x-original-client");
        }
        assert_eq!(tokens, [if index == 0 { "old" } else { "new" }], "{path}");
        assert_eq!(original_client, !segments.is_empty() && index < 2, "{path}");
        let status = if index < 2 { "403 Forbidden" } else { "200 OK" };
        assert_eq!(cookie.as_deref(), (index >= 2).then_some("sid=retry"));
        let set = if index == 1 {
            "Set-Cookie: sid=retry; Path=/\r\n"
        } else {
            ""
        };
        let response = format!(
            "HTTP/1.1 {status}\r\n{set}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.get_mut().write_all(response.as_bytes()).await?;
    }
    Ok(())
}

#[tokio::test]
async fn prepared_root_keeps_refreshed_token_across_http2_fallback_and_segments() -> TestResult {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let url = format!("http://{}/v.m3u8", listener.local_addr()?);
    let dir = tempfile::tempdir()?;
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let id = "root-retry";
    let dir_text = dir.path().to_string_lossy();
    db.insert_task(id, &url, "v.ts", &dir_text, 0, 0, "", "", "", 0)
        .await?;
    let (mut params, interceptor) = token_params(id, &url, dir.path(), &db, Some(REFRESH))?;
    // 明文回环不协商 ALPN，以仅初始 client 附加的头区分切换传输和原地重试。
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        "x-original-client",
        reqwest::header::HeaderValue::from_static("1"),
    );
    params.client = reqwest::Client::builder()
        .no_proxy()
        .default_headers(headers)
        .build()?;
    let download = async {
        let mut root = RootRequest::Fetch(None);
        params.file_name.clear();
        assert!(root.prepare_name(&mut params).await.is_some());
        params.file_name = "v.ts".into();
        let control = Control::new(&params.task_id);
        let output = run_hls_download_inner(&mut params, &control, root).await?;
        assert_eq!(output.total, 8);
        Ok::<_, Box<dyn std::error::Error>>(())
    };
    tokio::time::timeout(Duration::from_secs(15), async {
        let segments = [("/s0.ts", "AAAA"), ("/s1.ts", "BBBB")];
        tokio::try_join!(serve(listener, GATED_PLAYLIST, &segments), download)
    })
    .await??;
    let task = db.load_task_by_id(id).await?.ok_or("task row missing")?;
    assert_eq!(std::fs::read(dir.path().join(task.file_name))?, b"AAAABBBB");
    assert_eq!(refresh_calls(&interceptor)?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn recorded_live_recheck_consumes_recovered_playlist_with_refreshed_token() -> TestResult {
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let url = format!("http://{}/v.m3u8", listener.local_addr()?);
    let dir = tempfile::tempdir()?;
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let (params, interceptor) = token_params("live-retry", &url, dir.path(), &db, Some(REFRESH))?;
    let spec = DownloadSpec::for_hls(params.spec.clone())
        .with_refresher(Refresher::for_params(&params, ProtocolKind::Hls));
    let ctx = HlsRequestCtx {
        spec: &spec,
        header_origin_url: &url,
    };
    let recover = async {
        let fetched = parse_m3u8(&params.client, &url, &ctx, &params.cancel_token)
            .await
            .map_err(RequestFailure::into_error);
        assert!(matches!(
            &fetched,
            Err(super::DownloadError::Request(e)) if e.status() == Some(reqwest::StatusCode::FORBIDDEN)
        ));
        let recovered = recheck_playlist(&params, &url, &ctx, fetched, true)
            .await?
            .ok_or("a recovered live stream must not be finalized")?;
        assert_eq!(recovered.raw.as_ref(), LIVE.as_bytes());
        assert!(matches!(
            recovered.content,
            M3u8Content::Media {
                live: true,
                media_sequence: 17,
                ..
            }
        ));
        Ok::<_, Box<dyn std::error::Error>>(())
    };
    tokio::time::timeout(Duration::from_secs(15), async {
        tokio::try_join!(serve(listener, LIVE, &[]), recover)
    })
    .await??;
    assert_eq!(refresh_calls(&interceptor)?.len(), 1);
    Ok(())
}
