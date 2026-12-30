mod durability;
mod http_handoff;
mod identity_retry;
mod rejected_url;
mod resource_refusal;
mod session_cookies;

async fn run_hls_with_ffmpeg_for_test(
    params: &mut super::DownloadParams,
    ffmpeg: Option<std::path::PathBuf>,
    _discard: &tokio_util::sync::CancellationToken,
    root: super::RootRequest<'_>,
) -> Result<(i64, std::sync::Arc<std::path::Path>), DownloadError> {
    let control = super::Control::new(&params.task_id);
    let output = super::run_hls_download_with_ffmpeg(params, ffmpeg, &control, root).await?;
    assert!(
        output.delivery.is_none(),
        "VOD helper must not be used for live recordings"
    );
    Ok((output.total, output.path))
}

async fn run_hls_inner_for_test(
    params: &mut super::DownloadParams,
    _discard: &tokio_util::sync::CancellationToken,
    root: super::RootRequest<'_>,
) -> Result<(i64, std::sync::Arc<std::path::Path>), DownloadError> {
    let control = super::Control::new(&params.task_id);
    let output = super::run_hls_download_inner(params, &control, root).await?;
    assert!(
        output.delivery.is_none(),
        "VOD helper must not be used for live recordings"
    );
    Ok((output.total, output.path))
}

/// 写入先报成功、错误到下一次操作才返回的文件（tokio 的后台写就是这样）。
struct DeferredFailure;

impl tokio::io::AsyncWrite for DeferredFailure {
    fn poll_write(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        buffer: &[u8],
    ) -> std::task::Poll<std::io::Result<usize>> {
        std::task::Poll::Ready(Ok(buffer.len()))
    }

    fn poll_flush(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Err(std::io::ErrorKind::StorageFull.into()))
    }

    fn poll_shutdown(
        self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Ready(Ok(()))
    }
}

/// 磁盘写满的错误必须算在当前分片上，否则残缺分片会被记成已完成。
#[tokio::test]
async fn a_deferred_write_error_belongs_to_the_segment_being_written() -> std::io::Result<()> {
    use crate::hls_downloader::transfer::append_segment;

    let mut file = Vec::new();
    assert_eq!(append_segment(&mut file, Some(b"init"), b"media").await?, 9);
    assert_eq!(file, b"initmedia");
    let failed = append_segment(&mut DeferredFailure, None, b"media").await;
    assert!(failed.is_err_and(|error| error.kind() == std::io::ErrorKind::StorageFull));
    Ok(())
}

use super::DownloadError;
use crate::hls_downloader::playlist::HlsKeyMethod;
use crate::hls_downloader::playlist::M3u8Content;
use crate::hls_downloader::playlist::compute_default_iv;
use crate::hls_downloader::playlist::parse_iv_hex;
use crate::hls_downloader::playlist::parse_m3u8_bytes;
use crate::hls_downloader::playlist::resolve_uri;
use crate::hls_downloader::segment::decrypt_segment;
use crate::hls_downloader::segment::should_write_init;
use crate::hls_downloader::transfer::DEFAULT_HLS_CONCURRENCY;
use crate::hls_downloader::transfer::MAX_HLS_CONCURRENCY;
use crate::hls_downloader::transfer::hls_concurrency;
use crate::hls_downloader::transfer::parse_resume_checkpoint;
use crate::publication::ReusePublication;
use crate::url_kind::is_hls_url;
use aes::Aes128;
use cbc::cipher::block_padding::{NoPadding, Pkcs7};
use cbc::cipher::{BlockEncryptMut, KeyIvInit};

type Aes128CbcEnc = cbc::Encryptor<Aes128>;

/// 只有根播放列表本身的 403 才触发 HTTP/2 回退:其它 URL 的 403、其它状态码都不触发。
#[tokio::test]
async fn http2_fallback_triggers_only_on_root_playlist_403()
-> Result<(), Box<dyn std::error::Error>> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?;
    let server = tokio::spawn(async move {
        for status in ["403 Forbidden", "403 Forbidden", "404 Not Found"] {
            let (mut socket, _) = listener.accept().await?;
            let mut request = [0u8; 1024];
            let _ = socket.read(&mut request).await?;
            let head =
                format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            socket.write_all(head.as_bytes()).await?;
        }
        Ok::<(), std::io::Error>(())
    });
    let client = reqwest::Client::new();
    let root = format!("http://{address}/v/playlist.m3u8");
    let child = format!("http://{address}/v/1080p/video.m3u8");
    let mut errors = Vec::new();
    for url in [&root, &child, &root] {
        let response = client.get(url.as_str()).send().await?;
        let error = response
            .error_for_status()
            .err()
            .ok_or("expected HTTP error")?;
        errors.push(DownloadError::Request(error));
    }
    server.await??;
    assert!(crate::hls_downloader::playlist::root_playlist_forbidden(
        &errors[0], &root
    ));
    assert!(!crate::hls_downloader::playlist::root_playlist_forbidden(
        &errors[1], &root
    ));
    assert!(!crate::hls_downloader::playlist::root_playlist_forbidden(
        &errors[2], &root
    ));
    assert!(!crate::hls_downloader::playlist::root_playlist_forbidden(
        &DownloadError::Cancelled,
        &root
    ));
    Ok(())
}

#[tokio::test]
async fn body_activity_excludes_response_setup_and_ends_at_eof()
-> Result<(), Box<dyn std::error::Error>> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?;
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await?;
        let mut request = [0u8; 1024];
        let _ = socket.read(&mut request).await?;
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\n")
            .await?;
        release_rx
            .await
            .map_err(|e| std::io::Error::other(e.to_string()))?;
        socket.write_all(b"hello").await?;
        Ok::<(), std::io::Error>(())
    });
    let meter = crate::hls_downloader::segment::SegmentMeter::new(
        crate::speed_limiter::SpeedLimiter::new(0),
    );
    let tracker = meter.tracker.clone();
    let client = reqwest::Client::builder().no_proxy().build()?;
    let cancel = tokio_util::sync::CancellationToken::new();
    let url = format!("http://{address}/segment.ts");
    let download = tokio::spawn({
        let meter = meter.clone();
        async move {
            let spec = crate::http_exchange::DownloadSpec::new(
                crate::request_spec::RequestSpec::empty_get(),
            );
            let ctx = crate::hls_downloader::segment::HlsRequestCtx {
                spec: &spec,
                header_origin_url: &url,
            };
            let transport = crate::hls_downloader::segment::SegmentTransport {
                client: &client,
                ctx: &ctx,
                cancel_token: &cancel,
                meter: &meter,
                progress: None,
                header_timeout: std::time::Duration::from_secs(30),
                idle_timeout: std::time::Duration::from_secs(30),
            };
            crate::hls_downloader::segment::download_segment_once(&transport, &url, None, 2)
                .await
                .map_err(crate::hls_downloader::segment::RequestFailure::into_error)
        }
    });
    tokio::time::timeout(std::time::Duration::from_secs(3), async {
        while tracker.active() != 1 {
            tokio::task::yield_now().await;
        }
    })
    .await?;
    assert!(tracker.is_active(2));
    assert!(release_tx.send(()).is_ok());
    assert_eq!(download.await??, b"hello");
    server.await??;
    assert_eq!(tracker.active(), 0);
    Ok(())
}

/// PKCS7-encrypt `plaintext` with the given key/iv, returning ciphertext.
/// 返回 `None` 时由调用方断言失败,避免在测试中使用 `unwrap`/`expect`。
fn encrypt_pkcs7(plaintext: &[u8], key: &[u8; 16], iv: &[u8; 16]) -> Option<Vec<u8>> {
    let enc = Aes128CbcEnc::new_from_slices(key, iv).ok()?;
    // 输出缓冲需容纳 padding(最多多一整块)。
    let mut buf = vec![0u8; plaintext.len() + 16];
    let ct = enc
        .encrypt_padded_b2b_mut::<Pkcs7>(plaintext, &mut buf)
        .ok()?;
    Some(ct.to_vec())
}

/// No-padding encrypt (input must be block-aligned), returning ciphertext.
fn encrypt_nopad(plaintext: &[u8], key: &[u8; 16], iv: &[u8; 16]) -> Option<Vec<u8>> {
    let enc = Aes128CbcEnc::new_from_slices(key, iv).ok()?;
    let mut buf = plaintext.to_vec();
    let len = buf.len();
    let ct = enc.encrypt_padded_mut::<NoPadding>(&mut buf, len).ok()?;
    Some(ct.to_vec())
}

#[test]
fn test_is_hls_url_m3u8() {
    assert!(is_hls_url("https://example.com/stream.m3u8"));
    assert!(is_hls_url("https://example.com/stream.M3U8"));
    assert!(is_hls_url("https://example.com/stream.m3u8?token=abc"));
    assert!(is_hls_url("https://example.com/path/index.m3u8#fragment"));
}

#[test]
fn test_is_hls_url_m3u() {
    assert!(is_hls_url("https://example.com/stream.m3u"));
    assert!(is_hls_url("https://example.com/stream.M3U"));
}

#[test]
fn test_is_hls_url_not_hls() {
    assert!(!is_hls_url("https://example.com/video.mp4"));
    assert!(!is_hls_url("https://example.com/stream.mpd"));
    assert!(!is_hls_url("https://example.com/file.ts"));
}

#[test]
fn test_parse_m3u8_bytes_rejects_non_playlist_content() {
    // 拿 .m3u8 扩展名装普通文件列表的场景（WebDAV/网盘把曲目清单恰好命
    // 名为 .m3u8，无 #EXTM3U 头）：分类必须是 NotAnHlsPlaylist 而非泛化
    // 的 Other，这样调用方（`run_hls_download`）才能把它与"内容合法但
    // 下游步骤失败"的真实 HLS 错误区分开，退回普通 HTTP 下载器而不是
    // 上报终态失败。
    let content = "01. \u{9727}\u{6708}\u{306f}\u{308b}\u{304b} - break time.flac\r\n\
                        02. \u{9727}\u{6708}\u{306f}\u{308b}\u{304b} - vocal off.flac\r\n"
        .as_bytes();
    let err = match parse_m3u8_bytes("https://example.com/list.m3u8", content) {
        Ok(_) => panic!("non-playlist content must not parse as a valid M3U8 playlist"),
        Err(e) => e,
    };
    assert!(
        matches!(err, DownloadError::NotAnHlsPlaylist(_)),
        "expected NotAnHlsPlaylist, got {err:?}"
    );
}

#[test]
fn test_parse_m3u8_bytes_accepts_valid_playlist() {
    // 对照组：合法播放列表必须继续正常解析，不能被误分类为
    // NotAnHlsPlaylist。
    let playlist = "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:6\n\
                         #EXTINF:6.000,\nseg0.ts\n#EXT-X-ENDLIST\n";
    assert!(parse_m3u8_bytes("https://example.com/list.m3u8", playlist.as_bytes()).is_ok());
}

#[test]
fn test_resolve_uri_absolute() {
    assert_eq!(
        resolve_uri(
            "https://cdn.example.com/live/master.m3u8",
            "https://other.com/seg.ts"
        ),
        "https://other.com/seg.ts"
    );
}

#[test]
fn test_resolve_uri_relative() {
    assert_eq!(
        resolve_uri("https://cdn.example.com/live/master.m3u8", "segment0.ts"),
        "https://cdn.example.com/live/segment0.ts"
    );
}

#[test]
fn test_resolve_uri_absolute_path() {
    assert_eq!(
        resolve_uri("https://cdn.example.com/live/master.m3u8", "/data/seg.ts"),
        "https://cdn.example.com/data/seg.ts"
    );
}

#[test]
fn test_parse_iv_hex_with_prefix() {
    let iv = parse_iv_hex("0x00000000000000000000000000000001").unwrap_or([0; 16]);
    let mut expected = [0u8; 16];
    expected[15] = 1;
    assert_eq!(iv, expected);
}

#[test]
fn test_parse_iv_hex_without_prefix() {
    let iv = parse_iv_hex("00000000000000000000000000000002").unwrap_or([0; 16]);
    let mut expected = [0u8; 16];
    expected[15] = 2;
    assert_eq!(iv, expected);
}

#[test]
fn test_compute_default_iv() {
    let iv = compute_default_iv(0, 0);
    assert_eq!(iv, [0u8; 16]);

    let iv = compute_default_iv(0, 1);
    let mut expected = [0u8; 16];
    expected[15] = 1;
    assert_eq!(iv, expected);

    let iv = compute_default_iv(100, 5);
    let mut expected = [0u8; 16];
    let seq: u64 = 105;
    expected[8..16].copy_from_slice(&seq.to_be_bytes());
    assert_eq!(iv, expected);
}

#[test]
fn test_is_hls_ftp_m3u8() {
    // FTP URL with .m3u8 extension — still detected as HLS
    assert!(is_hls_url("ftp://example.com/stream.m3u8"));
}

// --- F036: decrypt_segment padding handling ---

#[test]
fn test_decrypt_segment_pkcs7_roundtrip() {
    // 块对齐明文经 PKCS7 加密后,decrypt_segment 应正确解出原文。
    let key = [0x11u8; 16];
    let iv = [0x22u8; 16];
    let plaintext = b"hello world, hls!".to_vec(); // 17 bytes -> padded to 32
    let Some(mut ct) = encrypt_pkcs7(&plaintext, &key, &iv) else {
        panic!("test fixture encryption failed");
    };
    assert_eq!(ct.len() % 16, 0, "pkcs7 ciphertext must be block-aligned");
    let out = decrypt_segment(&mut ct, &key, &iv, 0);
    match out {
        Ok(decoded) => assert_eq!(decoded, plaintext),
        Err(e) => panic!("pkcs7 decrypt should succeed: {e}"),
    }
}

#[test]
fn test_decrypt_segment_nopadding_when_unaligned() {
    // 源省略填充导致密文非块对齐:decrypt_segment 应走 NoPadding 解出
    // 对齐前缀,丢弃尾部不足一块的残余字节,而非整体失败(F036 核心)。
    let key = [0x33u8; 16];
    let iv = [0x44u8; 16];
    let plaintext = [0xABu8; 48]; // 3 blocks, no padding
    let Some(ct_aligned) = encrypt_nopad(&plaintext, &key, &iv) else {
        panic!("test fixture nopadding encryption failed");
    };
    // 追加 5 字节"残余",模拟非块对齐密文(总长 53)。
    let mut ct = ct_aligned.clone();
    ct.extend_from_slice(&[0x99u8; 5]);
    assert_ne!(ct.len() % 16, 0, "fixture must be unaligned");

    let out = decrypt_segment(&mut ct, &key, &iv, 7);
    match out {
        // 仅解出对齐前缀(48 字节),尾部 5 字节被丢弃。
        Ok(decoded) => assert_eq!(decoded, plaintext.to_vec()),
        Err(e) => panic!("nopadding fallback should succeed for unaligned data: {e}"),
    }
}

#[test]
fn test_decrypt_segment_aligned_wrong_key_errors() {
    // 块对齐但 PKCS7 解密失败(错误密钥)时,必须报错而非 fallback,
    // 避免掩盖真实解密失败(F036 安全约束)。
    let key = [0x55u8; 16];
    let iv = [0x66u8; 16];
    let plaintext = b"some aligned data here padded".to_vec();
    let Some(mut ct) = encrypt_pkcs7(&plaintext, &key, &iv) else {
        panic!("test fixture encryption failed");
    };
    let wrong_key = [0x00u8; 16];
    // 用错误密钥解密块对齐数据:绝大多数情况下 PKCS7 校验失败。
    let out = decrypt_segment(&mut ct, &wrong_key, &iv, 3);
    // 不强制必然 Err(理论上极小概率出现"看似合法"的尾字节),但若 Err
    // 必须携带段索引以便诊断;此处主要验证不会 panic 且未走 NoPadding
    // 静默通过——只要是 Ok 也应解码为非原文。
    match out {
        Err(e) => assert!(
            e.to_string().contains("segment 3"),
            "error must carry segment index for diagnostics: {e}"
        ),
        Ok(decoded) => assert_ne!(decoded, plaintext),
    }
}

#[test]
fn test_decrypt_segment_too_short_errors() {
    // 不足一个完整块(< 16 字节)无法解密,应返回携带段索引的错误。
    let key = [0x77u8; 16];
    let iv = [0x88u8; 16];
    let mut data = vec![0x01u8; 10];
    let out = decrypt_segment(&mut data, &key, &iv, 9);
    match out {
        Err(e) => assert!(e.to_string().contains("segment 9"), "got: {e}"),
        Ok(_) => panic!("data shorter than one AES block must error"),
    }
}

#[test]
fn test_decrypt_segment_empty_is_ok_empty() {
    // BUG-HLS-EMPTY-SEGMENT-PKCS7:加密段下载到 0 字节时必须短路返回空,
    // 而非走 PKCS7 分支报 UnpadError 把整个下载当永久失败中止。
    let key = [0x12u8; 16];
    let iv = [0x34u8; 16];
    let mut data: Vec<u8> = Vec::new();
    match decrypt_segment(&mut data, &key, &iv, 0) {
        Ok(out) => assert!(out.is_empty(), "empty ciphertext must decrypt to empty"),
        Err(e) => panic!("empty input must not error: {e}"),
    }
}

// --- BUG-HLS-MEDIASEQ-OVERFLOW: saturating IV sequence ---

#[test]
fn test_compute_default_iv_saturates_no_overflow() {
    // media_sequence 接近 u64::MAX 时,序号加法必须饱和而非 panic/回绕。
    let iv = compute_default_iv(u64::MAX, 5);
    let mut expected = [0u8; 16];
    // 饱和到 u64::MAX → 低 8 字节全 0xFF。
    expected[8..16].copy_from_slice(&u64::MAX.to_be_bytes());
    assert_eq!(iv, expected);
}

// --- F040: resume checkpoint parsing (backward compatibility) ---

#[test]
fn test_parse_resume_checkpoint_three_fields() {
    assert_eq!(parse_resume_checkpoint("5:1024:42"), (5, 1024, Some(42)));
}

#[tokio::test]
async fn initial_playlist_read_aborts_oversize_chunked_body_before_eof()
-> Result<(), Box<dyn std::error::Error>> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?;
    let (release, held_open) = tokio::sync::oneshot::channel::<()>();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await?;
        let mut request = [0u8; 1024];
        let _count = socket.read(&mut request).await?;
        socket
            .write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n")
            .await?;
        const CHUNK_SIZE: usize = 64 * 1024;
        let mut chunk = format!("{CHUNK_SIZE:x}\r\n").into_bytes();
        chunk.resize(chunk.len() + CHUNK_SIZE, b' ');
        chunk.extend_from_slice(b"\r\n");
        for _ in 0..crate::hls_downloader::segment::MAX_SMALL_RESPONSE / CHUNK_SIZE {
            socket.write_all(&chunk).await?;
        }
        socket.write_all(b"1\r\nx\r\n").await?;
        held_open.await.map_err(std::io::Error::other)
    });
    let client = reqwest::Client::builder().no_proxy().build()?;
    let response = client
        .get(format!("http://{address}/large.m3u8"))
        .send()
        .await?;
    assert_eq!(response.content_length(), None);
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        crate::hls_downloader::segment::read_small(response),
    )
    .await;
    release
        .send(())
        .map_err(|()| "oversized playlist fixture exited early")?;
    server.await??;
    assert!(
        matches!(result?, Err(DownloadError::Other(message)) if message.contains("exceeds 16 MiB"))
    );
    Ok(())
}

#[test]
fn test_parse_resume_checkpoint_two_fields_legacy() {
    // 旧格式无 media_sequence -> None。
    assert_eq!(parse_resume_checkpoint("3:512"), (3, 512, None));
}

#[test]
fn test_parse_resume_checkpoint_idx_only_legacy() {
    // 更早格式仅有 idx -> byte_offset 视为 0,media_sequence 未知。
    assert_eq!(parse_resume_checkpoint("7"), (7, 0, None));
}

#[test]
fn test_parse_resume_checkpoint_garbage() {
    // 完全无法解析 -> (0, 0, None),等同于不 resume。
    assert_eq!(parse_resume_checkpoint("not-a-number"), (0, 0, None));
    assert_eq!(parse_resume_checkpoint(""), (0, 0, None));
}

// --- F016: relative URI resolution against (redirect-final) base ---

#[test]
fn test_resolve_uri_cross_host_base() {
    // media playlist 重定向到 CDN 后,相对段 URI 应拼到 CDN 主机。
    assert_eq!(
        resolve_uri("https://cdn.example.com/path/media.m3u8", "seg1.ts"),
        "https://cdn.example.com/path/seg1.ts"
    );
}

// --- #275: concurrency selection bounds ---

#[test]
fn test_hls_concurrency_auto_uses_default() {
    // segment_count <= 0 means "auto": fall back to DEFAULT, but never
    // exceed the number of remaining segments.
    assert_eq!(hls_concurrency(0, 100), DEFAULT_HLS_CONCURRENCY);
    assert_eq!(hls_concurrency(-1, 100), DEFAULT_HLS_CONCURRENCY);
    assert_eq!(hls_concurrency(0, 3), 3);
}

#[test]
fn test_hls_concurrency_respects_user_value() {
    assert_eq!(hls_concurrency(4, 100), 4);
    assert_eq!(hls_concurrency(1, 100), 1);
}

#[test]
fn test_hls_concurrency_clamped_to_max() {
    // Never exceed the connection-pool ceiling even if the user asks for more.
    assert_eq!(hls_concurrency(999, 100), MAX_HLS_CONCURRENCY);
    assert_eq!(hls_concurrency(i32::MAX, 100), MAX_HLS_CONCURRENCY);
}

#[test]
fn test_hls_concurrency_never_below_one() {
    // Even with zero remaining (shouldn't happen — guarded earlier), the
    // semaphore must be created with at least one permit.
    assert_eq!(hls_concurrency(8, 0), 1);
    assert_eq!(hls_concurrency(0, 1), 1);
}

#[test]
fn test_hls_concurrency_capped_by_remaining() {
    // Spawning more workers than segments left is wasteful; cap at remaining.
    assert_eq!(hls_concurrency(16, 5), 5);
    assert_eq!(hls_concurrency(8, 2), 2);
}

// --- #682: EXT-X-MAP (fMP4/CMAF init segment) support ---

#[test]
fn test_parse_m3u8_bytes_without_map_is_ts() {
    // Baseline regression: plain MPEG-TS media playlists (no EXT-X-MAP)
    // must keep parsing with `has_map=false` and no `map` on any segment.
    let base_url = "https://cdn.example.com/live/media.m3u8";
    let playlist = "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:6\n\
#EXT-X-MEDIA-SEQUENCE:0\n#EXTINF:6.000,\nseg0.ts\n#EXT-X-ENDLIST\n";
    let content = match parse_m3u8_bytes(base_url, playlist.as_bytes()) {
        Ok(c) => c,
        Err(e) => panic!("plain TS playlist must parse, got error: {e}"),
    };
    match content {
        M3u8Content::Media {
            segments, has_map, ..
        } => {
            assert!(!has_map, "no EXT-X-MAP present -> has_map must be false");
            assert!(segments[0].map.is_none());
        }
        M3u8Content::Master { .. } => panic!("expected media playlist"),
    }
}

#[test]
fn test_parse_m3u8_bytes_ext_x_map_sticky_across_segments() {
    // EXT-X-MAP must no longer be rejected (#682) and must stick to every
    // segment that follows it (RFC 8216 §4.3.2.4), not just the segment the
    // tag is textually attached to.
    let base_url = "https://cdn.example.com/live/media.m3u8";
    let playlist = "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:6\n\
#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-MAP:URI=\"init.mp4\"\n\
#EXTINF:6.000,\nseg0.m4s\n#EXTINF:6.000,\nseg1.m4s\n#EXT-X-ENDLIST\n";
    let content = match parse_m3u8_bytes(base_url, playlist.as_bytes()) {
        Ok(c) => c,
        Err(e) => panic!("EXT-X-MAP playlist must parse, got error: {e}"),
    };
    match content {
        M3u8Content::Media {
            segments, has_map, ..
        } => {
            assert!(has_map);
            assert_eq!(segments.len(), 2);
            let expected_uri = "https://cdn.example.com/live/init.mp4";
            for (i, seg) in segments.iter().enumerate() {
                match &seg.map {
                    Some(m) => {
                        assert_eq!(m.uri, expected_uri, "segment {i} map uri mismatch");
                        assert_eq!(m.byte_range, None);
                    }
                    None => panic!("segment {i} must carry the sticky EXT-X-MAP"),
                }
            }
            // Stickiness: both segments resolve to the identical map.
            assert!(
                segments[0].map == segments[1].map,
                "map must be identical across segments sharing one EXT-X-MAP tag"
            );
        }
        M3u8Content::Master { .. } => panic!("expected media playlist"),
    }
}

#[test]
fn test_parse_m3u8_bytes_ext_x_map_byte_range() {
    // EXT-X-MAP's BYTERANGE attribute uses the same `<length>@<offset>`
    // grammar as EXT-X-BYTERANGE; unlike segment byte-ranges, a missing
    // offset means 0 (no cross-tag implicit chaining for init segments).
    let base_url = "https://cdn.example.com/live/media.m3u8";
    let playlist = "#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:6\n\
#EXT-X-MEDIA-SEQUENCE:0\n#EXT-X-MAP:URI=\"init.mp4\",BYTERANGE=\"800@100\"\n\
#EXTINF:6.000,\nseg0.m4s\n#EXT-X-ENDLIST\n";
    let content = match parse_m3u8_bytes(base_url, playlist.as_bytes()) {
        Ok(c) => c,
        Err(e) => panic!("EXT-X-MAP with BYTERANGE must parse, got error: {e}"),
    };
    match content {
        M3u8Content::Media { segments, .. } => match &segments[0].map {
            Some(m) => assert_eq!(m.byte_range, Some((100, 800)), "(offset, length)"),
            None => panic!("segment must carry map"),
        },
        M3u8Content::Master { .. } => panic!("expected media playlist"),
    }
}

// --- #682: writer-side init-segment prepend decision ---

#[test]
fn test_should_write_init() {
    let map_a = ("https://cdn.example.com/init.mp4".to_string(), None);
    let map_b = (
        "https://cdn.example.com/init2.mp4".to_string(),
        Some((0u64, 100u64)),
    );

    // MPEG-TS segment (no map in effect) never needs an init write.
    assert!(!should_write_init(None, None));
    assert!(!should_write_init(Some(&map_a), None));

    // First appearance of a map (nothing written to disk yet) -> write it.
    assert!(should_write_init(None, Some(&map_a)));

    // Same map as the one already on disk -> skip, avoid duplicating bytes.
    assert!(!should_write_init(Some(&map_a), Some(&map_a)));

    // Playlist switched to a different init segment -> write again.
    assert!(should_write_init(Some(&map_a), Some(&map_b)));
}

use crate::hls_downloader::playlist::HlsVariant;
use crate::hls_downloader::playlist::VariantId;
use crate::hls_downloader::playlist::match_saved_variant;
use crate::hls_downloader::playlist::parse_checkpoint_variant;
use crate::hls_downloader::segment::HlsRequestCtx;
use crate::hls_downloader::segment::SegmentTransport;
use crate::hls_downloader::transfer::format_resume_checkpoint;
use crate::hls_downloader::transfer::resume_is_usable;

fn variant(bandwidth: u64, resolution: Option<(u64, u64)>, uri: &str) -> HlsVariant {
    HlsVariant {
        bandwidth,
        average_bandwidth: None,
        resolution,
        uri: uri.to_string(),
        audio_uri: None,
    }
}

#[test]
fn parse_iv_hex_rejects_multibyte_without_panic() {
    // 32 字节但含多字节字符:按字节切片会落在字符中间。
    let iv = format!("0中{}", "a".repeat(28));
    assert_eq!(iv.len(), 32);
    assert!(parse_iv_hex(&iv).is_err());
}

#[test]
fn checkpoint_roundtrips_selected_variant_and_stays_backward_compatible() {
    let v = variant(
        2_000_000,
        Some((1280, 720)),
        "https://cdn.example.com/v/720/index.m3u8?token=abc",
    );
    let id = VariantId::of(&v);
    assert_eq!(id.path, "/v/720/index.m3u8");
    let cp = format_resume_checkpoint(5, 1024, 0, Some(&id.encode()));
    assert_eq!(parse_resume_checkpoint(&cp), (5, 1024, Some(0)));
    assert_eq!(parse_checkpoint_variant(&cp), Some(id));
    // 旧格式没有变体段。
    assert_eq!(parse_checkpoint_variant("5:1024:0"), None);
    assert_eq!(parse_checkpoint_variant("5:1024"), None);
    // 无分辨率的变体同样可往返。
    let no_res = VariantId::of(&variant(1, None, "https://a.example/x.m3u8"));
    assert_eq!(VariantId::decode(&no_res.encode()), Some(no_res));
}

#[test]
fn match_saved_variant_survives_rotated_signature_token() {
    let saved = VariantId::of(&variant(
        2_000_000,
        Some((1280, 720)),
        "https://a.example/720/i.m3u8?token=old",
    ));
    let variants = [
        variant(
            800_000,
            Some((640, 360)),
            "https://a.example/360/i.m3u8?token=new",
        ),
        variant(
            2_000_000,
            Some((1280, 720)),
            "https://a.example/720/i.m3u8?token=new",
        ),
    ];
    assert_eq!(match_saved_variant(&variants, &saved), Some(1));
}

#[test]
fn match_saved_variant_rejects_ambiguous_or_missing() {
    let variants = [
        variant(2_000_000, Some((1280, 720)), "https://a.example/a/x.m3u8"),
        variant(2_000_000, Some((1280, 720)), "https://a.example/b/y.m3u8"),
    ];
    // 画质相同无法区分、path 也对不上 -> 不能猜。
    let ambiguous = VariantId {
        bandwidth: 2_000_000,
        resolution: Some((1280, 720)),
        path: "/c/z.m3u8".to_string(),
    };
    assert_eq!(match_saved_variant(&variants, &ambiguous), None);
    // 画质变了但 path 唯一对应 -> 按 path 找回。
    let by_path = VariantId {
        bandwidth: 1,
        resolution: None,
        path: "/b/y.m3u8".to_string(),
    };
    assert_eq!(match_saved_variant(&variants, &by_path), Some(1));
    let missing = VariantId {
        bandwidth: 1,
        resolution: None,
        path: "/nope.m3u8".to_string(),
    };
    assert_eq!(match_saved_variant(&variants, &missing), None);
}

#[test]
fn resume_is_usable_guards_prefix_validity() {
    assert!(resume_is_usable(3, 100, 120, 10, false, false));
    // 检查点段数超过新播放列表:前缀无法对齐。
    assert!(!resume_is_usable(11, 100, 120, 10, false, false));
    assert!(resume_is_usable(10, 100, 120, 10, false, false));
    assert!(!resume_is_usable(0, 100, 120, 10, false, false));
    assert!(!resume_is_usable(3, 0, 120, 10, false, false));
    assert!(!resume_is_usable(3, 100, 0, 10, false, false));
    assert!(!resume_is_usable(3, 100, 99, 10, false, false));
    assert!(!resume_is_usable(3, 100, 120, 10, true, false));
    assert!(!resume_is_usable(3, 100, 120, 10, false, true));
}

/// 清单引出的请求均以用户清单 URL 为锚点：Cookie 按同站作用域，
/// 敏感头仅同源发送；普通自定义头跨站保留，凭据不随 https → http 降级。
#[test]
fn segment_credentials_follow_manifest_scope() {
    let mut identity = crate::request_spec::RequestSpec::empty_get();
    identity.cookies = "sid=1".to_string();
    identity
        .extra_headers
        .insert("Authorization".to_string(), "Bearer t".to_string());
    identity
        .extra_headers
        .insert("Proxy-Authorization".to_string(), "Basic x".to_string());
    identity
        .extra_headers
        .insert("X-Token".to_string(), "private-token".to_string());
    identity
        .extra_headers
        .insert("X-Editor".to_string(), "keep".to_string());
    let spec = crate::http_exchange::DownloadSpec::new(identity.clone());
    let ctx = HlsRequestCtx {
        spec: &spec,
        header_origin_url: "https://www.site.example/master.m3u8",
    };
    let client = reqwest::Client::new();
    let sent = |url: &str| {
        let request = ctx.get(&client, url, &identity).first_hop();
        let has = |name: &str| request.headers().contains_key(name);
        (
            has("cookie"),
            has("authorization") && has("proxy-authorization"),
            has("x-token"),
            has("x-editor"),
        )
    };

    assert_eq!(
        sent("https://www.site.example/seg0.ts"),
        (true, true, true, true)
    );
    assert_eq!(
        sent("https://cdn.site.example/seg0.ts"),
        (true, false, false, true)
    );
    assert_eq!(
        sent("https://www.site.example:8443/seg0.ts"),
        (true, false, false, true)
    );
    assert_eq!(
        sent("https://cdn.other.example/seg0.ts"),
        (false, false, false, true)
    );
    assert_eq!(
        sent("http://www.site.example/seg0.ts"),
        (false, false, false, true)
    );
}

#[test]
fn playlist_with_bom_and_leading_whitespace_parses() {
    let playlist = b"\xEF\xBB\xBF\n  #EXTM3U\n#EXT-X-TARGETDURATION:6\n#EXTINF:6.0,\nseg0.ts\n#EXT-X-ENDLIST\n";
    assert!(parse_m3u8_bytes("https://example.com/a.m3u8", playlist).is_ok());
}

#[test]
fn ext_x_bitrate_is_sticky_and_skips_byte_range_segments() -> Result<(), DownloadError> {
    let playlist = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n\
                        #EXT-X-BITRATE:1200\n#EXTINF:6,\ns0.ts\n#EXTINF:6,\ns1.ts\n\
                        #EXT-X-BYTERANGE:100@0\n#EXTINF:6,\nall.ts\n\
                        #EXT-X-BITRATE:800\n#EXTINF:6,\ns3.ts\n#EXT-X-ENDLIST\n";
    let M3u8Content::Media { segments, .. } =
        parse_m3u8_bytes("https://example.com/a.m3u8", playlist.as_bytes())?
    else {
        panic!("expected media playlist");
    };
    let rates: Vec<Option<u64>> = segments.iter().map(|s| s.bitrate_kbps).collect();
    assert_eq!(rates, [Some(1200), Some(1200), None, Some(800)]);
    Ok(())
}

#[test]
fn media_playlist_live_flag() {
    let base = "https://example.com/a.m3u8";
    let live_of = |body: &str| match parse_m3u8_bytes(base, body.as_bytes()) {
        Ok(M3u8Content::Media { live, .. }) => live,
        _ => panic!("expected media playlist"),
    };
    let head = "#EXTM3U\n#EXT-X-TARGETDURATION:6\n";
    let seg = "#EXTINF:6.0,\nseg0.ts\n";
    assert!(live_of(&format!("{head}{seg}")));
    assert!(!live_of(&format!("{head}{seg}#EXT-X-ENDLIST\n")));
    assert!(!live_of(&format!("{head}#EXT-X-PLAYLIST-TYPE:VOD\n{seg}")));
    assert!(live_of(&format!("{head}#EXT-X-PLAYLIST-TYPE:EVENT\n{seg}")));
}

#[test]
fn master_skips_iframe_variants_and_reports_external_audio() {
    let master = "#EXTM3U\n\
#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"en\",DEFAULT=YES,URI=\"audio/en.m3u8\"\n\
#EXT-X-STREAM-INF:BANDWIDTH=800000,RESOLUTION=640x360,AUDIO=\"aud\"\n\
v360.m3u8\n\
#EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=9000000,RESOLUTION=1920x1080,URI=\"iframe.m3u8\"\n";
    match parse_m3u8_bytes("https://example.com/m.m3u8", master.as_bytes()) {
        Ok(M3u8Content::Master { variants }) => {
            assert_eq!(variants.len(), 1, "I-frame variant must be skipped");
            assert_eq!(variants[0].bandwidth, 800_000);
            assert_eq!(
                variants[0].audio_uri.as_deref(),
                Some("https://example.com/audio/en.m3u8")
            );
        }
        _ => panic!("expected master playlist"),
    }
}

/// 起一个只接受一次连接的服务器:`send_headers` 为 true 时先发响应头和部分
/// body 再挂住,否则读完请求后什么都不发;返回地址与释放信号。
async fn stalling_server(
    send_headers: bool,
) -> Result<(std::net::SocketAddr, tokio::sync::oneshot::Sender<()>), std::io::Error> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?;
    let (release_tx, release_rx) = tokio::sync::oneshot::channel::<()>();
    tokio::spawn(async move {
        let Ok((mut socket, _)) = listener.accept().await else {
            return;
        };
        let mut request = [0u8; 1024];
        let received = socket
            .read(&mut request)
            .await
            .expect("read stalled fixture request");
        if received == 0 {
            return;
        }
        if send_headers {
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\nConnection: close\r\n\r\nhello",
                )
                .await
                .expect("write stalled fixture response");
        }
        release_rx.await.expect("release stalled fixture");
    });
    Ok((address, release_tx))
}

/// 签名过期的 CDN 用 200 返回网页：不能当成分片；只是标错类型的真实分片照收。
#[tokio::test]
async fn an_html_page_is_not_a_media_segment() -> Result<(), Box<dyn std::error::Error>> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    for (body, accepted) in [
        (&b"<!DOCTYPE html><html>expired</html>"[..], false),
        (b"\x47media-bytes", true),
    ] {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
        let url = format!("http://{}/segment.ts", listener.local_addr()?);
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await?;
            let mut request = [0u8; 1024];
            let received = socket.read(&mut request).await?;
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(head.as_bytes()).await?;
            socket.write_all(body).await?;
            Ok::<_, std::io::Error>(received)
        });
        let client = reqwest::Client::builder().no_proxy().build()?;
        let meter = crate::hls_downloader::segment::SegmentMeter::new(
            crate::speed_limiter::SpeedLimiter::new(0),
        );
        let cancel = tokio_util::sync::CancellationToken::new();
        let spec =
            crate::http_exchange::DownloadSpec::new(crate::request_spec::RequestSpec::empty_get());
        let ctx = HlsRequestCtx {
            spec: &spec,
            header_origin_url: &url,
        };
        let transport = SegmentTransport {
            client: &client,
            ctx: &ctx,
            cancel_token: &cancel,
            meter: &meter,
            progress: None,
            header_timeout: std::time::Duration::from_secs(5),
            idle_timeout: std::time::Duration::from_secs(5),
        };
        let result =
            crate::hls_downloader::segment::download_segment_once(&transport, &url, None, 0).await;
        assert!(server.await?? > 0);
        assert_eq!(result.is_ok(), accepted);
    }
    Ok(())
}

async fn stalled_segment_error(send_headers: bool) -> Result<String, Box<dyn std::error::Error>> {
    let (address, release_tx) = stalling_server(send_headers).await?;
    let client = reqwest::Client::builder().no_proxy().build()?;
    let meter = crate::hls_downloader::segment::SegmentMeter::new(
        crate::speed_limiter::SpeedLimiter::new(0),
    );
    let cancel = tokio_util::sync::CancellationToken::new();
    let url = format!("http://{address}/segment.ts");
    let spec =
        crate::http_exchange::DownloadSpec::new(crate::request_spec::RequestSpec::empty_get());
    let ctx = HlsRequestCtx {
        spec: &spec,
        header_origin_url: &url,
    };
    let transport = SegmentTransport {
        client: &client,
        ctx: &ctx,
        cancel_token: &cancel,
        meter: &meter,
        progress: None,
        header_timeout: std::time::Duration::from_millis(200),
        idle_timeout: std::time::Duration::from_millis(200),
    };
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        crate::hls_downloader::segment::download_segment_once(&transport, &url, None, 0),
    )
    .await?;
    release_tx
        .send(())
        .map_err(|()| "stalled fixture exited before release")?;
    match result {
        Err(crate::hls_downloader::segment::RequestFailure::Retryable(DownloadError::Other(
            message,
        ))) => Ok(message),
        other => Err(format!("expected stalled error, got ok={}", other.is_ok()).into()),
    }
}

#[tokio::test]
async fn segment_body_stall_is_reported_as_stalled() -> Result<(), Box<dyn std::error::Error>> {
    let message = stalled_segment_error(true).await?;
    assert!(message.contains("stalled"), "{message}");
    Ok(())
}

#[tokio::test]
async fn segment_header_stall_is_reported_as_stalled() -> Result<(), Box<dyn std::error::Error>> {
    let message = stalled_segment_error(false).await?;
    assert!(message.contains("stalled"), "{message}");
    Ok(())
}

#[test]
fn audio_track_tag_ignores_signed_query() {
    assert_eq!(
        crate::hls_downloader::audio::audio_track_tag(
            "https://cdn.example.com/a/en.m3u8?token=aaa&exp=1"
        ),
        crate::hls_downloader::audio::audio_track_tag(
            "https://cdn.example.com/a/en.m3u8?token=bbb&exp=2"
        )
    );
    assert_ne!(
        crate::hls_downloader::audio::audio_track_tag("https://cdn.example.com/a/en.m3u8"),
        crate::hls_downloader::audio::audio_track_tag("https://cdn.example.com/a/fr.m3u8")
    );
}

#[test]
fn write_failure_reports_full_disk_as_actionable_error() {
    let full = std::io::Error::from(std::io::ErrorKind::StorageFull);
    match super::write_failure(full) {
        DownloadError::Other(message) => assert!(message.contains("磁盘空间不足")),
        other => panic!("expected Other, got {other}"),
    }
    let denied = std::io::Error::from(std::io::ErrorKind::PermissionDenied);
    assert!(matches!(super::write_failure(denied), DownloadError::Io(_)));
}

/// 按路径返回固定 body 的服务器(404 兜底),记录收到的请求路径。
async fn static_server(
    routes: Vec<(&'static str, Vec<u8>)>,
) -> Result<
    (
        std::net::SocketAddr,
        std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    ),
    std::io::Error,
> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?;
    let hits = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let served = std::sync::Arc::clone(&hits);
    let routes = std::sync::Arc::new(routes);
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let routes = std::sync::Arc::clone(&routes);
            let served = std::sync::Arc::clone(&served);
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let Ok(n) = socket.read(&mut buf).await else {
                    return;
                };
                let request = String::from_utf8_lossy(&buf[..n]).into_owned();
                let path = request
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_owned();
                if let Ok(mut hits) = served.lock() {
                    hits.push(path.clone());
                }
                let body = routes
                    .iter()
                    .find(|(route, _)| *route == path)
                    .map(|(_, body)| body.clone());
                let response = match body {
                    Some(body) => {
                        let mut response = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        )
                        .into_bytes();
                        response.extend(body);
                        response
                    }
                    None => {
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_vec()
                    }
                };
                if let Err(error) = socket.write_all(&response).await {
                    tracing::debug!(%error, "HLS fixture client disconnected");
                }
            });
        }
    });
    Ok((address, hits))
}

fn scratch_dir(tag: &str) -> std::path::PathBuf {
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or_default();
    let dir =
        std::env::temp_dir().join(format!("fluxdown_hls_{tag}_{}_{nanos}", std::process::id()));
    std::fs::create_dir_all(&dir).expect("create HLS fixture directory");
    dir
}

const AUDIO_SEGMENTS: [&[u8]; 3] = [b"AAAA-0000", b"BBBB-1111-22", b"CCCC-3"];

/// 以固定的 3 段音轨跑一次 `run_audio_track`,返回 `(总字节, 进度原子值)`。
async fn run_audio_fixture(
    address: std::net::SocketAddr,
    temp_path: &std::path::Path,
    db: &crate::db::Db,
    is_resume: bool,
) -> Result<(i64, i64), Box<dyn std::error::Error>> {
    let playlist_url = format!("http://{address}/audio/index.m3u8");
    let segments: Vec<crate::hls_downloader::playlist::HlsSegment> = (0..AUDIO_SEGMENTS.len())
        .map(|i| crate::hls_downloader::playlist::HlsSegment {
            uri: format!("http://{address}/audio/seg{i}.ts"),
            duration: 1.0,
            key: None,
            byte_range: None,
            bitrate_kbps: None,
            discontinuity: false,
            map: None,
            sequence: i as u64,
            gap: false,
            timing: super::resume::SegmentTiming::default(),
        })
        .collect();
    let written = std::sync::Arc::new(crate::hls_downloader::size_estimate::TrackProgress::new(
        &segments,
    ));
    let run = crate::hls_downloader::audio::AudioRun {
        track: crate::hls_downloader::audio::AudioTrack {
            segments,
            media_sequence: 0,
            live_target: None,
            raw: bytes::Bytes::new(),
            filter: String::new(),
            filter_key: "hls_audio_filter_t-audio".into(),
            playlist_url: playlist_url.clone(),
            temp_path: temp_path.to_path_buf(),
            resume_key: crate::hls_downloader::segment::audio_resume_key("t-audio"),
            tag: crate::hls_downloader::audio::audio_track_tag(&playlist_url),
        },
        shared: std::sync::Arc::new(crate::hls_downloader::segment::SegmentShared {
            client: reqwest::Client::builder().no_proxy().build()?,
            spec: std::sync::Arc::new(crate::http_exchange::DownloadSpec::new(
                crate::request_spec::RequestSpec::empty_get(),
            )),
            playlist_url: playlist_url.clone(),
            header_origin_url: playlist_url,
            cancel: tokio_util::sync::CancellationToken::new(),
            task_id: "t-audio".to_owned(),
            db: db.clone(),
            sink: std::sync::Arc::new(crate::NoopSink),
            key_cache: std::sync::Arc::new(tokio::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            meter: crate::hls_downloader::segment::SegmentMeter::new(
                crate::speed_limiter::SpeedLimiter::new(0),
            ),
            progress: Some(std::sync::Arc::clone(&written)),
        }),
        written: std::sync::Arc::clone(&written),
        segment_limit: 2,
        connection_cap: 0,
    };
    let mut resume =
        crate::hls_downloader::audio::prepare_audio_track(&run, is_resume, false).await?;
    let file = resume.open(db, &run.track.resume_spec()).await?;
    written.resume(resume.bytes, resume.first_idx);
    let total = crate::hls_downloader::audio::run_audio_track(run, resume, file).await?;
    Ok((total, written.written()))
}

fn audio_routes() -> Vec<(&'static str, Vec<u8>)> {
    vec![
        ("/audio/seg0.ts", AUDIO_SEGMENTS[0].to_vec()),
        ("/audio/seg1.ts", AUDIO_SEGMENTS[1].to_vec()),
        ("/audio/seg2.ts", AUDIO_SEGMENTS[2].to_vec()),
    ]
}

#[tokio::test]
async fn audio_track_checkpoint_failure_preserves_durable_prefix_and_can_restart()
-> Result<(), Box<dyn std::error::Error>> {
    let (address, _) = static_server(audio_routes()).await?;
    let dir = scratch_dir("audio_checkpoint_failure");
    let temp = dir.join("clip.audio.m4a.fdownloading");
    let url = crate::db::sqlite_url(&dir.join("checkpoint.db"));
    let db = crate::db::Db::connect(&url).await?;
    let pool = sqlx::AnyPool::connect(&url).await?;
    sqlx::query("CREATE TRIGGER fail_checkpoint BEFORE INSERT ON config WHEN NEW.key = 'hls_audio_resume_t-audio' AND NEW.value NOT LIKE '0:0:%' BEGIN SELECT RAISE(ABORT, 'checkpoint write failed'); END")
            .execute(&pool).await?;
    let result = run_audio_fixture(address, &temp, &db, false).await;
    assert!(
        matches!(&result, Err(error) if error.to_string().contains("checkpoint write failed")),
        "{result:?}"
    );
    // 未落库检查点之后的段可能已在磁盘上(检查点节流);续传必须把它们截掉重下。
    assert!(std::fs::read(&temp)?.starts_with(AUDIO_SEGMENTS[0]));
    let checkpoint = db
        .get_config(&crate::hls_downloader::segment::audio_resume_key("t-audio"))
        .await?
        .unwrap_or_default();
    assert!(checkpoint.starts_with("0:0:"), "{checkpoint}");
    sqlx::query("DROP TRIGGER fail_checkpoint")
        .execute(&pool)
        .await?;
    run_audio_fixture(address, &temp, &db, true).await?;
    assert_eq!(std::fs::read(&temp)?, AUDIO_SEGMENTS.concat());
    pool.close().await;
    drop(db);
    if let Err(error) = std::fs::remove_dir_all(&dir) {
        crate::logger::report_warning("hls-test", "remove_checkpoint_fixture", &error);
    }
    Ok(())
}

#[tokio::test]
async fn audio_track_is_written_in_order_with_progress() -> Result<(), Box<dyn std::error::Error>> {
    let (address, hits) = static_server(audio_routes()).await?;
    let dir = scratch_dir("audio_order");
    let temp = dir.join("clip.audio.m4a.fdownloading");
    let db = crate::db::Db::connect("sqlite::memory:").await?;

    let (total, progress) = run_audio_fixture(address, &temp, &db, false).await?;

    let expected: Vec<u8> = AUDIO_SEGMENTS.concat();
    assert_eq!(std::fs::read(&temp)?, expected);
    assert_eq!(total, expected.len() as i64);
    assert_eq!(progress, expected.len() as i64);
    assert_eq!(hits.lock().map(|h| h.len()).unwrap_or_default(), 3);
    let checkpoint = db
        .get_config(&crate::hls_downloader::segment::audio_resume_key("t-audio"))
        .await?
        .unwrap_or_default();
    assert!(
        checkpoint.starts_with(&format!("3:{}:0:", expected.len())),
        "{checkpoint}"
    );
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[tokio::test]
async fn audio_track_resumes_from_checkpoint_and_drops_partial_tail()
-> Result<(), Box<dyn std::error::Error>> {
    let (address, hits) = static_server(audio_routes()).await?;
    let dir = scratch_dir("audio_resume");
    let temp = dir.join("clip.audio.m4a.fdownloading");
    let db = crate::db::Db::connect("sqlite::memory:").await?;

    // 前两段已完整落盘,第三段写了半截垃圾(崩溃残留)。
    let prefix: Vec<u8> = AUDIO_SEGMENTS[..2].concat();
    let mut on_disk = prefix.clone();
    on_disk.extend_from_slice(b"CC");
    std::fs::write(&temp, &on_disk)?;
    let playlist_url = format!("http://{address}/audio/index.m3u8");
    db.set_config(
        &crate::hls_downloader::segment::audio_resume_key("t-audio"),
        &crate::hls_downloader::transfer::format_resume_checkpoint(
            2,
            prefix.len() as i64,
            0,
            Some(&crate::hls_downloader::audio::audio_track_tag(
                &playlist_url,
            )),
        ),
    )
    .await?;

    let (total, _) = run_audio_fixture(address, &temp, &db, true).await?;

    let expected: Vec<u8> = AUDIO_SEGMENTS.concat();
    assert_eq!(std::fs::read(&temp)?, expected);
    assert_eq!(total, expected.len() as i64);
    let requested = hits.lock().map(|h| h.clone()).unwrap_or_default();
    assert_eq!(requested, vec!["/audio/seg2.ts".to_owned()]);
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[tokio::test]
async fn audio_track_restarts_when_checkpoint_belongs_to_another_rendition()
-> Result<(), Box<dyn std::error::Error>> {
    let (address, hits) = static_server(audio_routes()).await?;
    let dir = scratch_dir("audio_other");
    let temp = dir.join("clip.audio.m4a.fdownloading");
    let db = crate::db::Db::connect("sqlite::memory:").await?;

    let prefix: Vec<u8> = AUDIO_SEGMENTS[..2].concat();
    std::fs::write(&temp, &prefix)?;
    db.set_config(
        &crate::hls_downloader::segment::audio_resume_key("t-audio"),
        &crate::hls_downloader::transfer::format_resume_checkpoint(
            2,
            prefix.len() as i64,
            0,
            Some(&crate::hls_downloader::audio::audio_track_tag(
                "https://other.example.com/fr.m3u8",
            )),
        ),
    )
    .await?;

    let (total, _) = run_audio_fixture(address, &temp, &db, true).await?;

    // 磁盘前缀属于另一条音轨:不能拼接,必须整条重下。
    let expected: Vec<u8> = AUDIO_SEGMENTS.concat();
    assert_eq!(std::fs::read(&temp)?, expected);
    assert_eq!(total, expected.len() as i64);
    assert_eq!(hits.lock().map(|h| h.len()).unwrap_or_default(), 3);
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[tokio::test]
async fn unusable_ffmpeg_is_not_reported_available() {
    assert!(
        !crate::media_output::ffmpeg_usable(std::path::Path::new(
            "/nonexistent/dir/ffmpeg-does-not-exist"
        ))
        .await
    );
}

/// 用 `FLUXDOWN_TEST_FFMPEG` 指向的真实 ffmpeg 生成 1 秒测试 TS;未设置返回 `None`
/// (CI 无 ffmpeg 时跳过真实执行)。
fn ffmpeg_fixture(
    dir: &std::path::Path,
    name: &str,
    streams: &[&str],
) -> Option<(std::path::PathBuf, std::path::PathBuf)> {
    let ffmpeg = std::path::PathBuf::from(std::env::var("FLUXDOWN_TEST_FFMPEG").ok()?);
    let out = dir.join(name);
    let mut cmd = std::process::Command::new(&ffmpeg);
    cmd.args(["-y", "-loglevel", "error"]);
    for stream in streams {
        match *stream {
            "video" => {
                cmd.args(["-f", "lavfi", "-i", "testsrc=size=64x64:rate=10:duration=1"]);
            }
            _ => {
                cmd.args(["-f", "lavfi", "-i", "sine=frequency=440:duration=1"]);
            }
        }
    }
    for (i, stream) in streams.iter().enumerate() {
        let codec = if *stream == "video" { "-c:v" } else { "-c:a" };
        let name = if *stream == "video" { "mpeg4" } else { "aac" };
        cmd.args(["-map", &format!("{i}"), codec, name]);
    }
    let status = cmd.args(["-f", "mpegts"]).arg(&out).status().ok()?;
    status.success().then_some((ffmpeg, out))
}

fn probe_streams(ffmpeg: &std::path::Path, file: &std::path::Path) -> String {
    let output = std::process::Command::new(ffmpeg)
        .arg("-i")
        .arg(file)
        .output();
    output
        .map(|o| String::from_utf8_lossy(&o.stderr).into_owned())
        .unwrap_or_default()
}

/// 按默认 MP4 方案转封装单轨 TS,返回产物临时文件。
async fn produce_mp4(ts: &std::path::Path, ffmpeg: Option<&std::path::Path>) -> std::path::PathBuf {
    use crate::media_output::{MuxInputs, Produced};
    use crate::media_plan::{OutputPlan, SourceFormat};
    let plan = OutputPlan::global("mp4");
    let steps =
        crate::media_output::plan_steps(&plan, &plan, SourceFormat::Ts, false, ffmpeg.is_some());
    let cancel = tokio_util::sync::CancellationToken::new();
    let expected_bytes = std::fs::metadata(ts).expect("ts metadata").len();
    let (produced, fallback) = crate::media_output::produce(
        &MuxInputs {
            task_id: "t",
            video: ts,
            audio: None,
            work_dir: ts.parent().expect("ts parent"),
            ffmpeg,
            expected_bytes,
            cancel: &cancel,
            workspace: None,
        },
        &steps,
    )
    .await
    .expect("produce output");
    assert_eq!(fallback, None, "MP4 目标不应回退到其它容器");
    match produced {
        Produced::File { path, ext } => {
            assert_eq!(ext, "mp4");
            path
        }
        other => panic!("TS must be remuxed into a new MP4, got {other:?}"),
    }
}

#[tokio::test]
async fn remux_streams_ts_into_mp4_when_ffmpeg_is_available() {
    let dir = scratch_dir("remux_ffmpeg");
    let Some((ffmpeg, ts)) = ffmpeg_fixture(&dir, "clip.ts", &["video", "audio"]) else {
        eprintln!("[skip] 未设置 FLUXDOWN_TEST_FFMPEG，跳过真实 ffmpeg remux");
        std::fs::remove_dir_all(&dir).expect("remove HLS fixture directory");
        return;
    };

    let mp4 = produce_mp4(&ts, Some(ffmpeg.as_path())).await;
    let Ok(bytes) = std::fs::read(&mp4) else {
        panic!("read mp4");
    };
    assert_eq!(&bytes[4..8], b"ftyp");
    assert!(ts.exists(), "remux 不删除源 .ts,由调用方在落库后清理");
    let probe = probe_streams(&ffmpeg, &mp4);
    assert!(
        probe.contains("Video:") && probe.contains("Audio:"),
        "{probe}"
    );
    std::fs::remove_dir_all(&dir).expect("remove HLS fixture directory");
}

/// 无 ffmpeg 时走流式重封装:产出可播放的音视频 MP4,源 `.ts` 与临时文件都不留残。
#[tokio::test]
async fn remux_without_ffmpeg_streams_h264_ts_into_playable_mp4() {
    let Some(ffmpeg) = std::env::var_os("FLUXDOWN_TEST_FFMPEG").map(std::path::PathBuf::from)
    else {
        eprintln!("[skip] 未设置 FLUXDOWN_TEST_FFMPEG，跳过流式 remux 真实素材");
        return;
    };
    let dir = scratch_dir("remux_streaming");
    let ts = dir.join("clip.ts");
    let encoded = std::process::Command::new(&ffmpeg)
        .args(["-y", "-loglevel", "error"])
        .args([
            "-f",
            "lavfi",
            "-i",
            "testsrc2=size=320x240:rate=25:duration=3",
        ])
        .args([
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000:duration=3",
        ])
        .args(["-c:v", "libx264", "-c:a", "aac", "-f", "mpegts"])
        .arg(&ts)
        .status()
        .is_ok_and(|status| status.success());
    if !encoded {
        eprintln!("[skip] ffmpeg 无法编码 H.264 测试素材");
        std::fs::remove_dir_all(&dir).expect("remove HLS fixture directory");
        return;
    }
    let mp4 = produce_mp4(&ts, None).await;
    assert!(ts.exists(), "remux 不删除源 .ts,由调用方在落库后清理");
    let probe = probe_streams(&ffmpeg, &mp4);
    assert!(
        probe.contains("Video: h264") && probe.contains("Audio: aac"),
        "{probe}"
    );
    std::fs::remove_dir_all(&dir).expect("remove HLS fixture directory");
}

#[tokio::test]
async fn ffmpeg_copy_merges_separate_audio_into_video() {
    let dir = scratch_dir("mux_ffmpeg");
    let Some((ffmpeg, video)) = ffmpeg_fixture(&dir, "video.ts", &["video"]) else {
        eprintln!("[skip] 未设置 FLUXDOWN_TEST_FFMPEG，跳过真实 ffmpeg mux");
        std::fs::remove_dir_all(&dir).expect("remove HLS fixture directory");
        return;
    };
    let Some((_, audio)) = ffmpeg_fixture(&dir, "audio.ts", &["audio"]) else {
        std::fs::remove_dir_all(&dir).expect("remove HLS fixture directory");
        return;
    };
    let out = dir.join("merged.mp4.fdownloading");
    let cancel = tokio_util::sync::CancellationToken::new();

    let result = crate::media_output::copy_to_mp4(
        &video,
        Some(audio.as_path()),
        &out,
        1024,
        &cancel,
        &ffmpeg,
    )
    .await;

    assert!(result.is_ok(), "{result:?}");
    let Ok(bytes) = std::fs::read(&out) else {
        panic!("read merged");
    };
    assert_eq!(&bytes[4..8], b"ftyp");
    let probe = probe_streams(&ffmpeg, &out);
    assert!(
        probe.contains("Video:") && probe.contains("Audio:"),
        "{probe}"
    );
    std::fs::remove_dir_all(&dir).expect("remove HLS fixture directory");
}

// ---------------------------------------------------------------------
// EXT-X-KEY:METHOD=NONE — 结束加密,而非沿用上一段密钥
// ---------------------------------------------------------------------

#[test]
fn test_parse_m3u8_bytes_ext_x_key_method_none_ends_encryption() {
    // METHOD=NONE 声明其后的段为明文。该标签若被忽略,明文段会沿用上一段的
    // AES-128 密钥,下载阶段以 PKCS7 unpad 失败告终。
    let base_url = "https://cdn.example.com/live/media.m3u8";
    let playlist = "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:6\n\
#EXT-X-MEDIA-SEQUENCE:0\n\
#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\",IV=0x00000000000000000000000000000001\n\
#EXTINF:6.000,\nseg0.ts\n#EXT-X-KEY:METHOD=NONE\n#EXTINF:6.000,\nseg1.ts\n#EXT-X-ENDLIST\n";
    let content = match parse_m3u8_bytes(base_url, playlist.as_bytes()) {
        Ok(c) => c,
        Err(e) => panic!("playlist must parse, got error: {e}"),
    };
    match content {
        M3u8Content::Media { segments, .. } => {
            assert_eq!(segments.len(), 2);
            let encrypted = match &segments[0].key {
                Some(k) => k,
                None => panic!("segment 0 must stay AES-128 encrypted"),
            };
            assert!(
                encrypted.method == HlsKeyMethod::Aes128,
                "segment 0 must stay AES-128 encrypted"
            );
            assert_eq!(encrypted.uri, "https://cdn.example.com/live/key.bin");
            assert!(
                segments[1].key.is_none(),
                "METHOD=NONE must end encryption instead of inheriting the previous key"
            );
        }
        M3u8Content::Master { .. } => panic!("expected media playlist"),
    }
}

#[test]
fn test_parse_m3u8_bytes_unrelated_unknown_tag_keeps_sticky_key() {
    // 兜底只认 METHOD=NONE:其他未知标签不得改动粘性密钥状态。
    let base_url = "https://cdn.example.com/live/media.m3u8";
    let playlist = "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:6\n\
#EXT-X-MEDIA-SEQUENCE:0\n\
#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\",IV=0x00000000000000000000000000000001\n\
#EXTINF:6.000,\nseg0.ts\n#EXT-X-UNKNOWN-TAG:whatever\n#EXTINF:6.000,\nseg1.ts\n#EXT-X-ENDLIST\n";
    let content = match parse_m3u8_bytes(base_url, playlist.as_bytes()) {
        Ok(c) => c,
        Err(e) => panic!("playlist must parse, got error: {e}"),
    };
    match content {
        M3u8Content::Media { segments, .. } => {
            assert_eq!(segments.len(), 2);
            let inherited = match &segments[1].key {
                Some(k) => k,
                None => panic!("AES-128 must stay in effect across segments"),
            };
            assert!(
                inherited.method == HlsKeyMethod::Aes128,
                "AES-128 must stay in effect across segments"
            );
            assert_eq!(inherited.uri, "https://cdn.example.com/live/key.bin");
        }
        M3u8Content::Master { .. } => panic!("expected media playlist"),
    }
}

// ---------------------------------------------------------------------
// 直播录制
// ---------------------------------------------------------------------

#[test]
fn live_poll_interval_is_clamped_to_one_to_ten_seconds() {
    assert_eq!(
        crate::hls_downloader::live::live_poll_interval(0),
        std::time::Duration::from_secs(1)
    );
    assert_eq!(
        crate::hls_downloader::live::live_poll_interval(1),
        std::time::Duration::from_secs(1)
    );
    assert_eq!(
        crate::hls_downloader::live::live_poll_interval(6),
        std::time::Duration::from_secs(6)
    );
    assert_eq!(
        crate::hls_downloader::live::live_poll_interval(30),
        std::time::Duration::from_secs(10)
    );
}

#[test]
fn plan_live_segments_dedups_and_reports_gaps() {
    use crate::hls_downloader::live::LivePlan;
    use crate::hls_downloader::live::plan_live_segments;
    // 首次:取整个当前窗口。
    assert_eq!(
        plan_live_segments(None, 100, 4),
        LivePlan {
            start_idx: 0,
            missed: 0,
            regressed: false
        }
    );
    // 窗口滑动,只取序号 ≥ 期望序号的新分片。
    assert_eq!(
        plan_live_segments(Some(102), 100, 4),
        LivePlan {
            start_idx: 2,
            missed: 0,
            regressed: false
        }
    );
    // 无新分片(期望序号恰为窗口末尾之后)。
    assert_eq!(
        plan_live_segments(Some(104), 100, 4),
        LivePlan {
            start_idx: 4,
            missed: 0,
            regressed: false
        }
    );
    // 序号跳跃:期望的 98、99 已滚出窗口。
    assert_eq!(
        plan_live_segments(Some(98), 100, 4),
        LivePlan {
            start_idx: 0,
            missed: 2,
            regressed: false
        }
    );
    // 快照整体落后于已录进度(源站重启 / 旧缓存):不下载任何分片。
    assert_eq!(
        plan_live_segments(Some(500), 0, 4),
        LivePlan {
            start_idx: 4,
            missed: 0,
            regressed: true
        }
    );
}

#[test]
fn segment_jobs_carry_absolute_sequence_for_iv() {
    let mut segments: Vec<crate::hls_downloader::playlist::HlsSegment> = (0..4)
        .map(|i| crate::hls_downloader::playlist::HlsSegment {
            uri: format!("https://example.com/s{i}.ts"),
            duration: 1.0,
            key: None,
            byte_range: None,
            bitrate_kbps: None,
            discontinuity: false,
            map: None,
            sequence: 1000 + i as u64,
            gap: false,
            timing: super::resume::SegmentTiming::default(),
        })
        .collect();
    // 插件过滤掉中间一段后,剩余分片仍保留原绝对序号(隐式 IV 依赖它)。
    segments.remove(1);
    let jobs = crate::hls_downloader::segment::segment_jobs(&segments, 1);
    assert_eq!(
        jobs.iter().map(|j| (j.idx, j.sequence)).collect::<Vec<_>>(),
        vec![(1, 1002), (2, 1003)]
    );
}

/// 同一路径按请求次序依次返回不同 body(用尽后沿用最后一个);`None` = 404。
async fn sequenced_server(
    routes: Vec<(String, Vec<Option<Vec<u8>>>)>,
) -> Result<std::net::SocketAddr, std::io::Error> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?;
    let routes = std::sync::Arc::new(routes);
    let counts = std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::<
        String,
        usize,
    >::new()));
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let routes = std::sync::Arc::clone(&routes);
            let counts = std::sync::Arc::clone(&counts);
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let Ok(n) = socket.read(&mut buf).await else {
                    return;
                };
                let request = String::from_utf8_lossy(&buf[..n]).into_owned();
                let path = request
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_owned();
                let nth = match counts.lock() {
                    Ok(mut counts) => {
                        let hits = counts.entry(path.clone()).or_insert(0);
                        *hits += 1;
                        *hits - 1
                    }
                    Err(_) => 0,
                };
                let body =
                    routes
                        .iter()
                        .find(|(route, _)| *route == path)
                        .and_then(|(_, bodies)| {
                            bodies
                                .get(nth.min(bodies.len().saturating_sub(1)))
                                .cloned()
                                .flatten()
                        });
                let response = match body {
                    Some(body) => {
                        let mut response = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                            body.len()
                        )
                        .into_bytes();
                        response.extend(body);
                        response
                    }
                    None => {
                        b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                            .to_vec()
                    }
                };
                if let Err(error) = socket.write_all(&response).await {
                    tracing::debug!(%error, "HLS fixture client disconnected");
                }
            });
        }
    });
    Ok(address)
}

fn live_segment_body(sequence: u64) -> Vec<u8> {
    format!("S{sequence}-{}", "x".repeat(sequence as usize + 1)).into_bytes()
}

fn live_segment_routes(sequences: std::ops::Range<u64>) -> Vec<(String, Vec<Option<Vec<u8>>>)> {
    sequences
        .map(|n| (format!("/live/s{n}.ts"), vec![Some(live_segment_body(n))]))
        .collect()
}

fn live_playlist_text(media_sequence: u64, count: u64, end: bool) -> String {
    let mut text = format!(
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:{media_sequence}\n"
    );
    for n in media_sequence..media_sequence + count {
        text.push_str(&format!("#EXTINF:1.0,\ns{n}.ts\n"));
    }
    if end {
        text.push_str("#EXT-X-ENDLIST\n");
    }
    text
}

fn live_playlist_body(media_sequence: u64, count: u64, end: bool) -> Option<Vec<u8>> {
    Some(live_playlist_text(media_sequence, count, end).into_bytes())
}

fn live_task_ctx() -> crate::intercept::TaskCtx {
    crate::intercept::TaskCtx {
        id: "t-live".to_owned(),
        url: "http://127.0.0.1/live/index.m3u8".to_owned(),
        source_url: "http://127.0.0.1/live/index.m3u8".to_owned(),
        file_name: "live.ts".to_owned(),
        save_dir: String::new(),
        protocol: "hls",
        track_pair: false,
        is_resume: false,
    }
}

async fn live_run_fixture(
    address: std::net::SocketAddr,
    first_playlist: &str,
    temp: super::Track,
    db: &crate::db::Db,
    cancel: tokio_util::sync::CancellationToken,
    written: std::sync::Arc<std::sync::atomic::AtomicI64>,
) -> Result<super::live::LiveRun, Box<dyn std::error::Error>> {
    let playlist_url = format!("http://{address}/live/index.m3u8");
    let playlist = super::live::LivePlaylist::from_fetched(super::FetchedPlaylist {
        content: super::playlist::parse_m3u8_bytes(&playlist_url, first_playlist.as_bytes())?,
        raw: bytes::Bytes::copy_from_slice(first_playlist.as_bytes()),
    })?;
    Ok(super::live::LiveRun {
        label: "视频",
        client: reqwest::Client::builder().no_proxy().build()?,
        spec: std::sync::Arc::new(crate::http_exchange::DownloadSpec::new(
            crate::request_spec::RequestSpec::empty_get(),
        )),
        header_origin_url: playlist_url.clone(),
        playlist_url,
        playlist,
        cancel,
        task_id: "t-live".to_owned(),
        db: db.clone(),
        sink: std::sync::Arc::new(crate::NoopSink),
        key_cache: std::sync::Arc::new(tokio::sync::Mutex::new(std::collections::HashMap::new())),
        meter: super::SegmentMeter::new(crate::speed_limiter::SpeedLimiter::new(0)),
        written,
        concurrency: 3,
        temp,
        persist_with: None,
        interceptor: crate::intercept::noop(),
        task: live_task_ctx(),
        track: super::SegmentTrack::Video,
        notes: crate::intercept::ActivityNotes::new(
            db.clone(),
            std::sync::Arc::new(crate::NoopSink),
            "t-live".to_owned(),
        ),
    })
}

async fn live_scratch_dir(tag: &str) -> std::io::Result<Option<std::path::PathBuf>> {
    let dir = scratch_dir(tag);
    #[cfg(windows)]
    if crate::recording::fixtures::barrier_denied(&dir).await {
        std::fs::remove_dir_all(dir)?;
        return Ok(None);
    }
    Ok(Some(dir))
}

async fn fresh_live_temp(
    db: &crate::db::Db,
    path: &std::path::Path,
) -> Result<super::Track, DownloadError> {
    crate::recording::store::insert_test_task(db, "t-live", path).await;
    super::Track::open(
        db,
        &super::Control::new("t-live"),
        path,
        "hls_resume_t-live",
        false,
        "hls:video",
    )
    .await
}

fn concat_segments(sequences: &[u64]) -> Vec<u8> {
    sequences
        .iter()
        .flat_map(|n| live_segment_body(*n))
        .collect()
}

#[tokio::test]
async fn live_track_appends_new_segments_per_poll_until_endlist()
-> Result<(), Box<dyn std::error::Error>> {
    // 首个快照 5,6;第二次轮询窗口滑到 6,7(6 重叠);第三次 7,8 且 ENDLIST。
    let mut routes = live_segment_routes(5..9);
    routes.push((
        "/live/index.m3u8".to_owned(),
        vec![
            live_playlist_body(6, 2, false),
            live_playlist_body(7, 2, true),
        ],
    ));
    let address = sequenced_server(routes).await?;
    let Some(dir) = live_scratch_dir("live_append").await? else {
        return Ok(());
    };
    let temp = dir.join("live.ts.fdownloading");
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let written = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(0));
    let run = live_run_fixture(
        address,
        &live_playlist_text(5, 2, false),
        fresh_live_temp(&db, &temp).await?,
        &db,
        tokio_util::sync::CancellationToken::new(),
        std::sync::Arc::clone(&written),
    )
    .await?;

    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        super::live::run_live_track(run),
    )
    .await??;

    let expected = concat_segments(&[5, 6, 7, 8]);
    assert!(matches!(outcome.end, super::live::LiveEnd::EndList));
    assert_eq!(
        std::fs::read(&temp)?,
        expected,
        "every segment once, in order"
    );
    assert_eq!(outcome.bytes, expected.len() as i64);
    assert_eq!(
        written.load(std::sync::atomic::Ordering::Relaxed),
        expected.len() as i64
    );
    let checkpoint = db
        .get_config("hls_resume_t-live")
        .await?
        .unwrap_or_default();
    assert_eq!(
        parse_resume_checkpoint(&checkpoint),
        (4, expected.len() as i64, Some(9))
    );
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[tokio::test]
async fn live_track_sequence_gap_is_skipped_not_fatal() -> Result<(), Box<dyn std::error::Error>> {
    // 首个快照 0,1;下次轮询窗口已滚到 5,6(2–4 永久错过)且 ENDLIST。
    let mut routes = live_segment_routes(0..7);
    routes.push((
        "/live/index.m3u8".to_owned(),
        vec![live_playlist_body(5, 2, true)],
    ));
    let address = sequenced_server(routes).await?;
    let Some(dir) = live_scratch_dir("live_gap").await? else {
        return Ok(());
    };
    let temp = dir.join("live.ts.fdownloading");
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let run = live_run_fixture(
        address,
        &live_playlist_text(0, 2, false),
        fresh_live_temp(&db, &temp).await?,
        &db,
        tokio_util::sync::CancellationToken::new(),
        std::sync::Arc::new(std::sync::atomic::AtomicI64::new(0)),
    )
    .await?;

    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        super::live::run_live_track(run),
    )
    .await??;

    assert!(matches!(outcome.end, super::live::LiveEnd::EndList));
    assert_eq!(std::fs::read(&temp)?, concat_segments(&[0, 1, 5, 6]));
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// 空分片只跳过，不结束录制；末尾的空分片也要推进断点，续录时不再请求。
#[tokio::test]
async fn live_empty_segments_are_skipped_not_fatal() -> Result<(), Box<dyn std::error::Error>> {
    let mut routes = live_segment_routes(5..9);
    for (path, bodies) in &mut routes {
        if matches!(path.as_str(), "/live/s6.ts" | "/live/s8.ts") {
            *bodies = vec![Some(Vec::new())];
        }
    }
    routes.push((
        "/live/index.m3u8".to_owned(),
        vec![live_playlist_body(6, 3, true)],
    ));
    let address = sequenced_server(routes).await?;
    let Some(dir) = live_scratch_dir("live_empty").await? else {
        return Ok(());
    };
    let temp = dir.join("live.ts.fdownloading");
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let run = live_run_fixture(
        address,
        &live_playlist_text(5, 2, false),
        fresh_live_temp(&db, &temp).await?,
        &db,
        tokio_util::sync::CancellationToken::new(),
        std::sync::Arc::new(std::sync::atomic::AtomicI64::new(0)),
    )
    .await?;

    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        super::live::run_live_track(run),
    )
    .await??;

    let expected = concat_segments(&[5, 7]);
    assert!(matches!(outcome.end, super::live::LiveEnd::EndList));
    assert_eq!(std::fs::read(&temp)?, expected);
    let checkpoint = db
        .get_config("hls_resume_t-live")
        .await?
        .ok_or("missing cursor")?;
    assert_eq!(
        parse_resume_checkpoint(&checkpoint),
        (2, i64::try_from(expected.len())?, Some(9))
    );
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[test]
fn live_window_rejects_delta_and_unrepresentable_next_sequence() {
    let base = "https://example.com/index.m3u8";
    for sequence in [
        "5\n#EXT-X-SKIP:SKIPPED-SEGMENTS=2",
        "5\n#EXT-X-MEDIA-SEQUENCE:5",
        "18446744073709551615",
    ] {
        let raw = format!(
            "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:{sequence}\n#EXTINF:1,\ns.ts\n"
        );
        assert!(
            parse_m3u8_bytes(base, raw.as_bytes()).is_err(),
            "{sequence}"
        );
    }
}

#[tokio::test]
async fn live_part_only_waits_for_parent_and_commits_trailing_gap()
-> Result<(), Box<dyn std::error::Error>> {
    let initial = format!(
        "{}#EXT-X-PART:DURATION=0.5,URI=\"part.ts\"\n#EXT-X-PRELOAD-HINT:TYPE=PART,URI=\"hint.ts\"\n",
        live_playlist_text(5, 0, false)
    );
    let end = live_playlist_text(5, 2, true).replace("s6.ts", "#EXT-X-GAP\ns6.ts");
    let (address, hits) = static_server(vec![
        ("/live/index.m3u8", end.into_bytes()),
        ("/live/s5.ts", live_segment_body(5)),
    ])
    .await?;
    let Some(dir) = live_scratch_dir("live_parent").await? else {
        assert!(hits.lock().map_err(|e| e.to_string())?.is_empty());
        return Ok(());
    };
    let path = dir.join("live.ts.fdownloading");
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let run = live_run_fixture(
        address,
        &initial,
        fresh_live_temp(&db, &path).await?,
        &db,
        super::CancellationToken::new(),
        std::sync::Arc::new(std::sync::atomic::AtomicI64::new(0)),
    )
    .await?;
    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(5),
        super::live::run_live_track(run),
    )
    .await??;
    assert!(matches!(outcome.end, super::live::LiveEnd::EndList));
    assert_eq!(std::fs::read(&path)?, live_segment_body(5));
    let raw = db
        .get_config("hls_resume_t-live")
        .await?
        .ok_or("missing cursor")?;
    assert_eq!(parse_resume_checkpoint(&raw), (1, outcome.bytes, Some(7)));
    assert_eq!(
        hits.lock().map_err(|e| e.to_string())?.as_slice(),
        ["/live/index.m3u8", "/live/s5.ts"]
    );
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[tokio::test]
async fn live_failed_tail_before_gap_is_retried_on_reopen() -> Result<(), Box<dyn std::error::Error>>
{
    let mut responses = vec![None; super::MAX_RETRIES as usize];
    responses.push(Some(live_segment_body(5)));
    let address = sequenced_server(vec![("/live/s5.ts".into(), responses)]).await?;
    let Some(dir) = live_scratch_dir("live_failed_tail").await? else {
        return Ok(());
    };
    let path = dir.join("live.ts.fdownloading");
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let playlist = format!(
        "{}#EXTINF:1,\n#EXT-X-GAP\ns6.ts\n#EXT-X-ENDLIST\n",
        live_playlist_text(5, 1, false)
    );
    let mut track = fresh_live_temp(&db, &path).await?;
    for retry in [false, true] {
        let run = live_run_fixture(
            address,
            &playlist,
            track,
            &db,
            super::CancellationToken::new(),
            std::sync::Arc::new(std::sync::atomic::AtomicI64::new(0)),
        )
        .await?;
        let outcome = super::live::run_live_track(run).await?;
        if retry {
            assert_eq!(outcome.units, 1);
            assert_eq!(std::fs::read(&path)?, live_segment_body(5));
            break;
        }
        assert_eq!(outcome.units, 0);
        track = super::Track::open(
            &db,
            &super::Control::new("t-live"),
            &path,
            "hls_resume_t-live",
            true,
            "hls:video",
        )
        .await?;
        assert_eq!(track.next(), None);
    }
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[tokio::test]
async fn live_exhausted_bad_key_cannot_salvage_a_malformed_stream()
-> Result<(), Box<dyn std::error::Error>> {
    let mut routes = live_segment_routes(5..7);
    routes.push(("/live/key.bin".into(), vec![Some(Vec::new())]));
    let address = sequenced_server(routes).await?;
    let Some(dir) = live_scratch_dir("live_bad_key").await? else {
        return Ok(());
    };
    let path = dir.join("live.ts.fdownloading");
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let playlist = format!(
        "{}#EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n#EXTINF:1,\ns6.ts\n#EXT-X-ENDLIST\n",
        live_playlist_text(5, 1, false)
    );
    let run = live_run_fixture(
        address,
        &playlist,
        fresh_live_temp(&db, &path).await?,
        &db,
        super::CancellationToken::new(),
        std::sync::Arc::new(std::sync::atomic::AtomicI64::new(0)),
    )
    .await?;
    assert!(
        matches!(super::live::run_live_track(run).await, Err(DownloadError::Other(message)) if message.contains("AES-128 key"))
    );
    assert_eq!(std::fs::read(&path)?, live_segment_body(5));
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[tokio::test]
async fn live_track_stop_keeps_recorded_segments() -> Result<(), Box<dyn std::error::Error>> {
    // 播放列表永不结束;录到两个分片后用户停止。
    let mut routes = live_segment_routes(0..2);
    routes.push((
        "/live/index.m3u8".to_owned(),
        vec![live_playlist_body(0, 2, false)],
    ));
    let address = sequenced_server(routes).await?;
    let Some(dir) = live_scratch_dir("live_stop").await? else {
        return Ok(());
    };
    let temp = dir.join("live.ts.fdownloading");
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let cancel = tokio_util::sync::CancellationToken::new();
    let written = std::sync::Arc::new(std::sync::atomic::AtomicI64::new(0));
    let run = live_run_fixture(
        address,
        &live_playlist_text(0, 2, false),
        fresh_live_temp(&db, &temp).await?,
        &db,
        cancel.clone(),
        std::sync::Arc::clone(&written),
    )
    .await?;
    let expected = concat_segments(&[0, 1]);

    let handle = tokio::spawn(super::live::run_live_track(run));
    for _ in 0..400 {
        if written.load(std::sync::atomic::Ordering::Relaxed) >= expected.len() as i64 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    cancel.cancel();
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(10), handle).await???;

    assert!(matches!(outcome.end, super::live::LiveEnd::Stopped));
    assert_eq!(std::fs::read(&temp)?, expected);
    assert_eq!(outcome.bytes, expected.len() as i64);
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[tokio::test]
async fn live_track_gives_up_after_playlist_retries_but_keeps_recording()
-> Result<(), Box<dyn std::error::Error>> {
    // 首个快照之后播放列表一直 404:按 MAX_RETRIES 退避后放弃,已录内容保留。
    let mut routes = live_segment_routes(0..2);
    routes.push(("/live/index.m3u8".to_owned(), vec![None]));
    let address = sequenced_server(routes).await?;
    let Some(dir) = live_scratch_dir("live_give_up").await? else {
        return Ok(());
    };
    let temp = dir.join("live.ts.fdownloading");
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let run = live_run_fixture(
        address,
        &live_playlist_text(0, 2, false),
        fresh_live_temp(&db, &temp).await?,
        &db,
        tokio_util::sync::CancellationToken::new(),
        std::sync::Arc::new(std::sync::atomic::AtomicI64::new(0)),
    )
    .await?;

    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        super::live::run_live_track(run),
    )
    .await??;

    match &outcome.end {
        super::live::LiveEnd::GaveUp(message) => {
            assert!(
                message.contains(&super::MAX_RETRIES.to_string()),
                "{message}"
            );
        }
        _ => panic!("expected the recording to give up"),
    }
    assert_eq!(std::fs::read(&temp)?, concat_segments(&[0, 1]));
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[tokio::test]
async fn live_temp_resume_continues_from_saved_sequence() -> Result<(), Box<dyn std::error::Error>>
{
    // Only adopt an exact legacy prefix. After migration a torn append
    // can be truncated using the persisted identity and prefix proof.
    let address = sequenced_server({
        let mut routes = live_segment_routes(3..7);
        routes.push((
            "/live/index.m3u8".to_owned(),
            vec![live_playlist_body(3, 4, true)],
        ));
        routes
    })
    .await?;
    let Some(dir) = live_scratch_dir("live_resume").await? else {
        return Ok(());
    };
    let temp = dir.join("live.ts.fdownloading");
    let prefix = concat_segments(&[3, 4]);
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    crate::recording::store::insert_test_task(&db, "t-live", &temp).await;
    let key = "hls_resume_t-live";
    let legacy = super::transfer::format_resume_checkpoint(2, prefix.len() as i64, 5, None);
    db.set_config(key, &legacy).await?;
    let control = super::Control::new("t-live");
    let checkpoint = super::live_resume::Checkpoint::parse(Some(&legacy))?;
    let mut on_disk = prefix.clone();
    on_disk.extend_from_slice(b"partial-garbage");
    std::fs::write(&temp, &on_disk)?;
    assert!(
        checkpoint
            .open(&db, &control, &temp, key, "hls:video", None)
            .await
            .is_err()
    );
    assert_eq!(std::fs::read(&temp)?, on_disk);
    std::fs::write(&temp, &prefix)?;
    drop(
        checkpoint
            .open(&db, &control, &temp, key, "hls:video", None)
            .await?,
    );
    std::fs::write(&temp, &on_disk)?;
    let opened = super::Track::open(&db, &control, &temp, key, true, "hls:video").await?;
    assert_eq!(opened.next(), Some(5));
    assert_eq!(opened.units(), 2);
    let run = live_run_fixture(
        address,
        &live_playlist_text(3, 4, false),
        opened,
        &db,
        tokio_util::sync::CancellationToken::new(),
        std::sync::Arc::new(std::sync::atomic::AtomicI64::new(0)),
    )
    .await?;

    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        super::live::run_live_track(run),
    )
    .await??;

    assert!(matches!(outcome.end, super::live::LiveEnd::EndList));
    assert_eq!(std::fs::read(&temp)?, concat_segments(&[3, 4, 5, 6]));
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// 上次录到序号 `0..recorded` 后异常中断:残片与直播检查点都在。返回恢复后的成品内容。
async fn resume_interrupted_recording(
    routes: Vec<(String, Vec<Option<Vec<u8>>>)>,
    recorded: u64,
) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
    let address = sequenced_server(routes).await?;
    let dir = tempfile::tempdir()?;
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let url = format!("http://{address}/live/index.m3u8");
    let dir_text = dir.path().to_string_lossy();
    db.insert_task("t-live", &url, "v.ts", &dir_text, 0, 0, "", "", "", 0)
        .await?;
    let prefix = concat_segments(&(0..recorded).collect::<Vec<_>>());
    std::fs::write(dir.path().join("v.ts.fdownloading"), &prefix)?;
    let bytes = i64::try_from(prefix.len())?;
    let checkpoint =
        super::resume::format_live_checkpoint(usize::try_from(recorded)?, bytes, recorded, None);
    db.set_config("hls_resume_t-live", &checkpoint).await?;
    let mut params = vod_params("t-live", &url, dir.path(), &db, crate::intercept::noop())?;
    params.is_resume = true;
    params.unattended = false;
    let discard = tokio_util::sync::CancellationToken::new();
    assert!(super::run_hls_download(params, &discard).await.is_none());
    let task = db.load_task_by_id("t-live").await?.ok_or("task row")?;
    assert_eq!(task.status, 3, "{}", task.error_message);
    assert_eq!(db.get_config("hls_resume_t-live").await?, None);
    Ok(std::fs::read(dir.path().join(&task.file_name))?)
}

/// 录制中断、流随后结束:清单只剩最后一个窗口、原画质已撤或已下线,已录内容都不能丢。
#[tokio::test]
async fn an_interrupted_recording_survives_the_end_of_its_stream()
-> Result<(), Box<dyn std::error::Error>> {
    let index = "/live/index.m3u8".to_owned();
    let mut ended = live_segment_routes(3..6);
    ended.push((index.clone(), vec![live_playlist_body(3, 3, true)]));
    let master = "#EXTM3U\n\
        #EXT-X-STREAM-INF:BANDWIDTH=1,RESOLUTION=1x1\na.m3u8\n\
        #EXT-X-STREAM-INF:BANDWIDTH=2,RESOLUTION=2x2\nb.m3u8\n";
    let header_only = vec![(index.clone(), vec![live_playlist_body(5, 0, false)])];
    let other_variants = vec![(index, vec![Some(master.as_bytes().to_vec())])];
    for (routes, recorded, expected) in [
        (ended, 5, vec![0, 1, 2, 3, 4, 5]),
        (other_variants, 3, vec![0, 1, 2]),
        (header_only, 2, vec![0, 1]),
        (Vec::new(), 4, vec![0, 1, 2, 3]),
    ] {
        assert_eq!(
            resume_interrupted_recording(routes, recorded).await?,
            concat_segments(&expected)
        );
    }
    Ok(())
}

#[test]
fn only_an_explicit_refusal_ends_a_recording() -> Result<(), Box<dyn std::error::Error>> {
    for (status, refused) in [
        (401, true),
        (403, true),
        (404, true),
        (410, true),
        (429, false),
        (503, false),
    ] {
        let response = http::Response::builder().status(status).body("")?;
        let error = reqwest::Response::from(response)
            .error_for_status()
            .err()
            .ok_or("status error")?;
        assert_eq!(super::playlist_refused(&error.into()), refused, "{status}");
    }
    Ok(())
}

// --- 插件拦截:分片过滤 / 指纹 / 直播过滤 / 分片上下文 ---

use crate::intercept::drive::tests::{ScriptedInterceptor, entry};
use crate::intercept_port::InterceptStage;

fn scripted(stage: InterceptStage, reply: &str) -> std::sync::Arc<ScriptedInterceptor> {
    std::sync::Arc::new(
        ScriptedInterceptor::new(vec![entry("p@a", &[stage], false)]).reply(
            "p@a",
            stage,
            Ok(Some(reply)),
        ),
    )
}

/// 把进度通道排空,避免下载器的进度上报在有界通道上阻塞。
fn drained_progress() -> tokio::sync::mpsc::Sender<crate::job::ProgressUpdate> {
    let (tx, mut rx) = tokio::sync::mpsc::channel(64);
    tokio::spawn(async move { while rx.recv().await.is_some() {} });
    tx
}

fn vod_params(
    task_id: &str,
    url: &str,
    dir: &std::path::Path,
    db: &crate::db::Db,
    interceptor: std::sync::Arc<dyn crate::intercept_port::TaskInterceptor>,
) -> Result<crate::job::DownloadParams, Box<dyn std::error::Error>> {
    Ok(crate::job::DownloadParams {
        spawn_gen: 1,
        unattended: true,
        preprobed: None,
        interceptor,
        connection_cap: 0,
        run_meta: crate::intercept_port::RunMeta::default(),
        auto_proxy: None,
        multi_nic: None,
        peer_source: None,
        task_id: task_id.to_string(),
        url: url.to_string(),
        save_dir: dir.to_string_lossy().to_string(),
        file_name: "v.ts".to_string(),
        segment_count: 0,
        is_resume: false,
        range_verified: true,
        db: db.clone(),
        client: reqwest::Client::builder().no_proxy().build()?,
        progress_tx: drained_progress().into(),
        cancel_token: tokio_util::sync::CancellationToken::new(),
        sink: std::sync::Arc::new(crate::NoopSink),
        cookies: String::new(),
        referrer: String::new(),
        speed_limiter: crate::speed_limiter::SpeedLimiter::new(0),
        hint_file_size: 0,
        proxy_config: crate::proxy_config::ProxyConfig::default(),
        selector: std::sync::Arc::new(crate::NoopSelection),
        checksum: String::new(),
        extra_headers: std::collections::HashMap::new(),
        spec: crate::request_spec::RequestSpec::empty_get(),
        audio_url: None,
        auto_max_connections: 0,
        use_server_time: false,
        overwrite: crate::file_exists::OverwritePolicy::Never,
        ffmpeg_path: None,
        cdn: crate::cdn::CdnTaskInput::default(),
    })
}

#[tokio::test]
async fn live_resume_rejects_ambiguous_ended_and_vod_rolling_before_media()
-> Result<(), Box<dyn std::error::Error>> {
    let (address, hits) = static_server(vec![
        ("/ended.m3u8", live_playlist_text(4, 2, true).into_bytes()),
        (
            "/rolling.m3u8",
            live_playlist_text(4, 2, false).into_bytes(),
        ),
    ])
    .await?;
    let dir = scratch_dir("live_mode_conflict");
    let temp = dir.join("v.ts.fdownloading");
    std::fs::write(&temp, b"prefix")?;
    // Equality at the legacy lower bound still permits a live cursor.
    // Below that bound the same three fields can only represent VOD.
    for (id, manifest, checkpoint) in [("legacy", "ended", "5:6:5"), ("vod", "rolling", "5:6:4")] {
        let url = format!("http://{address}/{manifest}.m3u8");
        let db = crate::db::Db::connect("sqlite::memory:").await?;
        db.insert_task(
            id,
            &url,
            "v.ts",
            &dir.to_string_lossy(),
            0,
            0,
            "",
            "",
            "",
            0,
        )
        .await?;
        db.update_task_status(id, 5, "").await?;
        let key = format!("hls_resume_{id}");
        db.set_config(&key, checkpoint).await?;
        let mut params = vod_params(id, &url, &dir, &db, crate::intercept::noop())?;
        params.is_resume = true;
        let result = super::run_hls_download_with_ffmpeg(
            &mut params,
            None,
            &super::Control::new(id),
            super::RootRequest::Fetch(None),
        )
        .await;
        assert!(matches!(result, Err(DownloadError::Other(message))
            if message.contains("断点或轨道身份不匹配")));
        assert_eq!(db.get_config(&key).await?.as_deref(), Some(checkpoint));
        assert_eq!(std::fs::read(&temp)?, b"prefix");
        assert!(db.recording_journal(id).await?.is_none());
        assert!(!dir.join("v.ts").exists());
    }
    assert_eq!(
        hits.lock().map_err(|e| e.to_string())?.as_slice(),
        ["/ended.m3u8", "/rolling.m3u8"]
    );
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

/// v0.6.14 在首个分片落盘前就写入 `0:0:<序号>:<画质>`，升级后要能从头下载。
#[tokio::test]
async fn vod_checkpoint_without_media_restarts_after_upgrade()
-> Result<(), Box<dyn std::error::Error>> {
    let master = "#EXTM3U\n\
        #EXT-X-STREAM-INF:BANDWIDTH=1,RESOLUTION=1x1\na.m3u8\n\
        #EXT-X-STREAM-INF:BANDWIDTH=2,RESOLUTION=2x2\nb.m3u8\n";
    let mut routes = live_segment_routes(4..6);
    routes.push((
        "/live/index.m3u8".to_owned(),
        vec![Some(master.as_bytes().to_vec())],
    ));
    routes.push((
        "/live/b.m3u8".to_owned(),
        vec![live_playlist_body(4, 2, true)],
    ));
    let address = sequenced_server(routes).await?;
    let dir = tempfile::tempdir()?;
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let url = format!("http://{address}/live/index.m3u8");
    let dir_text = dir.path().to_string_lossy();
    db.insert_task("t-vod", &url, "v.ts", &dir_text, 0, 0, "", "", "", 0)
        .await?;
    let variant = super::VariantId::of(&HlsVariant {
        bandwidth: 2,
        average_bandwidth: None,
        resolution: Some((2, 2)),
        uri: format!("http://{address}/live/b.m3u8"),
        audio_uri: None,
    });
    let saved = super::transfer::format_resume_checkpoint(0, 0, 4, Some(variant.encode().as_str()));
    db.set_config("hls_resume_t-vod", &saved).await?;
    std::fs::write(dir.path().join("v.ts.fdownloading"), b"")?;
    let mut params = vod_params("t-vod", &url, dir.path(), &db, crate::intercept::noop())?;
    params.is_resume = true;
    let discard = tokio_util::sync::CancellationToken::new();
    assert!(super::run_hls_download(params, &discard).await.is_none());
    let task = db.load_task_by_id("t-vod").await?.ok_or("task row")?;
    assert_eq!(task.status, 3, "{}", task.error_message);
    assert_eq!(
        std::fs::read(dir.path().join(&task.file_name))?,
        concat_segments(&[4, 5])
    );
    Ok(())
}

#[tokio::test]
async fn live_preserve_keeps_independent_cursors_when_audio_ends_first()
-> Result<(), Box<dyn std::error::Error>> {
    preserve_live_pair(live_playlist_text(4, 1, false), 5, 20).await
}

#[tokio::test]
async fn live_video_gap_does_not_suppress_overlapping_audio()
-> Result<(), Box<dyn std::error::Error>> {
    let video = live_playlist_text(4, 2, false).replace("s4.ts", "#EXT-X-GAP\ns4.ts");
    preserve_live_pair(video, 6, 4).await
}

async fn preserve_live_pair(
    video: String,
    video_next: u64,
    audio_start: u64,
) -> Result<(), Box<dyn std::error::Error>> {
    let master = b"#EXTM3U\n#EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"a\",NAME=\"audio\",DEFAULT=YES,URI=\"audio.m3u8\"\n#EXT-X-STREAM-INF:BANDWIDTH=800000,AUDIO=\"a\"\nvideo.m3u8\n";
    let audio =
        live_playlist_text(audio_start, 1, true).replace(&format!("s{audio_start}.ts"), "audio.ts");
    let (address, hits) = static_server(vec![
        ("/master.m3u8", master.to_vec()),
        ("/video.m3u8", video.into_bytes()),
        ("/audio.m3u8", audio.into_bytes()),
        ("/s4.ts", b"video".to_vec()),
        ("/s5.ts", b"video".to_vec()),
        ("/audio.ts", b"audio".to_vec()),
    ])
    .await?;
    let Some(dir) = live_scratch_dir("live_audio_preserve").await? else {
        assert!(hits.lock().map_err(|e| e.to_string())?.is_empty());
        return Ok(());
    };
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let id = "live-pair";
    let url = format!("http://{address}/master.m3u8");
    db.insert_task(
        id,
        &url,
        "v.ts",
        &dir.to_string_lossy(),
        0,
        0,
        "",
        "",
        "",
        0,
    )
    .await?;
    let mut params = vod_params(id, &url, &dir, &db, crate::intercept::noop())?;
    let (tx, mut rx) = tokio::sync::mpsc::channel(32);
    params.progress_tx = tx.into();
    let cancel = params.cancel_token.clone();
    db.update_task_status(id, 5, "").await?;
    let control = super::Control::new(id);
    let preserve = async {
        while let Some(update) = rx.recv().await {
            if update.downloaded_bytes == 10 {
                control.preserve();
                cancel.cancel();
                break;
            }
        }
    };
    // After capability selection, preservation must skip mux entirely.
    let run = super::run_hls_download_with_ffmpeg(
        &mut params,
        Some("ffmpeg".into()),
        &control,
        super::RootRequest::Fetch(None),
    );
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(run, preserve)
    })
    .await?;
    assert!(matches!(result, Err(DownloadError::Cancelled)));
    assert_eq!(std::fs::read(dir.join("v.ts.fdownloading"))?, b"video");
    assert_eq!(
        std::fs::read(dir.join("v.audio.m4a.fdownloading"))?,
        b"audio"
    );
    for (key, next) in [
        ("hls_resume_live-pair", video_next),
        ("hls_audio_resume_live-pair", audio_start + 1),
    ] {
        let raw = db
            .get_config(key)
            .await?
            .ok_or("missing recording checkpoint")?;
        assert_eq!(parse_resume_checkpoint(&raw), (1, 5, Some(next)));
    }
    let mut media: Vec<_> = hits
        .lock()
        .map_err(|e| e.to_string())?
        .iter()
        .filter(|path| path.ends_with(".ts"))
        .cloned()
        .collect();
    media.sort();
    assert_eq!(
        media,
        ["/audio.ts".to_owned(), format!("/s{}.ts", video_next - 1)]
    );
    assert!(db.recording_journal(id).await?.is_none());
    assert!(!dir.join("v.ts").exists());
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[tokio::test]
async fn sealed_hls_without_ffmpeg_publishes_both_tracks() -> Result<(), Box<dyn std::error::Error>>
{
    check_sealed_hls_audio(false).await
}

#[tokio::test]
async fn sealed_hls_shutdown_abandons_plugin_but_publishes_both_tracks()
-> Result<(), Box<dyn std::error::Error>> {
    check_sealed_hls_audio(true).await
}

struct StalledRemux {
    entries: Vec<crate::intercept_port::InterceptorEntry>,
    entered: tokio::sync::Notify,
}

#[async_trait::async_trait]
impl crate::intercept_port::TaskInterceptor for StalledRemux {
    fn entries(&self) -> &[crate::intercept_port::InterceptorEntry] {
        &self.entries
    }
    fn source_url(&self) -> &str {
        "https://example.invalid/live.m3u8"
    }
    async fn call(
        &self,
        _: &str,
        stage: InterceptStage,
        _: String,
        _: Option<crate::intercept_port::FileScope>,
    ) -> Result<Option<String>, String> {
        assert_eq!(stage, InterceptStage::Remux);
        self.entered.notify_one();
        std::future::pending().await
    }
}

async fn check_sealed_hls_audio(shutdown: bool) -> Result<(), Box<dyn std::error::Error>> {
    let Some(dir) = live_scratch_dir("live_no_ffmpeg_audio").await? else {
        return Ok(());
    };
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let id = "live-pair-finalize";
    let url = "https://example.invalid/live.m3u8";
    db.insert_task(id, url, "v.ts", &dir.to_string_lossy(), 0, 0, "", "", "", 0)
        .await?;
    let plugin = std::sync::Arc::new(StalledRemux {
        entries: vec![entry("stalled", &[InterceptStage::Remux], false)],
        entered: tokio::sync::Notify::new(),
    });
    let interceptor: std::sync::Arc<dyn crate::intercept_port::TaskInterceptor> = if shutdown {
        plugin.clone()
    } else {
        crate::intercept::noop()
    };
    let params = vod_params(id, url, &dir, &db, interceptor)?;
    let temp = dir.join("v.ts.fdownloading");
    let audio = dir.join("v.audio.m4a.fdownloading");
    db.record_audio_partial(id, "v.audio.m4a.fdownloading")
        .await?;
    let control = super::Control::new(id);
    let mut video_track = crate::recording::store::Track::open(
        &db,
        &control,
        &temp,
        &format!("hls_resume_{id}"),
        false,
        "video",
    )
    .await?;
    video_track.append(1, b"", b"video").await?;
    drop(video_track);
    let mut audio_track = crate::recording::store::Track::open(
        &db,
        &control,
        &audio,
        &format!("hls_audio_resume_{id}"),
        false,
        "audio",
    )
    .await?;
    audio_track.append(1, b"", b"audio").await?;
    drop(audio_track);
    let target = dir.join("v.ts");
    let delivery = crate::recording::journal::begin(
        &db,
        id,
        control.seal(true)?,
        &temp,
        Some(&audio),
        &target,
    )
    .await?;
    let finalize = crate::hls_downloader::live::finalize_recording(
        &params,
        super::FinalizeInput {
            temp_path: temp,
            dest_path: target,
            save_dir: dir.clone(),
            audio_temp_path: Some(audio),
            ffmpeg: None,
            actual_name: "v.ts".into(),
            resume_key: None,
            is_fmp4: false,
            downloaded_bytes: 5,
            audio_bytes: 5,
        },
        &params.cancel_token,
    );
    let (_, landed) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        let signal = async {
            if shutdown {
                plugin.entered.notified().await;
                db.closing.cancel();
            }
        };
        let (result, ()) = tokio::join!(finalize, signal);
        result
    })
    .await??;
    assert_eq!(std::fs::read(&landed)?, b"video");
    let artifacts = db.load_task_artifacts(id).await?;
    assert_eq!(artifacts.len(), 1);
    let activity = db
        .query_task_activity(&crate::model::TaskActivityQuery {
            task_id: id.into(),
            ..Default::default()
        })
        .await?;
    assert!(activity.entries.iter().any(|entry| entry.kind == "warning" && entry.message.contains("ffmpeg is unavailable")));
    assert_eq!(std::fs::read(dir.join(&artifacts[0]))?, b"audio");
    crate::recording::journal::landed(&db, id, delivery, &landed).await?;
    db.update_task_status(id, 3, "").await?;
    crate::recording::journal::reconcile(&db, id).await?;
    assert!(db.recording_journal(id).await?.is_none());
    assert_eq!(std::fs::read(dir.join(&artifacts[0]))?, b"audio");
    db.close().await;
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[tokio::test]
async fn live_save_runs_finalize_after_stop_and_quarantines_plugin_failure()
-> Result<(), Box<dyn std::error::Error>> {
    let (address, requests) = static_server(vec![
        ("/live.m3u8", live_playlist_text(4, 1, false).into_bytes()),
        ("/s4.ts", b"video".to_vec()),
    ])
    .await?;
    let Some(dir) = live_scratch_dir("live_finalize").await? else {
        return Ok(());
    };
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let id = "live-finish";
    let url = format!("http://{address}/live.m3u8");
    db.insert_task(
        id,
        &url,
        "v.ts",
        &dir.to_string_lossy(),
        0,
        0,
        "",
        "",
        "",
        0,
    )
    .await?;
    let mut params = vod_params(
        id,
        &url,
        &dir,
        &db,
        scripted(
            InterceptStage::Finalize,
            r#"{"fail":"reject saved recording"}"#,
        ),
    )?;
    let (tx, mut rx) = tokio::sync::mpsc::channel(32);
    params.progress_tx = tx.into();
    let cancel = params.cancel_token.clone();
    db.update_task_status(id, 5, "").await?;
    let control = super::Control::new(id);
    let stop = async {
        while let Some(update) = rx.recv().await {
            if update.downloaded_bytes == 5 {
                control.save();
                cancel.cancel();
                break;
            }
        }
    };
    let run = super::run_hls_download_with_ffmpeg(
        &mut params,
        None,
        &control,
        super::RootRequest::Fetch(None),
    );
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(run, stop)
    })
    .await?;
    let output = result?;
    control.delete();
    assert!(matches!(
        super::finish_output(&params, output).await,
        Err(DownloadError::PluginAbort(_))
    ));
    assert!(db.recording_journal(id).await?.is_some());
    assert!(db.get_config("hls_resume_live-finish").await?.is_some());
    let before = requests.lock().map_err(|e| e.to_string())?.clone();
    params.is_resume = true;
    assert!(
        super::run_hls_download_inner(
            &mut params,
            &super::Control::new(id),
            super::RootRequest::Fetch(None)
        )
        .await
        .is_err()
    );
    assert_eq!(
        requests.lock().map_err(|e| e.to_string())?.as_slice(),
        before
    );
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[tokio::test]
async fn replacement_live_accepts_rotated_signature_but_not_a_different_resource()
-> Result<(), Box<dyn std::error::Error>> {
    let end = live_playlist_text(4, 2, true);
    let (address, hits) = static_server(vec![
        ("/v.m3u8?id=other&sig=new", end.as_bytes().to_vec()),
        ("/v.m3u8?id=main&sig=new", end.into_bytes()),
        ("/s5.ts", b"suffix".to_vec()),
    ])
    .await?;
    let Some(dir) = live_scratch_dir("live_replace").await? else {
        return Ok(());
    };
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let id = "live-replace";
    let old = format!("http://{address}/v.m3u8?id=main&sig=old");
    db.insert_task(
        id,
        &old,
        "v.ts",
        &dir.to_string_lossy(),
        0,
        0,
        "",
        "",
        "",
        0,
    )
    .await?;
    let temp = dir.join("v.ts.fdownloading");
    let key = format!("hls_resume_{id}");
    let identity = super::live_resume::identity(&old, &old, None, None);
    let mut track =
        super::Track::open(&db, &super::Control::new(id), &temp, &key, false, &identity).await?;
    track.append(5, &[], b"prefix").await?;
    drop(track);
    let original = db.get_config(&key).await?;
    for resource in ["other", "main"] {
        let url = format!("http://{address}/v.m3u8?id={resource}&sig=new");
        db.update_task_url(id, &url).await?;
        db.update_task_status(id, 5, "").await?;
        let mut params = vod_params(id, &url, &dir, &db, crate::intercept::noop())?;
        params.is_resume = true;
        let root = super::RootRequest::replacement(&mut params, None)
            .await?
            .ok_or("missing playlist")?;
        let output =
            super::run_hls_download_with_ffmpeg(&mut params, None, &super::Control::new(id), root)
                .await;
        if resource == "other" {
            assert!(output.is_err());
            assert!(db.task_source_changed(id).await?);
            assert_eq!(db.get_config(&key).await?, original);
            assert_eq!(std::fs::read(&temp)?, b"prefix");
        } else {
            let output = output?;
            assert_eq!(std::fs::read(&output.path)?, b"prefixsuffix");
            let outcome = super::finish_output(&params, output).await?;
            let super::WorkerOutcome::Completed(ref completion) = outcome else {
                panic!("expected completion");
            };
            assert_eq!(completion.frame.total_bytes, 12);
            outcome
                .commit_standalone(&db, id, &params.progress_tx)
                .await;
            assert!(!db.task_source_changed(id).await?);
            assert!(db.get_config(&key).await?.is_none());
        }
    }
    assert_eq!(
        hits.lock().map_err(|e| e.to_string())?.as_slice(),
        [
            "/v.m3u8?id=other&sig=new",
            "/v.m3u8?id=main&sig=new",
            "/s5.ts"
        ]
    );
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[tokio::test]
async fn replacement_vod_reuses_only_verified_prefix() -> Result<(), Box<dyn std::error::Error>> {
    for (tag, first_duration, new_init, expected_first_request) in [
        ("signed", 4, b"old-init".as_slice(), false),
        ("resliced", 3, b"old-init".as_slice(), true),
        ("new_init", 4, b"new-init".as_slice(), true),
    ] {
        let (stall, release) = stalling_server(true).await?;
        let original = format!(
            "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-MAP:URI=\"init.mp4?sig=old\"\n\
                 #EXTINF:4,\ns0.m4s?sig=old\n#EXTINF:4,\nhttp://{stall}/s1.m4s\n#EXT-X-ENDLIST\n"
        );
        let replacement = format!(
            "#EXTM3U\n#EXT-X-TARGETDURATION:5\n#EXT-X-MAP:URI=\"init.mp4?sig=new\"\n\
                 #EXTINF:{first_duration},\ns0.m4s?sig=new\n#EXTINF:{},\ns1.m4s?sig=new\n#EXT-X-ENDLIST\n",
            8 - first_duration
        );
        let (address, requests) = static_server(vec![
            ("/old.m3u8", original.into_bytes()),
            ("/new.m3u8", replacement.into_bytes()),
            (
                "/broken.m3u8",
                b"#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1000\nradio.m3u\n".to_vec(),
            ),
            (
                "/radio.m3u",
                b"#EXTM3U\n#EXTINF:-1,Radio\nstation\n".to_vec(),
            ),
            ("/init.mp4?sig=old", b"old-init".to_vec()),
            ("/init.mp4?sig=new", new_init.to_vec()),
            ("/s0.m4s?sig=old", b"old-first".to_vec()),
            (
                "/s0.m4s?sig=new",
                if expected_first_request {
                    b"new-first".to_vec()
                } else {
                    b"old-first".to_vec()
                },
            ),
            ("/s1.m4s?sig=new", b"last".to_vec()),
        ])
        .await?;
        let dir = scratch_dir(tag);
        let db = crate::db::Db::connect("sqlite::memory:").await?;
        let old_url = format!("http://{address}/old.m3u8");
        db.insert_task(
            tag,
            &old_url,
            "v.ts",
            &dir.to_string_lossy(),
            0,
            0,
            "",
            "",
            "",
            0,
        )
        .await?;
        let discard = tokio_util::sync::CancellationToken::new();
        let mut first = vod_params(tag, &old_url, &dir, &db, crate::intercept::noop())?;
        let (tx, mut rx) = tokio::sync::mpsc::channel(64);
        first.progress_tx = tx.into();
        let cancel = first.cancel_token.clone();
        let checkpoint_ready = async {
            while let Some(update) = rx.recv().await {
                if update.downloaded_bytes == 17
                    && update
                        .runtime
                        .is_some_and(|runtime| runtime.active_transfers == Some(1))
                {
                    cancel.cancel();
                    return;
                }
            }
        };
        let download = run_hls_with_ffmpeg_for_test(
            &mut first,
            None,
            &discard,
            crate::hls_downloader::root::RootRequest::Fetch(None),
        );
        let outcome = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(download, checkpoint_ready)
        })
        .await;
        release
            .send(())
            .map_err(|()| "stalled playlist fixture exited early")?;
        assert!(matches!(outcome?.0, Err(DownloadError::Cancelled)));
        let temp = dir.join(format!("v.ts{}", super::TEMP_EXT));
        let key = format!("hls_resume_{tag}");
        let old_checkpoint = db.get_config(&key).await?.ok_or("missing VOD checkpoint")?;
        assert_eq!(parse_resume_checkpoint(&old_checkpoint), (1, 17, Some(0)));
        assert_eq!(std::fs::read(&temp)?, b"old-initold-first");

        let broken_url = format!("http://{address}/broken.m3u8");
        db.update_task_url(tag, &broken_url).await?;
        let mut broken = vod_params(tag, &broken_url, &dir, &db, crate::intercept::noop())?;
        broken.is_resume = true;
        let root = crate::hls_downloader::root::RootRequest::replacement(&mut broken, None)
            .await?
            .ok_or("expected HLS master response")?;
        assert!(
            run_hls_with_ffmpeg_for_test(&mut broken, None, &discard, root)
                .await
                .is_err()
        );
        assert!(db.task_source_changed(tag).await?);
        assert_eq!(
            db.get_config(&key).await?.as_deref(),
            Some(old_checkpoint.as_str())
        );
        assert_eq!(std::fs::read(&temp)?, b"old-initold-first");

        let new_url = format!("http://{address}/new.m3u8");
        db.update_task_url(tag, &new_url).await?;
        let mut next = vod_params(tag, &new_url, &dir, &db, crate::intercept::noop())?;
        next.is_resume = true;
        let root = crate::hls_downloader::root::RootRequest::replacement(&mut next, None)
            .await?
            .ok_or("expected HLS media response")?;
        run_hls_with_ffmpeg_for_test(&mut next, None, &discard, root).await?;
        let task = db.load_task_by_id(tag).await?.ok_or("missing task")?;
        let first_bytes = if expected_first_request {
            b"new-first"
        } else {
            b"old-first"
        };
        assert_eq!(
            std::fs::read(dir.join(task.file_name))?,
            [new_init, first_bytes, b"last"].concat(),
            "{tag}"
        );
        assert!(!db.task_source_changed(tag).await?);
        let requests = requests.lock().expect("request log");
        assert_eq!(
            requests
                .iter()
                .filter(|path| *path == "/init.mp4?sig=new")
                .count(),
            1
        );
        assert_eq!(
            requests.iter().any(|path| path == "/s0.m4s?sig=new"),
            expected_first_request,
            "{tag}"
        );
        std::fs::remove_dir_all(dir)?;
    }
    Ok(())
}

#[tokio::test]
async fn slow_vod_init_reports_transfer_and_both_resumed_prefixes()
-> Result<(), Box<dyn std::error::Error>> {
    let (init, release_init) = stalling_server(true).await?;
    let init_url = format!("http://{init}/video-init.mp4");
    let master = "#EXTM3U\n\
            #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"audio\",NAME=\"main\",DEFAULT=YES,URI=\"a.m3u8\"\n\
            #EXT-X-STREAM-INF:BANDWIDTH=100000,AUDIO=\"audio\"\nv.m3u8\n";
    let video = format!(
        "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-MAP:URI=\"{init_url}\"\n\
             #EXTINF:4,\nv0.m4s\n#EXTINF:4,\nv1.m4s\n#EXT-X-ENDLIST\n"
    );
    let audio = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n#EXT-X-MAP:URI=\"audio-init.mp4\"\n\
            #EXTINF:4,\na0.m4s\n#EXTINF:4,\na1.m4s\n#EXTINF:4,\na2.m4s\n#EXT-X-ENDLIST\n";
    let (address, hits) = static_server(vec![
        ("/master.m3u8", master.as_bytes().to_vec()),
        ("/v.m3u8", video.into_bytes()),
        ("/a.m3u8", audio.as_bytes().to_vec()),
    ])
    .await?;

    let dir = scratch_dir("slow_vod_init");
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let url = format!("http://{address}/master.m3u8");
    let task_id = "t-slow-init";
    let dir_text = dir.to_string_lossy();
    db.insert_task(task_id, &url, "v.ts", &dir_text, 0, 0, "", "", "", 0)
        .await?;
    std::fs::write(dir.join(format!("v.ts{}", super::TEMP_EXT)), b"video")?;
    std::fs::write(
        dir.join(format!("v.audio.m4a{}", super::TEMP_EXT)),
        b"audio!",
    )?;
    db.set_config("hls_resume_t-slow-init", "1:5:0").await?;
    let audio_tag =
        crate::hls_downloader::audio::audio_track_tag(&format!("http://{address}/a.m3u8"));
    db.set_config(
        &crate::hls_downloader::segment::audio_resume_key(task_id),
        &crate::hls_downloader::transfer::format_resume_checkpoint(2, 6, 0, Some(&audio_tag)),
    )
    .await?;

    let (tx, mut rx) = tokio::sync::mpsc::channel(64);
    let mut params = vod_params(task_id, &url, &dir, &db, crate::intercept::noop())?;
    params.is_resume = true;
    params.progress_tx = tx.into();
    let cancel = params.cancel_token.clone();
    let observe = async {
        let mut first_fragments = None;
        while let Some(update) = rx.recv().await {
            let Some(runtime) = update.runtime else {
                continue;
            };
            first_fragments = first_fragments.or(runtime.hls_fragments);
            if update.transfer_bytes == Some(5) && runtime.active_transfers == Some(1) {
                cancel.cancel();
                return Some((
                    first_fragments,
                    runtime.hls_fragments,
                    update.downloaded_bytes,
                ));
            }
        }
        None
    };
    // Exercise the two-track path after capability detection; cancellation
    // during prefetch means no mux process is needed by this test.
    let discard = tokio_util::sync::CancellationToken::new();
    let download = run_hls_with_ffmpeg_for_test(
        &mut params,
        Some("ffmpeg".into()),
        &discard,
        crate::hls_downloader::root::RootRequest::Fetch(None),
    );
    let outcome = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        tokio::join!(download, observe)
    })
    .await;
    let released = release_init.send(());
    std::fs::remove_dir_all(&dir)?;
    let (downloaded, sample) = outcome?;
    released.map_err(|()| "stalled init fixture stopped early")?;
    assert!(matches!(downloaded, Err(DownloadError::Cancelled)));
    assert_eq!(sample, Some((Some((3, 5)), Some((3, 5)), 11)));
    assert!(
        hits.lock()
            .expect("request log")
            .iter()
            .all(|path| path.ends_with(".m3u8"))
    );
    Ok(())
}

#[tokio::test]
async fn converted_hls_output_survives_competing_overwrite_before_finalize()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = scratch_dir("converted_hls_finalize");
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let task_id = "t-converted";
    let url = "http://127.0.0.1/v.m3u8";
    db.insert_task(
        task_id,
        url,
        "v.ts",
        &dir.to_string_lossy(),
        0,
        0,
        "",
        "",
        "",
        0,
    )
    .await?;
    let params = vod_params(
        task_id,
        url,
        &dir,
        &db,
        scripted(
            InterceptStage::Finalize,
            r#"{"replaceWith":"processed.mp4"}"#,
        ),
    )?;
    let temp = dir.join("v.ts.fdownloading");
    tokio::fs::write(&temp, b"recorded").await?;
    let (_, landed) = crate::hls_downloader::live::finalize_recording(
        &params,
        super::FinalizeInput {
            temp_path: temp,
            dest_path: dir.join("v.ts"),
            save_dir: dir.clone(),
            audio_temp_path: None,
            ffmpeg: None,
            actual_name: "v.ts".into(),
            resume_key: Some(format!("hls_resume_{task_id}")),
            is_fmp4: true,
            downloaded_bytes: 8,
            audio_bytes: 0,
        },
        &params.cancel_token,
    )
    .await?;

    let competing = dir.join("challenger.fdownloading");
    tokio::fs::write(&competing, b"competing output").await?;
    let publication = ReusePublication::lock(&db).await;
    let chosen = crate::output::claim_output_name_locked(
        &publication,
        &competing,
        &dir,
        "v.mp4",
        &crate::file_exists::OverwritePolicy::Any,
        &Default::default(),
        false,
    )
    .await?;
    drop(publication);
    assert_ne!(chosen, "v.mp4");
    assert_eq!(tokio::fs::read(dir.join("v.mp4")).await?, b"recorded");
    tokio::fs::write(dir.join("processed.mp4"), b"processed").await?;
    assert_eq!(
        crate::category_route::finalize_output(&params, super::ProtocolKind::Hls, Some(landed))
            .await?,
        Some(("processed.mp4".into(), 9))
    );
    assert!(!dir.join("v.mp4").exists());
    assert_eq!(
        tokio::fs::read(dir.join(chosen)).await?,
        b"competing output"
    );
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

/// 记下归档规则收到的文件头。
#[cfg(feature = "plugins")]
#[derive(Default)]
struct HeaderArchiver(std::sync::Mutex<Option<String>>);

#[cfg(feature = "plugins")]
#[async_trait::async_trait]
impl crate::intercept_port::TaskInterceptor for HeaderArchiver {
    fn entries(&self) -> &[crate::intercept_port::InterceptorEntry] {
        &[]
    }

    fn source_url(&self) -> &str {
        ""
    }

    fn has_archivers(&self) -> bool {
        true
    }

    async fn archive_directories(
        &self,
        context: crate::model::ArchiveContext,
    ) -> Result<Option<crate::model::ArchiveDirectories>, String> {
        *self.0.lock().map_err(|error| error.to_string())? = context.header_hex;
        Ok(None)
    }

    async fn call(
        &self,
        _: &str,
        _: InterceptStage,
        _: String,
        _: Option<crate::intercept_port::FileScope>,
    ) -> Result<Option<String>, String> {
        Ok(None)
    }
}

/// 落名后被强杀的录制：恢复时补做转封装 / 改名，已转好的不再动；用户其间改过名就不再认它。
#[tokio::test]
async fn a_landed_recording_is_converted_once_when_resumed()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let url = "http://127.0.0.1/v.m3u8";
    let dir_text = dir.path().to_string_lossy();
    db.insert_task("landed", url, "v.ts", &dir_text, 0, 0, "", "", "", 0)
        .await?;
    let product = dir.path().join("v.ts");
    std::fs::write(&product, b"\0\0\0\x10ftypiso6\0\0\0\0")?;
    let params = vod_params("landed", url, dir.path(), &db, crate::intercept::noop())?;
    crate::landed_output::note(&params, &product).await;

    let landed = crate::landed_output::find(&params).await?.ok_or("landed")?;
    assert_eq!((landed.name.as_str(), landed.total), ("v.ts", 16));
    db.set_task_file_name("landed", "renamed.ts").await?;
    assert!(crate::landed_output::find(&params).await?.is_none());
    db.set_task_file_name("landed", "v.ts").await?;

    let mut path: std::sync::Arc<std::path::Path> = landed.path.into();
    for _ in 0..2 {
        path = super::finish_landed(&params, path, 16).await?.1;
        assert_eq!(path.as_ref(), dir.path().join("v.mp4").as_path());
        assert!(!product.exists());
    }
    let recorded = crate::landed_output::find(&params).await?;
    assert_eq!(recorded.map(|landed| landed.name).as_deref(), Some("v.mp4"));

    // 已经转好的不能再转：同格式会多出「(1)」，插件选的格式会被改掉。
    db.set_config("media_output_container", "mkv").await?;
    for (name, bytes) in [
        ("w.mkv", &b"\x1a\x45\xdf\xa3matroska-data"[..]),
        ("w.mov", &b"\0\0\0\x10ftypqt  \0\0\0\0"[..]),
        ("w.mp3", &b"ID3\x04audio-data"[..]),
    ] {
        let done = dir.path().join(name);
        std::fs::write(&done, bytes)?;
        let (_, path) = super::finish_landed(&params, done.clone().into(), 16).await?;
        assert_eq!(path.as_ref(), done.as_path());
        assert!(done.exists());
    }
    Ok(())
}

/// 停止直播录制会取消任务令牌，按文件内容匹配的归档规则仍要拿到文件头。
#[cfg(feature = "plugins")]
#[tokio::test]
async fn a_stopped_recording_is_still_recognized_by_content()
-> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let url = "http://127.0.0.1/v.m3u8";
    let dir_text = dir.path().to_string_lossy();
    db.insert_task("live", url, "v.ts", &dir_text, 0, 0, "", "", "", 0)
        .await?;
    let route = serde_json::json!({ "baseDir": dir_text }).to_string();
    db.set_task_category_route("live", &route).await?;
    std::fs::write(dir.path().join("v.ts"), [0x1a, 0x2b])?;
    let archiver = std::sync::Arc::new(HeaderArchiver::default());
    let params = vod_params("live", url, dir.path(), &db, archiver.clone())?;
    params.cancel_token.cancel();
    crate::category_route::finalize_output(&params, super::ProtocolKind::Hls, None).await?;
    let seen = archiver.0.lock().map_err(|error| error.to_string())?.take();
    assert_eq!(seen.as_deref(), Some("1a2b"));
    Ok(())
}

#[tokio::test]
async fn failed_vod_queues_the_saved_prefix_before_its_failure_frame()
-> Result<(), Box<dyn std::error::Error>> {
    let playlist = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n\
                        #EXTINF:4,\ns0.ts\n#EXTINF:4,\nmissing.ts\n#EXT-X-ENDLIST\n";
    let (address, _) = static_server(vec![
        ("/v.m3u8", playlist.as_bytes().to_vec()),
        ("/s0.ts", b"written".to_vec()),
    ])
    .await?;
    let dir = scratch_dir("vod_failure_prefix");
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let url = format!("http://{address}/v.m3u8");
    let task_id = "t-vod-failure";
    let dir_text = dir.to_string_lossy();
    db.insert_task(task_id, &url, "v.ts", &dir_text, 0, 0, "", "", "", 0)
        .await?;
    let (tx, mut rx) = tokio::sync::mpsc::channel(64);
    let mut params = vod_params(task_id, &url, &dir, &db, crate::intercept::noop())?;
    params.segment_count = 1;
    params.progress_tx = tx.into();
    let discard = tokio_util::sync::CancellationToken::new();
    let download = super::run_hls_download(params, &discard);
    let drain = async {
        let mut terminal = Vec::new();
        while let Some(update) = rx.recv().await {
            if update.cache_runtime_only || update.status == 4 {
                terminal.push((update.status, update.runtime.and_then(|r| r.hls_fragments)));
            }
        }
        terminal
    };
    let (fallback, terminal) = tokio::time::timeout(std::time::Duration::from_secs(30), async {
        tokio::join!(download, drain)
    })
    .await?;
    assert!(fallback.is_none());
    assert_eq!(terminal, [(0, Some((1, 2))), (4, None)]);
    let checkpoint = db
        .get_config("hls_resume_t-vod-failure")
        .await?
        .ok_or("missing failed VOD checkpoint")?;
    assert_eq!(parse_resume_checkpoint(&checkpoint), (1, 7, Some(0)));
    assert!(super::resume::checkpoint_tag(&checkpoint).is_some());
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[tokio::test]
async fn filtered_aes_playlist_decrypts_with_original_sequence_iv()
-> Result<(), Box<dyn std::error::Error>> {
    // 无显式 IV 的 AES-128:IV 来自绝对序号(5、6、7)。丢弃序号 6 后,序号 7 的分片
    // 在过滤后列表中下标变成 1,但仍必须用序号 7 的 IV 解密。
    let key = [7u8; 16];
    let plain: [&[u8]; 3] = [b"AAAA", b"BBBB", b"CCCC"];
    let encrypted: Vec<Vec<u8>> = plain
        .iter()
        .enumerate()
        .map(|(i, p)| encrypt_pkcs7(p, &key, &compute_default_iv(5, i)))
        .collect::<Option<_>>()
        .ok_or("encrypt failed")?;
    let playlist = "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:5\n\
                        #EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n\
                        #EXTINF:2,\ns0.ts\n#EXTINF:2,\ns1.ts\n#EXTINF:2,\ns2.ts\n#EXT-X-ENDLIST\n";
    let (address, hits) = static_server(vec![
        ("/v.m3u8", playlist.as_bytes().to_vec()),
        ("/key.bin", key.to_vec()),
        ("/s0.ts", encrypted[0].clone()),
        ("/s1.ts", encrypted[1].clone()),
        ("/s2.ts", encrypted[2].clone()),
    ])
    .await?;
    let dir = scratch_dir("filtered_aes");
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let url = format!("http://{address}/v.m3u8");
    let dir_text = dir.to_string_lossy().to_string();
    db.insert_task("t-aes", &url, "v.ts", &dir_text, 0, 0, "", "", "", 0)
        .await?;
    let mut params = vod_params(
        "t-aes",
        &url,
        &dir,
        &db,
        scripted(InterceptStage::Segments, r#"{"drop":[6]}"#),
    )?;

    let (total, _) = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        run_hls_inner_for_test(
            &mut params,
            &super::CancellationToken::new(),
            crate::hls_downloader::root::RootRequest::Fetch(None),
        ),
    )
    .await??;

    let task = db
        .load_task_by_id("t-aes")
        .await?
        .ok_or("task row missing")?;
    assert_eq!(std::fs::read(dir.join(&task.file_name))?, b"AAAACCCC");
    assert_eq!(total, 8);
    assert!(
        !hits
            .lock()
            .map_err(|e| e.to_string())?
            .iter()
            .any(|path| path == "/s1.ts"),
        "dropped segment must never be requested"
    );
    assert!(
        db.get_config("hls_filter_t-aes")
            .await?
            .is_some_and(|fp| !fp.is_empty()),
        "dropping segments must persist a fingerprint"
    );
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// 队首分片卡住时,其余连接继续下载后续分片(不再整批等队首写盘);测速用的接收
/// 字节随网络增长,落盘字节停在 0;放行后按序写成唯一一份最终文件。
#[tokio::test]
async fn slow_head_segment_keeps_other_connections_busy_and_speed_visible()
-> Result<(), Box<dyn std::error::Error>> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    const SEGMENTS: usize = 12;
    let bodies: Vec<Vec<u8>> = (0..SEGMENTS)
        .map(|i| format!("S{i:02}").repeat(4096).into_bytes())
        .collect();
    let playlist: String =
        std::iter::once("#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:0\n".to_owned())
            .chain((0..SEGMENTS).map(|i| format!("#EXTINF:2,\ns{i}.ts\n")))
            .chain(std::iter::once("#EXT-X-ENDLIST\n".to_owned()))
            .collect();
    let head_gate = std::sync::Arc::new(tokio::sync::Semaphore::new(0));
    let requested = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?;
    {
        let bodies = std::sync::Arc::new(bodies.clone());
        let playlist = std::sync::Arc::new(playlist);
        let head_gate = std::sync::Arc::clone(&head_gate);
        let requested = std::sync::Arc::clone(&requested);
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let bodies = std::sync::Arc::clone(&bodies);
                let playlist = std::sync::Arc::clone(&playlist);
                let head_gate = std::sync::Arc::clone(&head_gate);
                let requested = std::sync::Arc::clone(&requested);
                tokio::spawn(async move {
                    let mut buf = [0u8; 2048];
                    let Ok(n) = socket.read(&mut buf).await else {
                        return;
                    };
                    let request = String::from_utf8_lossy(&buf[..n]).into_owned();
                    let path = request
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or_default()
                        .to_owned();
                    if let Ok(mut seen) = requested.lock() {
                        seen.push(path.clone());
                    }
                    let segment = path
                        .strip_prefix("/s")
                        .and_then(|rest| rest.strip_suffix(".ts"))
                        .and_then(|index| index.parse::<usize>().ok())
                        .and_then(|index| bodies.get(index));
                    let (status, body) = match (path.as_str(), segment) {
                        ("/v.m3u8", _) => ("200 OK", playlist.as_bytes().to_vec()),
                        (_, Some(body)) => ("200 OK", body.clone()),
                        _ => ("404 Not Found", Vec::new()),
                    };
                    // 队首分片是慢连接:先给响应头和半个 body,其余等放行。
                    let split = if path == "/s0.ts" {
                        body.len() / 2
                    } else {
                        body.len()
                    };
                    let served = async {
                            socket
                                .write_all(
                                    format!(
                                        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                                        body.len()
                                    )
                                    .as_bytes(),
                                )
                                .await?;
                            socket.write_all(&body[..split]).await?;
                            if split < body.len() {
                                let _released =
                                    head_gate.acquire().await.map_err(std::io::Error::other)?;
                                socket.write_all(&body[split..]).await?;
                            }
                            Ok::<(), std::io::Error>(())
                        }
                        .await;
                    if let Err(error) = served {
                        tracing::debug!(%error, "HLS fixture client disconnected");
                    }
                });
            }
        });
    }

    let samples = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let (progress_tx, mut progress_rx) = tokio::sync::mpsc::channel(64);
    {
        let samples = std::sync::Arc::clone(&samples);
        tokio::spawn(async move {
            while let Some(update) = progress_rx.recv().await {
                let update: crate::job::ProgressUpdate = update;
                if update.status == 1
                    && let Ok(mut seen) = samples.lock()
                {
                    let fragments = update.runtime.and_then(|rt| rt.hls_fragments);
                    seen.push((update.downloaded_bytes, update.transfer_bytes, fragments));
                }
            }
        });
    }
    let dir = scratch_dir("slow_head");
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let url = format!("http://{address}/v.m3u8");
    let dir_text = dir.to_string_lossy().to_string();
    db.insert_task("t-slow", &url, "v.ts", &dir_text, 0, 0, "", "", "", 0)
        .await?;
    let mut params = vod_params("t-slow", &url, &dir, &db, crate::intercept::noop())?;
    // 两条连接:旧调度下队首卡住时最多只能再下一个分片。
    params.segment_count = 2;
    params.progress_tx = progress_tx.into();
    let download = tokio::spawn(async move {
        run_hls_inner_for_test(
            &mut params,
            &super::CancellationToken::new(),
            crate::hls_downloader::root::RootRequest::Fetch(None),
        )
        .await
    });

    let later: Vec<String> = (1..SEGMENTS).map(|i| format!("/s{i}.ts")).collect();
    let all_later_requested = tokio::time::timeout(std::time::Duration::from_secs(10), async {
        while !requested
            .lock()
            .is_ok_and(|seen| later.iter().all(|path| seen.contains(path)))
        {
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .is_ok();
    let received_behind_head: i64 =
        bodies[1..].iter().map(|b| b.len() as i64).sum::<i64>() + (bodies[0].len() / 2) as i64;
    let blocked_sample = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            let hit = samples.lock().ok().and_then(|seen| {
                seen.iter()
                    .copied()
                    .find(|(_, received, _)| received.is_some_and(|r| r >= received_behind_head))
            });
            if let Some(sample) = hit {
                return sample;
            }
            tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        }
    })
    .await
    .ok();
    head_gate.add_permits(1);
    let (total, _) = tokio::time::timeout(std::time::Duration::from_secs(30), download).await???;

    assert!(
        all_later_requested,
        "segments behind a stalled head must keep downloading: {requested:?}"
    );
    let (written, received, fragments) =
        blocked_sample.ok_or("speed never saw the received bytes")?;
    assert_eq!(written, 0, "nothing can be written before the head segment");
    assert!(received.is_some_and(|r| r >= received_behind_head));
    assert_eq!(fragments, Some((0, SEGMENTS as u64)));
    let expected = bodies.concat();
    assert_eq!(total, expected.len() as i64);
    let task = db
        .load_task_by_id("t-slow")
        .await?
        .ok_or("task row missing")?;
    assert_eq!(std::fs::read(dir.join(&task.file_name))?, expected);
    let remaining: Vec<std::ffi::OsString> = std::fs::read_dir(&dir)?
        .map(|entry| entry.map(|entry| entry.file_name()))
        .collect::<Result<_, _>>()?;
    assert_eq!(
        remaining,
        [std::ffi::OsString::from(&task.file_name)],
        "only the final file may remain"
    );
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// 点播进度:在途分段的响应头长度即计入总量估算(未落盘完永不满格),全部落盘后先发
/// 一帧收敛到实际字节的 100%(带文件名越过 manager 节流),库内总量终值 = 产物实际大小。
#[tokio::test]
async fn vod_progress_estimates_total_and_converges_to_actual_bytes()
-> Result<(), Box<dyn std::error::Error>> {
    let bodies: [Vec<u8>; 3] = [vec![b'A'; 65_536], vec![b'B'; 65_536], vec![b'C'; 65_536]];
    let actual: i64 = bodies.iter().map(|b| b.len() as i64).sum();
    let playlist = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n\
                        #EXTINF:4,\ns0.ts\n#EXTINF:4,\ns1.ts\n#EXTINF:4,\ns2.ts\n#EXT-X-ENDLIST\n";
    let [s0, s1, s2] = bodies;
    let (address, _hits) = static_server(vec![
        ("/v.m3u8", playlist.as_bytes().to_vec()),
        ("/s0.ts", s0),
        ("/s1.ts", s1),
        ("/s2.ts", s2),
    ])
    .await?;
    let frames = std::sync::Arc::new(std::sync::Mutex::new(Vec::<(i64, i64, String)>::new()));
    let (progress_tx, mut progress_rx) = tokio::sync::mpsc::channel(256);
    let collector = {
        let frames = std::sync::Arc::clone(&frames);
        tokio::spawn(async move {
            while let Some(update) = progress_rx.recv().await {
                let update: crate::job::ProgressUpdate = update;
                if update.status == 1
                    && let Ok(mut seen) = frames.lock()
                {
                    seen.push((
                        update.downloaded_bytes,
                        update.total_bytes,
                        update.file_name,
                    ));
                }
            }
        })
    };
    let dir = scratch_dir("vod_progress");
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let url = format!("http://{address}/v.m3u8");
    let dir_text = dir.to_string_lossy().to_string();
    db.insert_task("t-prog", &url, "v.ts", &dir_text, 0, 0, "", "", "", 0)
        .await?;
    let mut params = vod_params("t-prog", &url, &dir, &db, crate::intercept::noop())?;
    // 单连接 + 64 KiB/s:每段 body 至少传 0.75s,采样器必然报出「段在途、尚未落盘」的帧。
    params.segment_count = 1;
    params.speed_limiter = crate::speed_limiter::SpeedLimiter::new(65_536);
    params.speed_limiter.spawn_refill_task();
    params.progress_tx = progress_tx.into();
    let (result, _) = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        run_hls_inner_for_test(
            &mut params,
            &super::CancellationToken::new(),
            crate::hls_downloader::root::RootRequest::Fetch(None),
        ),
    )
    .await??;
    drop(params);
    tokio::time::timeout(std::time::Duration::from_secs(5), collector).await??;

    let frames = frames.lock().map_err(|e| e.to_string())?.clone();
    for (written, total, _) in &frames {
        assert!(
            *total == 0 || *written <= *total,
            "progress past 100%: {written}/{total}"
        );
        if *written < actual {
            assert!(
                *total == 0 || *total > *written,
                "100% shown before every segment is written: {written}/{total}"
            );
        }
    }
    assert!(
        frames
            .iter()
            .any(|(written, total, _)| *written == 0 && *total == actual),
        "the in-flight head segment's Content-Length must feed the estimate before any write: {frames:?}"
    );
    assert!(
        frames
            .iter()
            .any(|(written, total, _)| *written == 65_536 && *total == actual),
        "after the first write the estimate must stay on the real total: {frames:?}"
    );
    assert!(
        frames
            .iter()
            .any(|(written, total, name)| *written == actual
                && *total == actual
                && !name.is_empty()),
        "all segments written must report exactly 100% with a forwarded frame: {frames:?}"
    );
    let (last_written, last_total, _) = frames.last().ok_or("no downloading frame")?;
    assert_eq!(last_written, last_total, "must not end below 100%");

    let task = db
        .load_task_by_id("t-prog")
        .await?
        .ok_or("task row missing")?;
    let on_disk = std::fs::metadata(dir.join(&task.file_name))?.len() as i64;
    assert_eq!(result, on_disk);
    assert_eq!(
        task.total_bytes, on_disk,
        "stored total must be the real artifact size, never the estimate"
    );
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[tokio::test]
async fn filter_fingerprint_tracks_removed_sequence_numbers()
-> Result<(), Box<dyn std::error::Error>> {
    let db = crate::db::Db::connect("sqlite::memory:").await?;

    // 指纹 = hex(sha256(被丢弃序号以 "," 连接)),与具体插件无关。
    let segments: Vec<crate::hls_downloader::playlist::HlsSegment> = (3..6)
        .map(|n| crate::hls_downloader::playlist::HlsSegment {
            uri: format!("http://127.0.0.1/s{n}.ts"),
            duration: 1.0,
            key: None,
            byte_range: None,
            bitrate_kbps: None,
            discontinuity: false,
            map: None,
            sequence: n,
            gap: false,
            timing: super::resume::SegmentTiming::default(),
        })
        .collect();
    let dir = scratch_dir("filter_fp");
    let params = vod_params(
        "t-fp",
        "http://127.0.0.1/v.m3u8",
        &dir,
        &db,
        scripted(InterceptStage::Segments, r#"{"drop":[3,5]}"#),
    )?;
    let task = live_task_ctx();
    let notes = crate::intercept::ActivityNotes::new(
        db.clone(),
        std::sync::Arc::new(crate::NoopSink),
        "t-fp".to_owned(),
    );
    let (kept, fingerprint) = crate::hls_downloader::playlist::filter_vod_track(
        &params,
        &task,
        &notes,
        super::SegmentTrack::Video,
        "http://127.0.0.1/v.m3u8",
        b"",
        segments,
        3,
        1,
    )
    .await?;
    assert_eq!(kept.iter().map(|s| s.sequence).collect::<Vec<_>>(), [4]);
    assert_eq!(
        fingerprint,
        hex::encode(<sha2::Sha256 as sha2::Digest>::digest(b"3,5"))
    );
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[tokio::test]
async fn vod_segment_rewrite_fetches_signed_uris() -> Result<(), Box<dyn std::error::Error>> {
    // 插件把每片改写为带签名的地址:服务端只认签名地址,原地址一次都不会被请求。
    let playlist = "#EXTM3U\n#EXT-X-TARGETDURATION:2\n\
                        #EXTINF:2,\ns0.ts\n#EXTINF:2,\ns1.ts\n#EXTINF:2,\ns2.ts\n#EXT-X-ENDLIST\n";
    let (address, hits) = static_server(vec![
        ("/v.m3u8", playlist.as_bytes().to_vec()),
        ("/signed/s0.ts?sig=A", b"AAAA".to_vec()),
        ("/signed/s1.ts?sig=A", b"BBBB".to_vec()),
        ("/signed/s2.ts?sig=A", b"CCCC".to_vec()),
    ])
    .await?;
    let dir = scratch_dir("vod_rewrite");
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let url = format!("http://{address}/v.m3u8");
    let dir_text = dir.to_string_lossy().to_string();
    db.insert_task("t-rw", &url, "v.ts", &dir_text, 0, 0, "", "", "", 0)
        .await?;
    let rewrite = format!(
        r#"{{"rewrite":[{{"id":0,"uri":"http://{address}/signed/s0.ts?sig=A"}},{{"id":1,"uri":"http://{address}/signed/s1.ts?sig=A"}},{{"id":2,"uri":"http://{address}/signed/s2.ts?sig=A"}}]}}"#
    );
    let mut params = vod_params(
        "t-rw",
        &url,
        &dir,
        &db,
        scripted(InterceptStage::Segments, &rewrite),
    )?;

    let (total, _) = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        run_hls_inner_for_test(
            &mut params,
            &super::CancellationToken::new(),
            crate::hls_downloader::root::RootRequest::Fetch(None),
        ),
    )
    .await??;

    let task = db
        .load_task_by_id("t-rw")
        .await?
        .ok_or("task row missing")?;
    assert_eq!(std::fs::read(dir.join(&task.file_name))?, b"AAAABBBBCCCC");
    assert_eq!(total, 12);
    let requested = hits.lock().map_err(|e| e.to_string())?.clone();
    for original in ["/s0.ts", "/s1.ts", "/s2.ts"] {
        assert!(
            !requested.iter().any(|path| path == original),
            "original address {original} must never be requested: {requested:?}"
        );
    }
    // 只改写不丢弃时没有指纹:逐片签名每次运行都不同,不能影响续传判定。
    assert!(
        db.get_config("hls_filter_t-rw")
            .await?
            .is_none_or(|fp| fp.is_empty()),
        "rewrite alone must not persist a filter fingerprint"
    );
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[tokio::test]
async fn rewrite_signature_change_keeps_filter_fingerprint()
-> Result<(), Box<dyn std::error::Error>> {
    // 同样的丢弃集合、不同的逐片签名:指纹相同,续传不被放弃;保留分片带着本次的改写地址。
    let segments = || -> Vec<crate::hls_downloader::playlist::HlsSegment> {
        (3..6)
            .map(|n| crate::hls_downloader::playlist::HlsSegment {
                uri: format!("http://127.0.0.1/s{n}.ts"),
                duration: 1.0,
                key: None,
                byte_range: None,
                bitrate_kbps: None,
                discontinuity: false,
                map: None,
                sequence: n,
                gap: false,
                timing: super::resume::SegmentTiming::default(),
            })
            .collect()
    };
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let dir = scratch_dir("rewrite_fp");
    let task = live_task_ctx();
    let notes = crate::intercept::ActivityNotes::new(
        db.clone(),
        std::sync::Arc::new(crate::NoopSink),
        "t-rwfp".to_owned(),
    );
    let mut outcomes = Vec::new();
    for signature in ["A", "B"] {
        let reply = format!(
            r#"{{"drop":[4],"rewrite":[{{"id":3,"uri":"http://127.0.0.1:9/signed/s3.ts?sig={signature}"}},{{"id":5,"uri":"http://127.0.0.1:9/signed/s5.ts?sig={signature}"}}]}}"#
        );
        let params = vod_params(
            "t-rwfp",
            "http://127.0.0.1/v.m3u8",
            &dir,
            &db,
            scripted(InterceptStage::Segments, &reply),
        )?;
        outcomes.push(
            crate::hls_downloader::playlist::filter_vod_track(
                &params,
                &task,
                &notes,
                super::SegmentTrack::Video,
                "http://127.0.0.1/v.m3u8",
                b"",
                segments(),
                3,
                1,
            )
            .await?,
        );
    }
    let (kept_a, fp_a) = &outcomes[0];
    let (kept_b, fp_b) = &outcomes[1];
    assert_eq!(fp_a, fp_b);
    assert_eq!(
        *fp_a,
        hex::encode(<sha2::Sha256 as sha2::Digest>::digest(b"4"))
    );
    assert_eq!(
        kept_a.iter().map(|s| s.uri.as_str()).collect::<Vec<_>>(),
        [
            "http://127.0.0.1:9/signed/s3.ts?sig=A",
            "http://127.0.0.1:9/signed/s5.ts?sig=A"
        ]
    );
    assert_eq!(
        kept_b.iter().map(|s| s.uri.as_str()).collect::<Vec<_>>(),
        [
            "http://127.0.0.1:9/signed/s3.ts?sig=B",
            "http://127.0.0.1:9/signed/s5.ts?sig=B"
        ]
    );
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

/// 播放列表不设防;`.ts` 分片只接受 `X-Token: new`,否则 403。记录 (路径, 请求携带的令牌)。
async fn token_gated_server(
    playlist: &'static str,
    segments: Vec<(&'static str, Vec<u8>)>,
) -> Result<
    (
        std::net::SocketAddr,
        std::sync::Arc<std::sync::Mutex<Vec<(String, String)>>>,
    ),
    std::io::Error,
> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?;
    let hits = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let served = std::sync::Arc::clone(&hits);
    let segments = std::sync::Arc::new(segments);
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let segments = std::sync::Arc::clone(&segments);
            let served = std::sync::Arc::clone(&served);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = socket.read(&mut buf).await else {
                    return;
                };
                let request = String::from_utf8_lossy(&buf[..n]).into_owned();
                let path = request
                    .split_whitespace()
                    .nth(1)
                    .unwrap_or_default()
                    .to_owned();
                let token = request
                    .lines()
                    .skip(1)
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.trim()
                            .eq_ignore_ascii_case("x-token")
                            .then(|| value.trim().to_owned())
                    })
                    .unwrap_or_default();
                if let Ok(mut hits) = served.lock() {
                    hits.push((path.clone(), token.clone()));
                }
                let (status, body): (&str, Vec<u8>) = if path == "/v.m3u8" {
                    ("200 OK", playlist.as_bytes().to_vec())
                } else if token != "new" {
                    ("403 Forbidden", Vec::new())
                } else {
                    match segments.iter().find(|(route, _)| *route == path) {
                        Some((_, body)) => ("200 OK", body.clone()),
                        None => ("404 Not Found", Vec::new()),
                    }
                };
                let mut response = format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .into_bytes();
                response.extend(body);
                if let Err(error) = socket.write_all(&response).await {
                    tracing::debug!(%error, "HLS fixture client disconnected");
                }
            });
        }
    });
    Ok((address, hits))
}

const GATED_PLAYLIST: &str =
    "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXTINF:2,\ns0.ts\n#EXTINF:2,\ns1.ts\n#EXT-X-ENDLIST\n";

/// 带旧令牌的任务参数 + 只声明 `refresh` 阶段的插件(`reply` 为其返回值)。
fn token_params(
    task_id: &str,
    url: &str,
    dir: &std::path::Path,
    db: &crate::db::Db,
    reply: Option<&str>,
) -> Result<
    (
        crate::job::DownloadParams,
        std::sync::Arc<ScriptedInterceptor>,
    ),
    Box<dyn std::error::Error>,
> {
    let mut script =
        ScriptedInterceptor::new(vec![entry("p@a", &[InterceptStage::Refresh], false)]);
    if let Some(reply) = reply {
        script = script.reply("p@a", InterceptStage::Refresh, Ok(Some(reply)));
    }
    let interceptor = std::sync::Arc::new(script);
    let mut params = vod_params(task_id, url, dir, db, interceptor.clone())?;
    // 单并发让请求顺序确定。
    params.segment_count = 1;
    params.spec = crate::request_spec::RequestSpec {
        extra_headers: std::collections::HashMap::from([("X-Token".to_owned(), "old".to_owned())]),
        ..Default::default()
    };
    Ok((params, interceptor))
}

fn refresh_calls(
    interceptor: &ScriptedInterceptor,
) -> Result<Vec<serde_json::Value>, Box<dyn std::error::Error>> {
    let seen = interceptor.seen.lock().map_err(|e| e.to_string())?;
    Ok(seen
        .iter()
        .filter(|(_, stage, _)| *stage == InterceptStage::Refresh)
        .map(|(_, _, ctx)| ctx.clone())
        .collect())
}

#[tokio::test]
async fn segment_rejection_refreshes_credentials_once() -> Result<(), Box<dyn std::error::Error>> {
    let (address, hits) = token_gated_server(
        GATED_PLAYLIST,
        vec![("/s0.ts", b"AAAA".to_vec()), ("/s1.ts", b"BBBB".to_vec())],
    )
    .await?;
    let dir = scratch_dir("refresh_ok");
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let url = format!("http://{address}/v.m3u8");
    let dir_text = dir.to_string_lossy().to_string();
    db.insert_task("t-rf", &url, "v.ts", &dir_text, 0, 0, "", "", "", 0)
        .await?;
    let (mut params, interceptor) = token_params(
        "t-rf",
        &url,
        &dir,
        &db,
        Some(r#"{"setHeaders":{"X-Token":"new"}}"#),
    )?;

    let (total, _) = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        run_hls_inner_for_test(
            &mut params,
            &super::CancellationToken::new(),
            crate::hls_downloader::root::RootRequest::Fetch(None),
        ),
    )
    .await??;

    let task = db
        .load_task_by_id("t-rf")
        .await?
        .ok_or("task row missing")?;
    assert_eq!(std::fs::read(dir.join(&task.file_name))?, b"AAAABBBB");
    assert_eq!(total, 8);
    // s0 带旧令牌被拒 → 刷新 → 仅重发一次;刷新后的身份对 s1 立即生效,不再被拒。
    let requested = hits.lock().map_err(|e| e.to_string())?.clone();
    let segment_requests: Vec<(&str, &str)> = requested
        .iter()
        .filter(|(path, _)| path.ends_with(".ts"))
        .map(|(path, token)| (path.as_str(), token.as_str()))
        .collect();
    assert_eq!(
        segment_requests,
        [("/s0.ts", "old"), ("/s0.ts", "new"), ("/s1.ts", "new")]
    );
    let calls = refresh_calls(&interceptor)?;
    assert_eq!(calls.len(), 1, "{calls:?}");
    assert_eq!(calls[0]["status"], 403);
    assert_eq!(
        calls[0]["request"]["url"],
        format!("http://{address}/s0.ts")
    );
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[tokio::test]
async fn segment_rejection_without_refresh_result_fails_as_before()
-> Result<(), Box<dyn std::error::Error>> {
    // 插件不换发凭据:不多发任何请求,段按原有重试预算失败,插件只被问一次。
    let (address, hits) = token_gated_server(
        GATED_PLAYLIST,
        vec![("/s0.ts", b"AAAA".to_vec()), ("/s1.ts", b"BBBB".to_vec())],
    )
    .await?;
    let dir = scratch_dir("refresh_declined");
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let url = format!("http://{address}/v.m3u8");
    let dir_text = dir.to_string_lossy().to_string();
    db.insert_task("t-rd", &url, "v.ts", &dir_text, 0, 0, "", "", "", 0)
        .await?;
    let (mut params, interceptor) = token_params("t-rd", &url, &dir, &db, None)?;

    let result = tokio::time::timeout(
        std::time::Duration::from_secs(60),
        run_hls_inner_for_test(
            &mut params,
            &super::CancellationToken::new(),
            crate::hls_downloader::root::RootRequest::Fetch(None),
        ),
    )
    .await?;

    assert!(
        result.is_err(),
        "declined refresh must keep the task failing"
    );
    let requested = hits.lock().map_err(|e| e.to_string())?.clone();
    let s0: Vec<&str> = requested
        .iter()
        .filter(|(path, _)| path == "/s0.ts")
        .map(|(_, token)| token.as_str())
        .collect();
    assert_eq!(s0, ["old"; 3], "no extra request beyond the retry budget");
    assert_eq!(refresh_calls(&interceptor)?.len(), 1);
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[tokio::test]
async fn live_filter_skips_dropped_sequences_and_advances_cursor()
-> Result<(), Box<dyn std::error::Error>> {
    // 首个快照 5,6;第二次轮询 7,8 且 ENDLIST。插件在每轮都要求丢弃序号 8:第一轮里
    // 8 不在上下文中(未知 id,按 continue 策略忽略),第二轮才生效。8 是窗口末尾,
    // 游标必须越过它(next_seq = 9),检查点随之推进。
    let mut routes = live_segment_routes(5..9);
    routes.push((
        "/live/index.m3u8".to_owned(),
        vec![live_playlist_body(7, 2, true)],
    ));
    let address = sequenced_server(routes).await?;
    let dir = scratch_dir("live_filter");
    let temp = dir.join("live.ts.fdownloading");
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let mut run = live_run_fixture(
        address,
        &live_playlist_text(5, 2, false),
        fresh_live_temp(&db, &temp).await?,
        &db,
        tokio_util::sync::CancellationToken::new(),
        std::sync::Arc::new(std::sync::atomic::AtomicI64::new(0)),
    )
    .await?;
    run.interceptor = scripted(InterceptStage::LiveSegments, r#"{"drop":[8]}"#);

    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        crate::hls_downloader::live::run_live_track(run),
    )
    .await??;

    let expected = concat_segments(&[5, 6, 7]);
    assert!(matches!(
        outcome.end,
        crate::hls_downloader::live::LiveEnd::EndList
    ));
    assert_eq!(
        std::fs::read(&temp)?,
        expected,
        "dropped sequence 8 must not be written"
    );
    let checkpoint = db
        .get_config("hls_resume_t-live")
        .await?
        .unwrap_or_default();
    assert_eq!(
        parse_resume_checkpoint(&checkpoint),
        (3, expected.len() as i64, Some(9))
    );
    assert!(crate::recording::store::identity(&checkpoint).is_some());
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[tokio::test]
async fn live_rewrite_fetches_signed_uri_and_keeps_cursor() -> Result<(), Box<dyn std::error::Error>>
{
    // 快照 5,6,7 且 ENDLIST。插件把序号 6 改写到签名地址:原地址 /live/s6.ts 没有路由
    // (404),只要被请求就会失败;输出仍按序号顺序,检查点游标按绝对序号推进。
    let mut routes = live_segment_routes(5..8);
    routes.retain(|(path, _)| path != "/live/s6.ts");
    routes.push(("/signed/s6.ts".to_owned(), vec![Some(live_segment_body(6))]));
    let address = sequenced_server(routes).await?;
    let dir = scratch_dir("live_rewrite");
    let temp = dir.join("live.ts.fdownloading");
    let db = crate::db::Db::connect("sqlite::memory:").await?;
    let mut run = live_run_fixture(
        address,
        &live_playlist_text(5, 3, true),
        fresh_live_temp(&db, &temp).await?,
        &db,
        tokio_util::sync::CancellationToken::new(),
        std::sync::Arc::new(std::sync::atomic::AtomicI64::new(0)),
    )
    .await?;
    let reply = format!(r#"{{"rewrite":[{{"id":6,"uri":"http://{address}/signed/s6.ts"}}]}}"#);
    run.interceptor = scripted(InterceptStage::LiveSegments, &reply);

    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        crate::hls_downloader::live::run_live_track(run),
    )
    .await??;

    let expected = concat_segments(&[5, 6, 7]);
    assert!(matches!(
        outcome.end,
        crate::hls_downloader::live::LiveEnd::EndList
    ));
    assert_eq!(std::fs::read(&temp)?, expected);
    let checkpoint = db
        .get_config("hls_resume_t-live")
        .await?
        .unwrap_or_default();
    assert_eq!(
        parse_resume_checkpoint(&checkpoint),
        (3, expected.len() as i64, Some(8))
    );
    assert!(crate::recording::store::identity(&checkpoint).is_some());
    std::fs::remove_dir_all(&dir)?;
    Ok(())
}

#[test]
fn segment_items_expose_tags_title_and_dates() -> Result<(), Box<dyn std::error::Error>> {
    let text = "#EXTM3U\n#EXT-X-TARGETDURATION:2\n#EXT-X-MEDIA-SEQUENCE:10\n\
                    #EXTINF:2,first\ns0.ts\n\
                    #EXT-X-CUE-OUT:2\n#EXTINF:2,\nad.ts\n\
                    #EXT-X-CUE-IN\n#EXT-X-PROGRAM-DATE-TIME:2024-01-01T00:00:00.000Z\n\
                    #EXTINF:2,\ns1.ts\n#EXT-X-ENDLIST\n";
    let base = "http://127.0.0.1/v.m3u8";
    let M3u8Content::Media { segments, .. } = parse_m3u8_bytes(base, text.as_bytes())? else {
        return Err("expected media playlist".into());
    };
    let items = crate::hls_downloader::segment::segment_items(
        text.as_bytes(),
        &segments,
        0..segments.len(),
    );
    assert_eq!(
        items.iter().map(|i| i.id).collect::<Vec<_>>(),
        [10, 11, 12],
        "ids are absolute media sequences"
    );
    assert_eq!(items[0].title.as_deref(), Some("first"));
    assert_eq!(items[0].duration, Some(2.0));
    assert!(items[0].tags.is_empty());
    assert_eq!(items[1].tags, ["#EXT-X-CUE-OUT:2"]);
    assert_eq!(items[2].tags, ["#EXT-X-CUE-IN"]);
    assert_eq!(
        items[2].program_date_time.as_deref(),
        Some("2024-01-01T00:00:00+00:00")
    );
    // 只取窗口子区间时 id 仍是绝对序号。
    let tail = crate::hls_downloader::segment::segment_items(text.as_bytes(), &segments, 1..3);
    assert_eq!(tail.iter().map(|i| i.id).collect::<Vec<_>>(), [11, 12]);
    Ok(())
}
