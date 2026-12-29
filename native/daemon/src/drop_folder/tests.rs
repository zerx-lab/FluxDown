#![cfg(test)]
use super::{Controller, Paths};
use fluxdown_engine::file_hash::sha256_hex;
use fluxdown_protocol::{DropFolderConfigure, DropFolderQuery};
use std::fs::{self, Permissions};
use std::os::unix::fs::{PermissionsExt, symlink};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

struct Fixture {
    root: PathBuf,
    paths: Paths,
}
pub(super) fn mode(path: &Path, bits: u32) {
    fs::set_permissions(path, Permissions::from_mode(bits)).unwrap();
}
impl Fixture {
    fn new() -> Self {
        // macOS TMPDIR plus a UUID can exceed sockaddr_un.sun_path.
        let dir = Path::new("/tmp").join(format!("drop-test-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&dir).unwrap();
        let root = dir.canonicalize().unwrap();
        let paths = Paths {
            input: root.join("in"),
            output: root.join("out"),
            data: root.join("db"),
        };
        for path in [&paths.input, &paths.output, &paths.data] {
            fs::create_dir(path).unwrap();
        }
        mode(&paths.input, 0o555);
        Self { root, paths }
    }
    fn publish(&self, name: &str, data: &[u8], marker: &[u8]) {
        let staged = self.root.join("staged");
        mode(&self.paths.input, 0o755);
        for (file, bytes) in [(name.to_owned(), data), (format!("{name}.ready"), marker)] {
            fs::write(&staged, bytes).unwrap();
            mode(&staged, 0o444);
            fs::rename(&staged, self.paths.input.join(file)).unwrap();
        }
        mode(&self.paths.input, 0o555);
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if let Err(error) = fs::set_permissions(&self.paths.input, Permissions::from_mode(0o755))
            .and_then(|()| fs::remove_dir_all(&self.root))
        {
            eprintln!("drop fixture cleanup failed: {error}");
        }
    }
}

#[test]
fn persisted_identity_accepts_remount_only_when_creation_matches() {
    use fluxdown_engine::file_hash::directory_grant_token;
    use std::time::SystemTime;

    let born = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(123));
    assert_eq!(
        directory_grant_token(1, 99, born),
        directory_grant_token(2, 99, born)
    );
    assert_ne!(
        directory_grant_token(1, 99, born),
        directory_grant_token(2, 100, born)
    );
    let replaced = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(124));
    assert_ne!(
        directory_grant_token(1, 99, born),
        directory_grant_token(2, 99, replaced)
    );
    assert_ne!(
        directory_grant_token(1, 99, None),
        directory_grant_token(2, 99, None)
    );
    assert_ne!(
        directory_grant_token(1, 99, born),
        directory_grant_token(1, 99, None)
    );
}

#[test]
fn half_writes_links_special_files_and_directory_replacement_fail_closed() {
    let f = Fixture::new();
    let p = &f.paths;
    let bytes = b"https://example.test/file";
    f.publish(
        "a.txt",
        b"https://example.test/",
        sha256_hex(bytes).as_bytes(),
    );
    let grant = p.inspect().unwrap();
    let entries = grant.entries().unwrap();
    assert!(matches!(grant.read(&entries[0]), Err("incomplete")));
    f.publish("a.txt", bytes, sha256_hex(bytes).as_bytes());
    assert!(matches!(grant.read(&entries[0]), Err("incomplete")));
    assert_eq!(grant.read(&grant.entries().unwrap()[0]).unwrap().len(), 1);
    mode(&p.input, 0o755);
    assert!(matches!(p.inspect(), Err("permission")));
    let data = p.input.join("a.txt");
    let outside = f.root.join("outside");
    fs::rename(&data, &outside).unwrap();
    symlink(&outside, &data).unwrap();
    assert!(matches!(grant.entries().unwrap()[0].stamps, Err("invalid")));
    fs::remove_file(&data).unwrap();
    fs::hard_link(&outside, &data).unwrap();
    assert!(matches!(grant.entries().unwrap()[0].stamps, Err("invalid")));
    fs::remove_file(&data).unwrap();
    let socket = std::os::unix::net::UnixListener::bind(&data).unwrap();
    assert!(matches!(grant.entries().unwrap()[0].stamps, Err("invalid")));
    drop(socket);
    fs::remove_file(&data).unwrap();
    fs::rename(&outside, &data).unwrap();
    let marker = p.input.join("a.txt.ready");
    fs::remove_file(&marker).unwrap();
    symlink(&data, &marker).unwrap();
    assert!(matches!(grant.entries().unwrap()[0].stamps, Err("invalid")));
    let mut nested = p.clone();
    nested.output = p.input.clone();
    mode(&p.input, 0o555);
    assert!(matches!(nested.inspect(), Err("identity")));
    let moved = f.root.join("prior");
    fs::rename(&p.input, &moved).unwrap();
    symlink(&moved, &p.input).unwrap();
    assert!(p.inspect().is_err());
    fs::remove_file(&p.input).unwrap();
    fs::create_dir(&p.input).unwrap();
    mode(&p.input, 0o555);
    assert_ne!(grant.identity, p.inspect().unwrap().identity);
    mode(&moved, 0o755);
}

#[tokio::test]
async fn native_events_rescan_concurrency_and_consent_recovery() {
    use tokio::time::{sleep, timeout};
    let f = Fixture::new();
    let paths = &f.paths;
    let data = paths.data.to_string_lossy().into_owned();
    let engine = fluxdown_engine::Engine::new(
        fluxdown_engine::EngineConfig {
            max_concurrent: 1,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: paths.output.to_string_lossy().into_owned(),
            app_data_dir: data,
            bt_config: fluxdown_engine::bt_config::BtConfig {
                enabled: false,
                ..Default::default()
            },
            proxy_config: fluxdown_engine::proxy_config::ProxyConfig {
                mode: fluxdown_engine::proxy_config::ProxyMode::None,
                ..Default::default()
            },
            user_agent: String::new(),
            data_dir_override: Some(paths.data.clone()),
            database_url: None,
        },
        Arc::new(fluxdown_engine::NoopSink),
        Arc::new(fluxdown_engine::NoopSelection),
    )
    .await
    .unwrap();
    let db = engine.db.clone();
    #[cfg(feature = "bt")]
    {
        engine.db.set_config(fluxdown_engine::bt_file_rule::KEY, r#"{"enabled":true,"includeExtensions":["mkv"],"excludeExtensions":[],"minSizeMiB":0,"keepSubtitles":true}"#).await.unwrap();
        assert!(super::rules_enabled(&engine).await.unwrap());
        assert!(
            matches!(super::require_bt(&engine).await, Err(super::ActorError::Conflict(code)) if code == "bt_disabled")
        );
    }
    let events = crate::event_hub::DaemonEventHub::new(Default::default(), 32);
    let selection = crate::selection::DaemonSelection::new(events.clone());
    let (actor, task) = crate::actor::spawn_actor(engine, selection, events, Default::default());
    let controller = Controller {
        actor: actor.clone(),
        paths: Some(Arc::new(paths.clone())),
        cancel: CancellationToken::new(),
        session: Arc::default(),
    };
    controller.start().await;
    let set = |generation, enabled| DropFolderConfigure {
        generation,
        enabled,
        bt_enabled: false,
        confirm_bt: false,
    };
    let displayed = controller.status(Default::default()).await.unwrap();
    let old = paths.input.with_extension("old");
    std::fs::rename(&paths.input, &old).unwrap();
    std::fs::create_dir(&paths.input).unwrap();
    mode(&paths.input, 0o555);
    assert!(
        controller
            .configure(set(displayed.generation, true))
            .await
            .is_err()
    );
    std::fs::remove_dir(&paths.input).unwrap();
    std::fs::rename(old, &paths.input).unwrap();
    let initial = controller
        .configure(set(displayed.generation, true))
        .await
        .unwrap();
    assert!(
        controller
            .configure(set(displayed.generation, false))
            .await
            .is_err()
    );
    let client = &controller;
    let completed = |after: u64| async move {
        timeout(Duration::from_secs(8), async {
            loop {
                let state = client.status(DropFolderQuery::default()).await.unwrap();
                if state.scan_id > after && !state.scanning {
                    break state;
                }
                sleep(Duration::from_millis(30)).await;
            }
        })
        .await
        .unwrap()
    };
    let first = completed(0).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/file", listener.local_addr().unwrap());
    let input = format!(
        "{url}\n{url}\nnot-a-command\nmagnet:?xt=urn:btih:{}",
        "a".repeat(40)
    );
    f.publish(
        "mixed.txt",
        input.as_bytes(),
        sha256_hex(input.as_bytes()).as_bytes(),
    );
    let round = completed(first.scan_id).await;
    assert_eq!(round.created, 1, "{round:?}");
    assert_eq!(round.duplicates, 1);
    assert_eq!(round.failed, 2);
    assert_eq!(db.load_all_tasks().await.unwrap().len(), 1);
    let created = round.results.iter().find(|r| r.code == "created").unwrap();
    assert_eq!(created.file, sha256_hex(b"mixed.txt").get(..12).unwrap());
    assert_eq!(created.line, 1);
    let (one, two) = tokio::join!(controller.rescan(), controller.rescan());
    assert!(one.unwrap().scan_id > round.scan_id);
    assert!(two.unwrap().scan_id > round.scan_id);
    let rescanned = completed(round.scan_id).await;
    assert_eq!(rescanned.created, 0);
    assert_eq!(rescanned.duplicates, 2);
    mode(&paths.input, 0o755);
    let denied = controller.status(Default::default()).await.unwrap();
    assert_eq!(denied.issue, "permission");
    assert_eq!(denied.rules_enabled, cfg!(feature = "bt"));
    assert!(denied.rejections.is_empty());
    controller.rescan().await.unwrap();
    let stopped = completed(denied.scan_id).await;
    assert_eq!(stopped.issue, "permission");
    mode(&paths.input, 0o555);
    // Restoring permissions must recover even without a new event or manual rescan.
    let resumed = timeout(Duration::from_secs(8), async {
        let mut after = stopped.scan_id;
        loop {
            let state = completed(after).await;
            if state.issue.is_empty() {
                break state;
            }
            after = state.scan_id;
        }
    })
    .await
    .unwrap();
    assert_eq!(resumed.created, 0);
    sleep(super::worker::RECOVERY_DELAY * 3).await;
    assert_eq!(
        controller.status(Default::default()).await.unwrap().scan_id,
        resumed.scan_id,
        "a healthy watcher must not poll"
    );
    let repeated = format!("{url}\n").repeat(256);
    for n in 0..5 {
        f.publish(
            &format!("page-{n}.txt"),
            repeated.as_bytes(),
            sha256_hex(repeated.as_bytes()).as_bytes(),
        );
    }
    let before = controller.status(Default::default()).await.unwrap().scan_id;
    controller.rescan().await.unwrap();
    let paged = completed(before).await;
    assert_eq!(paged.duplicates, 1282, "{paged:?}");
    controller.stop().await;
    // Start from a legacy grant that did not bind creation time. Only the
    // exact previous device/inode identity may upgrade to the new token.
    let mut old = db.drop_consent().await.unwrap();
    old.identity = paths.inspect().unwrap().legacy_identity;
    db.store_drop_consent(&old).await.unwrap();
    // Simulate startup before a mount: the original descriptor/identity returns
    // without a notification on its missing path.
    let hidden = paths.input.with_extension("unmounted");
    fs::rename(&paths.input, &hidden).unwrap();
    controller.start().await;
    let unavailable = completed(0).await;
    assert_eq!(unavailable.issue, "permission");
    fs::create_dir(&paths.input).unwrap();
    mode(&paths.input, 0o555);
    sleep(super::worker::RECOVERY_DELAY * 3).await;
    assert_eq!(
        controller.status(Default::default()).await.unwrap().issue,
        "identity"
    );
    assert_eq!(db.drop_consent().await.unwrap().identity, old.identity);
    fs::remove_dir(&paths.input).unwrap();
    fs::rename(&hidden, &paths.input).unwrap();
    let cold = timeout(Duration::from_secs(8), async {
        let mut after = unavailable.scan_id;
        loop {
            let state = completed(after).await;
            if state.issue.is_empty() {
                break state;
            }
            after = state.scan_id;
        }
    })
    .await
    .unwrap();
    assert_eq!(cold.duplicates, 1282, "{cold:?}");
    assert_eq!(
        db.drop_consent().await.unwrap().identity,
        paths.inspect().unwrap().identity
    );
    let later = format!("{url}?later=1");
    f.publish(
        "zzz.txt",
        later.as_bytes(),
        sha256_hex(later.as_bytes()).as_bytes(),
    );
    let added = completed(cold.scan_id).await;
    assert_eq!(added.created, 1, "{added:?}");
    {
        let revoke = controller.configure(set(initial.generation, false));
        tokio::pin!(revoke);
        std::future::poll_fn(|cx| {
            assert!(std::future::Future::poll(revoke.as_mut(), cx).is_pending());
            std::task::Poll::Ready(())
        })
        .await;
        // Disconnect after dispatch, before the worker has drained.
    }
    assert!(!controller.status(Default::default()).await.unwrap().enabled);
    assert!(!db.drop_consent().await.unwrap().enabled);
    assert!(controller.rescan().await.is_err());
    assert!(paths.input.join("mixed.txt").exists());
    assert_eq!(db.load_all_tasks().await.unwrap().len(), 2);
    super::worker::check_revoked_output(actor.clone(), Arc::new(paths.clone())).await;
    // Simulate a previously authorized host whose BT or directory access was revoked.
    let mut prior = db.drop_consent().await.unwrap();
    prior.identity = paths.inspect().unwrap().identity;
    prior.enabled = true;
    prior.bt_enabled = true;
    db.store_drop_consent(&prior).await.unwrap();
    mode(&paths.input, 0o755);
    controller.start().await;
    let state = controller.status(Default::default()).await.unwrap();
    assert_eq!(state.issue, "permission");
    let narrowed = controller
        .configure(set(state.generation, true))
        .await
        .unwrap();
    assert!(narrowed.enabled && !narrowed.bt_enabled);
    assert_eq!(db.drop_consent().await.unwrap().identity, prior.identity);
    assert!(
        controller
            .configure(set(state.generation, false))
            .await
            .is_err()
    );
    assert!(
        !controller
            .configure(set(narrowed.generation, false))
            .await
            .unwrap()
            .enabled
    );
    controller.stop().await;
    actor.shutdown().await.unwrap();
    let report = task.await.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    db.close().await;
}
