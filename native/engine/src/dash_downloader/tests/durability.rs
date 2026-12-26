//! 发布前落盘与续传检查点的先后关系。

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use super::super::{
    DashSegment, DashTrack, DownloadError, TrackProgress, dash_resume_key, download_track,
    finish_output, load_dash_checkpoint, run_track_pair_inner, segments_fingerprint,
};
use super::{
    dash_db, dash_params, fresh_progress, hit_targets, refresh_interceptor, request_target,
    run_spec, scratch_dir, seg, serve, serve_response,
};
use crate::intercept::noop;
use crate::intercept_port::{FileScope, InterceptStage, InterceptorEntry, TaskInterceptor};
use crate::job::DownloadParams;
use crate::output::sync_probe;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const PARTS: [&[u8]; 4] = [b"AAAA", b"BBBB", b"CCCC", b"DDDD"];

fn part(target: &str) -> Option<&'static [u8]> {
    let index: usize = target
        .strip_prefix("/s")?
        .strip_suffix(".m4s")?
        .parse()
        .ok()?;
    PARTS.get(index).copied()
}

fn part_segments(address: std::net::SocketAddr) -> Vec<DashSegment> {
    (0..PARTS.len())
        .map(|i| seg(&format!("http://{address}/s{i}.m4s"), None))
        .collect()
}

async fn run_video(
    p: &DownloadParams,
    segments: &[DashSegment],
    dest: &Path,
) -> Result<i64, DownloadError> {
    download_track(
        p,
        &run_spec(p),
        &p.url,
        &None,
        segments,
        dest,
        &mut fresh_progress(),
        Some(DashTrack::Video),
        DashTrack::Video,
        "",
    )
    .await
    .map(|(bytes, _)| bytes)
}

fn partial_of(path: &Path) -> PathBuf {
    PathBuf::from(format!("{}{}", path.display(), super::super::TEMP_EXT))
}

/// 首个 `/s2.m4s` 请求只收到一半正文，连接保持打开。
async fn stall_in_third_part() -> Result<(std::net::SocketAddr, super::Hits), std::io::Error> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).await?;
    let address = listener.local_addr()?;
    let hits = super::Hits::default();
    let log = Arc::clone(&hits);
    let stall = Arc::new(AtomicBool::new(true));
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let (log, stall) = (Arc::clone(&log), Arc::clone(&stall));
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = socket.read(&mut buf).await?;
                let request = String::from_utf8_lossy(&buf[..n]).into_owned();
                let target = request_target(&request).to_string();
                log.lock().expect("hits lock").push(request);
                let body = part(&target).unwrap_or_default();
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                socket.write_all(head.as_bytes()).await?;
                if target == "/s2.m4s" && stall.swap(false, Ordering::Relaxed) {
                    socket.write_all(&body[..2]).await?;
                    std::future::pending::<()>().await;
                }
                socket.write_all(body).await
            });
        }
    });
    Ok((address, hits))
}

#[tokio::test]
async fn sync_count_does_not_grow_with_segments() -> TestResult {
    const SEGMENTS: usize = 40;
    let (address, _) = serve(Arc::new(|_| (200, b"DATA".to_vec()))).await;
    let dir = scratch_dir("sync_count");
    let db = dash_db(&dir).await;
    let p = dash_params(&format!("http://{address}/m.mpd"), &dir, &db, noop(), false);
    let segments: Vec<_> = (0..SEGMENTS)
        .map(|i| seg(&format!("http://{address}/{i}.m4s"), None))
        .collect();
    let dest = dir.join("out.mp4");

    let started = Instant::now();
    run_video(&p, &segments, &dest).await?;
    let intervals = usize::try_from(started.elapsed().as_secs() / 3)?;

    let synced = sync_probe::lengths(&partial_of(&dest));
    // 最后一次同步时临时文件仍在原位且内容完整，即早于改名。
    assert_eq!(synced.last(), Some(&Some(4 * SEGMENTS as u64)));
    assert!(synced.len() <= 1 + intervals, "synced {synced:?}");
    assert_eq!(std::fs::read(&dest)?, b"DATA".repeat(SEGMENTS));
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[tokio::test]
async fn pause_saves_last_complete_segment_and_resume_continues_there() -> TestResult {
    let (address, hits) = stall_in_third_part().await?;
    let dir = scratch_dir("pause_checkpoint");
    let db = dash_db(&dir).await;
    let url = format!("http://{address}/m.mpd");
    let segments = part_segments(address);
    let dest = dir.join("out.mp4");
    let temp = partial_of(&dest);

    let p = dash_params(&url, &dir, &db, noop(), false);
    let pause = async {
        while std::fs::metadata(&temp).map_or(0, |meta| meta.len()) < 10 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        p.cancel_token.cancel();
    };
    let (paused, ()) = tokio::time::timeout(Duration::from_secs(20), async {
        tokio::join!(run_video(&p, &segments, &dest), pause)
    })
    .await?;
    assert!(matches!(paused, Err(DownloadError::Cancelled)));
    assert_eq!(
        load_dash_checkpoint(&p).await?.video,
        Some(TrackProgress::Partial {
            idx: 2,
            bytes: 8,
            fingerprint: segments_fingerprint(&None, &segments),
        })
    );
    assert_eq!(sync_probe::lengths(&temp).last(), Some(&Some(10)));

    let resumed = dash_params(&url, &dir, &db, noop(), true);
    assert_eq!(run_video(&resumed, &segments, &dest).await?, 16);
    assert_eq!(std::fs::read(&dest)?, PARTS.concat());
    assert_eq!(
        hit_targets(&hits),
        ["/s0.m4s", "/s1.m4s", "/s2.m4s", "/s2.m4s", "/s3.m4s"]
    );
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[tokio::test]
async fn failed_segment_still_saves_the_synced_prefix() -> TestResult {
    let (address, _) = serve(Arc::new(|request| match request_target(request) {
        "/s1.m4s" => (403, Vec::new()),
        target => (200, part(target).unwrap_or_default().to_vec()),
    }))
    .await;
    let dir = scratch_dir("failure_checkpoint");
    let db = dash_db(&dir).await;
    let plugin = refresh_interceptor(true, Err("boom"));
    let p = dash_params(&format!("http://{address}/m.mpd"), &dir, &db, plugin, false);
    let segments = part_segments(address);
    let dest = dir.join("out.mp4");

    let failed = run_video(&p, &segments, &dest).await;
    assert!(matches!(failed, Err(DownloadError::PluginAbort(_))));
    assert_eq!(
        load_dash_checkpoint(&p).await?.video,
        Some(TrackProgress::Partial {
            idx: 1,
            bytes: 4,
            fingerprint: segments_fingerprint(&None, &segments),
        })
    );
    assert_eq!(
        sync_probe::lengths(&partial_of(&dest)).last(),
        Some(&Some(4))
    );
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[tokio::test]
async fn failed_sync_neither_publishes_nor_advances_the_checkpoint() -> TestResult {
    let (address, _) = serve(Arc::new(|request| {
        (
            200,
            part(request_target(request)).unwrap_or_default().to_vec(),
        )
    }))
    .await;
    let dir = scratch_dir("sync_failure");
    let db = dash_db(&dir).await;
    let url = format!("http://{address}/m.mpd");
    let segments = part_segments(address);
    let dest = dir.join("out.mp4");
    let temp = partial_of(&dest);
    sync_probe::fail(&temp);

    let p = dash_params(&url, &dir, &db, noop(), false);
    let failed = run_video(&p, &segments, &dest).await;
    assert!(matches!(failed, Err(DownloadError::Io(_))), "{failed:?}");
    assert!(!dest.exists());
    assert!(temp.exists());
    assert_eq!(load_dash_checkpoint(&p).await?.video, None);

    sync_probe::heal(&temp);
    let retry = dash_params(&url, &dir, &db, noop(), true);
    run_video(&retry, &segments, &dest).await?;
    assert_eq!(std::fs::read(&dest)?, PARTS.concat());
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

/// 临时文件短于检查点时会从头重写；旧检查点若留到首次保存，崩溃后会认领未同步的数据。
#[tokio::test]
async fn restarting_a_track_drops_its_stale_checkpoint() -> TestResult {
    let dir = scratch_dir("stale_checkpoint");
    let db = dash_db(&dir).await;
    let segments = part_segments(([127, 0, 0, 1], 9).into());
    let dest = dir.join("out.mp4");
    std::fs::write(partial_of(&dest), b"AA")?;
    let fingerprint = segments_fingerprint(&None, &segments);
    db.set_config(
        &dash_resume_key("t-dash"),
        &format!("dash1;v=seg:2:8:{fingerprint:x};a=done:5:ff"),
    )
    .await?;

    let p = dash_params("http://127.0.0.1:9/m.mpd", &dir, &db, noop(), true);
    p.cancel_token.cancel();
    let paused = run_video(&p, &segments, &dest).await;
    assert!(matches!(paused, Err(DownloadError::Cancelled)));
    let checkpoint = load_dash_checkpoint(&p).await?;
    assert_eq!(checkpoint.video, None);
    assert!(checkpoint.audio.is_some(), "另一条轨的进度必须保留");
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

/// 视频走多段（coordinator 已逐段同步），音频走单流，合并不可用时两轨分别发布。
#[tokio::test]
async fn track_pair_syncs_only_the_single_stream_track() -> TestResult {
    const VIDEO: usize = 3 * 1024 * 1024;
    let (address, _) = serve_response(|request| {
        if request_target(request) == "/audio" {
            return b"HTTP/1.1 200 OK\r\nContent-Length: 5\r\nConnection: close\r\n\r\naudio"
                .to_vec();
        }
        let range = request
            .lines()
            .filter_map(|line| line.split_once(':'))
            .find(|(name, _)| name.eq_ignore_ascii_case("range"))
            .and_then(|(_, value)| value.trim().strip_prefix("bytes=")?.split_once('-'));
        let (start, end) = range.unwrap_or(("0", ""));
        let start: usize = start.parse().unwrap_or(0);
        let end: usize = end.parse().unwrap_or(VIDEO - 1).min(VIDEO - 1);
        let mut response = format!(
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{VIDEO}\r\n\
             Content-Length: {}\r\nConnection: close\r\n\r\n",
            end + 1 - start
        )
        .into_bytes();
        response.resize(response.len() + end + 1 - start, b'V');
        response
    })
    .await;
    let dir = scratch_dir("pair_sync");
    let db = dash_db(&dir).await;
    let mut p = dash_params(&format!("http://{address}/video"), &dir, &db, noop(), false);
    let audio_url = format!("http://{address}/audio");
    p.audio_url = Some(audio_url.clone());
    p.ffmpeg_path = Some(dir.join("missing-ffmpeg"));

    run_track_pair_inner(&p, &run_spec(&p), &audio_url, &mut false).await?;

    let (video, audio) = (dir.join("out.mp4"), dir.join("out.audio.m4a"));
    assert_eq!(std::fs::metadata(&video)?.len(), VIDEO as u64);
    assert_eq!(std::fs::read(&audio)?, b"audio");
    assert_eq!(sync_probe::lengths(&partial_of(&video)), []);
    assert_eq!(sync_probe::lengths(&partial_of(&audio)), [Some(5)]);
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn muxed_pair_is_synced_before_it_replaces_the_raw_video() -> TestResult {
    use std::os::unix::fs::PermissionsExt;

    let dir = scratch_dir("mux_sync");
    let db = dash_db(&dir).await;
    let ffmpeg = dir.join("ffmpeg");
    std::fs::write(
        &ffmpeg,
        "#!/bin/sh\n[ \"$1\" = -version ] && exit 0\nfor output do :; done\nprintf merged > \"$output\"\n",
    )?;
    std::fs::set_permissions(&ffmpeg, std::fs::Permissions::from_mode(0o755))?;
    let mut p = dash_params("http://127.0.0.1/m.mpd", &dir, &db, noop(), false);
    p.ffmpeg_path = Some(ffmpeg);
    let (video, audio) = (dir.join("out.mp4"), dir.join("out.audio.m4a"));
    std::fs::write(&video, b"video")?;
    std::fs::write(&audio, b"audio")?;
    let product = dir.join(".t-dash.mp4.mux.fdownloading");
    let raw: Arc<Path> = super::super::ReusePublication::lock(&db)
        .await
        .protect_intermediate(video.clone());

    sync_probe::fail(&product);
    let failed = finish_output(&p, Arc::clone(&raw), Some(&audio), 10).await;
    assert!(matches!(failed, Err(DownloadError::Io(_))), "{failed:?}");
    assert_eq!(std::fs::read(&video)?, b"video");
    assert_eq!(std::fs::read(&audio)?, b"audio");
    assert!(!product.exists());

    sync_probe::heal(&product);
    finish_output(&p, raw, Some(&audio), 10).await?;
    assert_eq!(sync_probe::lengths(&product), [Some(6)]);
    assert_eq!(std::fs::read(&video)?, b"merged");
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

/// 在工作区写出 `product.mp4` 作为成品的 `remux` 插件。
struct ProductPlugin {
    entries: Vec<InterceptorEntry>,
    product: std::sync::Mutex<Option<PathBuf>>,
    fail_sync: bool,
}

#[async_trait::async_trait]
impl TaskInterceptor for ProductPlugin {
    fn entries(&self) -> &[InterceptorEntry] {
        &self.entries
    }

    fn source_url(&self) -> &str {
        ""
    }

    async fn call(
        &self,
        _identity: &str,
        _stage: InterceptStage,
        arg_json: String,
        _file_root: Option<FileScope>,
    ) -> Result<Option<String>, String> {
        let ctx: serde_json::Value = serde_json::from_str(&arg_json).map_err(|e| e.to_string())?;
        let root = Path::new(ctx["saveDir"].as_str().ok_or("saveDir missing")?)
            .canonicalize()
            .map_err(|e| e.to_string())?;
        let product = root.join("product.mp4");
        std::fs::write(&product, b"plugin product").map_err(|e| e.to_string())?;
        if self.fail_sync {
            sync_probe::fail(&product);
        }
        *self.product.lock().map_err(|e| e.to_string())? = Some(product);
        Ok(Some(r#"{"output":"product.mp4"}"#.into()))
    }
}

#[tokio::test]
async fn plugin_product_is_synced_before_adoption() -> TestResult {
    for fail_sync in [true, false] {
        let dir = scratch_dir("product_sync");
        let db = dash_db(&dir).await;
        let video = dir.join("out.mp4");
        std::fs::write(&video, b"raw video")?;
        let plugin = Arc::new(ProductPlugin {
            entries: vec![crate::intercept::drive::tests::entry(
                "a@b",
                &[InterceptStage::Remux],
                true,
            )],
            product: std::sync::Mutex::new(None),
            fail_sync,
        });
        let p = dash_params("http://127.0.0.1/m.mpd", &dir, &db, plugin.clone(), false);
        let raw = super::super::ReusePublication::lock(&db)
            .await
            .protect_intermediate(video.clone());

        let finished = finish_output(&p, raw, None, 9).await;
        let product = plugin
            .product
            .lock()
            .map_err(|e| e.to_string())?
            .take()
            .ok_or("plugin was not called")?;
        if fail_sync {
            assert!(
                matches!(finished, Err(DownloadError::Io(_))),
                "{finished:?}"
            );
            assert_eq!(std::fs::read(&video)?, b"raw video");
        } else {
            let (path, merged) = finished?;
            assert!(merged);
            assert_eq!(std::fs::read(&path)?, b"plugin product");
            assert_eq!(sync_probe::lengths(&product), [Some(14)]);
        }
        std::fs::remove_dir_all(dir)?;
    }
    Ok(())
}
