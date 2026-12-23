#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use base64::Engine as _;
use fluxdown_engine::bt_config::BtConfig;
use fluxdown_engine::download_manager::{
    FileExistsBehavior, NewTaskSpec, TaskDone, TaskDonePhase, progress_reporter,
};
use fluxdown_engine::downloader::ProgressUpdate;
use fluxdown_engine::events::{EngineEvent, EventSink};
use fluxdown_engine::model::{SourceBytes, TaskInfo};
use fluxdown_engine::proxy_config::ProxyConfig;
use fluxdown_engine::task_edit::EditTask;
use fluxdown_engine::{Engine, EngineConfig, NoopSelection, NoopSink};
use sha2::{Digest, Sha256, Sha512};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};

const DATA: &[u8] = b"published artifact contents";
const DIFFERENT: &[u8] = b"changed artifact contents!!";

struct Work(PathBuf);

impl Drop for Work {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("could not remove SHA-256 reuse test directory: {error}");
        }
    }
}

struct Http {
    port: u16,
    requests: Arc<AtomicUsize>,
    task: tokio::task::JoinHandle<()>,
}

impl Http {
    async fn start(bytes: &'static [u8]) -> Self {
        Self::serve(bytes, false, true).await
    }

    async fn serve(bytes: &'static [u8], digest_header: bool, send_body: bool) -> Self {
        Self::serve_before_reply(bytes, digest_header, send_body, || {}).await
    }

    async fn serve_before_reply(
        bytes: &'static [u8],
        digest_header: bool,
        send_body: bool,
        mut before_reply: impl FnMut() + Send + 'static,
    ) -> Self {
        let digest = if digest_header {
            let encoded = base64::engine::general_purpose::STANDARD.encode(Sha256::digest(bytes));
            format!("Content-Digest: sha-256=:{encoded}:\r\n")
        } else {
            String::new()
        };
        Self::responses(digest, send_body, move |_| {
            before_reply();
            (bytes, None)
        })
        .await
    }

    async fn responses(
        headers: String,
        send_body: bool,
        mut reply: impl FnMut(bool) -> (&'static [u8], Option<watch::Receiver<bool>>) + Send + 'static,
    ) -> Self {
        Self::routing(headers, send_body, false, move |_, head| reply(head)).await
    }

    async fn routing(
        headers: String,
        send_body: bool,
        probe_range: bool,
        mut reply: impl FnMut(&str, bool) -> (&'static [u8], Option<watch::Receiver<bool>>)
        + Send
        + 'static,
    ) -> Self {
        let server = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = server.local_addr().unwrap().port();
        let requests = Arc::new(AtomicUsize::new(0));
        let count = requests.clone();
        let task = tokio::spawn(async move {
            while let Ok((mut stream, _)) = server.accept().await {
                count.fetch_add(1, Ordering::Relaxed);
                let mut request = Vec::new();
                let mut buf = [0; 1024];
                while !request.ends_with(b"\r\n\r\n") {
                    match stream.read(&mut buf).await {
                        Ok(0) => break,
                        Ok(n) => request.extend_from_slice(&buf[..n]),
                        Err(error) => {
                            eprintln!("test HTTP read: {error}");
                            break;
                        }
                    }
                }
                let request = String::from_utf8_lossy(&request);
                let head = request.starts_with("HEAD ");
                let Some(target) = request.split_ascii_whitespace().nth(1) else {
                    continue;
                };
                let (bytes, gate) = reply(target, head);
                let probe = probe_range
                    && request
                        .lines()
                        .any(|line| line.eq_ignore_ascii_case("range: bytes=0-0"));
                let (bytes, header) = if probe {
                    (
                        &bytes[..1],
                        format!(
                            "HTTP/1.1 206 Partial Content\r\nContent-Length: 1\r\nContent-Range: bytes 0-0/{}\r\nConnection: close\r\n\r\n",
                            bytes.len()
                        ),
                    )
                } else {
                    (
                        bytes,
                        format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n{headers}Connection: close\r\n\r\n",
                            bytes.len()
                        ),
                    )
                };
                let delayed = gate.is_some();
                let send = async move {
                    if let Err(error) = async {
                        stream.write_all(header.as_bytes()).await?;
                        if send_body && !head {
                            if let Some(mut gate) = gate {
                                let (prefix, suffix) = bytes.split_at(bytes.len() / 2);
                                stream.write_all(prefix).await?;
                                gate.wait_for(|released| *released)
                                    .await
                                    .map_err(std::io::Error::other)?;
                                stream.write_all(suffix).await?;
                            } else {
                                stream.write_all(bytes).await?;
                            }
                        }
                        stream.shutdown().await
                    }
                    .await
                    {
                        eprintln!("test HTTP reply: {error}");
                    }
                };
                if delayed {
                    tokio::spawn(send);
                } else {
                    send.await;
                }
            }
        });
        Self {
            port,
            requests,
            task,
        }
    }

    fn url(&self, name: &str) -> String {
        format!("http://127.0.0.1:{}/{name}", self.port)
    }

    fn requests(&self) -> usize {
        self.requests.load(Ordering::Relaxed)
    }
}

impl Drop for Http {
    fn drop(&mut self) {
        self.task.abort();
    }
}

fn checksum() -> String {
    format!("sha256={:x}", Sha256::digest(DATA))
}

async fn fixture() -> (Work, Engine, mpsc::Receiver<TaskDone>) {
    let (work, engine, done, mut progress) = fixture_with_progress().await;
    tokio::spawn(async move { while progress.recv().await.is_some() {} });
    (work, engine, done)
}

async fn fixture_with_progress() -> (
    Work,
    Engine,
    mpsc::Receiver<TaskDone>,
    mpsc::Receiver<ProgressUpdate>,
) {
    let root =
        std::env::temp_dir().join(format!("fluxdown-content-reuse-{}", uuid::Uuid::new_v4()));
    let work = Work(root);
    for dir in ["default/nested", "history", "requested", "outside", "db"] {
        tokio::fs::create_dir_all(work.0.join(dir)).await.unwrap();
    }
    let mut engine = Engine::new(
        EngineConfig {
            max_concurrent: 1,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: work.0.join("default").to_str().unwrap().to_owned(),
            app_data_dir: work.0.join("db").to_str().unwrap().to_owned(),
            bt_config: BtConfig::default(),
            proxy_config: ProxyConfig::default(),
            user_agent: String::new(),
            data_dir_override: Some(work.0.join("db")),
            database_url: None,
        },
        Arc::new(NoopSink),
        Arc::new(NoopSelection),
    )
    .await
    .unwrap();
    let progress = engine.manager.take_progress_rx().unwrap();
    let done = engine.manager.take_done_rx().unwrap();
    (work, engine, done, progress)
}

struct CompletionSink(mpsc::UnboundedSender<(String, PathBuf)>);

impl EventSink for CompletionSink {
    fn emit(&self, event: EngineEvent) {
        if let EngineEvent::TaskProgress {
            task_id,
            status: 3,
            save_dir,
            file_name,
            ..
        } = event
        {
            // The fixture receiver can close while the reporter drains.
            drop(self.0.send((task_id, Path::new(&save_dir).join(file_name))));
        }
    }
}

async fn fixture_with_completion_events() -> (
    Work,
    Engine,
    mpsc::Receiver<TaskDone>,
    mpsc::UnboundedReceiver<(String, PathBuf)>,
) {
    let (work, engine, done, progress) = fixture_with_progress().await;
    let (events, receiver) = mpsc::unbounded_channel();
    tokio::spawn(progress_reporter(
        progress,
        engine.db.clone(),
        Arc::new(CompletionSink(events)),
    ));
    (work, engine, done, receiver)
}

async fn first_completion_path(
    events: &mut mpsc::UnboundedReceiver<(String, PathBuf)>,
    id: &str,
) -> PathBuf {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let (task_id, path) = events.recv().await.expect("progress reporter stopped");
            if task_id == id {
                return path;
            }
        }
    })
    .await
    .expect("first completion progress event")
}

async fn add(
    engine: &mut Engine,
    http: &Http,
    save_dir: &Path,
    name: &str,
    checksum: String,
    paused: bool,
) -> String {
    engine
        .manager
        .create_task(NewTaskSpec {
            url: http.url(name),
            save_dir: save_dir.to_str().unwrap().to_owned(),
            file_name: name.to_owned(),
            checksum,
            start_paused: paused,
            hint_file_size: DATA.len() as i64,
            segments: 1,
            ..Default::default()
        })
        .await
        .unwrap()
}

async fn terminal(engine: &mut Engine, done: &mut mpsc::Receiver<TaskDone>, id: &str) -> TaskInfo {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let next = done.recv().await.unwrap();
            engine.manager.on_task_done(&next).await;
            if next.task_id == id && matches!(next.phase, TaskDonePhase::Finished) {
                break;
            }
        }
    })
    .await
    .expect("download reached a terminal state");
    engine.db.load_task_by_id(id).await.unwrap().unwrap()
}

async fn completed(engine: &mut Engine, done: &mut mpsc::Receiver<TaskDone>, id: &str) -> TaskInfo {
    let task = terminal(engine, done, id).await;
    assert_eq!(task.status, 3, "{}", task.error_message);
    task
}

fn path(task: &TaskInfo) -> PathBuf {
    Path::new(&task.save_dir).join(&task.file_name)
}

#[cfg(unix)]
async fn gated_mux(engine: &Engine, work: &Work) {
    use std::os::unix::fs::PermissionsExt;

    let ffmpeg = work.0.join("ffmpeg");
    std::fs::write(
        &ffmpeg,
        r#"#!/bin/sh
[ "$1" = "-version" ] && exit 0
: > remux-started
i=0
while [ ! -f remux-release ]; do
    [ "$i" -lt 400 ] || exit 1
    i=$((i + 1))
    sleep 0.02
done
for output do :; done
printf 'remuxed contents' > "$output"
"#,
    )
    .unwrap();
    std::fs::set_permissions(&ffmpeg, std::fs::Permissions::from_mode(0o755)).unwrap();
    engine
        .db
        .set_config("component.ffmpeg.path", ffmpeg.to_str().unwrap())
        .await
        .unwrap();
}

#[cfg(unix)]
async fn wait_for_mux(dir: &Path) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while !dir.join("remux-started").exists() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("download reached remux");
}

#[cfg(all(unix, feature = "plugins"))]
#[tokio::test]
async fn completion_hook_hashes_published_bytes_not_staged_bytes() {
    use fluxdown_engine::file_hash::HashAlgorithm;

    let (work, mut engine, mut done) = fixture().await;
    let target = work.0.join("requested");
    tokio::fs::write(work.0.join("default/history.bin"), DIFFERENT)
        .await
        .unwrap();
    gated_mux(&engine, &work).await;

    let pkg = work.0.join("completion-plugin");
    tokio::fs::create_dir(&pkg).await.unwrap();
    tokio::fs::write(
        pkg.join("manifest.json"),
        r#"{"identity":"test@completed-hash","name":"Completed hash","version":"1.0.0",
            "permissions":["ffmpeg"],"hooks":{"entry":"hooks.js","events":["onDone"]}}"#,
    )
    .await
    .unwrap();
    tokio::fs::write(
        pkg.join("hooks.js"),
        "globalThis.onDone = async () => await flux.ffmpeg.run({ args: ['producer.bin'] });",
    )
    .await
    .unwrap();
    let plugins = engine.manager.plugin_manager().unwrap();
    let identity = plugins.install_from_dir(&pkg).await.unwrap();
    plugins
        .grant_consent(&identity, &["ffmpeg".into()], &[])
        .await
        .unwrap();
    plugins.set_enabled(&identity, true).await.unwrap();

    engine
        .manager
        .set_hash_after_download(Some(HashAlgorithm::Sha256));
    let mut hashes = engine.manager.take_file_hash_rx().unwrap();
    let server = Http::start(DATA).await;
    let id = add(
        &mut engine,
        &server,
        &target,
        "producer.bin",
        String::new(),
        false,
    )
    .await;
    let completion = tokio::time::timeout(Duration::from_secs(5), done.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(completion.task_id, id);
    assert!(matches!(completion.phase, TaskDonePhase::Finished));
    let staged = engine.db.load_task_by_id(&id).await.unwrap().unwrap();
    assert_eq!(
        staged.file_hash,
        checksum(),
        "reuse compared the staged bytes"
    );

    engine.manager.on_task_done(&completion).await;
    wait_for_mux(&target).await;
    let processing = engine.db.load_task_by_id(&id).await.unwrap().unwrap();
    assert!(
        processing.file_hash.is_empty(),
        "the staged hash must not survive into onDone"
    );
    tokio::fs::write(target.join("remux-release"), [])
        .await
        .unwrap();

    let hash = tokio::time::timeout(Duration::from_secs(5), hashes.recv())
        .await
        .unwrap()
        .unwrap();
    let hash = engine.manager.commit_file_hash(hash).await.unwrap();
    let completed = engine.db.load_task_by_id(&id).await.unwrap().unwrap();
    assert_eq!(
        tokio::fs::read(path(&completed)).await.unwrap(),
        b"remuxed contents"
    );
    assert_eq!(
        completed.file_hash,
        format!("sha256={:x}", Sha256::digest(b"remuxed contents"))
    );
    assert_eq!(hash.file_hash, completed.file_hash);
    engine.manager.shutdown().await;
}

#[tokio::test]
async fn default_directory_match_completes_without_request_or_copy() {
    let (work, mut engine, mut done) = fixture().await;
    let server = Http::start(DATA).await;
    let existing = work.0.join("default/nested/original.bin");
    tokio::fs::write(&existing, DATA).await.unwrap();
    let target = work.0.join("requested");
    let aliased = format!(" \tSHA-256 = Sha-256: {:X} \n", Sha256::digest(DATA));
    for (behavior, spec) in [
        (FileExistsBehavior::Rename, checksum()),
        (FileExistsBehavior::Overwrite, aliased),
    ] {
        engine.manager.set_file_exists_behavior(behavior);
        let id = add(&mut engine, &server, &target, "different.bin", spec, false).await;
        let task = completed(&mut engine, &mut done, &id).await;
        assert!(task.duplicate_download);
        assert_eq!(path(&task), existing);
        assert_eq!(task.file_hash, checksum());
        assert_eq!(task.total_bytes, DATA.len() as i64);
        assert_eq!(task.downloaded_bytes, task.total_bytes);
        assert_eq!(server.requests(), 0);
        assert!(!target.join("different.bin").exists());
        engine.manager.delete_task(&id, true).await.unwrap();
        assert_eq!(tokio::fs::read(&existing).await.unwrap(), DATA);
    }
    engine.manager.shutdown().await;
}

#[tokio::test]
async fn case_only_rename_never_overwrites_a_distinct_reused_destination() {
    let (work, mut engine, mut done) = fixture().await;
    let dir = work.0.join("default");
    let old = dir.join("Video.bin");
    let new = dir.join("video.bin");
    tokio::fs::write(&old, DIFFERENT).await.unwrap();
    let server = Http::start(DATA).await;
    let id = add(&mut engine, &server, &dir, "Video.bin", String::new(), true).await;

    if tokio::fs::try_exists(&new).await.unwrap() {
        // A real case change is still allowed where both spellings name the same entry.
        engine.manager.rename_task(&id, "video.bin").await.unwrap();
        assert_eq!(tokio::fs::read(&new).await.unwrap(), DIFFERENT);
        let task = engine.db.load_task_by_id(&id).await.unwrap().unwrap();
        assert_eq!(task.file_name, "video.bin");
    } else {
        tokio::fs::write(&new, DATA).await.unwrap();
        let reused = add(
            &mut engine,
            &server,
            &work.0.join("requested"),
            "copy.bin",
            checksum(),
            false,
        )
        .await;
        let link = completed(&mut engine, &mut done, &reused).await;
        assert!(link.duplicate_download);
        assert_eq!(path(&link), new);

        assert_eq!(
            engine.manager.rename_task(&id, "video.bin").await,
            Err("target-exists".into())
        );
        assert_eq!(tokio::fs::read(&old).await.unwrap(), DIFFERENT);
        assert_eq!(tokio::fs::read(path(&link)).await.unwrap(), DATA);
    }
    engine.manager.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn resumed_hls_intermediate_cannot_be_reused_during_remux() {
    let (work, mut engine, mut done) = fixture().await;
    engine.manager.set_max_concurrent(2).await;
    let dir = work.0.join("default");
    let intermediate = dir.join("clip.ts");
    gated_mux(&engine, &work).await;

    let playlist =
        Http::start(b"#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXTINF:1,\nsegment.ts\n#EXT-X-ENDLIST\n")
            .await;
    let recording = engine
        .manager
        .create_task(NewTaskSpec {
            url: playlist.url("clip.m3u8"),
            save_dir: dir.to_str().unwrap().to_owned(),
            file_name: "clip.ts".into(),
            start_paused: true,
            ..Default::default()
        })
        .await
        .unwrap();
    tokio::fs::write(dir.join("clip.ts.fdownloading"), DATA)
        .await
        .unwrap();
    engine
        .db
        .set_config(
            &format!("hls_resume_{recording}"),
            &format!("1:{}:0", DATA.len()),
        )
        .await
        .unwrap();
    engine.manager.resume_task(&recording).await;
    wait_for_mux(&dir).await;
    assert_eq!(tokio::fs::read(&intermediate).await.unwrap(), DATA);

    let server = Http::start(DATA).await;
    let requested = work.0.join("requested");
    let incoming = add(
        &mut engine,
        &server,
        &requested,
        "incoming.bin",
        checksum(),
        false,
    )
    .await;
    let downloaded = completed(&mut engine, &mut done, &incoming).await;

    let stable = dir.join("stable.bin");
    tokio::fs::write(&stable, DIFFERENT).await.unwrap();
    let stable_server = Http::start(DIFFERENT).await;
    let matching = add(
        &mut engine,
        &stable_server,
        &requested,
        "matching.bin",
        format!("sha256={:x}", Sha256::digest(DIFFERENT)),
        false,
    )
    .await;
    let reused = completed(&mut engine, &mut done, &matching).await;
    assert!(reused.duplicate_download);
    assert_eq!(path(&reused), stable);

    tokio::fs::write(dir.join("remux-release"), [])
        .await
        .unwrap();
    let remuxed = completed(&mut engine, &mut done, &recording).await;
    assert_eq!(path(&remuxed), dir.join("clip.mp4"));
    assert!(!intermediate.exists());
    assert!(!downloaded.duplicate_download);
    assert_eq!(path(&downloaded), requested.join("incoming.bin"));
    assert_eq!(tokio::fs::read(path(&downloaded)).await.unwrap(), DATA);
    engine.manager.shutdown().await;
}

#[tokio::test]
async fn checksum_skip_verifies_the_same_name_in_a_custom_destination() {
    let (work, mut engine, mut done) = fixture().await;
    let server = Http::start(DATA).await;
    let target = work.0.join("requested");
    let existing = target.join("incoming.bin");
    tokio::fs::write(&existing, DATA).await.unwrap();
    engine
        .manager
        .set_file_exists_behavior(FileExistsBehavior::Skip);

    let id = add(
        &mut engine,
        &server,
        &target,
        "incoming.bin",
        checksum(),
        false,
    )
    .await;
    let task = completed(&mut engine, &mut done, &id).await;
    assert_eq!(server.requests(), 0);
    assert_eq!(path(&task), existing);
    assert_eq!(task.file_hash, checksum());

    engine
        .manager
        .set_file_exists_behavior(FileExistsBehavior::Overwrite);
    let replacement = Http::start(DIFFERENT).await;
    let replace_id = add(
        &mut engine,
        &replacement,
        &target,
        "incoming.bin",
        String::new(),
        false,
    )
    .await;
    let output = completed(&mut engine, &mut done, &replace_id).await;
    assert_ne!(
        path(&output),
        existing,
        "overwrite must not mutate the verified adoption"
    );
    assert_eq!(tokio::fs::read(path(&output)).await.unwrap(), DIFFERENT);
    engine.manager.delete_task(&id, true).await.unwrap();
    assert_eq!(tokio::fs::read(existing).await.unwrap(), DATA);
    engine.manager.shutdown().await;
}

#[tokio::test]
async fn indexed_reuse_survives_a_different_display_hash_but_not_a_file_replacement() {
    let (work, mut engine, mut done) = fixture().await;
    let server = Http::start(DATA).await;
    let existing = work.0.join("default/nested/original.bin");
    tokio::fs::write(&existing, DATA).await.unwrap();
    let target = work.0.join("requested");
    let first = add(
        &mut engine,
        &server,
        &target,
        "first.bin",
        checksum(),
        false,
    )
    .await;
    let adopted = completed(&mut engine, &mut done, &first).await;
    assert_eq!(path(&adopted), existing);
    assert_eq!(server.requests(), 0);

    // With neither a matching display hash nor a size hint, only the verified
    // index can find this output before a request supplies the file size.
    let display = format!("sha512={:x}", Sha512::digest(DATA));
    engine
        .db
        .set_task_file_hash(&first, &display)
        .await
        .unwrap();
    let spec = |name: &str| NewTaskSpec {
        url: server.url(name),
        save_dir: target.to_str().unwrap().to_owned(),
        file_name: name.to_owned(),
        checksum: checksum(),
        hint_file_size: -1,
        segments: 1,
        ..Default::default()
    };
    let second = engine
        .manager
        .create_task(spec("second.bin"))
        .await
        .unwrap();
    let indexed = completed(&mut engine, &mut done, &second).await;
    assert!(indexed.duplicate_download);
    assert_eq!(path(&indexed), existing);
    assert_eq!(server.requests(), 0);
    engine
        .db
        .set_task_file_hash(&second, &display)
        .await
        .unwrap();

    let third = engine.manager.create_task(spec("third.bin")).await.unwrap();
    let pending = tokio::time::timeout(Duration::from_secs(5), done.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(pending.task_id, third);
    assert!(matches!(pending.phase, TaskDonePhase::ReuseCandidate(_)));
    assert_eq!(server.requests(), 0);
    tokio::fs::rename(&existing, work.0.join("outside/old.bin"))
        .await
        .unwrap();
    tokio::fs::write(&existing, DIFFERENT).await.unwrap();
    engine.manager.on_task_done(&pending).await;
    let fresh = completed(&mut engine, &mut done, &third).await;
    assert!(!fresh.duplicate_download);
    assert_eq!(path(&fresh), target.join("third.bin"));
    assert_eq!(tokio::fs::read(path(&fresh)).await.unwrap(), DATA);
    assert_eq!(tokio::fs::read(&existing).await.unwrap(), DIFFERENT);
    assert!(server.requests() > 0);
    engine.manager.shutdown().await;
}

#[tokio::test]
async fn checksum_without_size_uses_response_length_before_reading_body() {
    let (work, mut engine, mut done) = fixture().await;
    let server = Http::serve(DATA, false, false).await;
    let existing = work.0.join("default/nested/original.bin");
    tokio::fs::write(&existing, DATA).await.unwrap();
    let target = work.0.join("requested");
    let id = engine
        .manager
        .create_task(NewTaskSpec {
            url: server.url("incoming.bin"),
            save_dir: target.to_str().unwrap().to_owned(),
            file_name: "incoming.bin".to_owned(),
            checksum: checksum(),
            hint_file_size: -1,
            segments: 1,
            ..Default::default()
        })
        .await
        .unwrap();
    let task = completed(&mut engine, &mut done, &id).await;
    assert!(task.duplicate_download);
    assert_eq!(path(&task), existing);
    assert_eq!(server.requests(), 1);
    assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
    engine.manager.shutdown().await;
}

#[tokio::test]
async fn history_match_protects_the_source_from_edit_delete_and_restart() {
    let (work, mut engine, mut done) = fixture().await;
    let server = Http::start(DATA).await;
    let history = work.0.join("history");
    let target = work.0.join("requested");
    let owner = add(
        &mut engine,
        &server,
        &history,
        "archived.bin",
        String::new(),
        true,
    )
    .await;
    let original = history.join("archived.bin");
    tokio::fs::write(&original, DATA).await.unwrap();
    engine.db.update_task_status(&owner, 3, "").await.unwrap();
    let id = add(&mut engine, &server, &target, "new.bin", checksum(), false).await;
    let task = completed(&mut engine, &mut done, &id).await;
    assert_eq!(path(&task), original);
    assert_eq!(server.requests(), 0);

    for task_id in [&owner, &id] {
        assert!(engine.manager.clear_task_file(task_id).await.is_err());
        assert!(
            matches!(engine.manager.rename_task(task_id, "renamed.bin").await, Err(error) if error == "shared-source-file")
        );
        let snapshot = fluxdown_engine::task_edit::snapshot(&engine.db, task_id)
            .await
            .unwrap();
        assert!(matches!(engine.manager.begin_task_edit(EditTask {
            task_id: task_id.clone(),
            expected_revision: snapshot.revision,
            save_dir: Some(target.to_str().unwrap().to_owned()),
            ..Default::default()
        }).await, Err(error) if error == "shared-source-file"));
    }
    for batch in [false, true] {
        let second_owner = add(
            &mut engine,
            &server,
            &history,
            "archived.bin",
            String::new(),
            true,
        )
        .await;
        engine
            .db
            .update_task_status(&second_owner, 3, "")
            .await
            .unwrap();
        if batch {
            assert_eq!(
                engine
                    .manager
                    .delete_tasks_batch(&[second_owner], true)
                    .await
                    .unwrap()
                    .deleted,
                1
            );
        } else {
            engine
                .manager
                .delete_task(&second_owner, true)
                .await
                .unwrap();
        }
        assert_eq!(tokio::fs::read(&original).await.unwrap(), DATA);
    }
    // Explicit downloading again must not attach to the same file even when overwrite is enabled.
    engine
        .manager
        .set_file_exists_behavior(FileExistsBehavior::Overwrite);
    assert!(
        engine
            .manager
            .try_restart_missing_task_file(&owner)
            .await
            .unwrap()
    );
    let downloaded = completed(&mut engine, &mut done, &owner).await;
    assert!(!downloaded.duplicate_download);
    assert_ne!(path(&downloaded), original);
    assert!(server.requests() > 0);
    assert_eq!(tokio::fs::read(&original).await.unwrap(), DATA);

    let changed_server = Http::start(DIFFERENT).await;
    let other = add(
        &mut engine,
        &changed_server,
        &history,
        "archived.bin",
        String::new(),
        false,
    )
    .await;
    let overwritten = completed(&mut engine, &mut done, &other).await;
    assert_ne!(path(&overwritten), original);
    assert!(!overwritten.duplicate_download);
    assert_eq!(
        tokio::fs::read(path(&overwritten)).await.unwrap(),
        DIFFERENT
    );
    assert_eq!(tokio::fs::read(&original).await.unwrap(), DATA);

    // The physical file belongs to neither task after the original task re-downloaded.
    let deleted = engine
        .manager
        .delete_tasks_batch(&[id], true)
        .await
        .unwrap();
    assert_eq!(deleted.deleted, 1);
    assert_eq!(tokio::fs::read(original).await.unwrap(), DATA);
    engine.manager.shutdown().await;
}

#[tokio::test]
async fn deleting_owner_and_all_reuse_tasks_removes_shared_file() {
    let (work, mut engine, mut done) = fixture().await;
    let server = Http::start(DATA).await;
    let history = work.0.join("history");
    let owner = add(
        &mut engine,
        &server,
        &history,
        "shared.bin",
        String::new(),
        true,
    )
    .await;
    let original = history.join("shared.bin");
    tokio::fs::write(&original, DATA).await.unwrap();
    engine.db.update_task_status(&owner, 3, "").await.unwrap();
    let target = work.0.join("requested");
    let first = add(
        &mut engine,
        &server,
        &target,
        "first.bin",
        checksum(),
        false,
    )
    .await;
    assert_eq!(
        path(&completed(&mut engine, &mut done, &first).await),
        original
    );
    let second = add(
        &mut engine,
        &server,
        &target,
        "second.bin",
        checksum(),
        false,
    )
    .await;
    assert_eq!(
        path(&completed(&mut engine, &mut done, &second).await),
        original
    );

    let deleted = engine
        .manager
        .delete_tasks_batch(&[first, owner, second], true)
        .await
        .unwrap();
    assert_eq!(deleted.deleted, 3);
    assert!(
        !original.exists(),
        "all references were selected for file deletion"
    );
    engine.manager.shutdown().await;
}

#[tokio::test]
async fn out_of_scope_or_same_size_changed_bytes_are_not_reused() {
    let (work, mut engine, mut done) = fixture().await;
    assert_eq!(DIFFERENT.len(), DATA.len());
    let server = Http::start(DATA).await;
    let target = work.0.join("requested");
    let changed = work.0.join("history");
    let owner = add(
        &mut engine,
        &server,
        &changed,
        "old.bin",
        String::new(),
        true,
    )
    .await;
    let wrong = vec![b'x'; DATA.len()];
    tokio::fs::write(changed.join("old.bin"), &wrong)
        .await
        .unwrap();
    engine.db.update_task_status(&owner, 3, "").await.unwrap();
    engine
        .db
        .set_task_file_hash(&owner, &checksum())
        .await
        .unwrap();
    tokio::fs::write(work.0.join("outside/duplicate.bin"), DATA)
        .await
        .unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(work.0.join("outside"), work.0.join("default/outside")).unwrap();
    // Even the caller's chosen save directory is out of scope without a completed record there.
    tokio::fs::write(target.join("incoming.bin"), &wrong)
        .await
        .unwrap();
    tokio::fs::write(target.join("untracked.bin"), DATA)
        .await
        .unwrap();
    engine
        .manager
        .set_file_exists_behavior(FileExistsBehavior::Skip);
    let id = add(
        &mut engine,
        &server,
        &target,
        "incoming.bin",
        checksum(),
        false,
    )
    .await;
    let downloaded = completed(&mut engine, &mut done, &id).await;
    assert!(!downloaded.duplicate_download);
    assert_ne!(path(&downloaded), target.join("incoming.bin"));
    assert_eq!(tokio::fs::read(path(&downloaded)).await.unwrap(), DATA);
    assert_eq!(
        tokio::fs::read(target.join("incoming.bin")).await.unwrap(),
        wrong
    );
    let before = server.requests();
    assert!(before > 0);

    let changed_server = Http::start(DIFFERENT).await;
    let plain = add(
        &mut engine,
        &changed_server,
        &target,
        "unchecked.bin",
        String::new(),
        false,
    )
    .await;
    let plain = completed(&mut engine, &mut done, &plain).await;
    assert_eq!(path(&plain), target.join("unchecked.bin"));
    assert!(!plain.duplicate_download);
    assert_eq!(tokio::fs::read(path(&plain)).await.unwrap(), DIFFERENT);
    assert!(changed_server.requests() > 0);
    engine.manager.shutdown().await;
}

#[tokio::test]
async fn recorded_artifact_outside_default_directory_is_reused_and_kept() {
    let (work, mut engine, mut done, mut events) = fixture_with_completion_events().await;
    let server = Http::start(DATA).await;
    let history = work.0.join("history");
    let original = history.join("transcoded.bin");
    let owner = add(
        &mut engine,
        &server,
        &history,
        "primary.bin",
        String::new(),
        true,
    )
    .await;
    tokio::fs::write(&original, DATA).await.unwrap();
    engine
        .db
        .add_task_artifact(&owner, "transcoded.bin")
        .await
        .unwrap();
    engine.db.update_task_status(&owner, 3, "").await.unwrap();
    let id = add(
        &mut engine,
        &server,
        &work.0.join("requested"),
        "new.bin",
        checksum(),
        false,
    )
    .await;
    let task = completed(&mut engine, &mut done, &id).await;
    assert_eq!(path(&task), original);
    assert_eq!(first_completion_path(&mut events, &id).await, original);
    assert_eq!(server.requests(), 0);
    assert_eq!(
        engine
            .manager
            .delete_tasks_batch(&[owner], true)
            .await
            .unwrap()
            .deleted,
        1
    );
    assert_eq!(tokio::fs::read(original).await.unwrap(), DATA);
    engine.manager.shutdown().await;
}

#[tokio::test]
async fn complete_response_digest_reuses_without_reading_body() {
    let (work, mut engine, mut done, mut events) = fixture_with_completion_events().await;
    // This origin deliberately supplies headers only. Attempting to download
    // the body instead of recognizing the digest would fail with a short read.
    let server = Http::serve(DATA, true, false).await;
    let existing = work.0.join("default/nested/header-match.bin");
    tokio::fs::write(&existing, DATA).await.unwrap();
    let target = work.0.join("requested");
    let id = add(
        &mut engine,
        &server,
        &target,
        "incoming.bin",
        String::new(),
        false,
    )
    .await;
    let task = completed(&mut engine, &mut done, &id).await;
    assert!(task.duplicate_download);
    assert_eq!(path(&task), existing);
    assert_eq!(first_completion_path(&mut events, &id).await, existing);
    assert_eq!(task.file_hash, checksum());
    assert_eq!(server.requests(), 1);
    assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
    assert!(engine.db.load_segments(&id).await.unwrap().is_empty());
    engine.manager.shutdown().await;
}

#[tokio::test]
async fn segmented_size_hint_does_not_reuse_an_unexpected_html_response() {
    static LOGIN_PAGE: [u8; 2 * 1024 * 1024] = [b' '; 2 * 1024 * 1024];
    let (work, mut engine, mut done) = fixture().await;
    let existing = work.0.join("default/nested/cached-page.bin");
    tokio::fs::write(&existing, LOGIN_PAGE.as_slice())
        .await
        .unwrap();
    let encoded =
        base64::engine::general_purpose::STANDARD.encode(Sha256::digest(LOGIN_PAGE.as_slice()));
    let server = Http::responses(
        format!("Content-Type: text/html\r\nContent-Digest: sha-256=:{encoded}:\r\n"),
        false,
        |_| (LOGIN_PAGE.as_slice(), None),
    )
    .await;
    let target = work.0.join("requested").join("incoming.bin");
    let id = engine
        .manager
        .create_task(NewTaskSpec {
            url: server.url("incoming.bin"),
            save_dir: work.0.join("requested").to_str().unwrap().to_owned(),
            file_name: "incoming.bin".into(),
            hint_file_size: LOGIN_PAGE.len() as i64,
            segments: 4,
            ..Default::default()
        })
        .await
        .unwrap();
    let next = tokio::time::timeout(Duration::from_secs(10), done.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(next.task_id, id);
    assert!(matches!(&next.phase, TaskDonePhase::Finished));
    engine.manager.on_task_done(&next).await;
    let task = engine.db.load_task_by_id(&id).await.unwrap().unwrap();
    assert_eq!(task.status, 4);
    assert!(
        task.error_message.contains("server returned HTML page"),
        "{}",
        task.error_message
    );
    assert!(!target.exists());
    engine.manager.shutdown().await;
}

#[tokio::test]
async fn pre_body_reuse_preserves_a_foreign_partial_created_during_the_request() {
    static PAYLOAD: [u8; 2 * 1024 * 1024] = [42; 2 * 1024 * 1024];
    let (work, mut engine, mut done) = fixture().await;
    let existing = work.0.join("default/nested/header-match.bin");
    tokio::fs::write(&existing, &PAYLOAD).await.unwrap();
    let target = work.0.join("requested");
    for segments in [1, 4] {
        let name = format!("incoming-{segments}.bin");
        let partial = target.join(format!("{name}.fdownloading"));
        let foreign_path = partial.clone();
        let server = Http::serve_before_reply(&PAYLOAD, true, false, move || {
            if segments > 1 {
                std::fs::remove_file(&foreign_path).expect("replace the worker's preallocation");
            } else {
                assert!(
                    !foreign_path.exists(),
                    "single stream has not claimed a file"
                );
            }
            std::fs::write(&foreign_path, b"foreign partial").expect("create foreign stage");
        })
        .await;
        let id = engine
            .manager
            .create_task(NewTaskSpec {
                url: server.url(&name),
                save_dir: target.to_str().unwrap().to_owned(),
                file_name: name,
                hint_file_size: PAYLOAD.len() as i64,
                segments,
                ..Default::default()
            })
            .await
            .unwrap();
        let task = completed(&mut engine, &mut done, &id).await;
        assert!(task.duplicate_download);
        assert_eq!(path(&task), existing);
        assert_eq!(server.requests(), 1);
        assert_eq!(tokio::fs::read(partial).await.unwrap(), b"foreign partial");
    }
    engine.manager.shutdown().await;
}

#[tokio::test]
async fn segmented_first_response_reuses_without_reading_body_or_leaving_preallocation() {
    static PAYLOAD: [u8; 2 * 1024 * 1024] = [42; 2 * 1024 * 1024];
    let (work, mut engine, mut done, mut events) = fixture_with_completion_events().await;
    let server = Http::serve(&PAYLOAD, true, false).await;
    let existing = work.0.join("default/nested/header-match.bin");
    tokio::fs::write(&existing, &PAYLOAD).await.unwrap();
    let target = work.0.join("requested");
    let id = engine
        .manager
        .create_task(NewTaskSpec {
            url: server.url("incoming.bin"),
            save_dir: target.to_str().unwrap().to_owned(),
            file_name: "incoming.bin".to_owned(),
            hint_file_size: PAYLOAD.len() as i64,
            segments: 4,
            ..Default::default()
        })
        .await
        .unwrap();
    let candidate = tokio::time::timeout(Duration::from_secs(10), done.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(candidate.task_id, id);
    assert!(matches!(&candidate.phase, TaskDonePhase::ReuseCandidate(_)));
    let source_bytes = SourceBytes {
        cdn: 10,
        proxy: 20,
        nic: 30,
    };
    engine
        .db
        .add_task_source_bytes(&id, candidate.generation as i64, source_bytes)
        .await
        .unwrap();
    engine.manager.on_task_done(&candidate).await;
    let task = completed(&mut engine, &mut done, &id).await;
    assert!(task.duplicate_download);
    assert_eq!(task.downloaded_bytes, PAYLOAD.len() as i64);
    assert_eq!(
        engine.db.load_task_source_bytes(&id).await.unwrap(),
        source_bytes
    );
    assert_eq!(path(&task), existing);
    assert_eq!(first_completion_path(&mut events, &id).await, existing);
    assert_eq!(server.requests(), 1);
    assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
    assert!(engine.db.load_segments(&id).await.unwrap().is_empty());
    engine.manager.shutdown().await;
}

#[tokio::test]
async fn no_header_hashes_staged_bytes_and_discards_only_the_duplicate() {
    let (work, mut engine, mut done, mut events) = fixture_with_completion_events().await;
    let server = Http::start(DATA).await;
    let history = work.0.join("history");
    let owner = add(
        &mut engine,
        &server,
        &history,
        "history.bin",
        String::new(),
        false,
    )
    .await;
    let original = completed(&mut engine, &mut done, &owner).await;
    assert!(!original.duplicate_download);
    assert!(original.file_hash.is_empty());
    let target = work.0.join("requested");
    let before = server.requests();
    let id = add(
        &mut engine,
        &server,
        &target,
        "incoming.bin",
        String::new(),
        false,
    )
    .await;
    let reused = completed(&mut engine, &mut done, &id).await;
    assert!(reused.duplicate_download);
    assert_eq!(reused.downloaded_bytes, DATA.len() as i64);
    assert_eq!(path(&reused), path(&original));
    assert_eq!(
        first_completion_path(&mut events, &id).await,
        path(&original)
    );
    assert_eq!(server.requests() - before, 1);
    assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
    assert!(engine.db.load_segments(&id).await.unwrap().is_empty());

    assert!(
        engine
            .manager
            .try_restart_missing_task_file(&id)
            .await
            .unwrap()
    );
    let redownloaded = completed(&mut engine, &mut done, &id).await;
    assert!(!redownloaded.duplicate_download);
    assert_ne!(path(&redownloaded), path(&original));
    assert_eq!(tokio::fs::read(path(&original)).await.unwrap(), DATA);
    assert_eq!(tokio::fs::read(path(&redownloaded)).await.unwrap(), DATA);
    engine.manager.shutdown().await;
}

#[tokio::test]
async fn staged_reuse_preserves_verified_sha512_checksum() {
    let (work, mut engine, mut done) = fixture().await;
    let server = Http::start(DATA).await;
    let default_dir = work.0.join("default");
    tokio::fs::write(default_dir.join("original.bin"), DATA)
        .await
        .unwrap();
    let target = work.0.join("requested");
    let checksum = format!("sha512={:x}", Sha512::digest(DATA));
    let id = add(
        &mut engine,
        &server,
        &target,
        "incoming.bin",
        checksum.clone(),
        false,
    )
    .await;
    let task = completed(&mut engine, &mut done, &id).await;
    assert!(task.duplicate_download);
    assert_eq!(path(&task), default_dir.join("original.bin"));
    assert_eq!(task.checksum, checksum);
    assert_eq!(task.file_hash, checksum);
    assert!(!target.join("incoming.bin").exists());
    engine.manager.shutdown().await;
}

#[tokio::test]
async fn redownloading_the_last_duplicate_cannot_overwrite_the_original() {
    redownload_last_duplicate(false).await;
}

#[tokio::test]
async fn failed_redownload_of_the_last_duplicate_preserves_the_original() {
    redownload_last_duplicate(true).await;
}

async fn redownload_last_duplicate(checksum_must_fail: bool) {
    use std::sync::atomic::AtomicBool;

    let (work, mut engine, mut done) = fixture().await;
    let changed = Arc::new(AtomicBool::new(false));
    let switch = Arc::clone(&changed);
    let server = Http::responses(String::new(), true, move |_| {
        (
            if switch.load(Ordering::Relaxed) {
                DIFFERENT
            } else {
                DATA
            },
            None,
        )
    })
    .await;
    let dir = work.0.join("default");
    let original = dir.join("original.bin");
    tokio::fs::write(&original, DATA).await.unwrap();
    let owner = add(
        &mut engine,
        &server,
        &dir,
        "original.bin",
        String::new(),
        true,
    )
    .await;
    engine.db.update_task_status(&owner, 3, "").await.unwrap();
    let duplicate = add(
        &mut engine,
        &server,
        &dir,
        "duplicate.bin",
        if checksum_must_fail {
            checksum()
        } else {
            String::new()
        },
        false,
    )
    .await;
    let task = completed(&mut engine, &mut done, &duplicate).await;
    assert!(task.duplicate_download);
    assert_eq!(path(&task), original);

    changed.store(true, Ordering::Relaxed);
    engine.manager.set_max_auto_retries(0);
    engine
        .manager
        .set_file_exists_behavior(FileExistsBehavior::Overwrite);
    assert!(
        engine
            .manager
            .try_restart_missing_task_file(&duplicate)
            .await
            .unwrap()
    );
    let copy = terminal(&mut engine, &mut done, &duplicate).await;
    assert!(!copy.duplicate_download);
    assert_ne!(path(&copy), original);
    assert_eq!(tokio::fs::read(&original).await.unwrap(), DATA);
    let owner = engine.db.load_task_by_id(&owner).await.unwrap().unwrap();
    assert_eq!(owner.status, 3);
    assert_eq!(path(&owner), original);
    if checksum_must_fail {
        assert_eq!(copy.status, 4, "{}", copy.error_message);
        assert!(
            copy.error_message.contains("checksum"),
            "{}",
            copy.error_message
        );
        assert!(!path(&copy).exists());
    } else {
        assert_eq!(copy.status, 3, "{}", copy.error_message);
        assert_eq!(tokio::fs::read(path(&copy)).await.unwrap(), DIFFERENT);
    }
    engine.manager.shutdown().await;
}

#[tokio::test]
async fn rename_and_missing_file_redownload_keep_their_new_copy_after_pause() {
    static PAYLOAD: [u8; 2 * 1024 * 1024] = [42; 2 * 1024 * 1024];
    for redownload in [false, true] {
        let (work, mut engine, mut done) = fixture().await;
        let (release, gate) = watch::channel(false);
        let server = Http::responses(String::new(), true, move |head| {
            (&PAYLOAD, (!head).then(|| gate.clone()))
        })
        .await;
        let dir = work.0.join("default");
        let original = if redownload {
            dir.join("existing.bin")
        } else {
            dir.join("copy.bin")
        };
        tokio::fs::write(&original, &PAYLOAD).await.unwrap();
        engine
            .manager
            .set_file_exists_behavior(FileExistsBehavior::Rename);
        let id = engine
            .manager
            .create_task(NewTaskSpec {
                url: server.url("copy.bin"),
                save_dir: dir.to_str().unwrap().to_owned(),
                file_name: "copy.bin".into(),
                start_paused: redownload,
                segments: 1,
                hint_file_size: PAYLOAD.len() as i64,
                ..Default::default()
            })
            .await
            .unwrap();
        if redownload {
            engine.db.update_task_status(&id, 3, "").await.unwrap();
            engine.db.update_task_file_missing(&id, true).await.unwrap();
            assert!(
                engine
                    .manager
                    .try_restart_missing_task_file(&id)
                    .await
                    .unwrap()
            );
        }
        let chosen = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let task = engine.db.load_task_by_id(&id).await.unwrap().unwrap();
                if task.status == 1
                    && tokio::fs::metadata(dir.join(format!("{}.fdownloading", task.file_name)))
                        .await
                        .is_ok_and(|meta| meta.len() > 0)
                {
                    break path(&task);
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("new output bound and opened before pause");
        assert_ne!(chosen, original);
        engine.manager.pause_task(&id).await;
        let stopped = tokio::time::timeout(Duration::from_secs(5), done.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stopped.task_id, id);
        assert!(matches!(stopped.phase, TaskDonePhase::Finished));
        engine.manager.on_task_done(&stopped).await;
        release.send_replace(true);
        assert_eq!(
            engine
                .db
                .load_task_by_id(&id)
                .await
                .unwrap()
                .unwrap()
                .status,
            2
        );

        engine.manager.resume_task(&id).await;
        let copy = completed(&mut engine, &mut done, &id).await;
        assert!(!copy.duplicate_download);
        assert_eq!(path(&copy), chosen);
        assert_eq!(tokio::fs::read(&original).await.unwrap(), &PAYLOAD[..]);
        assert_eq!(tokio::fs::read(&chosen).await.unwrap(), &PAYLOAD[..]);
        engine.manager.shutdown().await;
    }
}

#[tokio::test]
async fn staged_reuse_preserves_a_replacement_created_while_the_actor_decides() {
    for verified in [false, true] {
        let (work, mut engine, mut done) = fixture().await;
        let original = work.0.join("default/existing.bin");
        let candidate = original.clone();
        let server = Http::serve_before_reply(DATA, false, true, move || {
            // Expose the match only once the request is made to force post-transfer reuse.
            std::fs::write(&candidate, DATA).unwrap();
        })
        .await;
        let dir = work.0.join("requested");
        let id = add(
            &mut engine,
            &server,
            &dir,
            "new.bin",
            if verified { checksum() } else { String::new() },
            false,
        )
        .await;
        let reuse = tokio::time::timeout(Duration::from_secs(5), done.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(reuse.task_id, id);
        assert!(matches!(reuse.phase, TaskDonePhase::ReuseCandidate(_)));
        let partial = dir.join("new.bin.fdownloading");
        assert_eq!(tokio::fs::read(&partial).await.unwrap(), DATA);
        tokio::fs::rename(&partial, dir.join("previous.part"))
            .await
            .unwrap();
        tokio::fs::write(&partial, DIFFERENT).await.unwrap();
        engine.manager.on_task_done(&reuse).await;

        let adopted = completed(&mut engine, &mut done, &id).await;
        assert!(adopted.duplicate_download);
        assert_eq!(path(&adopted), original);
        assert_eq!(tokio::fs::read(partial).await.unwrap(), DIFFERENT);
        engine.manager.shutdown().await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn late_deduplicated_dash_track_cannot_be_reused_during_remux() {
    let (work, mut engine, mut done) = fixture().await;
    engine.manager.set_max_concurrent(2).await;
    gated_mux(&engine, &work).await;
    let dir = work.0.join("default");
    let occupied = dir.join("clip.mp4");
    let late_conflict = occupied.clone();
    let video = Http::serve_before_reply(DATA, false, true, move || {
        std::fs::write(&late_conflict, b"occupied after startup").unwrap();
    })
    .await;
    let audio = Http::start(b"separate audio").await;
    let recording = engine
        .manager
        .create_task(NewTaskSpec {
            url: video.url("clip.mp4"),
            audio_url: Some(audio.url("audio.m4a")),
            save_dir: dir.to_str().unwrap().to_owned(),
            file_name: "clip.mp4".to_string(),
            hint_file_size: DATA.len() as i64,
            ..Default::default()
        })
        .await
        .unwrap();
    wait_for_mux(&dir).await;
    let intermediate = path(
        &engine
            .db
            .load_task_by_id(&recording)
            .await
            .unwrap()
            .unwrap(),
    );
    assert_ne!(intermediate, occupied);
    assert_eq!(tokio::fs::read(&intermediate).await.unwrap(), DATA);

    let requested = work.0.join("requested");
    let server = Http::start(DATA).await;
    let http = add(
        &mut engine,
        &server,
        &requested,
        "incoming.bin",
        checksum(),
        false,
    )
    .await;
    let downloaded = completed(&mut engine, &mut done, &http).await;
    assert!(!downloaded.duplicate_download);
    assert_eq!(path(&downloaded), requested.join("incoming.bin"));
    assert_eq!(tokio::fs::read(path(&downloaded)).await.unwrap(), DATA);

    tokio::fs::write(dir.join("remux-release"), [])
        .await
        .unwrap();
    let remuxed = completed(&mut engine, &mut done, &recording).await;
    assert_eq!(
        tokio::fs::read(path(&remuxed)).await.unwrap(),
        b"remuxed contents"
    );
    assert_eq!(
        tokio::fs::read(occupied).await.unwrap(),
        b"occupied after startup"
    );
    engine.manager.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn paused_dash_tracks_are_not_reused_until_completion_or_removal() {
    const MANIFEST: &[u8] = br#"<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static">
        <Period>
          <AdaptationSet contentType="video" mimeType="video/mp4">
            <Representation id="v" bandwidth="100">
              <SegmentList><SegmentURL media="video.m4s"/></SegmentList>
            </Representation>
          </AdaptationSet>
          <AdaptationSet contentType="audio" mimeType="audio/mp4">
            <Representation id="a" bandwidth="100">
              <SegmentList><SegmentURL media="audio.m4a"/></SegmentList>
            </Representation>
          </AdaptationSet>
        </Period>
      </MPD>"#;
    for (direct, remove) in [(true, false), (false, false), (true, true)] {
        let (work, mut engine, mut done) = fixture().await;
        gated_mux(&engine, &work).await;
        let dir = work.0.join("default");
        let requested = work.0.join("requested");
        let occupied = dir.join("clip.mp4");
        let late_conflict = occupied.clone();
        let media = Http::routing(String::new(), true, true, move |target, _| {
            let bytes = match target {
                "/manifest.mpd" => MANIFEST,
                "/video.m4s" => {
                    std::fs::write(&late_conflict, b"occupied after startup").unwrap();
                    DATA
                }
                "/audio.m4a" => b"separate audio",
                _ => panic!("unexpected DASH request: {target}"),
            };
            (bytes, None)
        })
        .await;
        let id = engine
            .manager
            .create_task(NewTaskSpec {
                url: media.url(if direct { "video.m4s" } else { "manifest.mpd" }),
                audio_url: direct.then(|| media.url("audio.m4a")),
                save_dir: dir.to_str().unwrap().to_owned(),
                file_name: "clip.mp4".to_owned(),
                hint_file_size: DATA.len() as i64,
                ..Default::default()
            })
            .await
            .unwrap();
        wait_for_mux(&dir).await;
        engine.manager.pause_task(&id).await;
        let stopped = tokio::time::timeout(Duration::from_secs(5), done.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(stopped.task_id, id);
        assert!(matches!(stopped.phase, TaskDonePhase::Finished));
        engine.manager.on_task_done(&stopped).await;
        let paused = engine.db.load_task_by_id(&id).await.unwrap().unwrap();
        assert_eq!(paused.status, 2);
        let intermediate = path(&paused);
        assert_ne!(intermediate, occupied);
        assert_eq!(tokio::fs::read(&intermediate).await.unwrap(), DATA);

        let http = Http::start(DATA).await;
        let incoming = add(
            &mut engine,
            &http,
            &requested,
            "incoming.bin",
            checksum(),
            false,
        )
        .await;
        let downloaded = completed(&mut engine, &mut done, &incoming).await;
        assert!(!downloaded.duplicate_download);
        assert_eq!(path(&downloaded), requested.join("incoming.bin"));
        engine.manager.delete_task(&incoming, true).await.unwrap();

        // Keeping one track out of the search must not prevent adopting another
        // file with the same bytes.
        let unrelated = dir.join("nested/unrelated.bin");
        tokio::fs::write(&unrelated, DATA).await.unwrap();
        let copy = add(
            &mut engine,
            &http,
            &requested,
            "copy.bin",
            checksum(),
            false,
        )
        .await;
        let adopted = completed(&mut engine, &mut done, &copy).await;
        assert!(adopted.duplicate_download);
        assert_eq!(path(&adopted), unrelated);
        engine.manager.delete_task(&copy, false).await.unwrap();
        tokio::fs::remove_file(&unrelated).await.unwrap();

        let bytes: &[u8] = if remove {
            engine.manager.delete_task(&id, false).await.unwrap();
            DATA
        } else {
            tokio::fs::remove_file(dir.join("remux-started"))
                .await
                .unwrap();
            let before = media.requests();
            engine.manager.resume_task(&id).await;
            wait_for_mux(&dir).await;
            // Resume only probes both direct tracks or rereads the MPD.
            assert_eq!(media.requests() - before, if direct { 2 } else { 1 });
            tokio::fs::write(dir.join("remux-release"), [])
                .await
                .unwrap();
            let remuxed = completed(&mut engine, &mut done, &id).await;
            assert_eq!(path(&remuxed), intermediate);
            b"remuxed contents"
        };
        assert_eq!(tokio::fs::read(&intermediate).await.unwrap(), bytes);
        assert_eq!(
            tokio::fs::read(&occupied).await.unwrap(),
            b"occupied after startup"
        );

        let http = Http::start(bytes).await;
        let released = engine
            .manager
            .create_task(NewTaskSpec {
                url: http.url("released.bin"),
                save_dir: requested.to_str().unwrap().to_owned(),
                file_name: "released.bin".to_owned(),
                checksum: format!("sha256={:x}", Sha256::digest(bytes)),
                hint_file_size: bytes.len() as i64,
                segments: 1,
                ..Default::default()
            })
            .await
            .unwrap();
        let adopted = completed(&mut engine, &mut done, &released).await;
        assert!(adopted.duplicate_download);
        assert_eq!(path(&adopted), intermediate);
        engine.manager.shutdown().await;
    }
}

#[cfg(feature = "plugins")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refined_http_output_cannot_be_reused_during_plugin_finalize() {
    use fluxdown_engine::file_hash::HashAlgorithm;

    let (work, mut engine, mut done) = fixture().await;
    engine.manager.set_max_concurrent(2).await;
    engine
        .manager
        .set_hash_after_download(Some(HashAlgorithm::Sha256));
    let mut hashes = engine.manager.take_file_hash_rx().unwrap();
    let dir = work.0.join("default");
    let target = dir.join("replaced.bin");
    assert_eq!(DIFFERENT.len(), DATA.len());
    tokio::fs::write(&target, DIFFERENT).await.unwrap();
    let (release, gate) = watch::channel(false);
    let plugin_gate = Http::responses(String::new(), true, move |_| {
        (b"continue", Some(gate.clone()))
    })
    .await;
    let publishing = Http::responses("Content-Type: application/pdf\r\n".into(), true, |_| {
        (DATA, None)
    })
    .await;
    let plugin_dir = work.0.join("plugin_src");
    tokio::fs::create_dir(&plugin_dir).await.unwrap();
    let manifest = serde_json::json!({
        "identity": "tester@finalize-lease",
        "name": "Finalize publication test",
        "version": "1.0.0",
        "permissions": ["intercept"],
        "interceptors": {
            "entry": "intercept.js",
            "stages": ["finalize"],
            "timeoutMs": 15000,
            "match": { "urls": [format!("http://127.0.0.1:{}/*", publishing.port)] }
        }
    });
    tokio::fs::write(plugin_dir.join("manifest.json"), manifest.to_string())
        .await
        .unwrap();
    let script = format!(
        r#"globalThis.intercept = async (ctx) => {{
          await flux.fetch({{url: "{}"}});
          return {{replaceWith: ctx.fileName === "report.pdf" ? "replaced.bin" : ctx.fileName}};
        }};"#,
        plugin_gate.url("release")
    );
    tokio::fs::write(plugin_dir.join("intercept.js"), script)
        .await
        .unwrap();
    let pm = engine.manager.plugin_manager().unwrap();
    let plugin = pm.install_dev(&plugin_dir).await.unwrap();
    pm.grant_consent(&plugin, &["intercept".to_owned()], &[])
        .await
        .unwrap();
    pm.set_enabled(&plugin, true).await.unwrap();

    let publisher = add(&mut engine, &publishing, &dir, "report", checksum(), false).await;
    let refined = dir.join("report.pdf");
    tokio::time::timeout(Duration::from_secs(5), async {
        while plugin_gate.requests() == 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("finalize plugin reached the gate");
    assert_eq!(tokio::fs::read(&refined).await.unwrap(), DATA);
    let staged = engine
        .db
        .load_task_by_id(&publisher)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        staged.file_hash,
        checksum(),
        "checksum was verified against the staged bytes",
    );

    let requested = work.0.join("requested");
    let server = Http::start(DATA).await;
    let http = add(
        &mut engine,
        &server,
        &requested,
        "incoming.bin",
        checksum(),
        false,
    )
    .await;
    let downloaded = completed(&mut engine, &mut done, &http).await;
    assert!(!downloaded.duplicate_download);
    assert_eq!(path(&downloaded), requested.join("incoming.bin"));
    assert_eq!(tokio::fs::read(path(&downloaded)).await.unwrap(), DATA);

    release.send_replace(true);
    let finished = completed(&mut engine, &mut done, &publisher).await;
    assert_eq!(path(&finished), target);
    assert!(!finished.duplicate_download);
    let expected_hash = format!("sha256={:x}", Sha256::digest(DIFFERENT));
    assert!(finished.file_hash.is_empty() || finished.file_hash == expected_hash);
    assert!(!refined.exists());
    assert_eq!(tokio::fs::read(&target).await.unwrap(), DIFFERENT);

    let outcome = tokio::time::timeout(Duration::from_secs(5), hashes.recv())
        .await
        .unwrap()
        .unwrap();
    let hash = engine.manager.commit_file_hash(outcome).await.unwrap();
    assert_eq!(hash.file_hash, expected_hash);
    let persisted = engine
        .db
        .load_task_by_id(&publisher)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(persisted.file_hash, hash.file_hash);

    // A same-name replacement must retain the digest verified for this file.
    engine.manager.delete_task(&http, true).await.unwrap();
    let before = plugin_gate.requests();
    let unchanged = add(
        &mut engine,
        &publishing,
        &dir,
        "unchanged.pdf",
        checksum(),
        false,
    )
    .await;
    let unchanged = completed(&mut engine, &mut done, &unchanged).await;
    assert!(plugin_gate.requests() > before);
    assert_eq!(path(&unchanged), dir.join("unchanged.pdf"));
    assert_eq!(unchanged.file_hash, checksum());
    engine.manager.shutdown().await;
}
