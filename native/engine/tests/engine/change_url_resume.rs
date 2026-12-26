//! A replacement URL must prove that it can continue the existing HTTP checkpoint.
//! Run with `cargo test -p fluxdown_engine --test engine change_url_resume -- --ignored`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use fluxdown_engine::bt_config::BtConfig;
use fluxdown_engine::download_manager::OfflineRenewalOutcome;
use fluxdown_engine::events::{EngineEvent, EventSink};
use fluxdown_engine::model::OfflineDeliverySource;
use fluxdown_engine::proxy_config::ProxyConfig;
use fluxdown_engine::{Engine, EngineConfig, NoopSelection};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{Notify, mpsc};

use crate::driver::next_finished;

const SIZE_A: usize = 2 * 1024 * 1024;
const SIZE_B: usize = SIZE_A + 1024;
const TEMP_FILE: &str = "file.bin.fdownloading";
const AUDIO_SIZE: usize = 96 * 1024;
const ORIGINAL: &str = "/a.bin?X-Amz-Signature=old";
const RETRY_PREFIX: usize = 384 * 1024;
/// The engine publishes at most one downloading snapshot per task in this interval.
const PUBLISH_INTERVAL: Duration = Duration::from_millis(500);
const ORIGINAL_HLS: &str = "/old.m3u8";
const VIDEO_LAST_MODIFIED: &str = "Wed, 21 Oct 2015 07:28:00 GMT";
const AUDIO_LAST_MODIFIED: &str = "Thu, 22 Oct 2015 07:28:00 GMT";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Normal,
    Unrecorded,
    LiveAhead,
    VolatileOnly,
    LostSyncedBytes,
    Full,
    ChangedTotal,
    Chunked,
    TooLong,
    TooShort,
    InterruptedBody,
    RetrySegmentBody,
    RetainedSegmentFailure,
    ChecksumRecovery,
    ChecksumInterrupted,
    MissingSegments,
    RetryStatus,
    Fresh,
    EmptySegments { preallocated: bool },
    SinglePrefixWithEmptyPlan,
    PostCheckpoint,
    HlsFallback,
    Offline,
    OfflinePair,
    OfflineAudio { remove_video: bool },
}

fn gen_body(len: usize, seed: u64) -> Vec<u8> {
    let mut x = seed.max(1);
    let mut out = Vec::with_capacity(len);
    while out.len() < len {
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        out.extend_from_slice(&x.wrapping_mul(0x2545_F491_4F6C_DD1D).to_le_bytes());
    }
    out.truncate(len);
    out
}

struct Request {
    method: String,
    path: String,
    range: Option<(usize, Option<usize>)>,
    delivery_key: Option<String>,
}

async fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let mut buf = Vec::with_capacity(1024);
    let mut tmp = [0u8; 1024];
    loop {
        let n = stream.read(&mut tmp).await.ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&tmp[..n]);
        if buf.windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines = text.split("\r\n");
    let mut first = lines.next()?.split_whitespace();
    let method = first.next()?.to_string();
    let path = first.next()?.to_string();
    let mut range = None;
    let mut delivery_key = None;
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("x-fd-key") {
                delivery_key = Some(value.trim().to_owned());
            }
            if name.eq_ignore_ascii_case("range") {
                let (s, e) = value.trim().strip_prefix("bytes=")?.split_once('-')?;
                let end = if e.trim().is_empty() {
                    None
                } else {
                    Some(e.trim().parse().ok()?)
                };
                range = Some((s.trim().parse().ok()?, end));
            }
        }
    }
    Some(Request {
        method,
        path,
        range,
        delivery_key,
    })
}

/// Forwards the progress and traffic events the retry scenarios inspect.
struct ProgressSink(mpsc::UnboundedSender<EngineEvent>);

impl EventSink for ProgressSink {
    fn emit(&self, event: EngineEvent) {
        if matches!(
            event,
            EngineEvent::TaskProgress { .. }
                | EngineEvent::TaskTransferred { .. }
                | EngineEvent::TaskRuntimeChanged(_)
                | EngineEvent::SegmentProgress { .. }
        ) {
            // Scenarios that inspect no progress drop the receiver.
            drop(self.0.send(event));
        }
    }
}

/// Published progress of one run: `transferred` sums the network traffic reported so far.
struct PublishedProgress {
    events: mpsc::UnboundedReceiver<EngineEvent>,
    transferred: i64,
}

impl PublishedProgress {
    async fn next(&mut self) -> EngineEvent {
        let event = self.events.recv().await.expect("engine sink closed");
        if let EngineEvent::TaskTransferred { bytes, .. } = &event {
            assert!(*bytes > 0, "a traffic event must carry traffic");
            self.transferred += bytes;
        }
        event
    }

    /// Waits for a downloading snapshot with received traffic whose byte count is `wanted`.
    async fn downloading(&mut self, wanted: impl Fn(i64) -> bool) {
        loop {
            if let EngineEvent::TaskProgress {
                status: 1,
                downloaded_bytes,
                ..
            } = self.next().await
                && wanted(downloaded_bytes)
                && self.transferred > 0
            {
                return;
            }
        }
    }
}

#[derive(Default)]
struct SegmentBodyRetry {
    ranges: Mutex<Vec<(usize, usize)>>,
    interrupt_first: Notify,
    serve_retry: Notify,
}

// The original response stops before EOF so pausing is deterministic.
// A distinct entry URL can redirect to the exact same final URL for valid continuation.
async fn serve(
    mut stream: TcpStream,
    files: Arc<HashMap<String, Arc<Vec<u8>>>>,
    zero_starts: Arc<AtomicUsize>,
    replacing: Arc<AtomicBool>,
    mode: Mode,
    hold_original: bool,
    segment_body_retry: Option<Arc<SegmentBodyRetry>>,
) {
    let Some(req) = read_request(&mut stream).await else {
        return;
    };
    let replacing = replacing.load(Ordering::SeqCst);
    if req.path == "/renew.bin" {
        let original = if mode == Mode::HlsFallback {
            ORIGINAL_HLS
        } else {
            ORIGINAL
        };
        let head = format!(
            "HTTP/1.1 302 Found\r\nLocation: {original}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        let _ignored = stream.write_all(head.as_bytes()).await;
        return;
    }
    if replacing && mode == Mode::RetryStatus {
        let _ignored = stream
            .write_all(
                b"HTTP/1.1 429 Too Many Requests\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            )
            .await;
        return;
    }
    if let Mode::OfflineAudio { remove_video } = mode
        && ((replacing && req.path == ORIGINAL)
            || (req.path == "/old-audio.bin" && req.range != Some((0, Some(0)))))
    {
        if req.path == ORIGINAL {
            zero_starts.fetch_add(1, Ordering::SeqCst);
        }
        let response: &[u8] = if remove_video && req.path == "/old-audio.bin" {
            b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        } else {
            b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        };
        let _ignored = stream.write_all(response).await;
        return;
    }
    let expected_key = if req.path == "/audio.bin" {
        "audio"
    } else {
        "new"
    };
    if replacing
        && matches!(
            mode,
            Mode::Offline | Mode::OfflinePair | Mode::OfflineAudio { .. }
        )
        && req.delivery_key.as_deref() != Some(expected_key)
    {
        let _ignored = stream
            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await;
        return;
    }
    let body_path = if mode == Mode::PostCheckpoint && req.method == "POST" && req.path == ORIGINAL
    {
        "/post-body"
    } else {
        req.path.as_str()
    };
    let Some(body) = files.get(body_path) else {
        let _ignored = stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await;
        return;
    };
    let total = body.len();
    let validator = match req.path.as_str() {
        "/weak.bin" | "/larger.bin" => "",
        "/a.bin?edition=new" => "ETag: \"edition-b\"\r\n",
        _ => "ETag: \"edition-a\"\r\n",
    };
    let server_time = if matches!(mode, Mode::OfflineAudio { .. }) {
        let time = if matches!(req.path.as_str(), ORIGINAL | "/a.bin?edition=new") {
            VIDEO_LAST_MODIFIED
        } else {
            AUDIO_LAST_MODIFIED
        };
        format!("Last-Modified: {time}\r\n")
    } else {
        String::new()
    };
    let common = format!(
        "Accept-Ranges: bytes\r\n{validator}{server_time}Content-Type: application/octet-stream\r\nConnection: close"
    );
    if req.method.eq_ignore_ascii_case("HEAD") {
        let head = format!("HTTP/1.1 200 OK\r\nContent-Length: {total}\r\n{common}\r\n\r\n");
        let _ignored = stream.write_all(head.as_bytes()).await;
        return;
    }
    let (start, end, status) = match req.range {
        Some((start, end)) => {
            let end = end.unwrap_or(total - 1).min(total - 1);
            if start > end {
                let head = format!(
                    "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ignored = stream.write_all(head.as_bytes()).await;
                return;
            }
            (start, end, "206 Partial Content")
        }
        None => (0, total - 1, "200 OK"),
    };
    let chunk = &body[start..=end];
    let zero_attempt =
        (start == 0 && chunk.len() > 1).then(|| zero_starts.fetch_add(1, Ordering::SeqCst));
    let advertised_total = total + usize::from(replacing && mode == Mode::ChangedTotal);
    let range_header = if req.range.is_some() {
        format!("Content-Range: bytes {start}-{end}/{advertised_total}\r\n")
    } else {
        String::new()
    };
    let rejected_segment = replacing && mode == Mode::RetainedSegmentFailure && start >= total / 2;
    if rejected_segment && let Some(retry) = &segment_body_retry {
        retry.serve_retry.notified().await;
    }
    let chunked = rejected_segment
        || (replacing && matches!(mode, Mode::Chunked | Mode::TooLong | Mode::TooShort));
    let framing = if chunked {
        "Transfer-Encoding: chunked".to_owned()
    } else {
        format!("Content-Length: {}", chunk.len())
    };
    let first_attempt = if let Some(retry) = &segment_body_retry
        && replacing
        && mode == Mode::RetrySegmentBody
        && req.range.is_some()
        && chunk.len() > 1
    {
        let mut ranges = retry.ranges.lock().unwrap();
        ranges.push((start, end));
        Some(ranges.len() == 1)
    } else {
        None
    };
    if first_attempt == Some(false)
        && let Some(retry) = &segment_body_retry
    {
        retry.serve_retry.notified().await;
    }
    let head = format!("HTTP/1.1 {status}\r\n{framing}\r\n{range_header}{common}\r\n\r\n");
    if stream.write_all(head.as_bytes()).await.is_err() {
        return;
    }
    if chunked {
        let len = chunk.len() - usize::from(rejected_segment || mode == Mode::TooShort);
        if stream
            .write_all(format!("{len:X}\r\n").as_bytes())
            .await
            .is_err()
            || stream.write_all(&chunk[..len]).await.is_err()
        {
            return;
        }
        let ending: &[u8] = if mode == Mode::TooLong {
            b"\r\n1\r\nx\r\n0\r\n\r\n"
        } else {
            b"\r\n0\r\n\r\n"
        };
        let _ignored = stream.write_all(ending).await;
        return;
    }
    if first_attempt == Some(true)
        && let Some(retry) = &segment_body_retry
    {
        stream.write_all(&chunk[..chunk.len() / 2]).await.unwrap();
        retry.interrupt_first.notified().await;
        return;
    }
    if replacing && mode == Mode::InterruptedBody && chunk.len() > 1 {
        let interrupted_at = chunk.len() / 2;
        if stream
            .write_all(&chunk[..interrupted_at / 2])
            .await
            .is_err()
        {
            return;
        }
        // Single-stream snapshots are emitted only when a chunk arrives, and the
        // engine publishes one only after its reporting interval. Hold EOF until
        // the test has seen that snapshot.
        tokio::time::sleep(PUBLISH_INTERVAL + Duration::from_millis(250)).await;
        if stream
            .write_all(&chunk[interrupted_at / 2..interrupted_at])
            .await
            .is_ok()
            && let Some(retry) = &segment_body_retry
        {
            retry.interrupt_first.notified().await;
        }
        return;
    }
    // The playlist parser must see EOF on the first request before falling back.
    let reading_playlist = mode == Mode::HlsFallback && zero_attempt == Some(0);
    for (index, piece) in chunk.chunks(16 * 1024).enumerate() {
        if stream.write_all(piece).await.is_err() {
            return;
        }
        if hold_original
            && !replacing
            && !reading_playlist
            && index == 23
            && chunk.len() > 384 * 1024
        {
            // Hold the body before EOF until pause closes this request; polling
            // durable progress must never race a completed fixture download.
            if let Err(error) = stream.read(&mut [0u8; 1]).await {
                assert!(matches!(
                    error.kind(),
                    std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::BrokenPipe
                ));
            }
            return;
        }
    }
}

async fn fixture_db(work_dir: &std::path::Path) -> sqlx::SqlitePool {
    sqlx::sqlite::SqlitePoolOptions::new()
        .connect_with(
            sqlx::sqlite::SqliteConnectOptions::new().filename(work_dir.join("flux_down.db")),
        )
        .await
        .unwrap()
}

async fn run(name: &str, replacement: &str, segments: i32, expect_verified: bool, mode: Mode) {
    let work_dir = std::env::temp_dir().join(format!("fluxdown_cu_{name}_{}", std::process::id()));
    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    let body_a = Arc::new(gen_body(SIZE_A, 1));
    let hls = mode == Mode::HlsFallback;
    let original = if hls { ORIGINAL_HLS } else { ORIGINAL };
    let post_body = (mode == Mode::PostCheckpoint).then(|| Arc::new(gen_body(SIZE_A, 4)));
    let prefix = post_body.as_ref().unwrap_or(&body_a)[..16].to_vec();
    let empty_segments = matches!(mode, Mode::EmptySegments { .. });
    let checksum_recovery = matches!(mode, Mode::ChecksumRecovery | Mode::ChecksumInterrupted);
    let mut files = HashMap::new();
    files.insert(original.into(), body_a.clone());
    if let Some(post_body) = post_body {
        files.insert("/post-body".into(), post_body);
    }
    if empty_segments {
        files.insert("/larger.bin".into(), Arc::new(gen_body(SIZE_B, 5)));
    }
    files.insert(
        "/a.bin?X-Amz-Signature=new".into(),
        Arc::new(gen_body(SIZE_A, 2)),
    );
    files.insert("/weak.bin".into(), body_a.clone());
    files.insert("/b.bin".into(), body_a.clone());
    files.insert(
        "/a.bin?edition=new".to_string(),
        Arc::new(gen_body(SIZE_A, 2)),
    );
    files.insert("/audio.bin".into(), Arc::new(gen_body(AUDIO_SIZE, 3)));
    let offline_audio = matches!(mode, Mode::OfflineAudio { .. });
    if offline_audio {
        files.insert("/old-audio.bin".into(), files["/audio.bin"].clone());
    }
    let files = Arc::new(files);
    let zero_starts = Arc::new(AtomicUsize::new(0));
    let replacing = Arc::new(AtomicBool::new(false));
    let segment_body_retry = matches!(
        mode,
        Mode::RetrySegmentBody | Mode::InterruptedBody | Mode::RetainedSegmentFailure
    )
    .then(|| Arc::new(SegmentBodyRetry::default()));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let offline = offline_audio || matches!(mode, Mode::Offline | Mode::OfflinePair);
    let completed_single = segments == 1 && matches!(mode, Mode::Full | Mode::ChangedTotal);
    let replacement_addr = if offline {
        let alternate = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let alternate_addr = alternate.local_addr().unwrap();
        let (files, starts, replacing) = (files.clone(), zero_starts.clone(), replacing.clone());
        tokio::spawn(async move {
            while let Ok((stream, _)) = alternate.accept().await {
                tokio::spawn(serve(
                    stream,
                    files.clone(),
                    starts.clone(),
                    replacing.clone(),
                    mode,
                    !completed_single,
                    None,
                ));
            }
        });
        alternate_addr
    } else {
        addr
    };
    {
        let (files, starts, replacing) = (files.clone(), zero_starts.clone(), replacing.clone());
        let segment_body_retry = segment_body_retry.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serve(
                    stream,
                    files.clone(),
                    starts.clone(),
                    replacing.clone(),
                    mode,
                    !completed_single && !offline_audio,
                    segment_body_retry.clone(),
                ));
            }
        });
    }

    let dir = work_dir.to_string_lossy().to_string();
    let config = EngineConfig {
        max_concurrent: 5,
        speed_limit_bps: 0,
        upload_limit_bps: 0,
        default_save_dir: dir.clone(),
        app_data_dir: dir.clone(),
        bt_config: BtConfig::default(),
        proxy_config: ProxyConfig::default(),
        user_agent: String::new(),
        data_dir_override: Some(work_dir.clone()),
        database_url: None,
    };
    let (sender, events) = mpsc::unbounded_channel();
    let mut engine = Engine::new(
        config,
        Arc::new(ProgressSink(sender)),
        Arc::new(NoopSelection),
    )
    .await
    .expect("engine");
    if matches!(
        mode,
        Mode::InterruptedBody | Mode::RetrySegmentBody | Mode::RetainedSegmentFailure
    ) {
        engine.manager.set_max_auto_retries(0);
    }
    let mut progress = segment_body_retry.is_some().then_some(PublishedProgress {
        events,
        transferred: 0,
    });

    // 浏览器扩展捕获：带大小 hint（续传时 manager 以库存大小作 hint 跳过探测）。
    let task_id = engine
        .manager
        .create_task(fluxdown_engine::download_manager::NewTaskSpec {
            url: format!("http://{addr}{original}"),
            save_dir: dir.clone(),
            file_name: "file.bin".to_string(),
            segments,
            hint_file_size: SIZE_A as i64,
            checksum: if checksum_recovery {
                format!("sha256={:x}", Sha256::digest(body_a.as_slice()))
            } else {
                String::new()
            },
            start_paused: empty_segments
                || offline_audio
                || matches!(mode, Mode::Fresh | Mode::OfflinePair),
            method: (mode == Mode::PostCheckpoint).then(|| "POST".into()),
            unattended_selection: offline,
            audio_url: (offline_audio || mode == Mode::OfflinePair)
                .then(|| format!("http://{addr}/old-audio.bin")),
            extra_headers: if offline {
                HashMap::from([("X-Fd-Key".into(), "old".into())])
            } else {
                HashMap::new()
            },
            ..Default::default()
        })
        .await
        .expect("create_task");

    let replacement = format!("http://{replacement_addr}{replacement}");
    if let Mode::OfflineAudio { remove_video } = mode {
        engine.manager.set_use_server_time(true);
        engine
            .db
            .update_task_status(&task_id, 4, "expired issuance")
            .await
            .unwrap();
        let old_source = |path: &str| OfflineDeliverySource {
            url: format!("http://{addr}{path}"),
            headers: HashMap::from([("X-Fd-Key".into(), "old".into())]),
            domain: Some(fluxdown_engine::model::OfflineDeliveryDomain {
                id: Some(path.to_owned()),
            }),
        };
        assert_eq!(
            engine
                .manager
                .renew_offline_delivery(
                    &task_id,
                    1,
                    Some(old_source(original)),
                    Some(old_source("/old-audio.bin")),
                )
                .await
                .unwrap(),
            OfflineRenewalOutcome::Renewed,
        );
        let failure_timeout = Duration::from_secs(if remove_video { 12 } else { 5 });
        next_finished(&mut engine, failure_timeout).await;
        let failed = engine.db.load_task_by_id(&task_id).await.unwrap().unwrap();
        assert_eq!(failed.status, 4);
        let expected_status = if remove_video { "503" } else { "403" };
        assert!(
            failed.error_message.contains(expected_status),
            "{}",
            failed.error_message
        );
        let target = engine
            .db
            .offline_renewal_target(&task_id)
            .await
            .unwrap()
            .unwrap();
        assert!(target.audio_only);
        assert!(target.failed_audio);
        assert_eq!(target.failure_revision, failed.offline_failure_revision);
        assert_eq!(
            target
                .domain
                .as_ref()
                .and_then(|domain| domain.id.as_deref()),
            Some("/old-audio.bin")
        );
        assert_eq!(
            tokio::fs::read(work_dir.join(&failed.file_name))
                .await
                .unwrap(),
            *body_a
        );
        let target = if remove_video {
            tokio::fs::remove_file(work_dir.join(&failed.file_name))
                .await
                .unwrap();
            let changed = engine
                .db
                .offline_renewal_target(&task_id)
                .await
                .unwrap()
                .unwrap();
            assert!(!changed.audio_only);
            assert!(changed.failed_audio);
            assert_eq!(changed.failure_revision, target.failure_revision);
            assert_eq!(changed.error_message, target.error_message);
            assert_eq!(
                changed
                    .domain
                    .as_ref()
                    .and_then(|domain| domain.id.as_deref()),
                Some("/old-audio.bin")
            );
            changed
        } else {
            target
        };

        // The old URLs are now unusable. Renewed tracks use a different
        // origin and keys; a retained video must not hit its old URL at all.
        replacing.store(true, Ordering::SeqCst);
        zero_starts.store(0, Ordering::SeqCst);
        let outcome = engine
            .manager
            .renew_offline_delivery(
                &task_id,
                target.failure_revision,
                (!target.audio_only).then(|| OfflineDeliverySource {
                    url: format!("http://{replacement_addr}/a.bin?edition=new"),
                    headers: HashMap::from([("X-Fd-Key".into(), "new".into())]),
                    domain: None,
                }),
                Some(OfflineDeliverySource {
                    url: replacement,
                    headers: HashMap::from([("X-Fd-Key".into(), "audio".into())]),
                    domain: None,
                }),
            )
            .await
            .unwrap();
        assert_eq!(outcome, OfflineRenewalOutcome::Renewed);
        next_finished(&mut engine, Duration::from_secs(5)).await;
        let completed = engine.db.load_task_by_id(&task_id).await.unwrap().unwrap();
        assert_eq!(completed.status, 3, "{}", completed.error_message);
        if !remove_video {
            assert_eq!(completed.file_name, failed.file_name);
        }
        assert_eq!(
            zero_starts.load(Ordering::SeqCst),
            if remove_video { 2 } else { 1 },
            "only renewed tracks should be requested"
        );
        let video_path = if remove_video {
            "/a.bin?edition=new"
        } else {
            original
        };
        assert_eq!(
            tokio::fs::read(work_dir.join(&completed.file_name))
                .await
                .unwrap(),
            *files[video_path]
        );
        let video_mtime: std::time::SystemTime =
            chrono::DateTime::parse_from_rfc2822(VIDEO_LAST_MODIFIED)
                .unwrap()
                .into();
        assert_eq!(
            tokio::fs::metadata(work_dir.join(&completed.file_name))
                .await
                .unwrap()
                .modified()
                .unwrap(),
            video_mtime,
            "the final video must keep its original server timestamp, not audio's"
        );
        let artifacts = engine.db.load_task_artifacts(&task_id).await.unwrap();
        let [audio] = artifacts.as_slice() else {
            panic!("expected one audio artifact");
        };
        assert_eq!(
            tokio::fs::read(work_dir.join(audio)).await.unwrap(),
            gen_body(AUDIO_SIZE, 3)
        );
        drop(engine);
        tokio::fs::remove_dir_all(work_dir).await.unwrap();
        return;
    }
    if mode == Mode::Fresh {
        engine
            .manager
            .change_task_url(&task_id, &replacement, None)
            .await
            .unwrap();
        engine.manager.resume_task(&task_id).await;
    }

    let partial = work_dir.join(if hls {
        "old.m3u8.fdownloading"
    } else {
        TEMP_FILE
    });
    if let Mode::EmptySegments { preallocated } = mode {
        // Model the two on-disk layouts immediately after planning, before a
        // worker receives a body. This is independent of the test filesystem.
        let total = SIZE_A as i64;
        engine
            .db
            .update_task_file_info(&task_id, "file.bin", total)
            .await
            .unwrap();
        let plan = [(0, 0, total / 2 - 1), (1, total / 2, total - 1)];
        let grow_plan = [(0, 0, total - 1)];
        engine
            .db
            .insert_segments(&task_id, if preallocated { &plan } else { &grow_plan })
            .await
            .unwrap();
        let file = tokio::fs::File::create(&partial).await.unwrap();
        if preallocated {
            file.set_len(SIZE_A as u64).await.unwrap();
        }
    } else if mode == Mode::OfflinePair {
        // The failed task left a staged file and a visible video; neither
        // proves what byte sequence the renewed addresses will serve.
        tokio::fs::write(work_dir.join("file.bin"), body_a.as_slice())
            .await
            .unwrap();
        tokio::fs::write(&partial, &body_a[..32]).await.unwrap();
        engine
            .db
            .update_task_progress(&task_id, SIZE_A as i64 + 32)
            .await
            .unwrap();
        // The legacy rows may describe audio, not this unrelated video partial.
        engine
            .db
            .insert_segments(&task_id, &[(0, 0, AUDIO_SIZE as i64 - 1)])
            .await
            .unwrap();
        engine
            .db
            .update_segment_progress(&task_id, 0, 32)
            .await
            .unwrap();
    } else if completed_single {
        next_finished(&mut engine, Duration::from_secs(8)).await;
        let task = engine.db.load_task_by_id(&task_id).await.unwrap().unwrap();
        assert_eq!(task.status, 3, "{}", task.error_message);
        // Restore the synced writer's file to its pre-publication position,
        // modeling a failed final rename without fabricating a checkpoint.
        tokio::fs::rename(work_dir.join(&task.file_name), &partial)
            .await
            .unwrap();
        engine
            .db
            .update_task_status(&task_id, 4, "final rename failed")
            .await
            .unwrap();
    } else {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(mut file) = tokio::fs::File::open(&partial).await {
                    let mut bytes = [0; 16];
                    if file.read_exact(&mut bytes).await.is_ok() && bytes.as_slice() == prefix {
                        break;
                    }
                }
                tokio::time::sleep(Duration::from_millis(25)).await;
            }
        })
        .await
        .expect("original transfer has written its partial file");

        engine.manager.pause_task(&task_id).await;
        next_finished(&mut engine, Duration::from_secs(10)).await;
    }
    if segments > 1 && matches!(mode, Mode::Full | Mode::ChangedTotal) {
        tokio::fs::write(&partial, body_a.as_slice()).await.unwrap();
        for segment in engine.db.load_segments(&task_id).await.unwrap() {
            engine
                .db
                .update_segment_progress(
                    &task_id,
                    segment.index,
                    segment.end_byte - segment.start_byte + 1,
                )
                .await
                .unwrap();
        }
        engine
            .db
            .update_task_progress(&task_id, SIZE_A as i64)
            .await
            .unwrap();
    }
    if mode == Mode::SinglePrefixWithEmptyPlan {
        let file = tokio::fs::OpenOptions::new()
            .write(true)
            .open(&partial)
            .await
            .unwrap();
        assert!((16..(SIZE_A as u64)).contains(&file.metadata().await.unwrap().len()));
        file.set_len(SIZE_A as u64).await.unwrap();
        let middle = SIZE_A as i64 / 2;
        engine
            .db
            .insert_segments(
                &task_id,
                &[(0, 0, middle - 1), (1, middle, SIZE_A as i64 - 1)],
            )
            .await
            .unwrap();
    }
    if matches!(mode, Mode::RetrySegmentBody | Mode::RetainedSegmentFailure) {
        // Install a deterministic layout for the transport fixture, retaining
        // the representation evidence learned from the actual prefix bytes.
        let mut file = tokio::fs::File::create(&partial).await.unwrap();
        file.write_all(&body_a[..RETRY_PREFIX]).await.unwrap();
        file.set_len(SIZE_A as u64).await.unwrap();
        file.sync_data().await.unwrap();
        let pool = fixture_db(&work_dir).await;
        sqlx::query("DELETE FROM task_segments WHERE task_id = $1")
            .bind(&task_id)
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
        let middle = SIZE_A as i64 / 2;
        let last = SIZE_A as i64 - 1;
        let layout = if mode == Mode::RetainedSegmentFailure {
            vec![(0, 0, middle - 1), (1, middle, last)]
        } else {
            vec![(0, 0, last)]
        };
        engine.db.insert_segments(&task_id, &layout).await.unwrap();
        engine
            .db
            .update_segment_progress(&task_id, 0, RETRY_PREFIX as i64)
            .await
            .unwrap();
        engine
            .db
            .update_task_progress(&task_id, RETRY_PREFIX as i64)
            .await
            .unwrap();
    }
    if mode == Mode::LostSyncedBytes {
        let file = tokio::fs::OpenOptions::new()
            .write(true)
            .open(&partial)
            .await
            .unwrap();
        let size = file.metadata().await.unwrap().len();
        file.set_len(size - 1).await.unwrap();
    }
    let checkpoint = tokio::fs::read(&partial).await.unwrap();
    let persisted = engine
        .db
        .load_task_by_id(&task_id)
        .await
        .unwrap()
        .unwrap()
        .downloaded_bytes;
    let segment_progress = engine.db.load_segments(&task_id).await.unwrap();
    if empty_segments {
        assert_eq!(persisted, 0);
        assert!(
            segment_progress
                .iter()
                .all(|segment| segment.downloaded_bytes == 0)
        );
    } else {
        assert!(
            persisted > 0
                || segment_progress
                    .iter()
                    .any(|segment| segment.downloaded_bytes > 0),
            "{name}: checkpoint has no persisted progress"
        );
    }
    if mode == Mode::PostCheckpoint {
        assert_eq!(&checkpoint[..16], prefix.as_slice());
        assert!(
            checkpoint.len() < 1024 * 1024,
            "test needs a sub-MiB prefix"
        );
    }
    if checksum_recovery {
        // A corrupted byte within the saved prefix passes size and range
        // checks but must cause the completed partial to be discarded.
        let mut file = tokio::fs::OpenOptions::new()
            .write(true)
            .open(&partial)
            .await
            .unwrap();
        file.write_all(&[checkpoint[0] ^ 1]).await.unwrap();
        file.sync_data().await.unwrap();
        if mode == Mode::ChecksumInterrupted {
            // Fail the metadata phase after the invalid file has been unlinked.
            let pool = fixture_db(&work_dir).await;
            sqlx::query(
                "CREATE TRIGGER interrupt_checksum_discard BEFORE DELETE ON task_segments
                 BEGIN SELECT RAISE(FAIL, 'interrupted checksum cleanup'); END",
            )
            .execute(&pool)
            .await
            .unwrap();
            pool.close().await;
        }
    } else if mode == Mode::MissingSegments {
        tokio::fs::remove_file(&partial).await.unwrap();
    }
    if matches!(mode, Mode::Unrecorded | Mode::VolatileOnly) {
        // A legacy database can have a live count and an identity but no proof
        // of what survived on disk. Don't let either field stand in for a sync.
        engine.db.update_task_progress(&task_id, 0).await.unwrap();
        let pool = fixture_db(&work_dir).await;
        sqlx::query("UPDATE tasks SET http_single_resume_bytes = 0 WHERE id = $1")
            .bind(&task_id)
            .execute(&pool)
            .await
            .unwrap();
        pool.close().await;
        engine
            .db
            .update_task_progress_monotonic(&task_id, checkpoint.len() as i64)
            .await
            .unwrap();
        if mode == Mode::VolatileOnly {
            tokio::fs::remove_file(&partial).await.unwrap();
        }
    } else if mode == Mode::LiveAhead {
        // Some unsynced tail survived, but less than the live progress reported.
        // Junk in the tail ensures the retry cannot use physical length either.
        let mut file = tokio::fs::OpenOptions::new()
            .append(true)
            .open(&partial)
            .await
            .unwrap();
        file.write_all(b"volatile").await.unwrap();
        file.flush().await.unwrap();
        engine
            .db
            .update_task_progress_monotonic(&task_id, checkpoint.len() as i64 + 32)
            .await
            .unwrap();
    } else if mode == Mode::InterruptedBody {
        engine
            .db
            .update_task_progress_monotonic(&task_id, persisted + 32)
            .await
            .unwrap();
    }
    let before = engine.db.load_task_by_id(&task_id).await.unwrap().unwrap();

    replacing.store(true, Ordering::SeqCst);
    if offline {
        engine
            .db
            .update_task_status(&task_id, 4, "HTTP 403")
            .await
            .unwrap();
        let failed = engine.db.load_task_by_id(&task_id).await.unwrap().unwrap();
        let outcome = engine
            .manager
            .renew_offline_delivery(
                &task_id,
                failed.offline_failure_revision,
                Some(OfflineDeliverySource {
                    url: replacement,
                    headers: HashMap::from([("X-Fd-Key".into(), "new".into())]),
                    domain: None,
                }),
                (mode == Mode::OfflinePair).then(|| OfflineDeliverySource {
                    url: format!("http://{addr}/audio.bin"),
                    headers: HashMap::from([("X-Fd-Key".into(), "audio".into())]),
                    domain: None,
                }),
            )
            .await
            .expect("renew offline delivery");
        assert_eq!(outcome, OfflineRenewalOutcome::Renewed);
    } else if mode != Mode::Fresh {
        engine
            .manager
            .change_task_url(&task_id, &replacement, None)
            .await
            .unwrap();
    }
    zero_starts.store(0, Ordering::SeqCst);
    let attempts = if mode == Mode::Unrecorded || checksum_recovery {
        2
    } else {
        1
    };
    for attempt in 0..attempts {
        if !offline {
            engine.manager.resume_task(&task_id).await;
        }
        if mode == Mode::RetainedSegmentFailure {
            // The other worker cannot fail until this range's commit is durable.
            tokio::time::timeout(Duration::from_secs(4), async {
                loop {
                    let committed = engine.db.load_segments(&task_id).await.unwrap();
                    if committed[0].downloaded_bytes == SIZE_A as i64 / 2 {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("first replacement range must commit before second fails");
            segment_body_retry
                .as_ref()
                .unwrap()
                .serve_retry
                .notify_one();
        } else if let (Some(retry), Some(progress)) = (&segment_body_retry, &mut progress) {
            let saved = persisted;
            // Only a replacement run reports traffic, so snapshots of the original
            // transfer that are still queued never match.
            tokio::time::timeout(
                Duration::from_secs(4),
                progress.downloading(|bytes| bytes > saved && bytes < SIZE_A as i64),
            )
            .await
            .expect("overall progress should advance before the held body ends");
            let received = progress.transferred;
            if mode == Mode::RetrySegmentBody {
                let checkpoint = engine.db.load_segments(&task_id).await.unwrap();
                assert_eq!(checkpoint[0].downloaded_bytes, saved);
            }
            if mode == Mode::InterruptedBody {
                // A single stream reports its rollback once. Let the reporting interval
                // of the snapshot above elapse so that report is published, not merged
                // into the terminal one.
                tokio::time::sleep(PUBLISH_INTERVAL).await;
            }
            retry.interrupt_first.notify_one();

            tokio::time::timeout(
                Duration::from_secs(4),
                progress.downloading(|bytes| bytes == saved),
            )
            .await
            .expect("failed range should roll back live progress before retrying");
            assert!(received > 0);
            assert!(progress.transferred >= received);
            assert_eq!(
                progress.transferred,
                (SIZE_A as i64 - saved) / 2,
                "rolled back bytes stay counted as traffic, exactly once"
            );
            if mode == Mode::InterruptedBody {
                // The geometry published with the rolled back snapshot.
                let EngineEvent::TaskRuntimeChanged(runtime) = progress.next().await else {
                    panic!("the snapshot must publish its runtime");
                };
                assert_eq!(runtime.segments[0].downloaded_bytes, saved);
                assert_eq!(runtime.segments[0].active, Some(false));
                let EngineEvent::SegmentProgress { segments, .. } = progress.next().await else {
                    panic!("the snapshot must publish its segments");
                };
                assert_eq!(segments[0].downloaded_bytes, saved);
            } else {
                let checkpoint = engine.db.load_segments(&task_id).await.unwrap();
                assert_eq!(checkpoint[0].downloaded_bytes, saved);
                retry.serve_retry.notify_one();
            }
        }
        next_finished(&mut engine, Duration::from_secs(8)).await;
        let task = engine.db.load_task_by_id(&task_id).await.unwrap().unwrap();
        if checksum_recovery && attempt == 0 {
            assert_eq!(task.status, 4);
            assert!(
                task.error_message.contains("checksum"),
                "{}",
                task.error_message
            );
            assert_eq!(
                zero_starts.load(Ordering::SeqCst),
                0,
                "must have resumed the old ranges"
            );
            assert!(!partial.exists());
            if mode == Mode::ChecksumInterrupted {
                assert!(!engine.db.load_segments(&task_id).await.unwrap().is_empty());
                let pool = fixture_db(&work_dir).await;
                sqlx::query("DROP TRIGGER interrupt_checksum_discard")
                    .execute(&pool)
                    .await
                    .unwrap();
                pool.close().await;
            } else {
                assert!(engine.db.load_segments(&task_id).await.unwrap().is_empty());
            }
            continue;
        }
        if empty_segments || checksum_recovery {
            assert!(
                zero_starts.load(Ordering::SeqCst) > 0,
                "must restart at zero"
            );
        } else if mode == Mode::VolatileOnly {
            assert_eq!(
                zero_starts.load(Ordering::SeqCst),
                1,
                "must start from zero"
            );
        } else if !offline && mode != Mode::Fresh {
            assert_eq!(zero_starts.load(Ordering::SeqCst), 0, "must not restart");
        }
        if expect_verified {
            assert_eq!(task.status, 3, "[{name}] {}", task.error_message);
            if let Some(retry) = &segment_body_retry
                && mode == Mode::RetrySegmentBody
            {
                let expected = (RETRY_PREFIX, SIZE_A - 1);
                assert_eq!(*retry.ranges.lock().unwrap(), [expected, expected]);
            }
            let output = tokio::fs::read(work_dir.join(&task.file_name))
                .await
                .unwrap();
            let (size, seed) = if empty_segments {
                assert_eq!(task.total_bytes, SIZE_B as i64);
                (SIZE_B, 5)
            } else {
                (SIZE_A, if offline { 2 } else { 1 })
            };
            assert!(output == gen_body(size, seed), "finished bytes differ");
            if mode == Mode::OfflinePair {
                assert_eq!(
                    tokio::fs::read(work_dir.join("file.bin")).await.unwrap(),
                    *body_a
                );
                assert_eq!(tokio::fs::read(&partial).await.unwrap(), checkpoint);
                let artifacts = engine.db.load_task_artifacts(&task_id).await.unwrap();
                let [audio] = artifacts.as_slice() else {
                    panic!("expected one audio artifact")
                };
                assert_eq!(
                    tokio::fs::read(work_dir.join(audio)).await.unwrap(),
                    gen_body(AUDIO_SIZE, 3)
                );
            }
        } else {
            assert_eq!(task.status, 4);
            let reason = match (mode, segments) {
                (Mode::RetryStatus, _) => "429",
                (Mode::InterruptedBody, 1) => "incomplete download",
                _ => "the existing partial file was kept",
            };
            assert!(
                task.error_message.contains(reason),
                "{}",
                task.error_message
            );
            assert!(task.downloaded_bytes < SIZE_A as i64 || mode == Mode::ChangedTotal);
            if mode == Mode::MissingSegments {
                assert!(
                    !partial.exists(),
                    "validation must not recreate a missing partial"
                );
            } else if matches!(mode, Mode::TooShort | Mode::TooLong) && segments > 1 {
                let after = engine.db.load_segments(&task_id).await.unwrap();
                for segment in &segment_progress {
                    let current = after.iter().find(|s| s.index == segment.index).unwrap();
                    assert_eq!(
                        current.downloaded_bytes, segment.downloaded_bytes,
                        "invalid replacement body advanced segment {}",
                        segment.index
                    );
                }
            } else if mode == Mode::RetainedSegmentFailure {
                let rows = engine.db.load_segments(&task_id).await.unwrap();
                assert_eq!(rows[0].downloaded_bytes, SIZE_A as i64 / 2);
                assert_eq!(rows[1].downloaded_bytes, 0);
                assert_eq!(task.downloaded_bytes, SIZE_A as i64 / 2);
            } else if mode == Mode::InterruptedBody {
                assert!(before.downloaded_bytes > persisted);
                assert_eq!(task.downloaded_bytes, persisted);
                assert_eq!(tokio::fs::read(&partial).await.unwrap(), checkpoint);
            } else if !matches!(mode, Mode::TooShort | Mode::TooLong) {
                assert_eq!(task.downloaded_bytes, before.downloaded_bytes);
                assert_eq!(tokio::fs::read(&partial).await.unwrap(), checkpoint);
            }
            assert!(!work_dir.join("file.bin").exists());
        }
    }
    drop(engine);
    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        eprintln!("cleanup {name}: {error}");
    }
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn switching_to_same_size_different_version_preserves_partial() {
    run("different", "/a.bin?edition=new", 1, false, Mode::Normal).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn a_new_entry_url_for_the_same_resource_accepts_chunked_segment_ranges() {
    run("segment-alias", "/renew.bin", 4, true, Mode::Chunked).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn single_stream_resumes_an_alias_from_the_durable_offset() {
    run("single-alias", "/renew.bin", 1, true, Mode::Chunked).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn post_response_cannot_become_a_get_checkpoint() {
    run("post", "/renew.bin", 1, false, Mode::PostCheckpoint).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn zero_progress_grow_on_write_layout_replans_for_a_slightly_larger_link() {
    run(
        "empty-grow",
        "/larger.bin",
        4,
        true,
        Mode::EmptySegments {
            preallocated: false,
        },
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn zero_progress_preallocation_replans_for_a_slightly_larger_link() {
    run(
        "empty-preallocated",
        "/larger.bin",
        4,
        true,
        Mode::EmptySegments { preallocated: true },
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn confirmed_plain_http_hls_fallback_can_change_link() {
    run("hls-fallback", "/renew.bin", 1, true, Mode::HlsFallback).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn single_stream_alias_uses_synced_prefix_when_disk_is_shorter_than_live_progress() {
    run("single-live-ahead", "/renew.bin", 1, true, Mode::LiveAhead).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn live_progress_without_a_synced_prefix_does_not_block_an_empty_restart() {
    run(
        "single-volatile-only",
        "/renew.bin",
        1,
        true,
        Mode::VolatileOnly,
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn shortened_synced_prefix_cannot_be_reused_even_with_matching_identity() {
    run(
        "single-lost-prefix",
        "/renew.bin",
        1,
        false,
        Mode::LostSyncedBytes,
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn strong_etag_from_another_resource_does_not_prove_reuse() {
    run("unrelated", "/b.bin", 4, false, Mode::Normal).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn repeated_switch_retry_rejects_partial_without_durable_progress() {
    run("unrecorded", "/renew.bin", 1, false, Mode::Unrecorded).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn signing_named_query_parameter_can_select_a_different_file() {
    run(
        "signing-query",
        "/a.bin?X-Amz-Signature=new",
        1,
        false,
        Mode::Normal,
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn completed_checkpoints_verify_the_replacement_before_publication() {
    for (valid, mode) in [(true, Mode::Full), (false, Mode::ChangedTotal)] {
        for segments in [1, 4] {
            run(
                &format!("full-{valid}-{segments}"),
                "/renew.bin",
                segments,
                valid,
                mode,
            )
            .await;
        }
    }
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn chunked_replacement_ranges_reject_short_and_overlong_bodies() {
    run("short", "/renew.bin", 1, false, Mode::TooShort).await;
    run("short-segmented", "/renew.bin", 4, false, Mode::TooShort).await;
    run("overlong", "/renew.bin", 4, false, Mode::TooLong).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn interrupted_segmented_replacement_reports_live_progress_and_retries_same_range() {
    run(
        "retry-segment-body",
        "/renew.bin",
        4,
        true,
        Mode::RetrySegmentBody,
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn interrupted_replacement_body_does_not_advance_single_stream_checkpoint() {
    run(
        "interrupted-single",
        "/renew.bin",
        1,
        false,
        Mode::InterruptedBody,
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn failed_segmented_replacement_reports_already_committed_ranges() {
    run(
        "retained-segment",
        "/renew.bin",
        4,
        false,
        Mode::RetainedSegmentFailure,
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn checksum_rejection_discards_segment_plan_so_retry_can_restart() {
    run(
        "checksum-recovery",
        "/renew.bin",
        4,
        true,
        Mode::ChecksumRecovery,
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn resume_finishes_an_interrupted_checksum_discard() {
    run(
        "checksum-interrupted",
        "/renew.bin",
        4,
        true,
        Mode::ChecksumInterrupted,
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn change_url_preserves_single_stream_prefix_with_an_unwritten_segment_plan() {
    run(
        "single-prefix-empty-plan",
        "/renew.bin",
        1,
        true,
        Mode::SinglePrefixWithEmptyPlan,
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn validating_a_segment_checkpoint_does_not_create_a_missing_partial() {
    run(
        "missing-segments",
        "/renew.bin",
        4,
        false,
        Mode::MissingSegments,
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn replacement_rate_limit_retains_http_error() {
    run("retry-status", "/renew.bin", 1, false, Mode::RetryStatus).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn first_start_after_url_edit_can_resume_without_strong_etag() {
    run("fresh", "/weak.bin", 1, true, Mode::Fresh).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn offline_domain_failover_restarts_with_new_scoped_credentials() {
    for segments in [1, 4] {
        run(
            &format!("offline-{segments}"),
            "/a.bin?edition=new",
            segments,
            true,
            Mode::Offline,
        )
        .await;
    }
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn offline_track_renewal_restarts_both_tracks_without_reusing_the_old_video() {
    run(
        "offline-pair",
        "/a.bin?edition=new",
        4,
        true,
        Mode::OfflinePair,
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn offline_audio_expiry_renews_only_audio_without_reprobing_video() {
    run(
        "offline-audio",
        "/audio.bin",
        4,
        true,
        Mode::OfflineAudio {
            remove_video: false,
        },
    )
    .await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn offline_audio_503_keeps_failed_domain_when_missing_video_requires_both_tracks() {
    run(
        "offline-audio-missing-video",
        "/audio.bin",
        4,
        true,
        Mode::OfflineAudio { remove_video: true },
    )
    .await;
}
