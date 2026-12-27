#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use fluxdown_engine::bt_config::BtConfig;
use fluxdown_engine::download_manager::NewTaskSpec;
use fluxdown_engine::events::{EngineEvent, EventSink};
use fluxdown_engine::file_exists::FileExistsBehavior;
use fluxdown_engine::model::TaskInfo;
use fluxdown_engine::proxy_config::ProxyConfig;
use fluxdown_engine::task_edit::EditTask;
use fluxdown_engine::{Engine, EngineConfig, NoopSelection, NoopSink};
use sha2::{Digest, Sha256, Sha512};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{mpsc, watch};

#[cfg(feature = "plugins")]
use crate::driver::drive;
use crate::driver::next_finished;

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
        Self::serve_before_reply(bytes, || {}).await
    }

    async fn serve_before_reply(
        bytes: &'static [u8],
        mut before_reply: impl FnMut() + Send + 'static,
    ) -> Self {
        Self::responses(String::new(), move |_| {
            before_reply();
            (bytes, None)
        })
        .await
    }

    async fn responses(
        headers: String,
        mut reply: impl FnMut(bool) -> (&'static [u8], Option<watch::Receiver<bool>>) + Send + 'static,
    ) -> Self {
        Self::routing(headers, false, move |_, head| reply(head)).await
    }

    async fn routing(
        headers: String,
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
                        if !head {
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

async fn fixture() -> (Work, Engine) {
    fixture_with_sink(Arc::new(NoopSink)).await
}

async fn fixture_with_sink(sink: Arc<dyn EventSink>) -> (Work, Engine) {
    let root =
        std::env::temp_dir().join(format!("fluxdown-content-reuse-{}", uuid::Uuid::new_v4()));
    let work = Work(root);
    for dir in ["default/nested", "history", "requested", "outside", "db"] {
        tokio::fs::create_dir_all(work.0.join(dir)).await.unwrap();
    }
    let engine = Engine::new(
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
        sink,
        Arc::new(NoopSelection),
    )
    .await
    .unwrap();
    (work, engine)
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

async fn fixture_with_completion_events()
-> (Work, Engine, mpsc::UnboundedReceiver<(String, PathBuf)>) {
    let (events, receiver) = mpsc::unbounded_channel();
    let (work, engine) = fixture_with_sink(Arc::new(CompletionSink(events))).await;
    (work, engine, receiver)
}

/// Forwards the digest of every completed task the engine publishes.
#[cfg(feature = "plugins")]
struct HashSink(mpsc::UnboundedSender<(String, String)>);

#[cfg(feature = "plugins")]
impl EventSink for HashSink {
    fn emit(&self, event: EngineEvent) {
        if let EngineEvent::TaskChanged(task) = event
            && task.status == 3
            && !task.file_hash.is_empty()
        {
            // The test can finish while the engine still publishes changes.
            drop(self.0.send((task.task_id, task.file_hash)));
        }
    }
}

/// Drives the engine until it publishes a digest for `id`.
#[cfg(feature = "plugins")]
async fn published_hash(
    engine: &mut Engine,
    hashes: &mut mpsc::UnboundedReceiver<(String, String)>,
    id: &str,
) -> String {
    let published = async {
        loop {
            let (task_id, hash) = hashes.recv().await.expect("engine sink closed");
            if task_id == id {
                return hash;
            }
        }
    };
    tokio::time::timeout(Duration::from_secs(5), drive(engine, published))
        .await
        .expect("automatic hash was not published in time")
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

async fn terminal(engine: &mut Engine, id: &str) -> TaskInfo {
    let limit = Duration::from_secs(10);
    tokio::time::timeout(limit, async {
        while next_finished(engine, limit).await.task_id != id {}
    })
    .await
    .expect("download reached a terminal state");
    engine.db.load_task_by_id(id).await.unwrap().unwrap()
}

async fn completed(engine: &mut Engine, id: &str) -> TaskInfo {
    let task = terminal(engine, id).await;
    assert_eq!(task.status, 3, "{}", task.error_message);
    task
}

fn path(task: &TaskInfo) -> PathBuf {
    Path::new(&task.save_dir).join(&task.file_name)
}

/// Downloads to `dir/name` with "skip existing" on and a checksum to verify that file with.
async fn download_or_adopt(
    engine: &mut Engine,
    http: &Http,
    dir: &Path,
    name: &str,
    checksum: String,
) -> TaskInfo {
    engine
        .manager
        .set_file_exists_behavior(FileExistsBehavior::Skip);
    let id = add(engine, http, dir, name, checksum, false).await;
    let task = completed(engine, &id).await;
    engine
        .manager
        .set_file_exists_behavior(FileExistsBehavior::Rename);
    task
}

async fn adopt(
    engine: &mut Engine,
    http: &Http,
    dir: &Path,
    name: &str,
    checksum: String,
) -> String {
    let task = download_or_adopt(engine, http, dir, name, checksum).await;
    assert!(task.duplicate_download);
    assert_eq!(path(&task), dir.join(name));
    task.task_id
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

    let (published, mut hashes) = mpsc::unbounded_channel();
    let (work, mut engine) = fixture_with_sink(Arc::new(HashSink(published))).await;
    let target = work.0.join("requested");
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
    let server = Http::start(DATA).await;
    let id = add(
        &mut engine,
        &server,
        &target,
        "producer.bin",
        checksum(),
        false,
    )
    .await;
    let completion = tokio::time::timeout(Duration::from_secs(5), engine.next())
        .await
        .unwrap();
    let staged = engine.db.load_task_by_id(&id).await.unwrap().unwrap();
    assert_eq!(
        staged.file_hash,
        checksum(),
        "checksum was verified against the staged bytes"
    );

    let finished = engine.handle(completion).await.finished;
    assert_eq!(finished.expect("run finished").task_id, id);
    wait_for_mux(&target).await;
    let processing = engine.db.load_task_by_id(&id).await.unwrap().unwrap();
    assert!(
        processing.file_hash.is_empty(),
        "the staged hash must not survive into onDone"
    );
    tokio::fs::write(target.join("remux-release"), [])
        .await
        .unwrap();

    let hash = published_hash(&mut engine, &mut hashes, &id).await;
    let completed = engine.db.load_task_by_id(&id).await.unwrap().unwrap();
    assert_eq!(
        tokio::fs::read(path(&completed)).await.unwrap(),
        b"remuxed contents"
    );
    assert_eq!(
        completed.file_hash,
        format!("sha256={:x}", Sha256::digest(b"remuxed contents"))
    );
    assert_eq!(hash, completed.file_hash);
    engine.manager.shutdown().await;
}

#[tokio::test]
async fn identical_downloads_keep_their_own_names_and_directories() {
    let (work, mut engine) = fixture().await;
    let server = Http::start(DATA).await;
    let dir = work.0.join("default");
    let elsewhere = work.0.join("requested");
    // The same bytes also sit in the default directory without a task.
    let untracked = dir.join("nested/untracked.bin");
    tokio::fs::write(&untracked, DATA).await.unwrap();

    let mut tasks = Vec::new();
    for (target, name, checksum) in [
        (&dir, "app-1.0-setup.exe", String::new()),
        (&dir, "app-setup.exe", String::new()),
        (&elsewhere, "app-setup.exe", String::new()),
        (&dir, "verified.exe", checksum()),
    ] {
        for behavior in [FileExistsBehavior::Rename, FileExistsBehavior::Skip] {
            engine.manager.set_file_exists_behavior(behavior);
            let name = format!("{behavior:?}-{name}");
            let id = add(&mut engine, &server, target, &name, checksum.clone(), false).await;
            let task = completed(&mut engine, &id).await;
            assert!(!task.duplicate_download);
            assert_eq!(path(&task), target.join(name));
            tasks.push(task);
        }
    }
    for task in &tasks {
        assert_eq!(tokio::fs::read(path(task)).await.unwrap(), DATA);
    }

    // Independent files: either one can be renamed or deleted alone.
    let (first, second) = (&tasks[0], &tasks[1]);
    engine
        .manager
        .rename_task(&first.task_id, "renamed.exe")
        .await
        .unwrap();
    engine
        .manager
        .delete_task(&first.task_id, true)
        .await
        .unwrap();
    assert!(!dir.join("renamed.exe").exists());
    assert_eq!(tokio::fs::read(path(second)).await.unwrap(), DATA);
    assert_eq!(tokio::fs::read(untracked).await.unwrap(), DATA);
    engine.manager.shutdown().await;
}

#[tokio::test]
async fn concurrent_identical_downloads_are_all_kept() {
    let (work, mut engine) = fixture().await;
    engine.manager.set_max_concurrent(4).await;
    let dir = work.0.join("default");
    let (release, gate) = watch::channel(false);
    let server = Http::responses(String::new(), move |head| {
        (DATA, (!head).then(|| gate.clone()))
    })
    .await;
    let names = ["a-1.0.exe", "a.exe", "b.exe", "c.exe"];
    let mut running = std::collections::HashMap::new();
    for name in names {
        let id = add(&mut engine, &server, &dir, name, String::new(), false).await;
        running.insert(id, name);
    }
    // All four transfers end together.
    release.send_replace(true);
    while !running.is_empty() {
        let done = next_finished(&mut engine, Duration::from_secs(10)).await;
        let name = running.remove(&done.task_id).expect("finished once");
        let task = engine
            .db
            .load_task_by_id(&done.task_id)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(task.status, 3, "{}", task.error_message);
        assert!(!task.duplicate_download);
        assert_eq!(path(&task), dir.join(name));
    }
    for name in names {
        assert_eq!(tokio::fs::read(dir.join(name)).await.unwrap(), DATA);
    }
    engine.manager.shutdown().await;
}

#[tokio::test]
async fn case_only_rename_never_overwrites_a_distinct_reused_destination() {
    let (work, mut engine) = fixture().await;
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
        adopt(&mut engine, &server, &dir, "video.bin", checksum()).await;
        assert_eq!(
            engine.manager.rename_task(&id, "video.bin").await,
            Err("target-exists".into())
        );
        assert_eq!(tokio::fs::read(&old).await.unwrap(), DIFFERENT);
        assert_eq!(tokio::fs::read(&new).await.unwrap(), DATA);
    }
    engine.manager.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn resumed_hls_intermediate_cannot_be_reused_during_remux() {
    let (work, mut engine) = fixture().await;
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
    let downloaded = download_or_adopt(&mut engine, &server, &dir, "clip.ts", checksum()).await;

    tokio::fs::write(dir.join("remux-release"), [])
        .await
        .unwrap();
    let remuxed = completed(&mut engine, &recording).await;
    assert_eq!(path(&remuxed), dir.join("clip.mp4"));
    assert!(!intermediate.exists());
    assert!(!downloaded.duplicate_download);
    assert_ne!(path(&downloaded), intermediate);
    assert_eq!(tokio::fs::read(path(&downloaded)).await.unwrap(), DATA);
    engine.manager.shutdown().await;
}

#[tokio::test]
async fn checksum_skip_verifies_the_same_name_in_a_custom_destination() {
    let (work, mut engine) = fixture().await;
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
    let task = completed(&mut engine, &id).await;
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
    let output = completed(&mut engine, &replace_id).await;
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
async fn adoption_protects_the_source_from_edit_delete_and_restart() {
    let (work, mut engine) = fixture().await;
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
    let id = adopt(&mut engine, &server, &history, "archived.bin", checksum()).await;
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
    let downloaded = completed(&mut engine, &owner).await;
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
    let overwritten = completed(&mut engine, &other).await;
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
    let (work, mut engine) = fixture().await;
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
    let first = adopt(&mut engine, &server, &history, "shared.bin", checksum()).await;
    let second = adopt(&mut engine, &server, &history, "shared.bin", checksum()).await;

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
async fn same_name_and_size_with_other_bytes_is_not_adopted() {
    let (work, mut engine) = fixture().await;
    let server = Http::start(DATA).await;
    let target = work.0.join("requested");
    let existing = target.join("incoming.bin");
    assert_eq!(DIFFERENT.len(), DATA.len());
    tokio::fs::write(&existing, DIFFERENT).await.unwrap();
    let task = download_or_adopt(&mut engine, &server, &target, "incoming.bin", checksum()).await;
    assert!(!task.duplicate_download);
    assert_ne!(path(&task), existing);
    assert_eq!(tokio::fs::read(path(&task)).await.unwrap(), DATA);
    assert_eq!(tokio::fs::read(&existing).await.unwrap(), DIFFERENT);
    engine.manager.shutdown().await;
}

#[tokio::test]
async fn adopted_artifact_survives_deleting_its_owner() {
    let (work, mut engine, mut events) = fixture_with_completion_events().await;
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
    let id = adopt(&mut engine, &server, &history, "transcoded.bin", checksum()).await;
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
async fn adoption_records_the_verified_sha512_checksum() {
    let (work, mut engine) = fixture().await;
    let server = Http::start(DATA).await;
    let dir = work.0.join("default");
    tokio::fs::write(dir.join("original.bin"), DATA)
        .await
        .unwrap();
    let checksum = format!("sha512={:x}", Sha512::digest(DATA));
    let id = adopt(&mut engine, &server, &dir, "original.bin", checksum.clone()).await;
    let task = engine.db.load_task_by_id(&id).await.unwrap().unwrap();
    assert_eq!(task.checksum, checksum);
    assert_eq!(task.file_hash, checksum);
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

    let (work, mut engine) = fixture().await;
    let changed = Arc::new(AtomicBool::new(false));
    let switch = Arc::clone(&changed);
    let server = Http::responses(String::new(), move |_| {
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
    let duplicate = adopt(&mut engine, &server, &dir, "original.bin", checksum()).await;

    changed.store(checksum_must_fail, Ordering::Relaxed);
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
    let copy = terminal(&mut engine, &duplicate).await;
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
        assert_eq!(tokio::fs::read(path(&copy)).await.unwrap(), DATA);
    }
    engine.manager.shutdown().await;
}

#[tokio::test]
async fn rename_and_missing_file_redownload_keep_their_new_copy_after_pause() {
    static PAYLOAD: [u8; 2 * 1024 * 1024] = [42; 2 * 1024 * 1024];
    for redownload in [false, true] {
        let (work, mut engine) = fixture().await;
        let (release, gate) = watch::channel(false);
        let server = Http::responses(String::new(), move |head| {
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
        let wake = tokio::time::timeout(Duration::from_secs(5), engine.next())
            .await
            .unwrap();
        let stopped = engine.handle(wake).await.finished.expect("run finished");
        assert_eq!(stopped.task_id, id);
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
        let copy = completed(&mut engine, &id).await;
        assert!(!copy.duplicate_download);
        assert_eq!(path(&copy), chosen);
        assert_eq!(tokio::fs::read(&original).await.unwrap(), &PAYLOAD[..]);
        assert_eq!(tokio::fs::read(&chosen).await.unwrap(), &PAYLOAD[..]);
        engine.manager.shutdown().await;
    }
}

#[cfg(unix)]
#[tokio::test]
async fn late_deduplicated_dash_track_cannot_be_reused_during_remux() {
    let (work, mut engine) = fixture().await;
    engine.manager.set_max_concurrent(2).await;
    gated_mux(&engine, &work).await;
    let dir = work.0.join("default");
    let occupied = dir.join("clip.mp4");
    let late_conflict = occupied.clone();
    let video = Http::serve_before_reply(DATA, move || {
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

    let server = Http::start(DATA).await;
    let name = intermediate.file_name().unwrap().to_str().unwrap();
    let downloaded = download_or_adopt(&mut engine, &server, &dir, name, checksum()).await;
    assert!(!downloaded.duplicate_download);
    assert_ne!(path(&downloaded), intermediate);
    assert_eq!(tokio::fs::read(path(&downloaded)).await.unwrap(), DATA);

    tokio::fs::write(dir.join("remux-release"), [])
        .await
        .unwrap();
    let remuxed = completed(&mut engine, &recording).await;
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
        let (work, mut engine) = fixture().await;
        gated_mux(&engine, &work).await;
        let dir = work.0.join("default");
        let occupied = dir.join("clip.mp4");
        let late_conflict = occupied.clone();
        let media = Http::routing(String::new(), true, move |target, _| {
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
        let wake = tokio::time::timeout(Duration::from_secs(5), engine.next())
            .await
            .unwrap();
        let stopped = engine.handle(wake).await.finished.expect("run finished");
        assert_eq!(stopped.task_id, id);
        let paused = engine.db.load_task_by_id(&id).await.unwrap().unwrap();
        assert_eq!(paused.status, 2);
        let intermediate = path(&paused);
        assert_ne!(intermediate, occupied);
        assert_eq!(tokio::fs::read(&intermediate).await.unwrap(), DATA);

        let http = Http::start(DATA).await;
        let name = intermediate.file_name().unwrap().to_str().unwrap();
        let downloaded = download_or_adopt(&mut engine, &http, &dir, name, checksum()).await;
        assert!(!downloaded.duplicate_download);
        assert_ne!(path(&downloaded), intermediate);
        engine
            .manager
            .delete_task(&downloaded.task_id, true)
            .await
            .unwrap();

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
            let remuxed = completed(&mut engine, &id).await;
            assert_eq!(path(&remuxed), intermediate);
            b"remuxed contents"
        };
        assert_eq!(tokio::fs::read(&intermediate).await.unwrap(), bytes);
        assert_eq!(
            tokio::fs::read(&occupied).await.unwrap(),
            b"occupied after startup"
        );

        let http = Http::start(bytes).await;
        let digest = format!("sha256={:x}", Sha256::digest(bytes));
        adopt(&mut engine, &http, &dir, name, digest).await;
        engine.manager.shutdown().await;
    }
}

#[cfg(feature = "plugins")]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn refined_http_output_cannot_be_reused_during_plugin_finalize() {
    use fluxdown_engine::file_hash::HashAlgorithm;

    let (published, mut hashes) = mpsc::unbounded_channel();
    let (work, mut engine) = fixture_with_sink(Arc::new(HashSink(published))).await;
    engine.manager.set_max_concurrent(2).await;
    engine
        .manager
        .set_hash_after_download(Some(HashAlgorithm::Sha256));
    let dir = work.0.join("default");
    let target = dir.join("replaced.bin");
    assert_eq!(DIFFERENT.len(), DATA.len());
    tokio::fs::write(&target, DIFFERENT).await.unwrap();
    let (release, gate) = watch::channel(false);
    let plugin_gate =
        Http::responses(String::new(), move |_| (b"continue", Some(gate.clone()))).await;
    let publishing =
        Http::responses("Content-Type: application/pdf\r\n".into(), |_| (DATA, None)).await;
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

    let server = Http::start(DATA).await;
    let downloaded = download_or_adopt(&mut engine, &server, &dir, "report.pdf", checksum()).await;
    assert!(!downloaded.duplicate_download);
    assert_ne!(path(&downloaded), refined);
    assert_eq!(tokio::fs::read(path(&downloaded)).await.unwrap(), DATA);

    release.send_replace(true);
    let finished = completed(&mut engine, &publisher).await;
    assert_eq!(path(&finished), target);
    assert!(!finished.duplicate_download);
    let expected_hash = format!("sha256={:x}", Sha256::digest(DIFFERENT));
    assert!(finished.file_hash.is_empty() || finished.file_hash == expected_hash);
    assert!(!refined.exists());
    assert_eq!(tokio::fs::read(&target).await.unwrap(), DIFFERENT);

    let hash = published_hash(&mut engine, &mut hashes, &publisher).await;
    assert_eq!(hash, expected_hash);
    let persisted = engine
        .db
        .load_task_by_id(&publisher)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(persisted.file_hash, hash);

    // A same-name replacement must retain the digest verified for this file.
    engine
        .manager
        .delete_task(&downloaded.task_id, true)
        .await
        .unwrap();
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
    let unchanged = completed(&mut engine, &unchanged).await;
    assert!(plugin_gate.requests() > before);
    assert_eq!(path(&unchanged), dir.join("unchanged.pdf"));
    assert_eq!(unchanged.file_hash, checksum());
    engine.manager.shutdown().await;
}
