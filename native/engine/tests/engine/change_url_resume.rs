//! A replacement URL must prove that it can continue the existing HTTP checkpoint.
//! Run with `cargo test -p fluxdown_engine --test engine change_url_resume -- --ignored`.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use fluxdown_engine::bt_config::BtConfig;
use fluxdown_engine::proxy_config::ProxyConfig;
use fluxdown_engine::{Engine, EngineConfig, NoopSelection, NoopSink};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const SIZE_A: usize = 2 * 1024 * 1024;
const TEMP_FILE: &str = "file.bin.fdownloading";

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
    for line in lines {
        if let Some((name, value)) = line.split_once(':')
            && name.trim().eq_ignore_ascii_case("range")
        {
            let (s, e) = value.trim().strip_prefix("bytes=")?.split_once('-')?;
            let end = if e.trim().is_empty() {
                None
            } else {
                Some(e.trim().parse().ok()?)
            };
            range = Some((s.trim().parse().ok()?, end));
        }
    }
    Some(Request {
        method,
        path,
        range,
    })
}

/// 按路径分发文件；慢速发送（16 KiB / 20 ms）留出暂停窗口。`zero_starts` 统计
/// 「从字节 0 开始」的数据请求数（用于判定是否从头重下）。
async fn serve(
    mut stream: TcpStream,
    files: Arc<HashMap<String, Arc<Vec<u8>>>>,
    zero_starts: Arc<AtomicUsize>,
) {
    let Some(req) = read_request(&mut stream).await else {
        return;
    };
    let Some(body) = files.get(&req.path) else {
        let _ignored = stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await;
        return;
    };
    let total = body.len();
    let etag = if req.path.contains("edition=new") {
        "\"edition-b\""
    } else {
        "\"edition-a\""
    };
    let common = format!(
        "Accept-Ranges: bytes\r\nETag: {etag}\r\nContent-Type: application/octet-stream\r\nConnection: close"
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
    if start == 0 && chunk.len() > 1 {
        zero_starts.fetch_add(1, Ordering::SeqCst);
    }
    let range_header = if req.range.is_some() {
        format!("Content-Range: bytes {start}-{end}/{total}\r\n")
    } else {
        String::new()
    };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\n{range_header}{common}\r\n\r\n",
        chunk.len()
    );
    if stream.write_all(head.as_bytes()).await.is_err() {
        return;
    }
    let original = req.path.ends_with("X-Amz-Signature=old");
    for (index, piece) in chunk.chunks(16 * 1024).enumerate() {
        if stream.write_all(piece).await.is_err() {
            return;
        }
        if original && index == 23 && chunk.len() > 384 * 1024 {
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

async fn run(name: &str, replacement: &str, segments: i32, expect_verified: bool) {
    let work_dir = std::env::temp_dir().join(format!("fluxdown_cu_{name}_{}", std::process::id()));
    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        assert_eq!(error.kind(), std::io::ErrorKind::NotFound);
    }
    tokio::fs::create_dir_all(&work_dir).await.unwrap();

    let body_a = Arc::new(gen_body(SIZE_A, 1));
    let prefix = body_a[..16].to_vec();
    let mut files = HashMap::new();
    files.insert("/a.bin?X-Amz-Signature=old".to_string(), body_a.clone());
    files.insert("/a.bin?X-Amz-Signature=new".to_string(), body_a.clone());
    files.insert("/b.bin".to_string(), body_a);
    files.insert(
        "/a.bin?edition=new".to_string(),
        Arc::new(gen_body(SIZE_A, 2)),
    );
    let files = Arc::new(files);
    let zero_starts = Arc::new(AtomicUsize::new(0));

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    {
        let files = files.clone();
        let zero_starts = zero_starts.clone();
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                tokio::spawn(serve(stream, files.clone(), zero_starts.clone()));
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
    let mut engine = Engine::new(config, Arc::new(NoopSink), Arc::new(NoopSelection))
        .await
        .expect("engine");
    if let Some(mut rx) = engine.manager.take_progress_rx() {
        tokio::spawn(async move { while rx.recv().await.is_some() {} });
    }
    let mut done_rx = engine.manager.take_done_rx().expect("done receiver");

    // 浏览器扩展捕获：带大小 hint（续传时 manager 以库存大小作 hint 跳过探测）。
    let task_id = engine
        .manager
        .create_task(fluxdown_engine::download_manager::NewTaskSpec {
            url: format!("http://{addr}/a.bin?X-Amz-Signature=old"),
            save_dir: dir.clone(),
            file_name: "file.bin".to_string(),
            segments,
            hint_file_size: SIZE_A as i64,
            ..Default::default()
        })
        .await
        .expect("create_task");

    let partial = work_dir.join(TEMP_FILE);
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
    let done = tokio::time::timeout(Duration::from_secs(10), done_rx.recv())
        .await
        .expect("pause should stop the downloader")
        .expect("done channel open");
    engine.manager.on_task_done(&done).await;
    let checkpoint = tokio::fs::read(work_dir.join(TEMP_FILE)).await.unwrap();
    let before = engine.db.load_task_by_id(&task_id).await.unwrap().unwrap();
    assert!(before.downloaded_bytes > 0);

    engine
        .manager
        .change_task_url(&task_id, &format!("http://{addr}{replacement}"))
        .await
        .expect("change url");
    zero_starts.store(0, Ordering::SeqCst);
    engine.manager.resume_task(&task_id).await;

    let done = tokio::time::timeout(Duration::from_secs(8), done_rx.recv())
        .await
        .expect("resumed download must finish instead of hanging")
        .expect("done channel open");
    engine.manager.on_task_done(&done).await;
    let task = engine.db.load_task_by_id(&task_id).await.unwrap().unwrap();
    assert_eq!(zero_starts.load(Ordering::SeqCst), 0, "must not restart");
    if expect_verified {
        assert_eq!(task.status, 3, "[{name}] {}", task.error_message);
        let output = tokio::fs::read(work_dir.join("file.bin")).await.unwrap();
        assert!(output == gen_body(SIZE_A, 1), "finished bytes differ");
    } else {
        assert_eq!(task.status, 4);
        assert!(
            task.error_message
                .contains("the existing partial file was kept")
        );
        assert_eq!(task.downloaded_bytes, before.downloaded_bytes);
        assert_eq!(
            tokio::fs::read(work_dir.join(TEMP_FILE)).await.unwrap(),
            checkpoint
        );
        assert!(!work_dir.join("file.bin").exists());
    }
    drop(engine);
    if let Err(error) = tokio::fs::remove_dir_all(&work_dir).await {
        eprintln!("cleanup {name}: {error}");
    }
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn switching_to_same_size_different_version_preserves_partial() {
    run("different", "/a.bin?edition=new", 1, false).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn switching_to_a_resigned_link_of_the_same_file_keeps_progress() {
    run("resigned", "/a.bin?X-Amz-Signature=new", 4, true).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn single_stream_resumes_a_resigned_link_from_the_durable_offset() {
    run("single-resigned", "/a.bin?X-Amz-Signature=new", 1, true).await;
}

#[tokio::test(flavor = "current_thread")]
#[ignore = "binds a local port; run with --ignored"]
async fn strong_etag_from_another_resource_does_not_prove_reuse() {
    run("unrelated", "/b.bin", 4, false).await;
}
