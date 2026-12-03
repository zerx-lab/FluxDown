#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use base64::Engine as _;
use fluxdown_engine::bt_config::BtConfig;
use fluxdown_engine::download_manager::{FileExistsBehavior, NewTaskSpec, TaskDone, TaskDonePhase};
use fluxdown_engine::model::TaskInfo;
use fluxdown_engine::proxy_config::ProxyConfig;
use fluxdown_engine::task_edit::EditTask;
use fluxdown_engine::{Engine, EngineConfig, NoopSelection, NoopSink};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::mpsc;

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
        let digest = if digest_header {
            let encoded = base64::engine::general_purpose::STANDARD.encode(Sha256::digest(bytes));
            format!("Content-Digest: sha-256=:{encoded}:\r\n")
        } else {
            String::new()
        };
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
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n{digest}Connection: close\r\n\r\n",
                    bytes.len()
                );
                if let Err(error) = async {
                    stream.write_all(header.as_bytes()).await?;
                    if send_body && !request.starts_with(b"HEAD ") {
                        stream.write_all(bytes).await?;
                    }
                    stream.shutdown().await
                }
                .await
                {
                    eprintln!("test HTTP reply: {error}");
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
    let mut progress = engine.manager.take_progress_rx().unwrap();
    tokio::spawn(async move { while progress.recv().await.is_some() {} });
    let done = engine.manager.take_done_rx().unwrap();
    (work, engine, done)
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

async fn completed(engine: &mut Engine, done: &mut mpsc::Receiver<TaskDone>, id: &str) -> TaskInfo {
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
    let task = engine.db.load_task_by_id(id).await.unwrap().unwrap();
    assert_eq!(task.status, 3, "{}", task.error_message);
    task
}

fn path(task: &TaskInfo) -> PathBuf {
    Path::new(&task.save_dir).join(&task.file_name)
}

#[tokio::test]
async fn default_directory_match_completes_without_request_or_copy() {
    let (work, mut engine, mut done) = fixture().await;
    let server = Http::start(DATA).await;
    let existing = work.0.join("default/nested/original.bin");
    tokio::fs::write(&existing, DATA).await.unwrap();
    let target = work.0.join("requested");
    let id = add(
        &mut engine,
        &server,
        &target,
        "different.bin",
        checksum(),
        false,
    )
    .await;
    let task = completed(&mut engine, &mut done, &id).await;
    assert!(task.duplicate_download);
    assert_eq!(path(&task), existing);
    assert_eq!(task.file_hash, checksum());
    assert_eq!(task.total_bytes, DATA.len() as i64);
    assert_eq!(task.downloaded_bytes, task.total_bytes);
    assert_eq!(server.requests(), 0);
    assert!(!target.join("different.bin").exists());
    engine.manager.delete_task(&id, true).await.unwrap();
    assert_eq!(tokio::fs::read(existing).await.unwrap(), DATA);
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
    let (work, mut engine, mut done) = fixture().await;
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
    let (work, mut engine, mut done) = fixture().await;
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
    assert_eq!(task.file_hash, checksum());
    assert_eq!(server.requests(), 1);
    assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
    assert!(engine.db.load_segments(&id).await.unwrap().is_empty());
    engine.manager.shutdown().await;
}

#[tokio::test]
async fn segmented_first_response_reuses_without_reading_body_or_leaving_preallocation() {
    static PAYLOAD: [u8; 2 * 1024 * 1024] = [42; 2 * 1024 * 1024];
    let (work, mut engine, mut done) = fixture().await;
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
    let task = completed(&mut engine, &mut done, &id).await;
    assert!(task.duplicate_download);
    assert_eq!(path(&task), existing);
    assert_eq!(server.requests(), 1);
    assert_eq!(std::fs::read_dir(&target).unwrap().count(), 0);
    assert!(engine.db.load_segments(&id).await.unwrap().is_empty());
    engine.manager.shutdown().await;
}

#[tokio::test]
async fn no_header_hashes_staged_bytes_and_discards_only_the_duplicate() {
    let (work, mut engine, mut done) = fixture().await;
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
    assert_eq!(path(&reused), path(&original));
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
