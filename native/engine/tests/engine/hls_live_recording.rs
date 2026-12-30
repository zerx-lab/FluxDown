//! HLS 直播录制端到端回归(本地 mock HTTP,经 `run_hls_download` 全链路):
//!   1. 播放列表无 EXT-X-ENDLIST 时不再报错,按轮询追加新分片,出现 ENDLIST 后以
//!      已录内容定稿并完成;
//!   2. 直播中途用户暂停/取消(任务令牌取消)不丢弃已录内容,而是定稿为完成文件。
//!
//! 分片载荷不是合法 TS,remux 必然失败并按既有降级保留 `.ts`,因此输出文件内容
//! 应恰好等于各分片按序拼接。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use fluxdown_engine::db::Db;
use fluxdown_engine::download_manager::NewTaskSpec;
use fluxdown_engine::events::{EngineEvent, EventSink};
use fluxdown_engine::http_client::build_client;
use fluxdown_engine::job::{DownloadParams, ProgressUpdate};
use fluxdown_engine::proxy_config::ProxyConfig;
use fluxdown_engine::request_spec::RequestSpec;
use fluxdown_engine::speed_limiter::SpeedLimiter;
use fluxdown_engine::{Engine, EngineConfig, NoopSelection};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::driver::drive;

/// Forwards the byte count of every "downloading" progress event.
struct DownloadedSink(mpsc::UnboundedSender<i64>);
impl EventSink for DownloadedSink {
    fn emit(&self, event: EngineEvent) {
        if let EngineEvent::TaskProgress {
            status: 1,
            downloaded_bytes,
            ..
        } = event
        {
            // The test stops listening once both segments are recorded.
            let _ignored = self.0.send(downloaded_bytes);
        }
    }
}

struct NoopTestSink;
impl EventSink for NoopTestSink {
    fn emit(&self, _event: EngineEvent) {}
}

fn segment_body(sequence: u64) -> Vec<u8> {
    format!("S{sequence}-{}", "x".repeat(sequence as usize + 1)).into_bytes()
}

fn concat_segments(sequences: &[u64]) -> Vec<u8> {
    sequences.iter().flat_map(|n| segment_body(*n)).collect()
}

fn playlist(media_sequence: u64, count: u64, end: bool) -> Vec<u8> {
    let mut text = format!(
        "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:{media_sequence}\n"
    );
    for n in media_sequence..media_sequence + count {
        text.push_str(&format!("#EXTINF:1.0,\nseg{n}.ts\n"));
    }
    if end {
        text.push_str("#EXT-X-ENDLIST\n");
    }
    text.into_bytes()
}

/// 播放列表按请求次序依次返回 `playlists`(用尽后沿用最后一份);`/segN.ts` 返回固定载荷。
async fn start_live_server(playlists: Vec<Vec<u8>>) -> String {
    observed_live_server(playlists).await.0
}

async fn observed_live_server(playlists: Vec<Vec<u8>>) -> (String, Arc<Mutex<Vec<String>>>) {
    let requests = Arc::new(Mutex::new(Vec::new()));
    let observed = requests.clone();
    let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let address = listener.local_addr().unwrap();
    let playlists = Arc::new(playlists);
    let playlist_hits = Arc::new(Mutex::new(0usize));
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let playlists = Arc::clone(&playlists);
            let playlist_hits = Arc::clone(&playlist_hits);
            let observed = observed.clone();
            tokio::spawn(async move {
                let mut buf = [0u8; 2048];
                let Ok(n) = socket.read(&mut buf).await else {
                    return;
                };
                let request = String::from_utf8_lossy(&buf[..n]).into_owned();
                let path = request.split_whitespace().nth(1).unwrap_or_default();
                observed.lock().unwrap().push(path.to_owned());
                let body = if path == "/live/index.m3u8" {
                    let mut hits = playlist_hits.lock().unwrap();
                    let body = playlists[(*hits).min(playlists.len() - 1)].clone();
                    *hits += 1;
                    Some(body)
                } else {
                    path.strip_prefix("/live/seg")
                        .and_then(|rest| rest.strip_suffix(".ts"))
                        .and_then(|n| n.parse::<u64>().ok())
                        .map(segment_body)
                };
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
                socket.write_all(&response).await.unwrap_or_else(|error| {
                    assert!(
                        matches!(
                            error.kind(),
                            std::io::ErrorKind::BrokenPipe
                                | std::io::ErrorKind::ConnectionReset
                                | std::io::ErrorKind::ConnectionAborted
                        ),
                        "test server response failed: {error}"
                    );
                });
            });
        }
    });
    (format!("http://{address}/live/index.m3u8"), requests)
}

fn make_params(
    url: &str,
    work_dir: &std::path::Path,
    db: &Db,
    tx: mpsc::Sender<ProgressUpdate>,
    cancel: CancellationToken,
) -> DownloadParams {
    DownloadParams {
        spawn_gen: 1,
        unattended: true,
        preprobed: None,
        interceptor: fluxdown_engine::intercept::noop(),
        connection_cap: 0,
        run_meta: fluxdown_engine::intercept_port::RunMeta::default(),
        auto_proxy: None,
        multi_nic: None,
        peer_source: None,
        task_id: "tlive".to_string(),
        url: url.to_string(),
        save_dir: work_dir.to_string_lossy().to_string(),
        file_name: "live.ts".to_string(),
        segment_count: 0,
        is_resume: false,
        range_verified: true,
        db: db.clone(),
        client: build_client(&ProxyConfig::default(), "FluxDownRealTest/1.0").expect("client"),
        progress_tx: tx.into(),
        cancel_token: cancel,
        sink: Arc::new(NoopTestSink),
        cookies: String::new(),
        referrer: String::new(),
        speed_limiter: {
            let limiter = SpeedLimiter::new(0);
            limiter.spawn_refill_task();
            limiter
        },
        hint_file_size: 0,
        proxy_config: ProxyConfig::default(),
        selector: Arc::new(fluxdown_engine::NoopSelection),
        checksum: String::new(),
        extra_headers: HashMap::new(),
        spec: RequestSpec::empty_get(),
        audio_url: None,
        auto_max_connections: 0,
        use_server_time: false,
        overwrite: fluxdown_engine::file_exists::OverwritePolicy::Never,
        ffmpeg_path: None,
        cdn: fluxdown_engine::cdn::CdnTaskInput::default(),
    }
}

async fn setup(tag: &str, url: &str) -> (std::path::PathBuf, Db) {
    let work_dir =
        std::env::temp_dir().join(format!("fluxdown-hls-live-{tag}-{}", uuid::Uuid::new_v4()));
    tokio::fs::create_dir_all(&work_dir).await.unwrap();
    let db = Db::connect("sqlite::memory:").await.expect("db");
    db.insert_task(
        "tlive",
        url,
        "live.ts",
        &work_dir.to_string_lossy(),
        0,
        0,
        "",
        "",
        "",
        0,
    )
    .await
    .expect("insert_task");
    (work_dir, db)
}

// Integration tests cannot call the private recording fixture. Require both
// the public task's exact Windows error and a denied writable volume handle.
#[cfg(windows)]
async fn barrier_denied(db: &Db, id: &str, dir: &std::path::Path) -> bool {
    use fluxdown_engine::error::DownloadError;
    use std::path::{Component, Prefix};
    use windows_sys::Win32::Foundation::ERROR_ACCESS_DENIED;

    let task = db.load_task_by_id(id).await.unwrap().unwrap();
    let denied = std::io::Error::from_raw_os_error(ERROR_ACCESS_DENIED as i32);
    if task.status != 4 || task.error_message != DownloadError::Io(denied).to_string() {
        return false;
    }
    let path = dir.canonicalize().unwrap();
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        panic!("missing volume prefix: {path:?}");
    };
    let (Prefix::Disk(drive) | Prefix::VerbatimDisk(drive)) = prefix.kind() else {
        panic!("expected a local test volume: {path:?}");
    };
    let error = std::fs::OpenOptions::new()
        .write(true)
        .open(format!(r"\\.\{}:", char::from(drive)))
        .unwrap_err();
    assert_eq!(error.raw_os_error(), Some(ERROR_ACCESS_DENIED as i32));
    assert_eq!(task.downloaded_bytes, 0);
    for key in [format!("hls_resume_{id}"), format!("recording_seal_{id}")] {
        assert!(db.get_config(&key).await.unwrap().is_none());
    }
    for name in ["live.ts", "live.ts.fdownloading"] {
        assert!(!dir.join(name).try_exists().unwrap());
    }
    eprintln!("verified recording refusal: volume write permission denied");
    true
}

#[cfg(windows)]
async fn refused_recording(db: &Db, dir: &std::path::Path) -> bool {
    if !barrier_denied(db, "tlive", dir).await {
        return false;
    }
    db.close().await;
    tokio::fs::remove_dir_all(dir).await.unwrap();
    true
}

/// 断言任务以"完成"收尾,返回输出文件字节。
async fn completed_output(db: &Db, work_dir: &std::path::Path) -> Vec<u8> {
    let task = db.load_task_by_id("tlive").await.unwrap().unwrap();
    assert_eq!(task.status, 3, "task must complete, got {task:?}");
    assert!(task.file_name.ends_with(".ts"), "{}", task.file_name);
    assert!(
        db.get_config("hls_resume_tlive").await.unwrap().is_none(),
        "completed recording must clear its resume checkpoint"
    );
    tokio::fs::read(work_dir.join(&task.file_name))
        .await
        .unwrap()
}

#[tokio::test]
async fn hls_live_recording_runs_until_endlist() {
    // 首个快照 0,1;随后窗口滑到 1,2、再到 2,3 并出现 ENDLIST。
    let url = start_live_server(vec![
        playlist(0, 2, false),
        playlist(1, 2, false),
        playlist(2, 2, true),
    ])
    .await;
    let (work_dir, db) = setup("endlist", &url).await;
    let (tx, mut rx) = mpsc::channel::<ProgressUpdate>(1024);
    let statuses = Arc::new(Mutex::new(Vec::<(i32, i64)>::new()));
    let seen = Arc::clone(&statuses);
    let collector = tokio::spawn(async move {
        while let Some(update) = rx.recv().await {
            if let Some(runtime) = update.runtime {
                assert_eq!(runtime.recording, Some("hls"));
                assert_eq!(
                    runtime.hls_fragments, None,
                    "live recordings have no fixed segment total"
                );
            }
            seen.lock()
                .unwrap()
                .push((update.status, update.total_bytes));
        }
    });

    let fallback = fluxdown_engine::hls_downloader::run_hls_download(
        make_params(&url, &work_dir, &db, tx, CancellationToken::new()),
        &CancellationToken::new(),
    )
    .await;
    collector.await.unwrap();

    assert!(
        fallback.is_none(),
        "live playlist is not a plain-HTTP fallback"
    );
    #[cfg(windows)]
    if refused_recording(&db, &work_dir).await {
        return;
    }
    assert_eq!(
        completed_output(&db, &work_dir).await,
        concat_segments(&[0, 1, 2, 3])
    );
    {
        let statuses = statuses.lock().unwrap();
        assert!(
            statuses.iter().any(|(status, _)| *status == 3),
            "a completed frame must be reported: {statuses:?}"
        );
        assert!(
            statuses
                .iter()
                .filter(|(status, _)| *status == 1)
                .all(|(_, total)| *total == 0),
            "live progress must report an unknown total: {statuses:?}"
        );
    }
    tokio::fs::remove_dir_all(&work_dir).await.unwrap();
}

#[tokio::test]
async fn hls_live_waits_for_parents_and_never_fetches_gap_parts_or_hints() {
    let head = "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:7\n";
    let parts = "#EXT-X-PART:DURATION=0.5,URI=\"seg20.ts\"\n#EXT-X-PRELOAD-HINT:TYPE=PART,URI=\"seg21.ts\"\n";
    let (url, requests) = observed_live_server(vec![
        format!("{head}{parts}").into_bytes(),
        format!("{head}{parts}#EXTINF:1,\nseg7.ts\n#EXTINF:1,\n#EXT-X-GAP\nseg8.ts\n#EXTINF:1,\nseg9.ts\n#EXT-X-ENDLIST\n").into_bytes(),
    ]).await;
    let (work_dir, db) = setup("ll", &url).await;
    let (tx, _rx) = mpsc::channel(128);
    let fallback = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        fluxdown_engine::hls_downloader::run_hls_download(
            make_params(&url, &work_dir, &db, tx, CancellationToken::new()),
            &CancellationToken::new(),
        ),
    )
    .await
    .unwrap();
    assert!(fallback.is_none());
    #[cfg(windows)]
    if refused_recording(&db, &work_dir).await {
        assert_eq!(requests.lock().unwrap().as_slice(), ["/live/index.m3u8"]);
        return;
    }
    assert_eq!(
        completed_output(&db, &work_dir).await,
        concat_segments(&[7, 9])
    );
    let mut paths = requests.lock().unwrap().clone();
    paths.sort();
    assert_eq!(
        paths,
        [
            "/live/index.m3u8",
            "/live/index.m3u8",
            "/live/seg7.ts",
            "/live/seg9.ts"
        ]
    );
    tokio::fs::remove_dir_all(&work_dir).await.unwrap();
}

#[tokio::test]
async fn hls_live_invalid_delta_preserves_prefix_then_endlist_resumes_only_new_media() {
    let (url, requests) = observed_live_server(vec![
        playlist(4, 2, false),
        b"#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:6\n#EXT-X-SKIP:SKIPPED-SEGMENTS=4\n#EXTINF:1,\nseg10.ts\n".to_vec(),
        playlist(5, 3, true),
    ]).await;
    let (work_dir, db) = setup("resume", &url).await;
    for resume in [false, true] {
        let (tx, _rx) = mpsc::channel(128);
        let mut params = make_params(&url, &work_dir, &db, tx, CancellationToken::new());
        params.is_resume = resume;
        // This standalone fixture explicitly performs the manager's per-run claim.
        db.update_task_status("tlive", 5, "").await.unwrap();
        let fallback = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            fluxdown_engine::hls_downloader::run_hls_download(params, &CancellationToken::new()),
        )
        .await
        .unwrap();
        assert!(fallback.is_none());
        if !resume {
            #[cfg(windows)]
            if refused_recording(&db, &work_dir).await {
                assert_eq!(requests.lock().unwrap().as_slice(), ["/live/index.m3u8"]);
                return;
            }
            assert_eq!(
                db.load_task_by_id("tlive").await.unwrap().unwrap().status,
                4
            );
            assert_eq!(
                tokio::fs::read(work_dir.join("live.ts.fdownloading"))
                    .await
                    .unwrap(),
                concat_segments(&[4, 5])
            );
            assert!(!work_dir.join("live.ts").exists());
        }
    }
    assert_eq!(
        completed_output(&db, &work_dir).await,
        concat_segments(&[4, 5, 6, 7])
    );
    let mut media: Vec<_> = requests
        .lock()
        .unwrap()
        .iter()
        .filter(|path| path.ends_with(".ts"))
        .cloned()
        .collect();
    media.sort();
    assert_eq!(
        media,
        [
            "/live/seg4.ts",
            "/live/seg5.ts",
            "/live/seg6.ts",
            "/live/seg7.ts"
        ]
    );
    tokio::fs::remove_dir_all(&work_dir).await.unwrap();
}

/// Verify live-refresh recovery at the public download entry point, including
/// persisted retry/warning activities and the exact set of media requests.
async fn assert_live_refresh(
    tag: &str,
    snapshots: Vec<Vec<u8>>,
    sequences: &[u64],
    playlist_hits: usize,
    retries: usize,
    warning: Option<&str>,
) {
    let (url, requests) = observed_live_server(snapshots).await;
    let (work_dir, db) = setup(tag, &url).await;
    let (tx, _rx) = mpsc::channel(128);
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(20),
        fluxdown_engine::hls_downloader::run_hls_download(
            make_params(&url, &work_dir, &db, tx, CancellationToken::new()),
            &CancellationToken::new(),
        ),
    )
    .await
    .unwrap();
    assert!(
        result.is_none(),
        "confirmed live must never fall back to HTTP"
    );
    #[cfg(windows)]
    if refused_recording(&db, &work_dir).await {
        assert_eq!(requests.lock().unwrap().as_slice(), ["/live/index.m3u8"]);
        return;
    }
    assert_eq!(
        completed_output(&db, &work_dir).await,
        concat_segments(sequences)
    );
    {
        let paths = requests.lock().unwrap();
        assert_eq!(
            paths
                .iter()
                .filter(|path| path.as_str() == "/live/index.m3u8")
                .count(),
            playlist_hits
        );
        let mut media: Vec<_> = paths
            .iter()
            .filter(|path| path.ends_with(".ts"))
            .cloned()
            .collect();
        media.sort();
        let mut expected: Vec<_> = sequences
            .iter()
            .map(|n| format!("/live/seg{n}.ts"))
            .collect();
        expected.sort();
        assert_eq!(media, expected);
    }
    let activity = db
        .query_task_activity(&fluxdown_engine::model::TaskActivityQuery {
            task_id: "tlive".into(),
            ..Default::default()
        })
        .await
        .unwrap();
    assert_eq!(
        activity
            .entries
            .iter()
            .filter(|entry| entry.kind == "retry")
            .count(),
        retries
    );
    if let Some(warning) = warning {
        assert!(
            activity.entries.iter().any(|entry| entry.kind == "warning"
                && entry.message.contains(warning)
                && entry.message.contains("已按已录内容完成")),
            "{:?}",
            activity.entries
        );
    }
    db.close().await;
    tokio::fs::remove_dir_all(&work_dir).await.unwrap();
}

#[tokio::test]
async fn hls_live_non_playlist_refresh_retries_and_recovers() {
    assert_live_refresh(
        "refresh-recover",
        vec![
            playlist(4, 2, false),
            b"<html>temporarily unavailable</html>".to_vec(),
            playlist(5, 2, true),
        ],
        &[4, 5, 6],
        3,
        1,
        None,
    )
    .await;
}

#[tokio::test]
async fn hls_live_non_playlist_refresh_exhaustion_seals_recorded_content() {
    assert_live_refresh(
        "refresh-exhausted",
        vec![playlist(4, 2, false), b"<html>offline</html>".to_vec()],
        &[4, 5],
        4,
        2,
        Some("播放列表连续 3 次拉取失败"),
    )
    .await;
}

#[tokio::test]
async fn hls_live_header_only_refresh_retries_and_recovers() {
    assert_live_refresh(
        "refresh-empty-recover",
        vec![
            playlist(4, 2, false),
            b"#EXTM3U\n#EXT-X-VERSION:3\n".to_vec(),
            playlist(5, 2, true),
        ],
        &[4, 5, 6],
        3,
        1,
        None,
    )
    .await;
}

#[tokio::test]
async fn hls_live_header_only_refresh_exhaustion_seals_recorded_content() {
    assert_live_refresh(
        "refresh-empty-exhausted",
        vec![playlist(4, 2, false), playlist(0, 0, false)],
        &[4, 5],
        4,
        2,
        Some("播放列表连续 3 次拉取失败"),
    )
    .await;
}

#[tokio::test]
async fn hls_live_persistent_sequence_rollback_seals_without_splicing() {
    assert_live_refresh(
        "sequence-rollback",
        vec![playlist(10, 2, false), playlist(0, 2, false)],
        &[10, 11],
        4,
        0,
        Some("序号回退"),
    )
    .await;
}

#[tokio::test]
async fn hls_live_regressed_endlist_seals_without_splicing() {
    assert_live_refresh(
        "sequence-endlist",
        vec![playlist(10, 2, false), playlist(0, 2, true)],
        &[10, 11],
        2,
        0,
        Some("序号回退"),
    )
    .await;
}

#[tokio::test]
async fn hls_live_ambiguous_legacy_endlist_preserves_unverified_file() {
    let (url, requests) = observed_live_server(vec![playlist(5, 3, true)]).await;
    let (work_dir, db) = setup("ambiguous", &url).await;
    let temp = work_dir.join("live.ts.fdownloading");
    tokio::fs::write(&temp, b"old").await.unwrap();
    db.set_config("hls_resume_tlive", "1:3:5").await.unwrap();
    let (tx, _rx) = mpsc::channel(128);
    let mut params = make_params(&url, &work_dir, &db, tx, CancellationToken::new());
    params.is_resume = true;
    let fallback =
        fluxdown_engine::hls_downloader::run_hls_download(params, &CancellationToken::new()).await;
    assert!(fallback.is_none());
    assert_eq!(
        db.load_task_by_id("tlive").await.unwrap().unwrap().status,
        4
    );
    assert_eq!(tokio::fs::read(temp).await.unwrap(), b"old");
    assert_eq!(
        db.get_config("hls_resume_tlive").await.unwrap().as_deref(),
        Some("1:3:5")
    );
    assert_eq!(requests.lock().unwrap().as_slice(), ["/live/index.m3u8"]);
    tokio::fs::remove_dir_all(&work_dir).await.unwrap();
}

#[tokio::test]
async fn hls_live_gap_only_stop_does_not_publish_an_empty_file() {
    let (url, requests) = observed_live_server(vec![
        b"#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:7\n#EXTINF:1,\n#EXT-X-GAP\nseg7.ts\n".to_vec()
    ]).await;
    let (work_dir, db) = setup("empty", &url).await;
    let (tx, mut rx) = mpsc::channel(32);
    let stop = CancellationToken::new();
    let discard = CancellationToken::new();
    let run = fluxdown_engine::hls_downloader::run_hls_download(
        make_params(&url, &work_dir, &db, tx, stop.clone()),
        &discard,
    );
    let observe = async {
        while let Some(update) = rx.recv().await {
            if update.runtime.is_some()
                && db
                    .get_config("hls_resume_tlive")
                    .await
                    .unwrap()
                    .is_some_and(|raw| raw.starts_with("0:0:8:"))
            {
                stop.cancel();
                break;
            }
        }
    };
    let (fallback, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(run, observe)
    })
    .await
    .unwrap();
    assert!(fallback.is_none());
    #[cfg(windows)]
    if refused_recording(&db, &work_dir).await {
        assert_eq!(requests.lock().unwrap().as_slice(), ["/live/index.m3u8"]);
        return;
    }
    assert!(stop.is_cancelled());
    assert_ne!(
        db.load_task_by_id("tlive").await.unwrap().unwrap().status,
        3
    );
    assert!(!work_dir.join("live.ts").exists());
    assert!(
        requests
            .lock()
            .unwrap()
            .iter()
            .all(|path| path == "/live/index.m3u8")
    );
    tokio::fs::remove_dir_all(&work_dir).await.unwrap();
}

#[tokio::test]
async fn hls_live_user_stop_finalizes_recorded_content() {
    // 播放列表永不结束;录到两个分片后用户暂停/取消(令牌取消)。
    let url = start_live_server(vec![playlist(0, 2, false)]).await;
    let (work_dir, db) = setup("stop", &url).await;
    let (tx, mut rx) = mpsc::channel::<ProgressUpdate>(1024);
    let cancel = CancellationToken::new();
    let watcher_cancel = cancel.clone();
    let recorded = concat_segments(&[0, 1]).len() as i64;
    let collector = tokio::spawn(async move {
        while let Some(update) = rx.recv().await {
            if update.status == 1 && update.downloaded_bytes >= recorded {
                watcher_cancel.cancel();
            }
        }
    });

    let fallback = fluxdown_engine::hls_downloader::run_hls_download(
        make_params(&url, &work_dir, &db, tx, cancel),
        &CancellationToken::new(),
    )
    .await;
    collector.await.unwrap();

    assert!(fallback.is_none());
    #[cfg(windows)]
    if refused_recording(&db, &work_dir).await {
        return;
    }
    assert_eq!(
        completed_output(&db, &work_dir).await,
        concat_segments(&[0, 1])
    );
    tokio::fs::remove_dir_all(&work_dir).await.unwrap();
}

#[tokio::test]
async fn hls_live_delete_discards_recording_without_output() {
    assert_live_delete(false, false).await;
    assert_live_delete(true, false).await;
}

#[tokio::test]
async fn hls_live_batch_delete_plan_failure_preserves_recording() {
    assert_live_delete(true, true).await;
}

async fn assert_live_delete(delete_files: bool, fail_plan: bool) {
    let url = start_live_server(vec![playlist(0, 2, false)]).await;
    let work_dir =
        std::env::temp_dir().join(format!("fluxdown-hls-delete-{}", uuid::Uuid::new_v4()));
    tokio::fs::create_dir_all(&work_dir)
        .await
        .expect("work directory");
    let db_url = format!(
        "sqlite:{}?mode=rwc",
        work_dir
            .join("flux_down.db")
            .to_string_lossy()
            .replace('\\', "/")
    );
    let config = EngineConfig {
        max_concurrent: 1,
        speed_limit_bps: 0,
        upload_limit_bps: 0,
        default_save_dir: work_dir.to_string_lossy().into_owned(),
        app_data_dir: work_dir.to_string_lossy().into_owned(),
        data_dir_override: Some(work_dir.clone()),
        database_url: None,
        bt_config: Default::default(),
        proxy_config: ProxyConfig::default(),
        user_agent: String::new(),
    };
    let (sender, mut downloaded) = mpsc::unbounded_channel();
    let mut engine = Engine::new(
        config,
        Arc::new(DownloadedSink(sender)),
        Arc::new(NoopSelection),
    )
    .await
    .expect("engine");
    let db = engine.db.clone();
    let id = engine
        .manager
        .create_task(NewTaskSpec {
            url,
            file_name: "live.ts".into(),
            save_dir: work_dir.to_string_lossy().into_owned(),
            ..Default::default()
        })
        .await
        .expect("start recording");
    let recorded = concat_segments(&[0, 1]);
    let recorded_both = async {
        loop {
            tokio::select! {
                bytes = downloaded.recv() => match bytes {
                    Some(bytes) if bytes == recorded.len() as i64 => return None,
                    Some(_) => {},
                    None => panic!("engine sink closed before recording any content"),
                },
                _ = tokio::time::sleep(std::time::Duration::from_millis(20)) => {
                    if let Some(task) = db.load_task_by_id(&id).await.expect("read recording")
                        && task.status == 4
                    {
                        return Some(task.error_message);
                    }
                }
            }
        }
    };
    let failure = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        drive(&mut engine, recorded_both),
    )
    .await
    .expect("recorded both segments");
    if let Some(error) = failure {
        engine.manager.shutdown().await;
        drop(engine);
        #[cfg(windows)]
        if barrier_denied(&db, &id, &work_dir).await {
            db.close().await;
            tokio::fs::remove_dir_all(&work_dir).await.unwrap();
            return;
        }
        panic!("recording failed before deletion: {error}");
    }

    if fail_plan {
        let raw = sqlx::any::AnyPoolOptions::new()
            .max_connections(1)
            .connect(&db_url)
            .await
            .expect("fault injection connection");
        sqlx::query("ALTER TABLE task_artifacts RENAME TO unavailable_artifacts")
            .execute(&raw)
            .await
            .expect("make deletion plan fail");
        assert!(
            engine
                .manager
                .delete_tasks_batch(std::slice::from_ref(&id), true)
                .await
                .is_err()
        );
        sqlx::query("ALTER TABLE unavailable_artifacts RENAME TO task_artifacts")
            .execute(&raw)
            .await
            .expect("restore artifacts table");
        raw.close().await;
        let task = db
            .load_task_by_id(&id)
            .await
            .expect("read task")
            .expect("kept task");
        assert_eq!(task.status, 2, "the stopped recording must remain paused");
    } else {
        let outcome = engine
            .manager
            .delete_tasks_batch(std::slice::from_ref(&id), delete_files)
            .await
            .expect("delete recording");
        assert_eq!(outcome.deleted, 1);
        assert!(db.load_task_by_id(&id).await.expect("read task").is_none());
    }

    for name in ["live.ts", "live.mp4"] {
        assert!(
            !work_dir.join(name).exists(),
            "{name} must not be finalized"
        );
    }
    let partial = work_dir.join("live.ts.fdownloading");
    if fail_plan {
        assert_eq!(
            tokio::fs::read(partial).await.expect("retained recording"),
            recorded
        );
    } else {
        assert!(
            !partial.exists(),
            "successful deletion must clean the owned recording"
        );
    }
    assert_eq!(
        db.get_config(&format!("hls_resume_{id}"))
            .await
            .expect("read checkpoint")
            .is_some(),
        fail_plan,
    );
    engine.manager.shutdown().await;
    drop(engine);
    db.close().await;
    drop(db);
    tokio::fs::remove_dir_all(&work_dir)
        .await
        .expect("remove fixture");
}
