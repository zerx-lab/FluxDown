use super::runtime::{persist_probe, transition_probe};
use super::{Db, DbError, Outcome, Policy, Snapshot, admission, new_state};
use crate::bt_downloader::TorrentSource;
use crate::bt_downloader::rule_metadata::{inspect, restore_magnet};
use crate::error::DownloadError;
use tokio_util::sync::CancellationToken;

#[tokio::test]
async fn confirmed_magnet_reuses_verified_bytes_but_still_rejects_unsafe_metadata() {
    let db = Db::connect("sqlite::memory:").await.unwrap();
    let policy = Policy::parse(r#"{"enabled":true,"includeExtensions":["mkv"],"excludeExtensions":[],"minSizeMiB":0,"keepSubtitles":true}"#).unwrap();
    let mut snapshot: Snapshot =
        serde_json::from_str(&new_state(Some(&policy), false).unwrap()).unwrap();
    snapshot.result = Outcome::Selected;
    for (id, component) in [("valid", "ok"), ("unsafe", "..")] {
        let bytes = format!(
            "d4:infod5:filesld6:lengthi1e4:pathl2:{component}5:a.mkveee4:name1:t12:piece lengthi16384e6:pieces20:01234567890123456789ee"
        );
        let hash = librqbit::torrent_from_bytes(bytes.as_bytes())
            .unwrap()
            .info_hash
            .as_string();
        let url = format!("magnet:?xt=urn:btih:{hash}");
        snapshot.verified = Some(super::Identity {
            v1: Some(hash),
            v2: None,
        });
        sqlx::query("INSERT INTO tasks (id,url,file_name,save_dir,created_at,status,bt_rule_state,bt_selected_files) VALUES ($1,$2,'a.mkv','save','2026-01-01',2,$3,'0')")
            .bind(id)
            .bind(&url)
            .bind(serde_json::to_string(&snapshot).unwrap())
            .execute(db.pool())
            .await
            .unwrap();
        db.save_torrent_file_bytes(id, bytes.as_bytes())
            .await
            .unwrap();
        let result = admission(&db, id).await;
        if id == "unsafe" {
            assert!(matches!(result, Err(DbError::InvalidConfig(_))));
            continue;
        }
        let mut selected = result.unwrap();
        assert!(!selected.needs_decision());
        assert_eq!(selected.indices, [0]);
        let TorrentSource::TorrentFileBytes(saved) = selected.source(TorrentSource::Magnet(url))
        else {
            panic!("confirmed magnet must reuse its verified metadata");
        };
        assert_eq!(saved, bytes.as_bytes());
    }
    db.close().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cold_recheck_uses_only_matching_database_magnet_metadata() {
    use super::super::tests::{bt_test_config, bt_test_manager};

    let work = tempfile::tempdir().unwrap();
    let database = crate::db::sqlite_url(&work.path().join("tasks.db"));
    let db = Db::connect(&database).await.unwrap();
    let bytes =
        b"d4:infod6:lengthi1e4:name5:a.mkv12:piece lengthi16384e6:pieces20:01234567890123456789ee";
    let hash = librqbit::torrent_from_bytes(bytes)
        .unwrap()
        .info_hash
        .as_string();
    let policy = Policy::parse(r#"{"enabled":true,"includeExtensions":["mkv"],"excludeExtensions":[],"minSizeMiB":0,"keepSubtitles":true}"#).unwrap();
    let mut snapshot: Snapshot =
        serde_json::from_str(&new_state(Some(&policy), false).unwrap()).unwrap();
    snapshot.result = Outcome::Selected;
    snapshot.verified = Some(super::Identity {
        v1: Some(hash.clone()),
        v2: None,
    });
    for (id, xt) in [("wrong", "ab".repeat(20)), ("cold", hash)] {
        sqlx::query("INSERT INTO tasks (id,url,file_name,save_dir,created_at,status,bt_rule_state,bt_selected_files) VALUES ($1,$2,'a.mkv',$3,'2026-01-01',2,$4,'0')")
            .bind(id)
            .bind(format!("magnet:?xt=urn:btih:{xt}"))
            .bind(work.path().to_string_lossy().as_ref())
            .bind(serde_json::to_string(&snapshot).unwrap())
            .execute(db.pool())
            .await
            .unwrap();
        db.save_torrent_file_bytes(id, bytes).await.unwrap();
    }
    db.close().await;

    let db = Db::connect(&database).await.unwrap();
    let port = std::net::TcpListener::bind(("0.0.0.0", 0))
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut manager = bt_test_manager(db.clone(), work.path(), bt_test_config(port));
    assert!(manager.recheck_bt_task("wrong").await.is_err());
    manager.recheck_bt_task("cold").await.unwrap();
    let bt = manager.bt_session.as_ref().unwrap();
    assert!(bt.cached_handle("wrong").await.is_none());
    let handle = bt.cached_handle("cold").await.unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(10),
        handle.wait_until_initialized(),
    )
    .await
    .unwrap()
    .unwrap();
    assert!(handle.is_paused());
    drop(handle);
    manager.shutdown().await;
    db.close().await;
}

#[tokio::test]
async fn bt_rule_completed_private_probe_pause_delete_and_failed_save_survive_restart() {
    let work = tempfile::tempdir().unwrap();
    let database = crate::db::sqlite_url(&work.path().join("tasks.db"));
    let db = Db::connect(&database).await.unwrap();
    let raw = b"d8:announce13:https://extra4:infod6:lengthi1e4:name5:a.mkv12:piece lengthi16384e6:pieces20:012345678901234567897:privatei1eee";
    let hash = librqbit::torrent_from_bytes(raw)
        .unwrap()
        .info_hash
        .as_string();
    let url = format!(
        "magnet:?xt=urn:btih:{hash}&tr=https://original/announce&ws=https://original/data/"
    );
    let bytes = restore_magnet(raw, &url).unwrap();
    let policy = Policy::parse(r#"{"enabled":true,"includeExtensions":["mkv"],"excludeExtensions":[],"minSizeMiB":0,"keepSubtitles":true}"#).unwrap();
    let pending = new_state(Some(&policy), true).unwrap();
    let mut snapshot: Snapshot = serde_json::from_str(&pending).unwrap();
    snapshot.result = Outcome::Discovering;
    let guarded = serde_json::to_string(&snapshot).unwrap();
    sqlx::query("CREATE TRIGGER reject_metadata BEFORE INSERT ON torrent_files WHEN NEW.task_id='failed' BEGIN SELECT RAISE(ABORT,'storage failure'); END")
        .execute(db.pool()).await.unwrap();
    for id in ["paused", "deleted", "failed", "interrupted"] {
        sqlx::query("INSERT INTO tasks (id,url,file_name,save_dir,created_at,status,bt_rule_state) VALUES ($1,$2,'a.mkv',$3,'2026-01-01',2,$4)")
            .bind(id).bind(&url).bind(work.path().to_string_lossy().as_ref()).bind(&pending)
            .execute(db.pool()).await.unwrap();
        transition_probe(&db, id, &pending, &guarded).await.unwrap();
        if id == "interrupted" {
            continue;
        }
        let metadata = inspect(&bytes, Some(&url)).unwrap();
        assert!(metadata.private);
        let cancel = CancellationToken::new();
        cancel.cancel();
        let result = persist_probe(&db, id, &bytes, metadata, &cancel).await;
        if id == "failed" {
            assert!(matches!(result, Err(DownloadError::Db(_))));
        } else {
            assert!(matches!(result, Err(DownloadError::Cancelled)));
        }
        if id == "deleted" {
            db.delete_task(id).await.unwrap();
            assert!(matches!(
                transition_probe(&db, id, &guarded, &pending).await,
                Err(DownloadError::Cancelled)
            ));
        }
    }
    db.close().await;
    let db = Db::connect(&database).await.unwrap();
    for id in ["failed", "interrupted"] {
        assert!(
            matches!(admission(&db, id).await, Err(DbError::InvalidConfig(reason)) if reason == "missing verified magnet metadata")
        );
    }
    assert!(db.load_task_by_id("deleted").await.unwrap().is_none());
    assert!(
        db.load_torrent_file_bytes("deleted")
            .await
            .unwrap()
            .is_none()
    );
    let paused = db.load_task_by_id("paused").await.unwrap().unwrap();
    assert_eq!((paused.status, paused.downloaded_bytes), (2, 0));
    assert!(db.load_bt_selected_files("paused").await.unwrap().is_none());
    {
        let manager =
            super::super::tests::bt_test_manager(db.clone(), work.path(), Default::default());
        let (share, _) = manager.torrent_share("paused", false).await.unwrap();
        let shared = librqbit::Magnet::parse(&share.magnet).unwrap();
        assert_eq!(shared.web_seeds, ["https://original/data/"]);
    }
    let mut resumed = admission(&db, "paused").await.unwrap();
    assert!(resumed.needs_decision());
    let TorrentSource::TorrentFileBytes(saved) = resumed.source(TorrentSource::Magnet(url)) else {
        panic!("must not rediscover a private magnet");
    };
    let torrent = librqbit::torrent_from_bytes(&saved).unwrap();
    assert!(torrent.info.data.private);
    assert_eq!(torrent.info_hash.as_string(), hash);
    assert_eq!(
        torrent.announce.unwrap().as_ref(),
        b"https://original/announce"
    );
    assert_eq!(torrent.announce_list.len(), 1);
    assert_eq!(
        torrent.announce_list[0][0].as_ref(),
        b"https://original/announce"
    );
    db.close().await;
    work.close().unwrap();
}
