use std::path::PathBuf;
use std::time::Duration;

use tokio::io::{AsyncBufReadExt as _, AsyncWriteExt as _, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::time::timeout;

use super::{AAC_CONFIG, HEADER, stream, tag};
use crate::downloader::test_support;
use crate::job::{DownloadParams, ProgressUpdate};
use crate::path_guard::TEMP_EXT;
async fn run(params: DownloadParams, control: &Control) {
    let db = params.db.clone();
    let task_id = params.task_id.clone();
    let progress_tx = params.progress_tx.clone();
    crate::flv_downloader::run(params, control)
        .await
        .commit_standalone(&db, &task_id, &progress_tx)
        .await;
}
use crate::recording::{Control, store::insert_test_task};

const TASK: &str = "flv-test";
const NAME: &str = "live.flv";
const KEY: &str = "hls_resume_flv-test";
const LIMIT: Duration = Duration::from_secs(5);

struct Fixture {
    listener: TcpListener,
    dir: PathBuf,
    db: crate::db::Db,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("FLV fixture cleanup: {error}");
        }
    }
}

impl Fixture {
    async fn new() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let db = crate::db::Db::connect("sqlite::memory:").await.unwrap();
        let dir = std::env::temp_dir().join(format!("flv-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let fixture = Self { listener, dir, db };
        insert_test_task(&fixture.db, TASK, &fixture.temp()).await;
        fixture
    }

    fn temp(&self) -> PathBuf {
        self.dir.join(format!("{NAME}{TEMP_EXT}"))
    }

    async fn params(&self, resume: bool) -> (DownloadParams, mpsc::Receiver<ProgressUpdate>) {
        let url = format!("http://{}/live", self.listener.local_addr().unwrap());
        let mut p = test_support::params_with_interceptor(&url, crate::intercept::noop())
            .await
            .unwrap();
        self.db.update_task_status(TASK, 1, "").await.unwrap();
        p.task_id = TASK.into();
        p.db = self.db.clone();
        p.is_resume = resume;
        p.save_dir = self.dir.to_str().unwrap().into();
        p.file_name = NAME.into();
        p.spec.extra_headers.insert("X-Source".into(), "flv".into());
        p.spec
            .extra_headers
            .insert("Range".into(), "bytes=123-".into());
        let (tx, rx) = mpsc::channel(64);
        p.progress_tx = tx.into();
        (p, rx)
    }

    async fn read_get(listener: &TcpListener, path: &str) -> (TcpStream, String) {
        let (socket, _) = listener.accept().await.unwrap();
        let mut socket = BufReader::new(socket);
        let mut request = String::new();
        while !request.ends_with("\r\n\r\n") {
            assert_ne!(socket.read_line(&mut request).await.unwrap(), 0);
        }
        let request = request.to_ascii_lowercase();
        assert!(request.starts_with(&format!("get {path} http/")));
        assert!(request.contains("\r\nx-source: flv\r\n"));
        assert!(!request.contains("\r\nrange:"));
        (socket.into_inner(), request)
    }

    async fn accept_get(&self) -> TcpStream {
        Self::read_get(&self.listener, "/live").await.0
    }

    async fn serve(&self, body: &[u8], declared: usize) -> TcpStream {
        let mut socket = self.accept_get().await;
        socket
            .write_all(
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {declared}\r\nConnection: close\r\n\r\n"
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        socket.write_all(body).await.unwrap();
        socket
    }

    async fn download(&self, body: &[u8], declared: usize) -> ProgressUpdate {
        let (p, mut rx) = self.params(false).await;
        let control = Control::new(TASK);
        timeout(LIMIT, async {
            tokio::join!(run(p, &control), async {
                drop(self.serve(body, declared).await)
            });
        })
        .await
        .unwrap();
        let mut last = None;
        while let Some(frame) = rx.recv().await {
            last = Some(frame);
        }
        last.unwrap()
    }

    async fn resume_locally(&self, expected_status: i32) {
        let (p, _rx) = self.params(true).await;
        let control = Control::new(TASK);
        tokio::select! {
            _ = self.listener.accept() => panic!("unexpected second FLV GET"),
            result = timeout(LIMIT, run(p, &control)) => result.unwrap(),
        }
        let row = self.db.load_task_by_id(TASK).await.unwrap().unwrap();
        assert_eq!(row.status, expected_status);
    }
}

#[tokio::test]
async fn paused_before_adapter_start_never_reactivates_the_row() {
    let fixture = Fixture::new().await;
    let (p, mut rx) = fixture.params(false).await;
    fixture.db.update_task_status(TASK, 2, "").await.unwrap();
    let control = Control::new(TASK);
    tokio::select! {
        _ = fixture.listener.accept() => panic!("paused source contacted"),
        result = timeout(LIMIT, run(p, &control)) => result.unwrap(),
    }
    assert!(rx.recv().await.is_none());
    assert_eq!(
        fixture
            .db
            .load_task_by_id(TASK)
            .await
            .unwrap()
            .unwrap()
            .status,
        2
    );
    assert!(!fixture.temp().exists());
}

#[tokio::test]
async fn restored_checkpoint_is_a_local_baseline_not_received_traffic() {
    let fixture = Fixture::new().await;
    let prefix = stream();
    let mut body = prefix.clone();
    body.push(9);
    assert_eq!(fixture.download(&body, body.len()).await.status, 4);
    fixture.db.update_task_progress(TASK, 0).await.unwrap();
    let (p, mut rx) = fixture.params(true).await;
    let control = Control::new(TASK);
    tokio::select! {
        _ = fixture.listener.accept() => panic!("local seal sent a GET"),
        result = timeout(LIMIT, run(p, &control)) => result.unwrap(),
    }
    let first = rx.recv().await.unwrap();
    assert_eq!(first.download_baseline, Some(prefix.len() as i64));
    assert_eq!(first.transfer_bytes, Some(0));
    assert_eq!(std::fs::read(fixture.dir.join(NAME)).unwrap(), prefix);
}

#[tokio::test]
async fn redirect_chain_reauthorizes_each_get_without_probing_or_reconnecting() {
    let fixture = Fixture::new().await;
    let relay = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (mut p, mut rx) = fixture.params(false).await;
    p.client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .unwrap();
    p.spec
        .extra_headers
        .insert("Authorization".into(), "Bearer origin-only".into());
    let control = Control::new(TASK);
    let body = stream();
    timeout(LIMIT, async {
        tokio::join!(run(p, &control), async {
            for (from, path, to, next, authorized) in [
                (&fixture.listener, "/live", &relay, "/relay", true),
                (&relay, "/relay", &fixture.listener, "/media", false),
            ] {
                let (mut socket, request) = Fixture::read_get(from, path).await;
                assert_eq!(request.contains("\r\nauthorization:"), authorized);
                let target = to.local_addr().unwrap();
                let response = format!(
                    "HTTP/1.1 302 Found\r\nLocation: http://{target}{next}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            }
            let (mut socket, request) = Fixture::read_get(&fixture.listener, "/media").await;
            assert!(request.contains("\r\nauthorization: bearer origin-only\r\n"));
            let headers = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(headers.as_bytes()).await.unwrap();
            socket.write_all(&body).await.unwrap();
        });
    })
    .await
    .unwrap();
    let mut terminal = Vec::new();
    while let Some(frame) = rx.recv().await {
        if frame.status != 1 {
            terminal.push(frame.status);
        }
    }
    assert_eq!(terminal, [3]);
    assert_eq!(std::fs::read(fixture.dir.join(NAME)).unwrap(), body);
    let row = fixture.db.load_task_by_id(TASK).await.unwrap().unwrap();
    assert_eq!(row.status, 3);
    assert!(fixture.db.get_config(KEY).await.unwrap().is_none());
    assert!(fixture.db.recording_journal(TASK).await.unwrap().is_none());
}

#[tokio::test]
async fn unsupported_redirect_does_not_persist_signed_urls() {
    let fixture = Fixture::new().await;
    let (mut p, mut rx) = fixture.params(false).await;
    p.client = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .unwrap();
    let control = Control::new(TASK);
    timeout(LIMIT, async {
        tokio::join!(run(p, &control), async {
            let mut socket = fixture.accept_get().await;
            socket.write_all(b"HTTP/1.1 302 Found\r\nLocation: ftp://example.invalid/live?token=secret-marker\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await.unwrap();
        });
    }).await.unwrap();
    let row = fixture.db.load_task_by_id(TASK).await.unwrap().unwrap();
    assert_eq!(row.status, 4);
    assert!(!row.error_message.contains("secret-marker"));
    let mut failed = false;
    while let Some(frame) = rx.recv().await {
        assert!(!frame.error_message.contains("secret-marker"));
        failed |= frame.status == 4;
    }
    assert!(failed);
}

#[tokio::test]
async fn natural_eof_does_not_overwrite_existing_artifact() {
    let fixture = Fixture::new().await;
    std::fs::write(fixture.dir.join(NAME), b"original").unwrap();
    let body = stream();
    let frame = fixture.download(&body, body.len()).await;
    assert_eq!(frame.status, 3, "{}", frame.error_message);
    assert_eq!(frame.total_bytes, body.len() as i64);
    assert_eq!(std::fs::read(fixture.dir.join(NAME)).unwrap(), b"original");
    assert_eq!(
        std::fs::read(fixture.dir.join(frame.file_name)).unwrap(),
        body
    );
    assert!(fixture.db.get_config(KEY).await.unwrap().is_none());
    assert!(fixture.db.recording_journal(TASK).await.unwrap().is_none());
}

#[tokio::test]
async fn transport_and_parser_faults_keep_only_complete_prefix_for_local_seal() {
    for fault in 0..3 {
        let fixture = Fixture::new().await;
        let prefix = stream();
        let mut data = prefix.clone();
        let mut tail = tag(8, &[0xaf, 1, 3]);
        if fault == 0 {
            *tail.last_mut().unwrap() ^= 1;
        } else {
            tail.truncate(tail.len() - 1);
        }
        data.extend(tail);
        let frame = fixture
            .download(&data, data.len() + usize::from(fault == 2))
            .await;
        assert_eq!(frame.status, 4);
        assert_eq!(frame.transfer_bytes, Some(data.len() as i64));
        assert_eq!(frame.downloaded_bytes, prefix.len() as i64);
        assert_eq!(std::fs::read(fixture.temp()).unwrap(), prefix);
        assert!(!fixture.dir.join(NAME).exists());
        fixture.resume_locally(3).await;
        assert_eq!(std::fs::read(fixture.dir.join(NAME)).unwrap(), prefix);
    }
}

#[tokio::test]
async fn empty_checkpoint_cannot_restart_or_deliver_configuration_only_stream() {
    let fixture = Fixture::new().await;
    let body = [HEADER, &tag(8, AAC_CONFIG)].concat();
    assert_eq!(fixture.download(&body, body.len()).await.status, 4);
    fixture.resume_locally(4).await;
    assert_eq!(std::fs::metadata(fixture.temp()).unwrap().len(), 0);
    assert!(!fixture.dir.join(NAME).exists());
}

#[tokio::test]
async fn stop_while_waiting_for_partial_tag_settles_only_the_admitted_batch() {
    for save in [true, false] {
        let fixture = Fixture::new().await;
        let (p, mut rx) = fixture.params(false).await;
        let cancel = p.cancel_token.clone();
        let control = Control::new(TASK);
        let mut prefix = stream();
        for _ in 0..24 {
            prefix.extend(tag(8, &[0xaf, 1, 1]));
        }
        let mut body = prefix.clone();
        body.extend_from_slice(&[8, 0, 2]);
        timeout(LIMIT, async {
            tokio::join!(run(p, &control), async {
                let _socket = fixture.serve(&body, body.len() + 100).await;
                loop {
                    let frame = rx.recv().await.unwrap();
                    if frame.transfer_bytes == Some(body.len() as i64)
                        && (save || frame.downloaded_bytes == prefix.len() as i64)
                    {
                        assert_eq!(frame.runtime.unwrap().recording, Some("flv"));
                        break;
                    }
                }
                if save {
                    control.save();
                } else {
                    control.preserve();
                }
                cancel.cancel();
            });
        })
        .await
        .unwrap();
        if !save {
            assert!(!fixture.dir.join(NAME).exists());
            assert_eq!(std::fs::read(fixture.temp()).unwrap(), prefix);
            assert!(
                fixture
                    .db
                    .get_config(KEY)
                    .await
                    .unwrap()
                    .unwrap()
                    .starts_with("1:")
            );
            fixture.resume_locally(3).await;
        }
        assert_eq!(std::fs::read(fixture.dir.join(NAME)).unwrap(), prefix);
    }
}

#[tokio::test]
async fn deleting_while_waiting_for_rate_tokens_does_not_publish_unadmitted_data() {
    let fixture = Fixture::new().await;
    let (mut p, mut rx) = fixture.params(false).await;
    // No refill worker: admission must remain interruptible without a grant.
    p.speed_limiter = crate::speed_limiter::SpeedLimiter::new(1);
    let cancel = p.cancel_token.clone();
    let control = Control::new(TASK);
    let body = stream();
    timeout(LIMIT, async {
        tokio::join!(run(p, &control), async {
            let _socket = fixture.serve(&body, body.len()).await;
            loop {
                let frame = rx.recv().await.unwrap();
                if frame.transfer_bytes == Some(body.len() as i64) {
                    assert_eq!(frame.downloaded_bytes, 0);
                    break;
                }
            }
            control.delete();
            cancel.cancel();
        });
    })
    .await
    .unwrap();
    assert_eq!(std::fs::metadata(fixture.temp()).unwrap().len(), 0);
    assert!(!fixture.dir.join(NAME).exists());
    assert!(fixture.db.recording_journal(TASK).await.unwrap().is_none());
}

#[tokio::test]
async fn lost_watermark_never_reopens_source_or_replaces_the_partial() {
    let fixture = Fixture::new().await;
    let prefix = stream();
    let mut body = prefix.clone();
    body.push(9);
    assert_eq!(fixture.download(&body, body.len()).await.status, 4);
    fixture.db.delete_config(KEY).await.unwrap();
    fixture.resume_locally(4).await;
    assert_eq!(std::fs::read(fixture.temp()).unwrap(), prefix);
    assert!(!fixture.dir.join(NAME).exists());
}

#[tokio::test]
async fn unsupported_requests_do_not_contact_source_or_create_partial() {
    let fixture = Fixture::new().await;
    let (mut p, _rx) = fixture.params(false).await;
    p.spec.method = reqwest::Method::POST;
    let control = Control::new(TASK);
    tokio::select! {
        _ = fixture.listener.accept() => panic!("unsupported FLV source contacted"),
        result = timeout(LIMIT, run(p, &control)) => result.unwrap(),
    }
    assert_eq!(
        fixture
            .db
            .load_task_by_id(TASK)
            .await
            .unwrap()
            .unwrap()
            .status,
        4
    );
    assert!(!fixture.temp().exists());
}
