use super::{
    MIN_SYNC_GAP, SegState, beneficial_hint_scale, build_seg_state_vec, has_other_in_flight,
    initial_allowed_workers, is_single_conn_domain, is_tail, should_expand,
    sustained_shrink_next_state,
};
use crate::conn_policy::{conn_cap_cache, extract_host};
use crate::error::DownloadError;
use crate::http_exchange::{is_range_not_satisfiable, is_server_rejection};
use crate::job::SegmentProgressInfo;
use crate::segment_advisor::SEGMENT_HARD_CAP;
use crate::segment_coordinator::conn_caps::domain_conn_hint;
use crate::segment_coordinator::conn_caps::record_domain_conn_cap;
use crate::segment_coordinator::conn_caps::record_domain_conn_hint;
use crate::segment_coordinator::file_sync::FileSyncGate;
use crate::segment_coordinator::ramp::FreezeState;
use crate::segment_coordinator::ramp::HINT_UNCAP_MAX;
use crate::segment_coordinator::ramp::RAMP_SOFT_PROBE_COOLDOWN_TICKS;
use crate::segment_coordinator::ramp::RAMP_SOFT_PROBE_MAX_ATTEMPTS;
use crate::segment_coordinator::ramp::RAMP_SOFT_PROBE_TASK_BUDGET;
use crate::segment_coordinator::ramp::RampVerdict;
use crate::segment_coordinator::ramp::freeze_verdict_next_state;
use crate::segment_coordinator::ramp::hint_uncap_ceiling;
use crate::segment_coordinator::ramp::ramp_verdict;
use crate::segment_coordinator::ramp::should_shrink;
use crate::segment_coordinator::ramp::soft_probe_eval_transition;
use crate::segment_coordinator::ramp::soft_probe_ready;
use crate::segment_coordinator::split::LiveSegment;
use crate::segment_coordinator::split::MIN_SPLIT_BYTES;
use crate::segment_coordinator::split::SplitCost;
use crate::segment_coordinator::split::TAIL_MIN_SPLIT_BYTES;
use crate::segment_coordinator::split::all_done;
use crate::segment_coordinator::split::dynamic_min_split_bytes;
use crate::segment_coordinator::split::find_next_pending_only;
use crate::segment_coordinator::split::find_next_work;
use crate::segment_coordinator::split::rebuild_seg_states;
use crate::segment_coordinator::split::try_proactive_split;
use crate::segment_coordinator::split::try_split_largest;
use crate::segment_coordinator::split::validate_coverage;
use crate::segment_coordinator::worker::check_cross_segment_validators;
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex as StdMutex};
use std::time::{Duration, Instant};

#[test]
fn committed_reuse_wins_over_sibling_failure_during_worker_drain() {
    let mut outcome = Some(DownloadError::Other("sibling segment failed".into()));
    crate::segment_coordinator::worker::record_shutdown_worker_event(
        crate::segment_coordinator::worker::WorkerEvent::Failed {
            worker_id: 0,
            seg_index: 0,
            error: DownloadError::ReusedFile {
                size: 8,
                name: "existing.bin".into(),
                save_dir: "existing-directory".into(),
                after_transfer: false,
            },
        },
        &mut outcome,
    );
    crate::segment_coordinator::worker::record_shutdown_worker_event(
        crate::segment_coordinator::worker::WorkerEvent::Failed {
            worker_id: 2,
            seg_index: 2,
            error: DownloadError::Io(std::io::Error::other("sibling checkpoint failed")),
        },
        &mut outcome,
    );
    assert!(matches!(
        outcome,
        Some(DownloadError::ReusedFile { size: 8, name, .. }) if name == "existing.bin"
    ));
}

#[tokio::test]
async fn preallocate_file_len_preserves_data_and_never_shrinks_existing_file() {
    let dir = std::env::temp_dir().join(format!("fluxdown_prealloc_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let dest = dir.join("payload");
    std::fs::write(&dest, b"keep").unwrap();
    let guard = crate::temp_file_guard::TempFileGuard::acquire(&dest, "prealloc")
        .await
        .unwrap();
    crate::segment_coordinator::file_sync::preallocate_file_len(&dest, 4096, &guard)
        .await
        .unwrap();
    assert_eq!(std::fs::metadata(&dest).unwrap().len(), 4096);
    crate::segment_coordinator::file_sync::preallocate_file_len(&dest, 16, &guard)
        .await
        .unwrap();
    let data = std::fs::read(&dest).unwrap();
    assert_eq!(data.len(), 4096);
    assert_eq!(&data[..4], b"keep");
    assert!(data[4..].iter().all(|byte| *byte == 0));
    drop(guard);
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn coordinator_rejects_another_writer_before_truncating_stale_tail() {
    use crate::cdn::NodePool;
    use crate::events::{EngineEvent, EventSink};
    use crate::request_spec::RequestSpec;
    use crate::speed_limiter::SpeedLimiter;
    use crate::temp_file_guard::TempFileGuard;
    use tokio_util::sync::CancellationToken;

    struct NoopSink;
    impl EventSink for NoopSink {
        fn emit(&self, _event: EngineEvent) {}
    }

    let dir = std::env::temp_dir().join(format!("fluxdown_coord_lock_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).unwrap();
    let db = crate::db::Db::open(&dir).await.unwrap();
    db.insert_task(
        "second",
        "http://127.0.0.1:1/f",
        "f",
        "",
        1,
        0,
        "",
        "",
        "",
        0,
    )
    .await
    .unwrap();
    let dest = dir.join("f.fdownloading");
    std::fs::write(&dest, b"existing partial data").unwrap();
    let first = TempFileGuard::acquire(&dest, "first").await.unwrap();
    let (tx, _rx) = tokio::sync::mpsc::channel(1024);
    let spec = RequestSpec {
        method: reqwest::Method::GET,
        cookies: String::new(),
        referrer: String::new(),
        extra_headers: std::collections::HashMap::new(),
        body: None,
        ..Default::default()
    };
    let result = super::run_coordinated_download(
        "second",
        "http://127.0.0.1:1/f",
        &dest,
        4,
        false,
        2,
        NodePool::single(reqwest::Client::new()),
        &db,
        &tx.clone().into(),
        &CancellationToken::new(),
        &SpeedLimiter::new(0),
        &Arc::new(crate::http_exchange::DownloadSpec::new(spec)),
        &NoopSink,
        "",
        "",
        crate::segment_coordinator::report::ReportScope::whole_task(),
        1,
        false,
        None,
        None,
    )
    .await;
    assert!(matches!(
        result,
        Err(DownloadError::Io(e)) if e.kind() == std::io::ErrorKind::WouldBlock
    ));
    assert_eq!(std::fs::read(&dest).unwrap(), b"existing partial data");
    assert!(db.load_segments("second").await.unwrap().is_empty());
    drop(first);
    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%error, "test directory cleanup failed");
    }
}

#[tokio::test]
async fn redispatch_keeps_durable_offset_and_split_starts_new_child_at_zero() {
    let db = crate::db::Db::connect("sqlite::memory:")
        .await
        .expect("open DB");
    db.insert_task(
        "layout",
        "http://localhost/f",
        "f",
        "",
        2,
        100,
        "",
        "",
        "",
        1,
    )
    .await
    .expect("insert task");
    db.insert_segments("layout", &[(0, 0, 99)])
        .await
        .expect("insert segment");
    db.update_segment_progress("layout", 0, 10)
        .await
        .expect("save durable offset");
    let mut segments = BTreeMap::new();
    segments.insert(0, make_seg(0, 0, 99, 50, SegState::Pending));
    crate::segment_coordinator::split::persist_segment_change(&db, "layout", &segments, 0, None)
        .await
        .expect("redispatch");
    assert_eq!(
        db.load_segments("layout").await.expect("load segment")[0].downloaded_bytes,
        10,
        "live progress must never become a durable offset on redispatch"
    );
    segments.get_mut(&0).expect("parent").end_byte = 74;
    segments.insert(1, make_seg(1, 75, 99, 0, SegState::Pending));
    crate::segment_coordinator::split::persist_segment_change(&db, "layout", &segments, 1, Some(0))
        .await
        .expect("split");
    let rows = db.load_segments("layout").await.expect("load split");
    assert_eq!(
        rows.iter()
            .map(|r| (r.index, r.start_byte, r.end_byte, r.downloaded_bytes))
            .collect::<Vec<_>>(),
        vec![(0, 0, 74, 10), (1, 75, 99, 0)]
    );
}

#[tokio::test]
async fn coordinated_cancel_joins_readers_and_preserves_durable_prefixes() {
    use crate::events::{EngineEvent, EventSink};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    struct Sink;
    impl EventSink for Sink {
        fn emit(&self, _: EngineEvent) {}
    }
    const TOTAL: i64 = 4 * 1024 * 1024;
    let db = crate::db::Db::connect("sqlite::memory:")
        .await
        .expect("open DB");
    db.insert_task(
        "cancel",
        "http://localhost/f",
        "f",
        "",
        4,
        TOTAL,
        "",
        "",
        "",
        1,
    )
    .await
    .expect("insert task");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind HTTP server");
    let url = format!(
        "http://{}/f",
        listener.local_addr().expect("server address")
    );
    let cancel = tokio_util::sync::CancellationToken::new();
    let server_cancel = cancel.clone();
    let server = tokio::spawn(async move {
        let mut readers = tokio::task::JoinSet::new();
        loop {
            let (mut socket, _) = tokio::select! {
                _ = server_cancel.cancelled() => break,
                accepted = listener.accept() => accepted.expect("accept HTTP request"),
            };
            let cancel = server_cancel.clone();
            readers.spawn(async move {
                    let mut request = Vec::new();
                    let mut buf = [0; 1024];
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        let n = socket.read(&mut buf).await.expect("read request");
                        if n == 0 { return; }
                        request.extend_from_slice(&buf[..n]);
                    }
                    let text = String::from_utf8(request).expect("ASCII request").to_ascii_lowercase();
                    let range = text.lines().find_map(|line| line.strip_prefix("range: bytes=")).expect("Range request");
                    let (start, end) = range.trim().split_once('-').expect("range bounds");
                    let start: i64 = start.parse().expect("range start");
                    let end: i64 = if end.is_empty() { TOTAL - 1 } else { end.parse().expect("range end") };
                    let header = format!("HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{end}/{TOTAL}\r\nConnection: close\r\n\r\n", end - start + 1);
                    socket.write_all(header.as_bytes()).await.expect("send headers");
                    socket.write_all(&[0x5a; 16 * 1024]).await.expect("send prefix");
                    cancel.cancelled().await;
                });
        }
        while let Some(joined) = readers.join_next().await {
            joined.expect("server reader finishes");
        }
    });
    let dir = std::env::temp_dir().join(format!("fluxdown_coord_cancel_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create fixture directory");
    let dest = dir.join("f.fdownloading");
    let (tx, mut rx) = tokio::sync::mpsc::channel(16);
    let tx = crate::job::ProgressSender::from(tx);
    let spec = Arc::new(crate::http_exchange::DownloadSpec::new(
        crate::request_spec::RequestSpec {
            method: reqwest::Method::GET,
            cookies: String::new(),
            referrer: String::new(),
            extra_headers: std::collections::HashMap::new(),
            body: None,
            ..Default::default()
        },
    ));
    let pool = crate::cdn::NodePool::single(
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("build client"),
    );
    let limiter = crate::speed_limiter::SpeedLimiter::new(0);
    let download = super::run_coordinated_download(
        "cancel",
        &url,
        &dest,
        TOTAL,
        false,
        4,
        pool,
        &db,
        &tx,
        &cancel,
        &limiter,
        &spec,
        &Sink,
        "",
        "",
        crate::segment_coordinator::report::ReportScope::whole_task(),
        1,
        false,
        None,
        None,
    );
    tokio::pin!(download);
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                tokio::select! {
                    result = &mut download => panic!("partial response completed before cancellation: {result:?}"),
                    update = rx.recv() => if update.expect("progress channel alive").downloaded_bytes > 0 { break; },
                }
            }
        }).await.expect("observe downloaded prefix");
    cancel.cancel();
    assert!(matches!(
        tokio::time::timeout(std::time::Duration::from_secs(5), &mut download)
            .await
            .expect("coordinator joins cancelled readers"),
        Err(crate::error::DownloadError::Cancelled)
    ));
    server.await.expect("HTTP server stops");
    let rows = db
        .load_segments("cancel")
        .await
        .expect("load durable checkpoints");
    let disk = tokio::fs::read(&dest).await.expect("read partial file");
    assert!(
        rows.iter().any(|row| row.downloaded_bytes > 0),
        "observed bytes must remain resumable after clean cancellation"
    );
    for row in rows {
        let start = row.start_byte as usize;
        let end = start + row.downloaded_bytes as usize;
        assert!(
            disk[start..end].iter().all(|byte| *byte == 0x5a),
            "checkpoint cannot include preallocated zero bytes"
        );
    }
    assert_eq!(disk.len(), TOTAL as usize);
    tokio::fs::remove_dir_all(dir)
        .await
        .expect("remove fixture directory");
}

#[tokio::test]
async fn connection_cap_bounds_concurrent_workers() {
    use crate::events::{EngineEvent, EventSink};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    struct Sink;
    impl EventSink for Sink {
        fn emit(&self, _: EngineEvent) {}
    }
    const TOTAL: i64 = 4 * 1024 * 1024;
    let db = crate::db::Db::connect("sqlite::memory:")
        .await
        .expect("open DB");
    db.insert_task(
        "cap",
        "http://localhost/f",
        "f",
        "",
        8,
        TOTAL,
        "",
        "",
        "",
        1,
    )
    .await
    .expect("insert task");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind HTTP server");
    let url = format!(
        "http://{}/f",
        listener.local_addr().expect("server address")
    );
    let active = Arc::new(AtomicUsize::new(0));
    let peak = Arc::new(AtomicUsize::new(0));
    let server = {
        let active = active.clone();
        let peak = peak.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let active = active.clone();
                let peak = peak.clone();
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut buf = [0; 1024];
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        let n = socket.read(&mut buf).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        request.extend_from_slice(&buf[..n]);
                    }
                    let text = String::from_utf8_lossy(&request).to_ascii_lowercase();
                    let (start, end) = text
                        .lines()
                        .find_map(|l| l.strip_prefix("range: bytes="))
                        .and_then(|r| r.trim().split_once('-'))
                        .map(|(s, e)| {
                            (
                                s.parse::<i64>().unwrap_or(0),
                                e.parse::<i64>().unwrap_or(TOTAL - 1).min(TOTAL - 1),
                            )
                        })
                        .unwrap_or((0, TOTAL - 1));
                    let now = active.fetch_add(1, Ordering::SeqCst) + 1;
                    peak.fetch_max(now, Ordering::SeqCst);
                    // 持有连接一小段时间，让并发窗口可被观测。
                    tokio::time::sleep(std::time::Duration::from_millis(80)).await;
                    let header = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{end}/{TOTAL}\r\nConnection: close\r\n\r\n",
                        end - start + 1
                    );
                    let body = vec![0x5a; (end - start + 1) as usize];
                    if socket.write_all(header.as_bytes()).await.is_ok()
                        && let Err(error) = socket.write_all(&body).await
                    {
                        tracing::debug!(%error, "test client closed");
                    }
                    active.fetch_sub(1, Ordering::SeqCst);
                });
            }
        })
    };
    let dir = std::env::temp_dir().join(format!("fluxdown_coord_cap_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create fixture directory");
    let dest = dir.join("f.fdownloading");
    let (tx, mut rx) = tokio::sync::mpsc::channel(1024);
    let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let spec = Arc::new(
        crate::http_exchange::DownloadSpec::new(crate::request_spec::RequestSpec::empty_get())
            .with_connection_cap(2),
    );
    let pool = crate::cdn::NodePool::single(
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("build client"),
    );
    let limiter = crate::speed_limiter::SpeedLimiter::new(0);
    let cancel = tokio_util::sync::CancellationToken::new();
    let total = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        super::run_coordinated_download(
            "cap",
            &url,
            &dest,
            TOTAL,
            false,
            8,
            pool,
            &db,
            &tx.clone().into(),
            &cancel,
            &limiter,
            &spec,
            &Sink,
            "",
            "",
            crate::segment_coordinator::report::ReportScope::whole_task(),
            1,
            false,
            None,
            None,
        ),
    )
    .await
    .expect("download finishes")
    .expect("download succeeds");
    assert_eq!(total, TOTAL);
    assert!(
        peak.load(Ordering::SeqCst) <= 2,
        "peak concurrent connections {} exceeded cap 2",
        peak.load(Ordering::SeqCst)
    );
    server.abort();
    drop(tx);
    drain.abort();
    tokio::fs::remove_dir_all(dir)
        .await
        .expect("remove fixture directory");
}

#[tokio::test]
async fn coordinator_refreshes_rejected_segment_credentials() {
    use crate::downloader::test_support::{RefreshScript, params_with_interceptor};
    use crate::events::{EngineEvent, EventSink};
    use std::collections::HashSet;
    use std::sync::Mutex;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    struct Sink;
    impl EventSink for Sink {
        fn emit(&self, _: EngineEvent) {}
    }
    const TOTAL: i64 = 4 * 1024 * 1024;
    fn byte_at(i: i64) -> u8 {
        (i % 251) as u8
    }
    let db = crate::db::Db::connect("sqlite::memory:")
        .await
        .expect("open DB");
    db.insert_task(
        "tokens",
        "http://localhost/f",
        "f",
        "",
        4,
        TOTAL,
        "",
        "",
        "",
        1,
    )
    .await
    .expect("insert task");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind HTTP server");
    let url = format!(
        "http://{}/f",
        listener.local_addr().expect("server address")
    );
    // 每个 X-Token 只接受一次请求；记录被接受的令牌序列。
    let spent = Arc::new(Mutex::new(HashSet::<String>::new()));
    let accepted = Arc::new(Mutex::new(Vec::<String>::new()));
    let server = {
        let spent = spent.clone();
        let accepted = accepted.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                let spent = spent.clone();
                let accepted = accepted.clone();
                tokio::spawn(async move {
                    let mut request = Vec::new();
                    let mut buf = [0; 1024];
                    while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                        let n = socket.read(&mut buf).await.unwrap_or(0);
                        if n == 0 {
                            return;
                        }
                        request.extend_from_slice(&buf[..n]);
                    }
                    let text = String::from_utf8_lossy(&request).to_ascii_lowercase();
                    let token = text
                        .lines()
                        .find_map(|l| l.strip_prefix("x-token:"))
                        .map(|t| t.trim().to_string())
                        .unwrap_or_default();
                    let fresh = !token.is_empty()
                        && spent.lock().expect("spent lock").insert(token.clone());
                    if !fresh {
                        let denied = "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                        if let Err(error) = socket.write_all(denied.as_bytes()).await {
                            tracing::debug!(%error, "test client closed");
                        }
                        return;
                    }
                    accepted.lock().expect("accepted lock").push(token);
                    let (start, end) = text
                        .lines()
                        .find_map(|l| l.strip_prefix("range: bytes="))
                        .and_then(|r| r.trim().split_once('-'))
                        .map(|(s, e)| {
                            (
                                s.parse::<i64>().unwrap_or(0),
                                e.parse::<i64>().unwrap_or(TOTAL - 1).min(TOTAL - 1),
                            )
                        })
                        .unwrap_or((0, TOTAL - 1));
                    let header = format!(
                        "HTTP/1.1 206 Partial Content\r\nContent-Length: {}\r\nContent-Range: bytes {start}-{end}/{TOTAL}\r\nConnection: close\r\n\r\n",
                        end - start + 1
                    );
                    let body: Vec<u8> = (start..=end).map(byte_at).collect();
                    if socket.write_all(header.as_bytes()).await.is_ok()
                        && let Err(error) = socket.write_all(&body).await
                    {
                        tracing::debug!(%error, "test client closed");
                    }
                });
            }
        })
    };
    let script = Arc::new(RefreshScript::new(std::time::Duration::ZERO, |n| {
        Some(format!(r#"{{"setHeaders":{{"X-Token":"tok{n}"}}}}"#))
    }));
    let params = params_with_interceptor(&url, script.clone())
        .await
        .expect("build params");
    let mut base = crate::request_spec::RequestSpec::empty_get();
    base.extra_headers
        .insert("X-Token".to_string(), "tok0".to_string());
    // 单连接：段按序下载，每段的请求都撞上已用掉的令牌，必须经刷新换发后才能完成。
    let spec = Arc::new(
        crate::http_exchange::DownloadSpec::new(base)
            .with_connection_cap(1)
            .with_refresher(crate::intercept::Refresher::for_params(
                &params,
                crate::url_kind::ProtocolKind::Http,
            )),
    );
    let dir = std::env::temp_dir().join(format!("fluxdown_coord_refresh_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create fixture directory");
    let dest = dir.join("f.fdownloading");
    let (tx, mut rx) = tokio::sync::mpsc::channel(1024);
    let drain = tokio::spawn(async move { while rx.recv().await.is_some() {} });
    let pool = crate::cdn::NodePool::single(
        reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("build client"),
    );
    let limiter = crate::speed_limiter::SpeedLimiter::new(0);
    let cancel = tokio_util::sync::CancellationToken::new();
    let total = tokio::time::timeout(
        std::time::Duration::from_secs(30),
        super::run_coordinated_download(
            "tokens",
            &url,
            &dest,
            TOTAL,
            false,
            4,
            pool,
            &db,
            &tx.clone().into(),
            &cancel,
            &limiter,
            &spec,
            &Sink,
            "",
            "",
            crate::segment_coordinator::report::ReportScope::whole_task(),
            1,
            false,
            None,
            None,
        ),
    )
    .await
    .expect("download finishes")
    .expect("download succeeds");
    assert_eq!(total, TOTAL);
    let written = std::fs::read(&dest).expect("read downloaded file");
    assert_eq!(written.len() as i64, TOTAL);
    assert!(
        written
            .iter()
            .enumerate()
            .all(|(i, b)| *b == byte_at(i as i64)),
        "downloaded bytes differ from the served file"
    );
    let accepted = accepted.lock().expect("accepted lock").clone();
    let distinct: HashSet<&String> = accepted.iter().collect();
    assert_eq!(
        distinct.len(),
        accepted.len(),
        "token accepted twice: {accepted:?}"
    );
    assert!(
        script.calls.load(std::sync::atomic::Ordering::SeqCst) >= 1,
        "rejected segments must have triggered a refresh"
    );
    server.abort();
    drop(tx);
    drain.abort();
    tokio::fs::remove_dir_all(dir)
        .await
        .expect("remove fixture directory");
}

fn make_seg(index: i32, start: i64, end: i64, downloaded: i64, state: SegState) -> LiveSegment {
    LiveSegment {
        index,
        start_byte: start,
        end_byte: end,
        downloaded_bytes: downloaded,
        state,
        rate_bps: None,
    }
}

// -----------------------------------------------------------------------
// ramp_verdict（扩容评估三档判定）
// -----------------------------------------------------------------------

/// 扩容后吞吐显著提升 → 继续扩容。
#[test]
fn ramp_verdict_improved_on_clear_gain() {
    assert_eq!(
        ramp_verdict(10_000_000.0, 18_000_000.0),
        RampVerdict::Improved
    );
}

/// 增益不足（<= 前值 × 1.05）→ 冻结；含持平与轻微下降。
#[test]
fn ramp_verdict_freeze_on_marginal_change() {
    assert_eq!(
        ramp_verdict(10_000_000.0, 10_000_000.0),
        RampVerdict::Freeze
    );
    assert_eq!(
        ramp_verdict(10_000_000.0, 10_400_000.0),
        RampVerdict::Freeze
    );
    assert_eq!(ramp_verdict(10_000_000.0, 8_000_000.0), RampVerdict::Freeze);
}

/// 吞吐腰斩以下 → 崩塌回滚（惩罚型限速，实测 59 MB/s -> 2 MB/s 场景）。
#[test]
fn ramp_verdict_collapse_on_throughput_cliff() {
    assert_eq!(
        ramp_verdict(59_109_230.0, 2_095_233.0),
        RampVerdict::Collapse
    );
}

/// 恰在崩塌线上（等于 前值 × 0.5）判 Freeze——回滚只留给明确信号。
#[test]
fn ramp_verdict_boundary_is_freeze() {
    assert_eq!(ramp_verdict(10_000_000.0, 5_000_000.0), RampVerdict::Freeze);
}

/// 前后同为 0（服务器停滞）→ Freeze，绝不对停滞服务器继续扩容。
#[test]
fn ramp_verdict_zero_throughput_freezes() {
    assert_eq!(ramp_verdict(0.0, 0.0), RampVerdict::Freeze);
}

// -----------------------------------------------------------------------
// is_tail / should_shrink / should_expand（尾部自适应门控）
// -----------------------------------------------------------------------

const MB: i64 = 1024 * 1024;

/// 大文件尾部场景：5.6GB @cap16，剩余 15MB → 尾部（abs 15<32MB ∧ rel 15<112MB）。
#[test]
fn is_tail_true_at_large_file_tail() {
    assert!(is_tail(15 * MB, 16, 5600 * MB));
}

/// 双阈值 AND：小/中文件中段不得判尾部，否则其真实惩罚检测会被整程禁用。
/// 50MB@cap64，剩余 40MB：abs(40<128MB)✓ 但 rel(40 < 50/50=1MB)✗ → 非尾部。
#[test]
fn is_tail_false_for_small_file_midway() {
    assert!(!is_tail(40 * MB, 64, 50 * MB));
}

/// 巨型文件远未工作饥饿不得判尾部：100GB@cap16，剩余 2GB，abs(2GB<32MB)✗。
#[test]
fn is_tail_false_for_huge_file_far_from_end() {
    assert!(!is_tail(2048 * MB, 16, 102_400 * MB));
}

/// cap==1 的 no-op 由下游 allowed>1 / allowed<cap 守卫保证，非 is_tail 恒真：
/// is_tail(x,1,_) 仅在 remaining 同时 <2MB 且 <total/50 时为真。
#[test]
fn is_tail_cap_one_is_not_always_true() {
    assert!(is_tail(512 * 1024, 1, 50 * MB));
    assert!(!is_tail(3 * MB, 1, 50 * MB));
}

/// 绝对阈值用严格 <：恰等于 cap×MIN_SPLIT 判非尾部，减 1 才入尾部。
#[test]
fn is_tail_absolute_boundary_excludes_equal() {
    assert!(!is_tail(32 * MB, 16, 5600 * MB));
    assert!(is_tail(32 * MB - 1, 16, 5600 * MB));
}

/// 直连比限速值慢：令牌恒有余量，限速器不等待 → 窗口不算 app-limited，
/// 即使限速已启用（旧逻辑任何限速都整体关闭多路径）。
#[test]
fn window_below_limit_without_throttle_waits_is_not_app_limited() {
    let limit = 10 * 1024 * 1024;
    assert!(!super::window_app_limited(limit, 0, 2.0 * 1024.0 * 1024.0));
    // 吞吐恰在限速值上但限速器从未让连接等待：链路自己跑满，不是限速器。
    assert!(!super::window_app_limited(limit, 0, limit as f64));
}

/// 限速器饱和窗口（有节流等待且吞吐贴近限速值）才被判为 app-limited。
#[test]
fn saturated_window_with_throttle_waits_is_app_limited() {
    let limit = 10 * 1024 * 1024;
    assert!(super::window_app_limited(limit, 1, limit as f64));
    assert!(super::window_app_limited(limit, 500, 0.95 * limit as f64));
}

/// 边界：未限速永不 app-limited；偶发等待但吞吐远低于限速（刚改限速、
/// 令牌桶冷启动）不算；吞吐恰为饱和下限算。
#[test]
fn app_limited_boundaries() {
    assert!(!super::window_app_limited(0, 100, 1e9), "limit=0 即未限速");
    let limit = 1_000_000u64;
    let floor = crate::segment_coordinator::ramp::LIMITER_SATURATION_FLOOR * limit as f64;
    assert!(super::window_app_limited(limit, 1, floor));
    assert!(!super::window_app_limited(limit, 1, floor - 1.0));
    assert!(!super::window_app_limited(limit, 1, 0.0));
}

/// 快放手资格：需存活备选 + 改道配额，且生命线段（open_ended / no_range）排除。
#[test]
fn sys_fast_release_needs_live_alternate_and_excludes_lifeline_segments() {
    use super::sys_fast_release;
    assert!(sys_fast_release(true, false, false));
    assert!(
        !sys_fast_release(false, false, false),
        "无存活备选 / 配额耗尽"
    );
    assert!(!sys_fast_release(true, true, false), "open_ended 生命线");
    assert!(!sys_fast_release(true, false, true), "no_range 生命线");
}

/// SYS 租约快放手只对传输层失败生效：HTTP 类瞬时错误（503 等）保持原预算；
/// 无资格时传输失败同样保持原预算；非 SYS 租约恒收紧。
#[test]
fn sys_lease_fast_release_applies_to_transport_errors_only() {
    use super::{MAX_RETRIES, PINNED_NODE_MAX_RETRIES};
    use crate::segment_coordinator::worker::segment_retry_budget;
    // 有资格 + 传输失败 → 快速放手。
    assert_eq!(
        segment_retry_budget(false, true, true),
        PINNED_NODE_MAX_RETRIES
    );
    // 有资格 + HTTP 类错误 → 原耐心（换路修不好服务器错误）。
    assert_eq!(segment_retry_budget(false, true, false), MAX_RETRIES);
    // 无资格：传输失败也保持原预算。
    assert_eq!(segment_retry_budget(false, false, true), MAX_RETRIES);
    assert_eq!(segment_retry_budget(false, false, false), MAX_RETRIES);
    // 非 SYS 租约恒收紧，不论错误类别。
    assert_eq!(
        segment_retry_budget(true, false, false),
        PINNED_NODE_MAX_RETRIES
    );
    assert_eq!(
        segment_retry_budget(true, false, true),
        PINNED_NODE_MAX_RETRIES
    );
}

/// 中段真实惩罚（59MB/s→2MB/s、已到 cap、alive==allowed）仍应收缩。
#[test]
fn should_shrink_true_on_midway_penalty() {
    assert!(should_shrink(
        2_000_000.0,
        59_000_000.0,
        16,
        16,
        16,
        true,
        false
    ));
}

/// 扩容评估期内不收缩（留给扩容前后的直接对照，避免误判）。
#[test]
fn should_shrink_false_while_awaiting_eval() {
    assert!(!should_shrink(
        2_000_000.0,
        59_000_000.0,
        16,
        16,
        16,
        true,
        true
    ));
}

/// 未冻结且未到顶 → 收缩前置条件不满足。
#[test]
fn should_shrink_false_when_not_frozen_and_below_cap() {
    assert!(!should_shrink(
        2_000_000.0,
        59_000_000.0,
        8,
        16,
        8,
        false,
        false
    ));
}

/// alive != allowed（尾声退休 / 收缩过渡期）不收缩。
#[test]
fn should_shrink_false_when_alive_ne_allowed() {
    assert!(!should_shrink(
        2_000_000.0,
        59_000_000.0,
        16,
        16,
        8,
        true,
        false
    ));
}

/// allowed==1 到达下限不再收缩。
#[test]
fn should_shrink_false_at_min_allowed() {
    assert!(!should_shrink(
        2_000_000.0,
        59_000_000.0,
        1,
        1,
        1,
        true,
        false
    ));
}

/// 收缩验证：收缩后吞吐回升（连接数惩罚解除）保留收缩；观察满窗口仍未回升
/// （链路噪声）撤销；窗口不足继续观察。
#[test]
fn shrink_eval_keeps_only_shrinks_that_recover_throughput() {
    use super::{ShrinkEval, shrink_eval_verdict};
    use crate::segment_coordinator::ramp::RAMP_SHRINK_EVAL_WINDOWS;
    assert_eq!(
        shrink_eval_verdict(5_000_000.0, 9_000_000.0, 1),
        ShrinkEval::Confirmed
    );
    assert_eq!(
        shrink_eval_verdict(5_000_000.0, 3_000_000.0, 1),
        ShrinkEval::Pending
    );
    assert_eq!(
        shrink_eval_verdict(5_000_000.0, 5_100_000.0, RAMP_SHRINK_EVAL_WINDOWS),
        ShrinkEval::Revert
    );
}

/// 正常可扩：未冻结、无连接敏感、额度用满、未达上限、本窗口未收缩。
#[test]
fn should_expand_true_when_healthy() {
    assert!(should_expand(false, false, 8, 8, 16, false));
}

/// 本窗口发生过收缩 → 禁止同窗口 re-expand（根治震荡）。
#[test]
fn should_expand_false_after_shrink_same_tick() {
    assert!(!should_expand(false, false, 16, 8, 16, true));
}

/// 已冻结 / 连接敏感 / 已达上限 均不扩容。
#[test]
fn should_expand_false_on_guards() {
    assert!(!should_expand(true, false, 8, 8, 16, false));
    assert!(!should_expand(false, true, 8, 8, 16, false));
    assert!(!should_expand(false, false, 16, 16, 16, false));
}

// -----------------------------------------------------------------------
// is_http_400（配额型端点连接级拒绝分类）
// -----------------------------------------------------------------------

/// 构造带指定 HTTP 状态码的 DownloadError::Request（与 downloader.rs 测试
/// 的同名辅助一致：从合成响应调用 error_for_status 得到真实 reqwest::Error）。
fn make_status_error(status: u16) -> DownloadError {
    let http_resp = ::reqwest::Response::from(
        ::http::Response::builder()
            .status(status)
            .body("")
            .unwrap_or_else(|_| panic!("failed to build http::Response with status {}", status)),
    );
    let err = http_resp.error_for_status().unwrap_err();
    DownloadError::Request(err)
}

#[test]
fn http_400_detected() {
    assert!(super::is_http_400(&make_status_error(400)));
}

#[test]
fn http_400_is_not_server_rejection() {
    // 分类必须与 403/429 区分：400 走连接级拒绝降级（需同 generation
    // 其它在途请求佐证），但绝不写入域名连接数缓存。
    assert!(!is_server_rejection(&make_status_error(400)));
}

#[test]
fn http_400_ignores_other_statuses() {
    assert!(!super::is_http_400(&make_status_error(403)));
    assert!(!super::is_http_400(&make_status_error(404)));
    assert!(!super::is_http_400(&make_status_error(500)));
}

#[test]
fn http_400_ignores_non_request_errors() {
    assert!(!super::is_http_400(&DownloadError::Other(
        "400".to_string()
    )));
}

#[test]
fn range_not_satisfiable_detects_416_in_coordinator_scope() {
    assert!(is_range_not_satisfiable(&make_status_error(416)));
    assert!(!is_range_not_satisfiable(&make_status_error(400)));
    assert!(!is_range_not_satisfiable(&DownloadError::Other(
        "416".to_string()
    )));
}

// -----------------------------------------------------------------------
// check_cross_segment_validators（hint 模式跨段版本一致性 latch）
// -----------------------------------------------------------------------

#[test]
fn cross_segment_validators_latch_first_then_accept_same() {
    let latch = StdMutex::new(None);
    // 第一个 206：建立基线。
    assert!(check_cross_segment_validators(&latch, "\"e1\"", "Mon, 01 Jan 2024").is_ok());
    // 后续段同版本：通过。
    assert!(check_cross_segment_validators(&latch, "\"e1\"", "Mon, 01 Jan 2024").is_ok());
}

#[test]
fn cross_segment_validators_detect_etag_drift() {
    let latch = StdMutex::new(None);
    assert!(check_cross_segment_validators(&latch, "\"e1\"", "").is_ok());
    // 文件中途被替换：ETag 漂移必须报错（否则拼出新旧混合的损坏文件）。
    let err = check_cross_segment_validators(&latch, "\"e2\"", "");
    assert_eq!(err, Err(("\"e1\"".to_string(), String::new())));
}

#[test]
fn cross_segment_validators_detect_last_modified_drift() {
    let latch = StdMutex::new(None);
    assert!(check_cross_segment_validators(&latch, "", "Mon, 01 Jan 2024").is_ok());
    let err = check_cross_segment_validators(&latch, "", "Tue, 02 Jan 2024");
    assert_eq!(err, Err((String::new(), "Mon, 01 Jan 2024".to_string())));
}

#[test]
fn cross_segment_validators_tolerate_stripped_headers() {
    // CDN 在 206 上剥离 validator：基线为空串 → 永不比较（缺失容忍，
    // 与 probe 路径策略一致）。
    let latch = StdMutex::new(None);
    assert!(check_cross_segment_validators(&latch, "", "").is_ok());
    assert!(check_cross_segment_validators(&latch, "\"e9\"", "any").is_ok());
    // 反向：基线有值、响应剥离 → 同样容忍。
    let latch2 = StdMutex::new(None);
    assert!(check_cross_segment_validators(&latch2, "\"e1\"", "lm1").is_ok());
    assert!(check_cross_segment_validators(&latch2, "", "").is_ok());
}

// -----------------------------------------------------------------------
// rebuild_seg_states (F044: single-writer contract for downloaded_bytes)
// -----------------------------------------------------------------------

// rebuild_seg_states 必须保留 worker 在 seg_states 里维护的 downloaded_bytes，
// 而不是用 coordinator 内存映射里可能陈旧的值覆盖之。否则会回退活跃段进度、
// 让 UI 短暂倒退，并向 try_split_largest 喂入过期的 split point。
#[test]
fn rebuild_preserves_worker_downloaded_bytes() {
    let mut segs = BTreeMap::new();
    // coordinator 映射里的 downloaded_bytes 是陈旧的低值（100）。
    segs.insert(0, make_seg(0, 0, 999, 100, SegState::Active));

    // 共享状态里 worker 已推进到更高的值（700）。
    let seg_states: Arc<StdMutex<Vec<SegmentProgressInfo>>> =
        Arc::new(StdMutex::new(vec![SegmentProgressInfo {
            index: 0,
            start_byte: 0,
            end_byte: 999,
            downloaded_bytes: 700,
            active: None,
        }]));

    rebuild_seg_states(&segs, &seg_states);

    let states = seg_states.lock().expect("lock not poisoned");
    let s0 = states.iter().find(|s| s.index == 0).expect("seg 0 exists");
    assert_eq!(
        s0.downloaded_bytes, 700,
        "rebuild 必须保留 worker 的较高进度，而非覆盖为 coordinator 的陈旧值"
    );
}

// 新生 split 子段（不在旧 seg_states 快照里）应保留来自映射的 downloaded_bytes，
// 同时父段已存在的进度仍被保留。
#[test]
fn rebuild_keeps_new_split_child_and_preserves_parent() {
    let mut segs = BTreeMap::new();
    // 父段 0 被 split：end_byte 收窄到 499；映射里其 downloaded 为陈旧 100。
    segs.insert(0, make_seg(0, 0, 499, 100, SegState::Active));
    // split 出的新子段 1，downloaded_bytes 来自映射（0）。
    segs.insert(1, make_seg(1, 500, 999, 0, SegState::Pending));

    // 旧快照只有父段 0，且 worker 进度已到 300（高于映射）。
    let seg_states: Arc<StdMutex<Vec<SegmentProgressInfo>>> =
        Arc::new(StdMutex::new(vec![SegmentProgressInfo {
            index: 0,
            start_byte: 0,
            end_byte: 999,
            downloaded_bytes: 300,
            active: None,
        }]));

    rebuild_seg_states(&segs, &seg_states);

    let states = seg_states.lock().expect("lock not poisoned");
    let s0 = states.iter().find(|s| s.index == 0).expect("seg 0 exists");
    let s1 = states.iter().find(|s| s.index == 1).expect("seg 1 exists");
    // 父段保留 worker 进度（300），但 end_byte 取映射里收窄后的新值（499）。
    assert_eq!(s0.downloaded_bytes, 300, "父段进度应被保留");
    assert_eq!(s0.end_byte, 499, "父段 end_byte 应反映 split 收窄");
    // 新子段不在旧快照里，downloaded_bytes 取映射值（0）。
    assert_eq!(s1.downloaded_bytes, 0, "新 split 子段进度取映射值");
    assert_eq!(s1.start_byte, 500);
    assert_eq!(s1.end_byte, 999);
}

// build_seg_state_vec 自身仍按 map 原样构建（不涉及保留逻辑），作为基线对照。
#[test]
fn build_seg_state_vec_mirrors_map() {
    let mut segs = BTreeMap::new();
    segs.insert(0, make_seg(0, 0, 499, 250, SegState::Active));
    segs.insert(1, make_seg(1, 500, 999, 0, SegState::Pending));
    let v = build_seg_state_vec(&segs);
    assert_eq!(v.len(), 2);
    assert_eq!(v[0].downloaded_bytes, 250);
    assert_eq!(v[1].downloaded_bytes, 0);
}

// -----------------------------------------------------------------------
// validate_coverage
// -----------------------------------------------------------------------

#[test]
fn coverage_valid_single_segment() {
    let mut segs = BTreeMap::new();
    segs.insert(0, make_seg(0, 0, 999, 0, SegState::Active));
    assert!(validate_coverage(&segs, 1000).is_ok());
}

#[test]
fn coverage_valid_multi_segment() {
    let mut segs = BTreeMap::new();
    segs.insert(0, make_seg(0, 0, 499, 500, SegState::Completed));
    segs.insert(1, make_seg(1, 500, 999, 0, SegState::Active));
    assert!(validate_coverage(&segs, 1000).is_ok());
}

#[test]
fn coverage_gap_detected() {
    let mut segs = BTreeMap::new();
    segs.insert(0, make_seg(0, 0, 499, 0, SegState::Active));
    // Gap: 500 is missing
    segs.insert(1, make_seg(1, 501, 999, 0, SegState::Active));
    assert!(validate_coverage(&segs, 1000).is_err());
}

#[test]
fn coverage_overlap_detected() {
    let mut segs = BTreeMap::new();
    segs.insert(0, make_seg(0, 0, 500, 0, SegState::Active));
    // Overlap: both cover byte 500
    segs.insert(1, make_seg(1, 500, 999, 0, SegState::Active));
    assert!(validate_coverage(&segs, 1000).is_err());
}

#[test]
fn coverage_wrong_start() {
    let mut segs = BTreeMap::new();
    segs.insert(0, make_seg(0, 1, 999, 0, SegState::Active));
    assert!(validate_coverage(&segs, 1000).is_err());
}

#[test]
fn coverage_wrong_end() {
    let mut segs = BTreeMap::new();
    segs.insert(0, make_seg(0, 0, 998, 0, SegState::Active));
    assert!(validate_coverage(&segs, 1000).is_err());
}

#[test]
fn coverage_empty_segments() {
    let segs = BTreeMap::new();
    assert!(validate_coverage(&segs, 1000).is_err());
}

// -----------------------------------------------------------------------
// try_split_largest
// -----------------------------------------------------------------------

#[test]
fn split_largest_basic() {
    let mut segs = BTreeMap::new();
    // Segment 0: 0..99MB, downloaded 10MB — remaining 90MB
    segs.insert(
        0,
        make_seg(0, 0, 100_000_000 - 1, 10_000_000, SegState::Active),
    );
    // Segment 1: 100MB..199MB, downloaded 50MB — remaining 50MB
    segs.insert(
        1,
        make_seg(
            1,
            100_000_000,
            200_000_000 - 1,
            50_000_000,
            SegState::Active,
        ),
    );

    let mut next_idx = 2;
    let result = try_split_largest(
        &mut segs,
        &mut next_idx,
        MIN_SPLIT_BYTES,
        SplitCost::default(),
    );
    assert!(result.is_some(), "should split the largest segment");

    let next = result.expect("already checked");
    assert_eq!(
        next.assignment.seg_index, 2,
        "new segment index should be 2"
    );
    assert_eq!(next_idx, 3);
    assert_eq!(next.split_parent, Some(0), "parent should be segment 0");

    // Original segment 0 should have a smaller end_byte now.
    let orig = segs.get(&0).expect("segment 0 exists");
    assert!(
        orig.end_byte < 100_000_000 - 1,
        "segment 0 should be shrunk"
    );

    // New segment should cover the upper half.
    let new_seg = segs.get(&2).expect("segment 2 exists");
    assert_eq!(new_seg.end_byte, 100_000_000 - 1);
    assert_eq!(new_seg.start_byte, next.assignment.seg_start);

    // Coverage must remain valid.
    assert!(
        validate_coverage(&segs, 200_000_000).is_ok(),
        "coverage must be valid after split"
    );
}

#[test]
fn split_no_split_when_too_small() {
    let mut segs = BTreeMap::new();
    // Segment with only 2MB remaining — below MIN_SPLIT_BYTES.
    segs.insert(0, make_seg(0, 0, 3_000_000, 1_000_001, SegState::Active));

    let mut next_idx = 1;
    let result = try_split_largest(
        &mut segs,
        &mut next_idx,
        MIN_SPLIT_BYTES,
        SplitCost::default(),
    );
    assert!(result.is_none(), "should not split small segments");
}

#[test]
fn split_respects_max_segments() {
    let mut segs = BTreeMap::new();
    for i in 0..SEGMENT_HARD_CAP {
        segs.insert(
            i,
            make_seg(
                i,
                i as i64 * 10_000_000,
                (i as i64 + 1) * 10_000_000 - 1,
                0,
                SegState::Active,
            ),
        );
    }
    let mut next_idx = SEGMENT_HARD_CAP;
    let result = try_split_largest(
        &mut segs,
        &mut next_idx,
        MIN_SPLIT_BYTES,
        SplitCost::default(),
    );
    assert!(result.is_none(), "should not exceed SEGMENT_HARD_CAP");
}

/// After Fix 1: completed segments do not count toward SEGMENT_HARD_CAP.
/// SEGMENT_HARD_CAP-1 Completed + 1 Active of 10 MB should allow a split because
/// active_or_pending = 1 < SEGMENT_HARD_CAP.
#[test]
fn split_allowed_when_completed_segments_free_slots() {
    let total_bytes: i64 = 10_000_000;
    let mut segs = BTreeMap::new();
    // SEGMENT_HARD_CAP-1 completed segments (minimal placeholder ranges).
    for i in 0..(SEGMENT_HARD_CAP - 1) {
        segs.insert(i, make_seg(i, i as i64, i as i64, 1, SegState::Completed));
    }
    // 1 active segment with 10 MB remaining (well above MIN_SPLIT_BYTES).
    segs.insert(
        SEGMENT_HARD_CAP - 1,
        make_seg(
            SEGMENT_HARD_CAP - 1,
            0,
            total_bytes - 1,
            0,
            SegState::Active,
        ),
    );
    let mut next_idx = SEGMENT_HARD_CAP;

    // With old code: segments.len() == SEGMENT_HARD_CAP → None (workers retired).
    // With fix: active_or_pending == 1 < SEGMENT_HARD_CAP → should split successfully.
    let result = try_split_largest(
        &mut segs,
        &mut next_idx,
        MIN_SPLIT_BYTES,
        SplitCost::default(),
    );
    assert!(
        result.is_some(),
        "completed segments must not prevent splits of the remaining active segment"
    );
    // next_idx must have been incremented, confirming a new segment was created.
    assert_eq!(
        next_idx,
        SEGMENT_HARD_CAP + 1,
        "next_idx must advance after a successful split"
    );
    // The new segment must exist in the map.
    assert!(
        segs.contains_key(&SEGMENT_HARD_CAP),
        "new segment must be inserted into the map"
    );
    // Note: validate_coverage is intentionally omitted here because the 63
    // Completed placeholder segments use non-contiguous byte ranges (they are
    // stand-ins for "historically finished" slots, not a valid byte layout).
    // The purpose of this test is solely to verify that the active_or_pending
    // count check allows the split; byte-range integrity is covered by the
    // split_consecutive_splits_maintain_coverage and split_largest_basic tests.
}

/// SEGMENT_HARD_CAP still limits truly concurrent connections:
/// when SEGMENT_HARD_CAP Active/Pending segments exist, no further split is allowed.
#[test]
fn split_blocked_when_max_active_segments_reached() {
    let mut segs = BTreeMap::new();
    for i in 0..SEGMENT_HARD_CAP {
        segs.insert(
            i,
            make_seg(
                i,
                i as i64 * 1000,
                i as i64 * 1000 + 999,
                0,
                SegState::Active,
            ),
        );
    }
    let mut next_idx = SEGMENT_HARD_CAP;

    // active_or_pending == SEGMENT_HARD_CAP → must still return None.
    let result = try_split_largest(
        &mut segs,
        &mut next_idx,
        MIN_SPLIT_BYTES,
        SplitCost::default(),
    );
    assert!(
        result.is_none(),
        "must not exceed SEGMENT_HARD_CAP active connections"
    );
}

#[test]
fn split_consecutive_splits_maintain_coverage() {
    let total_bytes: i64 = 200_000_000;
    let mut segs = BTreeMap::new();
    segs.insert(0, make_seg(0, 0, total_bytes - 1, 0, SegState::Active));

    let mut next_idx = 1;

    // Perform multiple consecutive splits.
    for _ in 0..5 {
        let result = try_split_largest(
            &mut segs,
            &mut next_idx,
            MIN_SPLIT_BYTES,
            SplitCost::default(),
        );
        assert!(result.is_some(), "should be able to split");
        assert!(
            validate_coverage(&segs, total_bytes).is_ok(),
            "coverage must remain valid after each split"
        );
    }

    // All segments should cover exactly [0, total_bytes-1].
    let total_coverage: i64 = segs.values().map(|s| s.size()).sum();
    assert_eq!(total_coverage, total_bytes);
}

#[test]
fn split_with_progress_uses_correct_midpoint() {
    let total_bytes: i64 = 100_000_000;
    let mut segs = BTreeMap::new();
    // Segment at 70% progress — remaining 30MB.
    segs.insert(
        0,
        make_seg(0, 0, total_bytes - 1, 70_000_000, SegState::Active),
    );

    let mut next_idx = 1;
    let result = try_split_largest(
        &mut segs,
        &mut next_idx,
        MIN_SPLIT_BYTES,
        SplitCost::default(),
    );
    assert!(result.is_some());

    let next = result.expect("checked");
    // Split should be at midpoint of remaining [70_000_000, 99_999_999].
    // remaining = 30_000_000, midpoint = 70_000_000 + 15_000_000 = 85_000_000
    assert_eq!(next.assignment.seg_start, 85_000_000);
    assert_eq!(next.assignment.seg_end, 99_999_999);

    let orig = segs.get(&0).expect("exists");
    assert_eq!(orig.end_byte, 84_999_999);

    assert!(validate_coverage(&segs, total_bytes).is_ok());
}

#[test]
fn split_does_not_split_completed_segments() {
    let mut segs = BTreeMap::new();
    segs.insert(
        0,
        make_seg(0, 0, 9_999_999, 10_000_000, SegState::Completed),
    );
    segs.insert(1, make_seg(1, 10_000_000, 19_999_999, 0, SegState::Active));
    let mut next = 2;

    let result = try_split_largest(&mut segs, &mut next, MIN_SPLIT_BYTES, SplitCost::default());
    assert!(result.is_some());

    let next = result.expect("checked");
    // Should split segment 1 (Active), not segment 0 (Completed).
    assert_eq!(next.split_parent, Some(1));
}

// -----------------------------------------------------------------------
// find_next_work
// -----------------------------------------------------------------------

#[test]
fn find_work_prefers_pending() {
    let mut segs = BTreeMap::new();
    segs.insert(0, make_seg(0, 0, 50_000_000, 0, SegState::Active));
    segs.insert(
        1,
        make_seg(1, 50_000_001, 100_000_000, 0, SegState::Pending),
    );

    let mut next_idx = 2;
    let result = find_next_work(
        &mut segs,
        &mut next_idx,
        100_000_001,
        MIN_SPLIT_BYTES,
        SplitCost::default(),
    );
    assert!(result.is_some());
    let next = result.expect("checked");
    assert_eq!(
        next.assignment.seg_index, 1,
        "should pick the pending segment first"
    );
    assert!(
        next.split_parent.is_none(),
        "pending reuse should not have split_parent"
    );
}

#[test]
fn find_work_splits_when_no_pending() {
    let mut segs = BTreeMap::new();
    segs.insert(0, make_seg(0, 0, 9_999_999, 0, SegState::Active));
    let mut next_idx = 1;

    let result = find_next_work(
        &mut segs,
        &mut next_idx,
        10_000_000,
        MIN_SPLIT_BYTES,
        SplitCost::default(),
    );
    assert!(result.is_some());
    let next = result.expect("checked");
    assert!(next.split_parent.is_some(), "should come from a split");
    assert_eq!(next_idx, 2, "next_index should have advanced");
}

#[test]
fn find_work_returns_none_when_all_done() {
    let mut segs = BTreeMap::new();
    segs.insert(0, make_seg(0, 0, 99, 100, SegState::Completed));

    let mut next_idx = 1;
    let result = find_next_work(
        &mut segs,
        &mut next_idx,
        100,
        MIN_SPLIT_BYTES,
        SplitCost::default(),
    );
    assert!(result.is_none(), "no work when all completed");
}

// -----------------------------------------------------------------------
// Tail micro-split (Strategy 3 in find_next_work)
// -----------------------------------------------------------------------

/// When a segment's remaining bytes are between TAIL_MIN_SPLIT_BYTES*2 and
/// MIN_SPLIT_BYTES, normal split fails but tail micro-split succeeds.
#[test]
fn tail_microsplit_splits_below_normal_threshold() {
    let mut segs = BTreeMap::new();
    // 500 KB remaining — too small for MIN_SPLIT_BYTES (2 MB) but
    // large enough for TAIL_MIN_SPLIT_BYTES (64 KB).
    let remaining = 500 * 1024; // 500 KB
    assert!(
        remaining < MIN_SPLIT_BYTES,
        "precondition: below normal threshold"
    );
    assert!(
        remaining >= TAIL_MIN_SPLIT_BYTES * 2,
        "precondition: above tail threshold"
    );
    segs.insert(0, make_seg(0, 0, remaining - 1, 0, SegState::Active));

    let mut next_idx = 1;

    // Normal split should fail:
    let normal = try_split_largest(
        &mut segs,
        &mut next_idx,
        MIN_SPLIT_BYTES,
        SplitCost::default(),
    );
    assert!(normal.is_none(), "normal split should fail for 500 KB");

    // But find_next_work should succeed via tail micro-split (Strategy 3):
    let result = find_next_work(
        &mut segs,
        &mut next_idx,
        remaining,
        MIN_SPLIT_BYTES,
        SplitCost::default(),
    );
    assert!(
        result.is_some(),
        "tail micro-split should succeed for 500 KB"
    );
    let next = result.expect("checked");
    assert!(next.split_parent.is_some(), "should come from a split");
    assert!(
        validate_coverage(&segs, remaining).is_ok(),
        "coverage must be valid after tail micro-split"
    );
}

/// Segments smaller than 2× TAIL_MIN_SPLIT_BYTES cannot be micro-split.
#[test]
fn tail_microsplit_respects_minimum() {
    let mut segs = BTreeMap::new();
    // 100 KB remaining — just above TAIL_MIN_SPLIT_BYTES (64 KB) but below 2×64 KB=128 KB.
    // Actually TAIL_MIN_SPLIT_BYTES is 64KB, and try_split_largest requires remaining >= threshold.
    // With 100KB remaining and threshold 64KB, the split point would be at 50KB from current_pos.
    // Each half would be 50KB, which is < 64KB... but the check is remaining >= threshold,
    // not each-half >= threshold. Let's use 60 KB which is < 64 KB.
    let remaining = 60 * 1024; // 60 KB < TAIL_MIN_SPLIT_BYTES
    segs.insert(0, make_seg(0, 0, remaining - 1, 0, SegState::Active));

    let mut next_idx = 1;
    let result = find_next_work(
        &mut segs,
        &mut next_idx,
        remaining,
        MIN_SPLIT_BYTES,
        SplitCost::default(),
    );
    assert!(
        result.is_none(),
        "should not split segment smaller than TAIL_MIN_SPLIT_BYTES"
    );
}

/// Tail micro-split does not trigger when min_split is already at
/// TAIL_MIN_SPLIT_BYTES (guard: min_split > TAIL_MIN_SPLIT_BYTES).
#[test]
fn tail_microsplit_no_infinite_retry() {
    let mut segs = BTreeMap::new();
    // 100 KB remaining, min_split already at TAIL_MIN_SPLIT_BYTES.
    let remaining = 100 * 1024;
    segs.insert(0, make_seg(0, 0, remaining - 1, 0, SegState::Active));

    let mut next_idx = 1;
    // When min_split == TAIL_MIN_SPLIT_BYTES, Strategy 3 should not retry.
    let result = find_next_work(
        &mut segs,
        &mut next_idx,
        remaining,
        TAIL_MIN_SPLIT_BYTES,
        SplitCost::default(),
    );
    // 100KB >= 64KB so try_split_largest(TAIL) succeeds, but we're testing
    // that when called with TAIL_MIN_SPLIT_BYTES directly, Strategy 2
    // handles it (not Strategy 3 infinite loop).
    // Strategy 2: try_split_largest(segs, next, 64KB) with 100KB remaining → succeeds.
    assert!(
        result.is_some(),
        "Strategy 2 itself should handle TAIL_MIN_SPLIT_BYTES"
    );
}

/// 逐段速率尚无样本时按单连接估计判断：持有者 0.25s 能下完的 128KB 尾巴，
/// 帮手要 1.2s 才能收到首字节——不拆（否则多一个请求、空占一条连接）；
/// 无延迟样本时仍按历史行为拆分。
#[test]
fn tail_split_waits_for_holder_when_helper_setup_dominates() {
    let remaining = 128 * 1024;
    let slow_setup = SplitCost {
        setup_secs: 1.2,
        conn_bps: Some(512.0 * 1024.0),
        max_keep: None,
    };
    let mut segs = BTreeMap::new();
    segs.insert(0, make_seg(0, 0, remaining - 1, 0, SegState::Active));
    let mut next_idx = 1;
    assert!(
        find_next_work(
            &mut segs,
            &mut next_idx,
            remaining,
            MIN_SPLIT_BYTES,
            slow_setup
        )
        .is_none()
    );

    let mut segs = BTreeMap::new();
    segs.insert(0, make_seg(0, 0, remaining - 1, 0, SegState::Active));
    let mut next_idx = 1;
    assert!(
        find_next_work(
            &mut segs,
            &mut next_idx,
            remaining,
            MIN_SPLIT_BYTES,
            SplitCost::default()
        )
        .is_some()
    );
}

/// 随写增长的文件（exFAT SD 卡，#974）：每次拆分帮手都紧贴持有者一个窗口
/// 起写，连续扩容后所有起写点都落在前沿附近，而不是跳到剩余区间中点
/// （高偏移首写会零填充整个间隙）。不限窗口时仍按中点均衡拆分。
#[test]
fn windowed_split_keeps_helpers_adjacent_to_the_write_frontier() {
    let total: i64 = 1024 * 1024 * 1024;
    let window = super::file_layout::FRONTIER_WINDOW_BYTES;
    let cost = SplitCost {
        max_keep: Some(window),
        ..SplitCost::default()
    };
    let mut segs = BTreeMap::new();
    segs.insert(0, make_seg(0, 0, total - 1, 0, SegState::Active));
    let mut next_idx = 1;
    for step in 1..=4 {
        let next = find_next_work(&mut segs, &mut next_idx, total, MIN_SPLIT_BYTES, cost)
            .expect("tail segment must split");
        assert_eq!(next.assignment.actual_start, step * window, "split #{step}");
        assert_eq!(next.assignment.seg_end, total - 1);
    }
    validate_coverage(&segs, total).expect("windowed splits keep exact coverage");

    let mut segs = BTreeMap::new();
    segs.insert(0, make_seg(0, 0, total - 1, 0, SegState::Active));
    let mut next_idx = 1;
    let next = find_next_work(
        &mut segs,
        &mut next_idx,
        total,
        MIN_SPLIT_BYTES,
        SplitCost::default(),
    )
    .expect("split");
    assert_eq!(next.assignment.actual_start, total / 2);
}

/// dynamic_min_split_bytes returns expected thresholds at boundary speeds.
#[test]
fn dynamic_min_split_at_boundaries() {
    // < 1 MB/s → 512 KB
    assert_eq!(dynamic_min_split_bytes(500.0 * 1024.0), 512 * 1024);
    // 1 MB/s – 10 MB/s → 1 MB
    assert_eq!(dynamic_min_split_bytes(5.0 * 1024.0 * 1024.0), 1024 * 1024);
    // > 10 MB/s → 2 MB (MIN_SPLIT_BYTES)
    assert_eq!(
        dynamic_min_split_bytes(50.0 * 1024.0 * 1024.0),
        MIN_SPLIT_BYTES
    );
}

/// Tail micro-split maintains full byte coverage after splitting.
#[test]
fn tail_microsplit_maintains_coverage() {
    let total: i64 = 10 * 1024 * 1024; // 10 MB
    let mut segs = BTreeMap::new();
    // Two segments: seg0 completed, seg1 active with 300 KB remaining.
    let seg1_start = total - 300 * 1024;
    segs.insert(
        0,
        make_seg(0, 0, seg1_start - 1, seg1_start, SegState::Completed),
    );
    segs.insert(1, make_seg(1, seg1_start, total - 1, 0, SegState::Active));
    assert!(validate_coverage(&segs, total).is_ok(), "precondition");

    let mut next_idx = 2;
    let result = find_next_work(
        &mut segs,
        &mut next_idx,
        total,
        MIN_SPLIT_BYTES,
        SplitCost::default(),
    );
    assert!(result.is_some(), "tail micro-split should work");
    assert!(
        validate_coverage(&segs, total).is_ok(),
        "coverage must remain valid after tail micro-split"
    );
    // Verify three segments now exist.
    assert_eq!(segs.len(), 3);
}

// -----------------------------------------------------------------------
// try_proactive_split
// -----------------------------------------------------------------------

#[test]
fn proactive_split_skips_when_pending_exists() {
    let mut segs = BTreeMap::new();
    segs.insert(0, make_seg(0, 0, 49_999_999, 0, SegState::Active));
    segs.insert(1, make_seg(1, 50_000_000, 99_999_999, 0, SegState::Pending));

    let mut next_idx = 2;
    assert!(
        try_proactive_split(
            &mut segs,
            &mut next_idx,
            MIN_SPLIT_BYTES,
            SplitCost::default()
        )
        .is_none(),
        "should not proactively split when Pending segments exist"
    );
}

#[test]
fn proactive_split_creates_pending() {
    let mut segs = BTreeMap::new();
    segs.insert(0, make_seg(0, 0, 19_999_999, 0, SegState::Active));
    let mut next = 1;

    let result = try_proactive_split(&mut segs, &mut next, MIN_SPLIT_BYTES, SplitCost::default());
    assert!(result.is_some(), "proactive split should succeed");

    // New segment should be Pending.
    let new_seg = segs.get(&1).expect("new segment exists");
    assert_eq!(new_seg.state, SegState::Pending);
    assert!(validate_coverage(&segs, 20_000_000).is_ok());
}

// -----------------------------------------------------------------------
// all_done
// -----------------------------------------------------------------------

#[test]
fn all_done_true_when_all_completed() {
    let mut segs = BTreeMap::new();
    segs.insert(0, make_seg(0, 0, 99, 100, SegState::Completed));
    segs.insert(1, make_seg(1, 100, 199, 100, SegState::Completed));
    assert!(all_done(&segs));
}

#[test]
fn all_done_false_when_active() {
    let mut segs = BTreeMap::new();
    segs.insert(0, make_seg(0, 0, 99, 100, SegState::Completed));
    segs.insert(1, make_seg(1, 100, 199, 50, SegState::Active));
    assert!(!all_done(&segs));
}

#[test]
fn all_done_false_when_pending() {
    let mut segs = BTreeMap::new();
    segs.insert(0, make_seg(0, 0, 99, 100, SegState::Completed));
    segs.insert(1, make_seg(1, 100, 199, 0, SegState::Pending));
    assert!(!all_done(&segs));
}

#[test]
fn completed_segments_do_not_prove_current_connection_success() {
    let mut segs = BTreeMap::new();
    segs.insert(0, make_seg(0, 0, 99, 100, SegState::Completed));
    segs.insert(1, make_seg(1, 100, 199, 0, SegState::Active));

    assert!(
        !has_other_in_flight(&segs, 1),
        "恢复前完成的段不能把当前 URL 的 403 误判为并发限制"
    );

    segs.insert(2, make_seg(2, 200, 299, 0, SegState::Active));
    assert!(
        has_other_in_flight(&segs, 1),
        "同 generation 的其它在途请求应允许当前任务自适应降级"
    );
}

// -----------------------------------------------------------------------
// LiveSegment methods
// -----------------------------------------------------------------------

#[test]
fn segment_size_and_remaining() {
    let seg = make_seg(0, 100, 199, 50, SegState::Active);
    assert_eq!(seg.size(), 100);
    assert_eq!(seg.remaining(), 50);
    assert!(!seg.is_complete());
}

#[test]
fn segment_complete() {
    let seg = make_seg(0, 0, 99, 100, SegState::Completed);
    assert!(seg.is_complete());
    assert_eq!(seg.remaining(), 0);
}

// -----------------------------------------------------------------------
// find_next_pending_only（串行模式专用）
// -----------------------------------------------------------------------

#[test]
fn pending_only_returns_pending_segment() {
    let mut segs = BTreeMap::new();
    segs.insert(0, make_seg(0, 0, 99, 100, SegState::Completed));
    segs.insert(1, make_seg(1, 100, 199, 0, SegState::Pending));
    segs.insert(2, make_seg(2, 200, 299, 0, SegState::Pending));

    let result = find_next_pending_only(&mut segs);
    assert!(result.is_some());
    let next = result.unwrap();
    assert_eq!(next.assignment.seg_index, 1);
    assert!(next.split_parent.is_none(), "串行模式不应产生拆分");
    // 分段应被标记为 Active
    assert_eq!(segs.get(&1).unwrap().state, SegState::Active);
}

#[test]
fn pending_only_returns_none_when_no_pending() {
    let mut segs = BTreeMap::new();
    segs.insert(0, make_seg(0, 0, 99, 100, SegState::Completed));
    segs.insert(1, make_seg(1, 100, 199, 50, SegState::Active));

    let result = find_next_pending_only(&mut segs);
    assert!(result.is_none(), "没有 Pending 分段时应返回 None");
}

#[test]
fn pending_only_never_splits() {
    // 即使有很大的 Active 分段，串行模式也不应拆分
    let mut segs = BTreeMap::new();
    segs.insert(0, make_seg(0, 0, 99_999_999, 1_000_000, SegState::Active));

    let result = find_next_pending_only(&mut segs);
    assert!(result.is_none(), "串行模式不应拆分 Active 分段");
    assert_eq!(segs.len(), 1, "分段数量不应增加");
}

#[test]
fn pending_only_resumes_partial_progress() {
    let mut segs = BTreeMap::new();
    segs.insert(0, make_seg(0, 0, 999, 500, SegState::Pending));

    let result = find_next_pending_only(&mut segs);
    assert!(result.is_some());
    let next = result.unwrap();
    assert_eq!(next.assignment.seg_start, 0);
    assert_eq!(next.assignment.actual_start, 500, "应从已下载位置续传");
    assert_eq!(next.assignment.seg_end, 999);
}

// -----------------------------------------------------------------------
// is_server_rejection
// -----------------------------------------------------------------------

#[test]
fn server_rejection_ignores_non_request_errors() {
    // Other、Cancelled、Io 等非 Request 类型的错误不应被判定为服务器拒绝
    assert!(!is_server_rejection(&DownloadError::Other(
        "some error".to_string()
    )));
    assert!(!is_server_rejection(&DownloadError::Cancelled));
    assert!(!is_server_rejection(&DownloadError::Other(
        "403 forbidden".to_string()
    )));
}

// -----------------------------------------------------------------------
// 域名缓存（extract_host / record / is_single_conn）
// -----------------------------------------------------------------------

#[test]
fn extract_host_basic() {
    assert_eq!(
        extract_host("https://example.com/file.zip"),
        Some("example.com".to_string())
    );
}

#[test]
fn extract_host_with_port() {
    assert_eq!(
        extract_host("https://example.com:8443/file.zip"),
        Some("example.com:8443".to_string())
    );
}

#[test]
fn extract_host_invalid_url() {
    assert_eq!(extract_host("not a url"), None);
}

#[test]
fn single_conn_domain_record_and_check() {
    let url = "http://single-conn-test-record.example.com/file";
    let domain = "single-conn-test-record.example.com";

    // 预清理：确保本测试域名在全局缓存中不存在（防止并行/重试干扰）
    if let Ok(mut cache) = conn_cap_cache().lock() {
        cache.remove(domain);
    }

    assert!(!is_single_conn_domain(url), "记录前不应命中缓存");

    record_domain_conn_cap(url, 1);
    assert!(is_single_conn_domain(url), "记录后应命中缓存");

    // 同域名不同路径也应命中
    assert!(
        is_single_conn_domain("http://single-conn-test-record.example.com/other.zip"),
        "同域名不同路径应命中缓存"
    );

    // 不同域名不应命中
    assert!(
        !is_single_conn_domain("http://single-conn-test-record-other.example.com/file"),
        "不同域名不应命中缓存"
    );

    // 清理：从缓存中移除测试数据
    if let Ok(mut cache) = conn_cap_cache().lock() {
        cache.remove(domain);
    }
}

#[test]
fn single_conn_domain_different_ports_are_separate() {
    let url_a = "http://single-conn-test-ports-a.example.com:8080/file";
    let url_b = "http://single-conn-test-ports-b.example.com:9090/file";
    let domain_a = "single-conn-test-ports-a.example.com:8080";
    let domain_b = "single-conn-test-ports-b.example.com:9090";

    // 预清理：确保两个测试域名在全局缓存中不存在
    if let Ok(mut cache) = conn_cap_cache().lock() {
        cache.remove(domain_a);
        cache.remove(domain_b);
    }

    record_domain_conn_cap(url_a, 1);
    assert!(is_single_conn_domain(url_a), "记录后 url_a 应命中缓存");
    // 不同域名（含不同端口）不应命中
    assert!(
        !is_single_conn_domain(url_b),
        "不同端口/域名应视为不同服务器"
    );

    // 清理
    if let Ok(mut cache) = conn_cap_cache().lock() {
        cache.remove(domain_a);
        cache.remove(domain_b);
    }
}

#[test]
fn domain_conn_cap_records_and_keeps_minimum() {
    use crate::conn_policy::domain_conn_cap;
    use crate::segment_coordinator::conn_caps::record_domain_conn_cap;
    let url = "http://conn-cap-test-min.example.com/file";
    let domain = "conn-cap-test-min.example.com";

    // 预清理：确保本测试域名在全局缓存中不存在
    if let Ok(mut cache) = conn_cap_cache().lock() {
        cache.remove(domain);
    }

    assert_eq!(domain_conn_cap(url), None, "记录前不应命中缓存");

    // 记录上限 8：命中 cap 缓存但不是单连接
    record_domain_conn_cap(url, 8);
    assert_eq!(domain_conn_cap(url), Some(8));
    assert!(!is_single_conn_domain(url), "cap>1 不应视为单连接");

    // 更低的观察优先：先 8 后 4 → 4；再记 16 不得回涨
    record_domain_conn_cap(url, 4);
    assert_eq!(domain_conn_cap(url), Some(4));
    record_domain_conn_cap(url, 16);
    assert_eq!(
        domain_conn_cap(url),
        Some(4),
        "更高的 cap 不应覆盖更低的观察"
    );

    // cap 下限钳制到 1；cap==1 即单连接语义
    record_domain_conn_cap(url, 0);
    assert_eq!(domain_conn_cap(url), Some(1));
    assert!(is_single_conn_domain(url), "cap==1 即单连接");

    // 清理
    if let Ok(mut cache) = conn_cap_cache().lock() {
        cache.remove(domain);
    }
}

#[test]
fn conn_caps_serialize_parse_roundtrip() {
    use crate::conn_policy::ConnPolicyEntry;
    use crate::segment_coordinator::conn_caps::parse_conn_caps;
    use crate::segment_coordinator::conn_caps::serialize_conn_caps;
    let mut map = std::collections::HashMap::new();
    map.insert(
        "a.example.com".to_string(),
        ConnPolicyEntry {
            cap: 4,
            cap_ts: 1000,
            hint: 0,
            hint_ts: 0,
        },
    );
    map.insert(
        "b.example.com:8443".to_string(),
        ConnPolicyEntry {
            cap: 1,
            cap_ts: 2000,
            hint: 12,
            hint_ts: 2100,
        },
    );

    let raw = serialize_conn_caps(&map);
    assert!(raw.starts_with("v3\n"), "首行必须是版本标记");
    assert_eq!(parse_conn_caps(&raw), map, "roundtrip 必须无损");
}

#[test]
fn conn_caps_unknown_version_discarded_entirely() {
    use crate::segment_coordinator::conn_caps::parse_conn_caps;
    // 旧版本（含产生过误降级记录的 v2）/未来版本/无版本头整体丢弃，
    // 绝不跨版本猜测字段含义。
    assert!(parse_conn_caps("v1\na.example.com\t4\t1000").is_empty());
    assert!(
        parse_conn_caps("v2\na.example.com\t1\t1000\t0\t0").is_empty(),
        "旧策略写出的单连接缓存必须失效并重新学习"
    );
    assert!(parse_conn_caps("v4\na.example.com\t4\t1000\t8\t1000").is_empty());
    assert!(parse_conn_caps("a.example.com\t4\t1000\t0\t0").is_empty());
    assert!(parse_conn_caps("").is_empty());
}

#[test]
fn conn_caps_malformed_lines_skipped_within_version() {
    use crate::conn_policy::ConnPolicyEntry;
    use crate::segment_coordinator::conn_caps::parse_conn_caps;
    let raw = "v3\nok.example.com\t4\t1000\t8\t1500\n\
                   缺字段\t4\t1\nbad-cap.example.com\tx\t1\t0\t0\n\
                   neg.example.com\t-1\t1\t0\t0\nempty.example.com\t0\t0\t0\t0";
    let map = parse_conn_caps(raw);
    assert_eq!(map.len(), 1, "畸形/非法行应被跳过");
    assert_eq!(
        map.get("ok.example.com"),
        Some(&ConnPolicyEntry {
            cap: 4,
            cap_ts: 1000,
            hint: 8,
            hint_ts: 1500,
        })
    );
}

#[test]
fn http_runtime_counts_only_body_readers_and_maps_physical_ranges() {
    use crate::job::SegmentProgressInfo;
    use crate::segment_coordinator::report::ReportScope;
    use crate::segment_coordinator::report::sampled_http_runtime;
    use crate::transfer_activity::TransferTracker;
    use std::sync::Mutex;

    let segments = Mutex::new(vec![
        SegmentProgressInfo {
            index: 0,
            start_byte: 0,
            end_byte: 499,
            downloaded_bytes: 300,
            active: None,
        },
        SegmentProgressInfo {
            index: 1,
            start_byte: 500,
            end_byte: 999,
            downloaded_bytes: 20,
            active: None,
        },
    ]);
    let scope = ReportScope {
        base: 200,
        total_override: 1200,
        owns_task_total: false,
        strict_total: true,
    };
    let tracker = TransferTracker::new();
    let reading = tracker.start(1);
    let (_, live) = sampled_http_runtime("track-pair", 1200, 8, &segments, scope, &tracker);
    assert_eq!(live.active_transfers, Some(1));
    assert_eq!(
        live.segments.iter().map(|s| s.active).collect::<Vec<_>>(),
        vec![None, Some(false), Some(true)]
    );
    assert_eq!(
        live.segments
            .iter()
            .map(|s| (s.start_byte, s.end_byte))
            .collect::<Vec<_>>(),
        vec![(0, 199), (200, 699), (700, 1199)]
    );
    drop(reading);
    let (_, idle) = sampled_http_runtime("track-pair", 1200, 8, &segments, scope, &tracker);
    assert_eq!(idle.active_transfers, Some(0));
    assert_eq!(
        idle.segments.iter().map(|s| s.active).collect::<Vec<_>>(),
        vec![None, Some(false), Some(false)]
    );
    assert_eq!(idle.segments[2].downloaded_bytes, 20);
}

#[test]
fn conn_cap_learning_requires_concurrent_validated_response() {
    use super::GenerationEvidence;

    let evidence = GenerationEvidence::default();
    assert!(
        !evidence.can_learn_conn_cap(true),
        "仅收到 403/429、没有当前成功响应时不得学习域名连接上限"
    );

    {
        let _active = evidence.response_started(0);
        assert!(
            evidence.can_learn_conn_cap(true),
            "拒绝与另一个已验证响应同时存在时才构成连接压力证据"
        );
        assert!(
            !evidence.can_learn_conn_cap(false),
            "非 403/429 错误不得写入连接上限"
        );
    }

    assert!(
        !evidence.can_learn_conn_cap(true),
        "成功响应结束后不能用旧证据污染后续 URL"
    );
}

#[test]
fn content_audit_only_when_version_evidence_is_suspiciously_missing() {
    use super::GenerationEvidence;

    // 无基线、响应也无 validator（hint 无 validator）：无嫌疑依据，不审计。
    assert!(!GenerationEvidence::default().content_audit_warranted("", ""));

    // 探测基线带 ETag，分段 206 全部剥离：审计。
    assert!(GenerationEvidence::default().content_audit_warranted("\"e1\"", ""));

    // 探测基线带 ETag 且有响应回显 ETag：已逐段强比对，不审计。
    let echoed = GenerationEvidence::default();
    echoed.note_response_validators("\"e1\"", "");
    assert!(!echoed.content_audit_warranted("\"e1\"", ""));

    // 基线仅有 Last-Modified：被剥离才审计，回显则不审计。
    assert!(GenerationEvidence::default().content_audit_warranted("", "lm"));
    let lm_echoed = GenerationEvidence::default();
    lm_echoed.note_response_validators("", "lm");
    assert!(!lm_echoed.content_audit_warranted("", "lm"));

    // 被容忍的 Last-Modified 漂移（无 ETag 佐证）：审计；有 ETag 佐证则不审计。
    let drift = GenerationEvidence::default();
    drift.note_response_validators("", "lm");
    drift.note_lm_drift_tolerated();
    assert!(drift.content_audit_warranted("", ""));
    let drift_with_etag = GenerationEvidence::default();
    drift_with_etag.note_response_validators("\"e1\"", "lm");
    drift_with_etag.note_lm_drift_tolerated();
    assert!(!drift_with_etag.content_audit_warranted("\"e1\"", "lm"));
}

#[test]
fn count_domain_conn_policies_skips_stale_and_foreign_versions() {
    use crate::conn_policy::now_unix_secs;
    use crate::segment_coordinator::conn_caps::count_domain_conn_policies;
    let now = now_unix_secs();
    let stale = now.saturating_sub(48 * 3600);
    let raw = format!(
        "v3\nfresh.example\t1\t{now}\t0\t0\nold.example\t1\t{stale}\t0\t0\nhinted.example\t0\t0\t8\t{now}\nbroken\tx\n"
    );
    assert_eq!(count_domain_conn_policies(&raw), 2);
    assert_eq!(count_domain_conn_policies(""), 0);
    assert_eq!(
        count_domain_conn_policies(&format!("v1\nfresh.example\t1\t{now}")),
        0
    );
}

/// 来源累计的采样 / 落库：单直连池不归因；多路径池按在途 + 已回报累计，
/// 峰值单调（在途瞬时回落不抖动）；落库只写增量，重复 flush 不重复计数，
/// 被夺权的旧 spawn 写不进去。
#[tokio::test]
async fn source_bytes_sampling_is_monotonic_and_flushes_only_increments() {
    use crate::cdn::NodePool;
    use crate::cdn::node_pool::LeaseRequest;
    use crate::model::SourceBytes;
    use crate::route::{CandidateSource, RoutePath};
    use crate::segment_coordinator::report::flush_source_bytes;
    use crate::segment_coordinator::report::sample_run_source_bytes;
    use tokio_util::sync::CancellationToken;

    let dir = std::env::temp_dir().join(format!("fluxdown_srcb_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let db = crate::db::Db::open(&dir).await.expect("open db");
    db.insert_task(
        "t",
        "http://example.com/f",
        "f",
        "/tmp",
        1,
        0,
        "",
        "",
        "",
        0,
    )
    .await
    .expect("insert task");
    db.set_segments_epoch("t", 7).await.expect("set epoch");

    let mut segments = BTreeMap::new();
    segments.insert(0, make_seg(0, 0, 9_999, 0, SegState::Active));
    let seg_states = Arc::new(StdMutex::new(build_seg_state_vec(&segments)));
    let set_progress = |bytes: i64| {
        seg_states.lock().unwrap()[0].downloaded_bytes = bytes;
    };
    let base = SourceBytes {
        cdn: 1,
        proxy: 10,
        nic: 100,
    };
    let mut peak = SourceBytes::default();

    // 单直连池：该路径不做来源归因。
    let single = NodePool::single(reqwest::Client::new());
    assert_eq!(
        sample_run_source_bytes(&single, &mut segments, &seg_states, base, &mut peak),
        None
    );

    // 多路径池：槽位 1 = 已有先验的代理路径，实测更快 → 租约落在代理上。
    let manual = RoutePath::Proxy(CandidateSource::ManualFields);
    let pool = NodePool::single(reqwest::Client::new());
    pool.add_paths(
        RoutePath::Direct,
        None,
        vec![(manual, reqwest::Client::new(), Some(1e6))],
    );
    pool.observe_window(&[(0, 1e3), (1, 1e6)]);
    let lease = pool.lease_for(LeaseRequest {
        seg_index: 0,
        start_downloaded: 0,
        bytes: i64::MAX,
        allow_alternates: true,
        cancel: CancellationToken::new(),
    });
    assert_eq!(lease.route(), manual);

    // 在途 800 B 全部走代理；返回值 = 基数 + 本次运行累计。
    set_progress(800);
    let live = sample_run_source_bytes(&pool, &mut segments, &seg_states, base, &mut peak);
    assert_eq!(
        live,
        Some(SourceBytes {
            cdn: 1,
            proxy: 810,
            nic: 100
        })
    );
    let mut flushed = SourceBytes::default();
    flush_source_bytes(&db, "t", 7, peak, &mut flushed).await;
    assert_eq!(flushed.proxy, 800);
    assert_eq!(
        db.load_task_source_bytes("t").await.expect("load").proxy,
        800
    );

    // 在途口径瞬时回落：峰值不回退，落库无新增。
    set_progress(300);
    sample_run_source_bytes(&pool, &mut segments, &seg_states, base, &mut peak);
    assert_eq!(peak.proxy, 800);
    flush_source_bytes(&db, "t", 7, peak, &mut flushed).await;
    assert_eq!(
        db.load_task_source_bytes("t").await.expect("load").proxy,
        800
    );

    // 租约结束回报 1200 B、在途清零后继续增长：只追加 400 B 增量。
    pool.record_transfer(&lease, 1_200);
    drop(lease);
    sample_run_source_bytes(&pool, &mut segments, &seg_states, base, &mut peak);
    assert_eq!(peak.proxy, 1_200);
    flush_source_bytes(&db, "t", 7, peak, &mut flushed).await;
    flush_source_bytes(&db, "t", 7, peak, &mut flushed).await;
    assert_eq!(
        db.load_task_source_bytes("t").await.expect("load"),
        SourceBytes {
            cdn: 0,
            proxy: 1_200,
            nic: 0
        },
        "repeated flush of the same cumulative value must not double count"
    );

    // 被新 spawn 夺权：旧 coordinator 的落库不生效。
    db.set_segments_epoch("t", 8).await.expect("set epoch");
    let mut stale_flushed = SourceBytes::default();
    flush_source_bytes(&db, "t", 7, peak, &mut stale_flushed).await;
    assert_eq!(
        db.load_task_source_bytes("t").await.expect("load").proxy,
        1_200
    );

    drop(db);
    if let Err(error) = std::fs::remove_dir_all(dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%error, "test directory cleanup failed");
    }
}

#[tokio::test]
async fn conn_caps_persist_and_reload_roundtrip() {
    use crate::conn_policy::{ConnPolicyEntry, domain_conn_cap, now_unix_secs};
    use crate::segment_coordinator::conn_caps::CONN_CAP_CONFIG_KEY;
    use crate::segment_coordinator::conn_caps::load_domain_conn_caps;
    use crate::segment_coordinator::conn_caps::serialize_conn_caps;
    let dir = std::env::temp_dir().join(format!("fluxdown_connp_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let db = crate::db::Db::open(&dir).await.expect("open db");

    let fresh_host = "persist-fresh.example.com";
    let stale_host = "persist-stale.example.com";
    let mixed_host = "persist-mixed.example.com";
    // 预清理全局缓存
    if let Ok(mut cache) = conn_cap_cache().lock() {
        cache.remove(fresh_host);
        cache.remove(stale_host);
        cache.remove(mixed_host);
    }

    // 三种条目：全新鲜 / 全过期（25h 前）/ cap 过期但 hint 新鲜
    let now = now_unix_secs();
    let mut map = std::collections::HashMap::new();
    map.insert(
        fresh_host.to_string(),
        ConnPolicyEntry {
            cap: 4,
            cap_ts: now,
            hint: 3,
            hint_ts: now,
        },
    );
    map.insert(
        stale_host.to_string(),
        ConnPolicyEntry {
            cap: 1,
            cap_ts: now - 25 * 3600,
            hint: 8,
            hint_ts: now - 25 * 3600,
        },
    );
    map.insert(
        mixed_host.to_string(),
        ConnPolicyEntry {
            cap: 2,
            cap_ts: now - 25 * 3600,
            hint: 16,
            hint_ts: now,
        },
    );
    db.set_config(CONN_CAP_CONFIG_KEY, &serialize_conn_caps(&map))
        .await
        .expect("set_config");

    load_domain_conn_caps(&db).await;

    let fresh_url = format!("http://{fresh_host}/f");
    assert_eq!(
        domain_conn_cap(&fresh_url),
        Some(4),
        "新鲜 cap 应跨重启恢复"
    );
    assert_eq!(
        domain_conn_hint(&fresh_url),
        Some(3),
        "新鲜 hint 应跨重启恢复（3 < cap=4，钳制不生效）"
    );
    let stale_url = format!("http://{stale_host}/f");
    assert_eq!(
        domain_conn_cap(&stale_url),
        None,
        "全过期条目在加载时应被丢弃"
    );
    assert_eq!(domain_conn_hint(&stale_url), None);
    let mixed_url = format!("http://{mixed_host}/f");
    assert_eq!(domain_conn_cap(&mixed_url), None, "过期 cap 面应被独立丢弃");
    assert_eq!(
        domain_conn_hint(&mixed_url),
        Some(16),
        "hint 面新鲜时应独立于过期 cap 面存活"
    );

    // 清理
    if let Ok(mut cache) = conn_cap_cache().lock() {
        cache.remove(fresh_host);
        cache.remove(stale_host);
        cache.remove(mixed_host);
    }
    drop(db);
    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%error, "test directory cleanup failed");
    }
}

#[tokio::test]
async fn legacy_v2_single_connection_cap_is_ignored_on_engine_start() {
    use crate::conn_policy::{domain_conn_cap, now_unix_secs};
    use crate::segment_coordinator::conn_caps::CONN_CAP_CONFIG_KEY;
    use crate::segment_coordinator::conn_caps::load_domain_conn_caps;

    let dir = std::env::temp_dir().join(format!("fluxdown_connv2_{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let db = crate::db::Db::open(&dir).await.expect("open db");
    let host = format!("legacy-v2-{}.example.com", uuid::Uuid::new_v4());
    let url = format!("https://{host}/signed?token=expired");
    if let Ok(mut cache) = conn_cap_cache().lock() {
        cache.remove(&host);
    }

    db.set_config(
        CONN_CAP_CONFIG_KEY,
        &format!("v2\n{host}\t1\t{}\t0\t0", now_unix_secs()),
    )
    .await
    .expect("seed legacy cap");

    load_domain_conn_caps(&db).await;
    assert_eq!(
        domain_conn_cap(&url),
        None,
        "旧实现由失效签名 URL 写出的 24h 单连接限制不得继续生效"
    );

    if let Ok(mut cache) = conn_cap_cache().lock() {
        cache.remove(&host);
    }
    drop(db);
    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        tracing::warn!(%error, "test directory cleanup failed");
    }
}

#[test]
fn domain_conn_hint_take_higher_and_clamped_by_cap() {
    use crate::conn_policy::domain_conn_cap;
    let url = "http://conn-hint-test.example.com/file";
    let domain = "conn-hint-test.example.com";
    if let Ok(mut cache) = conn_cap_cache().lock() {
        cache.remove(domain);
    }

    assert_eq!(domain_conn_hint(url), None, "记录前不应命中");

    // 取更高合并：8 → 4 不回落 → 16 覆盖
    record_domain_conn_hint(url, 8);
    assert_eq!(domain_conn_hint(url), Some(8));
    record_domain_conn_hint(url, 4);
    assert_eq!(
        domain_conn_hint(url),
        Some(8),
        "更低的 hint 不应覆盖更高观察"
    );
    record_domain_conn_hint(url, 16);
    assert_eq!(domain_conn_hint(url), Some(16));

    // 负面 cap 恒压制正面 hint（读取侧钳制，双面记录均保留）
    record_domain_conn_cap(url, 6);
    assert_eq!(domain_conn_hint(url), Some(6), "hint 必须被未过期 cap 钳制");
    assert_eq!(domain_conn_cap(url), Some(6));

    if let Ok(mut cache) = conn_cap_cache().lock() {
        cache.remove(domain);
    }
}

#[test]
fn conn_policy_faces_expire_independently() {
    use crate::conn_policy::{ConnPolicyEntry, domain_conn_cap, now_unix_secs};
    let url = "http://conn-face-ttl-test.example.com/file";
    let domain = "conn-face-ttl-test.example.com";
    let now = now_unix_secs();
    if let Ok(mut cache) = conn_cap_cache().lock() {
        // cap 已过期（25h 前）、hint 新鲜
        cache.insert(
            domain.to_string(),
            ConnPolicyEntry {
                cap: 2,
                cap_ts: now - 25 * 3600,
                hint: 8,
                hint_ts: now,
            },
        );
    }
    assert_eq!(domain_conn_cap(url), None, "过期 cap 面不可读");
    assert_eq!(
        domain_conn_hint(url),
        Some(8),
        "新鲜 hint 面不受过期 cap 面牵连（且无钳制）"
    );

    if let Ok(mut cache) = conn_cap_cache().lock() {
        cache.remove(domain);
    }
}

#[test]
fn initial_allowed_workers_hint_semantics() {
    use crate::segment_coordinator::ramp::RAMP_INITIAL_WORKERS;
    // 无提示 → 保守起步
    assert_eq!(initial_allowed_workers(16, None), RAMP_INITIAL_WORKERS);
    // 提示直接抬起点，但绝不越过 worker_cap
    assert_eq!(initial_allowed_workers(16, Some(16)), 16);
    assert_eq!(initial_allowed_workers(8, Some(16)), 8);
    // 不高于默认起步的提示不生效（无信息量）
    assert_eq!(initial_allowed_workers(16, Some(1)), RAMP_INITIAL_WORKERS);
    assert_eq!(initial_allowed_workers(16, Some(2)), RAMP_INITIAL_WORKERS);
    // 单连接 cap 恒压制
    assert_eq!(initial_allowed_workers(1, Some(16)), 1);
}

// -----------------------------------------------------------------------
// FileSyncGate（fdatasync 合并闸）
// -----------------------------------------------------------------------

/// 在系统临时目录创建一个内容非空、可读写的临时文件，返回其路径与已打开的
/// `tokio::fs::File` 句柄。调用方负责在测试结束时
/// 关闭文件句柄后显式处理临时文件清理错误。
async fn open_sync_gate_test_file() -> (std::path::PathBuf, tokio::fs::File) {
    let path = std::env::temp_dir().join(format!("fdgate-{}", uuid::Uuid::new_v4()));
    std::fs::write(&path, b"fluxdown-file-sync-gate-test").expect("write temp file content");
    let file = tokio::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&path)
        .await
        .expect("open temp file for FileSyncGate test");
    (path, file)
}

fn std_handle(path: &std::path::Path) -> Arc<std::fs::File> {
    Arc::new(
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .expect("open std handle for FileSyncGate test"),
    )
}

/// 等待一次与 `prev` 不同的后台 fsync 完成，返回其起始时刻（5s 超时即失败）。
async fn wait_background_sync(gate: &FileSyncGate, prev: Option<Instant>) -> Instant {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if let Some(start) = gate.last_completed_start()
            && Some(start) != prev
        {
            return start;
        }
        assert!(Instant::now() < deadline, "后台 fsync 未在 5s 内完成");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

// 合并闸的核心契约：MIN_SYNC_GAP 窗口内的重复 kick 必须是 no-op，绝不重复触发
// 整盘 fdatasync——这正是 BUG-COORD-FSYNC 想避免的「N 段各自整盘刷写」退化。
#[tokio::test]
async fn kick_within_gap_is_noop() {
    let (path, file) = open_sync_gate_test_file().await;
    let handle = std_handle(&path);
    let gate = FileSyncGate::new();

    gate.kick_background(&handle);
    let s1 = wait_background_sync(&gate, None).await;
    gate.kick_background(&handle);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        gate.last_completed_start(),
        Some(s1),
        "MIN_SYNC_GAP 内的第二次 kick 不得发起新的 fdatasync"
    );

    drop((file, handle));
    std::fs::remove_file(&path).expect("test cleanup succeeds");
}

// gap 之外必须真正触发新一轮 fsync：防「数据长期得不到刷新」回归。用真实
// sleep：sync_data 落在真实阻塞线程池，与虚拟时钟交互不可靠。
#[tokio::test]
async fn kick_after_gap_syncs_again() {
    let (path, file) = open_sync_gate_test_file().await;
    let handle = std_handle(&path);
    let gate = FileSyncGate::new();

    gate.kick_background(&handle);
    let s1 = wait_background_sync(&gate, None).await;
    tokio::time::sleep(MIN_SYNC_GAP + Duration::from_millis(100)).await;
    gate.kick_background(&handle);
    let s2 = wait_background_sync(&gate, Some(s1)).await;
    assert!(
        s2 > s1,
        "超过 MIN_SYNC_GAP 后必须发起一次起始更晚的新 fdatasync"
    );

    drop((file, handle));
    std::fs::remove_file(&path).expect("test cleanup succeeds");
}

// 并发突发：16 个 worker 同时 kick 只跑一次 fsync；随后的覆盖式等待复用这次
// 起始晚于其快照的后台 fsync，不再自刷、也不死锁（notify TOCTOU 回归）。
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_kicks_coalesce_and_cover_waiters() {
    let (path, file) = open_sync_gate_test_file().await;
    let handle = std_handle(&path);
    let gate = FileSyncGate::new();
    let snap_t = Instant::now();

    let mut kicks = Vec::new();
    for _ in 0..16 {
        let gate = gate.clone();
        let handle = Arc::clone(&handle);
        kicks.push(tokio::spawn(async move { gate.kick_background(&handle) }));
    }
    for kick in kicks {
        kick.await.expect("kick task must not panic");
    }
    let background = wait_background_sync(&gate, None).await;
    let covering = gate
        .sync_covering(&file, snap_t)
        .await
        .expect("sync_covering");
    assert_eq!(
        covering, background,
        "后台 fsync 起始晚于快照时，覆盖式等待必须直接复用它"
    );

    drop((file, handle));
    std::fs::remove_file(&path).expect("test cleanup succeeds");
}

// -----------------------------------------------------------------------
// FileSyncGate::sync_covering（覆盖式 fdatasync）
// -----------------------------------------------------------------------

/// 返回值恒 ≥ snap_t：多次调用、穿插写入后仍成立。
#[tokio::test]
async fn sync_covering_returns_start_ge_snap_t() {
    use tokio::io::AsyncWriteExt;
    let (path, mut file) = open_sync_gate_test_file().await;
    let gate = FileSyncGate::new();

    for i in 0..3u8 {
        file.write_all(&[i]).await.expect("write");
        file.flush().await.expect("flush");
        let snap_t = std::time::Instant::now();
        let s = gate
            .sync_covering(&file, snap_t)
            .await
            .expect("sync_covering");
        assert!(
            s >= snap_t,
            "覆盖式 fsync 起始时刻必须 ≥ snap_t；s={s:?} snap_t={snap_t:?}"
        );
    }

    drop(file);
    std::fs::remove_file(&path).expect("test cleanup succeeds");
}

/// 新鲜覆盖复用：T0 sync 后以 snap_t < T0 调用返回同一 T0。
#[tokio::test]
async fn sync_covering_reuses_completed_start_when_fresh() {
    let (path, file) = open_sync_gate_test_file().await;
    let gate = FileSyncGate::new();

    let before = std::time::Instant::now();
    let t0 = gate
        .sync_covering(&file, before)
        .await
        .expect("first covering sync");

    // snap_t 取在 T0 之前 → 已有覆盖，必须复用 T0，不触发新 fsync。
    let s = gate
        .sync_covering(&file, before)
        .await
        .expect("reuse covering sync");
    assert_eq!(
        s, t0,
        "snap_t ≤ last_completed_start 时必须复用同一起始时刻"
    );

    drop(file);
    std::fs::remove_file(&path).expect("test cleanup succeeds");
}

/// 过期强制：snap_t > last S 时必产生新 S ≥ snap_t（不受 MIN_SYNC_GAP 阻挡）。
#[tokio::test]
async fn sync_covering_forces_new_sync_ignoring_min_gap() {
    let (path, file) = open_sync_gate_test_file().await;
    let gate = FileSyncGate::new();

    let before = std::time::Instant::now();
    let s1 = gate
        .sync_covering(&file, before)
        .await
        .expect("first covering sync");

    // 仍在 MIN_SYNC_GAP 内；sync_if_stale 会复用，但 covering 必须以更新的
    // snap_t 强制推进。
    let snap_t = std::time::Instant::now();
    assert!(snap_t > s1, "测试前提：snap_t 必须严格晚于 s1");
    let s2 = gate
        .sync_covering(&file, snap_t)
        .await
        .expect("forced covering sync");
    assert!(
        s2 >= snap_t && s2 > s1,
        "snap_t > last S 时必须无视 MIN_SYNC_GAP 产生新的覆盖 fsync；\
             s1={s1:?} s2={s2:?} snap_t={snap_t:?}"
    );

    drop(file);
    std::fs::remove_file(&path).expect("test cleanup succeeds");
}

// -----------------------------------------------------------------------
// hint_uncap_ceiling（hint 解封天花板）
// -----------------------------------------------------------------------

#[test]
fn hint_uncap_ceiling_table() {
    // allow=false → base
    assert_eq!(hint_uncap_ceiling(false, None, Some(16), 16), 16);
    // 负面 cap 存在 → base（含单连接）
    assert_eq!(hint_uncap_ceiling(true, Some(1), Some(16), 16), 16);
    assert_eq!(hint_uncap_ceiling(true, Some(8), Some(16), 16), 16);
    // hint None → base
    assert_eq!(hint_uncap_ceiling(true, None, None, 16), 16);
    // hint=16, base=16 → 32
    assert_eq!(hint_uncap_ceiling(true, None, Some(16), 16), 32);
    // hint=40, base=16 → ×2=80 被 HINT_UNCAP_MAX 钳
    assert_eq!(
        hint_uncap_ceiling(true, None, Some(40), 16),
        HINT_UNCAP_MAX.min(SEGMENT_HARD_CAP as usize)
    );
    // hint=4, base=16 → ×2=8 < base → 保持 16
    assert_eq!(hint_uncap_ceiling(true, None, Some(4), 16), 16);
}

#[test]
fn in_task_uncap_only_on_near_linear_gain_at_cap() {
    use crate::segment_coordinator::ramp::in_task_uncap_ceiling;
    const MB: f64 = 1024.0 * 1024.0;
    let plenty = 1 << 40;
    // 8 → 16 连接吞吐 16 → 31 MB/s（单连接限速）：天花板 16 → 32。
    assert_eq!(
        in_task_uncap_ceiling(true, None, 16, 8, 16, 16.0 * MB, 31.0 * MB, plenty),
        32.min(HINT_UNCAP_MAX)
    );
    // 带宽已饱和：翻倍连接只多 20% → 不解封。
    assert_eq!(
        in_task_uncap_ceiling(true, None, 16, 8, 16, 100.0 * MB, 120.0 * MB, plenty),
        16
    );
    // 还没到天花板 / 用户显式上限 / 负面记录 / 剩余字节喂不饱：都不动。
    assert_eq!(
        in_task_uncap_ceiling(true, None, 16, 4, 8, 8.0 * MB, 16.0 * MB, plenty),
        16
    );
    assert_eq!(
        in_task_uncap_ceiling(false, None, 16, 8, 16, 16.0 * MB, 32.0 * MB, plenty),
        16
    );
    assert_eq!(
        in_task_uncap_ceiling(true, Some(16), 16, 8, 16, 16.0 * MB, 32.0 * MB, plenty),
        16
    );
    assert_eq!(
        in_task_uncap_ceiling(true, None, 16, 8, 16, 16.0 * MB, 32.0 * MB, 32 << 20),
        16
    );
    // 已在平台上限：不再上抬。
    assert_eq!(
        in_task_uncap_ceiling(
            true,
            None,
            HINT_UNCAP_MAX,
            HINT_UNCAP_MAX / 2,
            HINT_UNCAP_MAX,
            16.0 * MB,
            32.0 * MB,
            plenty
        ),
        HINT_UNCAP_MAX
    );
}

// -----------------------------------------------------------------------
// 软冻结试探就绪 / 转移（结构上无域名缓存写入分支）
// -----------------------------------------------------------------------

#[test]
fn soft_probe_ready_guards() {
    let soft = FreezeState::Soft {
        ticks_waited: RAMP_SOFT_PROBE_COOLDOWN_TICKS,
        cooldown: RAMP_SOFT_PROBE_COOLDOWN_TICKS,
        attempts: 0,
    };
    // 健康路径就绪
    assert!(soft_probe_ready(
        soft, false, true, false, false, 0, 8, 8, 16, 0
    ));
    // tail 短路
    assert!(!soft_probe_ready(
        soft, true, true, false, false, 0, 8, 8, 16, 0
    ));
    // Active 不试探
    assert!(!soft_probe_ready(
        FreezeState::Active,
        false,
        true,
        false,
        false,
        0,
        8,
        8,
        16,
        0
    ));
    // Hard 不试探
    assert!(!soft_probe_ready(
        FreezeState::Hard,
        false,
        true,
        false,
        false,
        0,
        8,
        8,
        16,
        0
    ));
    // 冷却未到
    let cooling = FreezeState::Soft {
        ticks_waited: 3,
        cooldown: RAMP_SOFT_PROBE_COOLDOWN_TICKS,
        attempts: 0,
    };
    assert!(!soft_probe_ready(
        cooling, false, true, false, false, 0, 8, 8, 16, 0
    ));
    // 任务预算耗尽
    assert!(!soft_probe_ready(
        soft,
        false,
        true,
        false,
        false,
        0,
        8,
        8,
        16,
        RAMP_SOFT_PROBE_TASK_BUDGET
    ));
    // attempts 已达上限
    let exhausted = FreezeState::Soft {
        ticks_waited: RAMP_SOFT_PROBE_COOLDOWN_TICKS,
        cooldown: RAMP_SOFT_PROBE_COOLDOWN_TICKS,
        attempts: RAMP_SOFT_PROBE_MAX_ATTEMPTS,
    };
    assert!(!soft_probe_ready(
        exhausted, false, true, false, false, 0, 8, 8, 16, 0
    ));
}

/// 噪声谷：一次 Freeze → 冷却后 +1 Improved → 恢复 Active。
/// 转移函数不含写缓存分支——试探失败零域名缓存写入由结构保证。
#[test]
fn soft_probe_noise_valley_recovers() {
    let (s1, rb1) =
        soft_probe_eval_transition(RampVerdict::Freeze, 0, RAMP_SOFT_PROBE_COOLDOWN_TICKS);
    assert!(rb1);
    assert_eq!(
        s1,
        FreezeState::Soft {
            ticks_waited: 0,
            cooldown: RAMP_SOFT_PROBE_COOLDOWN_TICKS * 2,
            attempts: 1,
        }
    );
    let (s2, rb2) =
        soft_probe_eval_transition(RampVerdict::Improved, 1, RAMP_SOFT_PROBE_COOLDOWN_TICKS * 2);
    assert!(!rb2);
    assert_eq!(s2, FreezeState::Active);
}

/// 持续劣化：两次试探 Freeze → Hard。
#[test]
fn soft_probe_two_failures_go_hard() {
    let (s1, _) =
        soft_probe_eval_transition(RampVerdict::Freeze, 0, RAMP_SOFT_PROBE_COOLDOWN_TICKS);
    match s1 {
        FreezeState::Soft {
            attempts, cooldown, ..
        } => {
            let (s2, rb2) = soft_probe_eval_transition(RampVerdict::Freeze, attempts, cooldown);
            assert!(rb2);
            assert_eq!(s2, FreezeState::Hard);
        }
        other => panic!("expected Soft after first freeze, got {other:?}"),
    }
}

/// 试探窗 Collapse → Hard（不写域名缓存，转移函数无副作用）。
#[test]
fn soft_probe_collapse_goes_hard_no_cache() {
    let (s, rb) =
        soft_probe_eval_transition(RampVerdict::Collapse, 0, RAMP_SOFT_PROBE_COOLDOWN_TICKS);
    assert!(rb);
    assert_eq!(s, FreezeState::Hard);
}

/// 任务软试探预算耗尽后 Freeze verdict 直接 Hard。
#[test]
fn freeze_verdict_budget_exhausted_hard() {
    assert_eq!(
        freeze_verdict_next_state(RAMP_SOFT_PROBE_TASK_BUDGET),
        FreezeState::Hard
    );
    assert_eq!(
        freeze_verdict_next_state(0),
        FreezeState::Soft {
            ticks_waited: 0,
            cooldown: RAMP_SOFT_PROBE_COOLDOWN_TICKS,
            attempts: 0,
        }
    );
}
/// Active 在持续劣化后必须先冷却，不能下一 tick 立即 32 → 64 抖回去。
#[test]
fn sustained_shrink_cools_active_before_reexpand() {
    let next = sustained_shrink_next_state(FreezeState::Active, 0);
    assert_eq!(
        next,
        FreezeState::Soft {
            ticks_waited: 0,
            cooldown: RAMP_SOFT_PROBE_COOLDOWN_TICKS,
            attempts: 0,
        }
    );
    assert!(!should_expand(
        !matches!(next, FreezeState::Active),
        false,
        32,
        32,
        64,
        false
    ));
}

/// 冷却期间继续劣化或任务试探预算耗尽时永久停扩，避免连接风暴反复出现。
#[test]
fn sustained_shrink_escalates_unhealthy_or_exhausted_state() {
    let soft = FreezeState::Soft {
        ticks_waited: 0,
        cooldown: RAMP_SOFT_PROBE_COOLDOWN_TICKS,
        attempts: 0,
    };
    assert_eq!(sustained_shrink_next_state(soft, 0), FreezeState::Hard);
    assert_eq!(
        sustained_shrink_next_state(FreezeState::Active, RAMP_SOFT_PROBE_TASK_BUDGET),
        FreezeState::Hard
    );
}

// -----------------------------------------------------------------------
// beneficial_hint_scale
// -----------------------------------------------------------------------

#[test]
fn beneficial_hint_scale_min_convergence() {
    assert_eq!(beneficial_hint_scale(16, 8), 8);
    assert_eq!(beneficial_hint_scale(8, 16), 8);
    assert_eq!(beneficial_hint_scale(12, 12), 12);
    assert_eq!(beneficial_hint_scale(0, 8), 0);
}
