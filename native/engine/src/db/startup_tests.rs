//! 打开数据库与启动矫正。

use std::path::PathBuf;

use super::{Db, STARTUP_RESUME_KEY};
use crate::error::DbError;

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct TempDir(PathBuf);

impl TempDir {
    fn new() -> std::io::Result<Self> {
        let dir = std::env::temp_dir().join(format!("fluxdown_open_{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir)?;
        Ok(Self(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            tracing::debug!(%error, "database test directory cleanup skipped");
        }
    }
}

#[tokio::test]
async fn database_opens_inside_directories_with_url_syntax() -> TestResult {
    let root = TempDir::new()?;
    // Windows 目录名不允许 `?`。
    let names: &[&str] = if cfg!(windows) {
        &["a%41b", "c#d", "100%"]
    } else {
        &["a%41b", "c#d", "100%", "e?f"]
    };
    for name in names {
        let dir = root.0.join(name);
        std::fs::create_dir_all(&dir)?;
        let db = Db::open(&dir).await?;
        db.set_config("k", name).await?;
        db.close().await;
        assert!(dir.join("flux_down.db").is_file(), "{name}");
    }
    Ok(())
}

/// 旧版把 `a%41b` 解码成 `aAb` 建库。返回 `(数据目录, 旧库目录)`，旧库里有一条配置。
async fn misplaced_fixture(root: &TempDir) -> Result<(PathBuf, PathBuf), DbError> {
    let (dir, decoded) = (root.0.join("a%41b"), root.0.join("aAb"));
    std::fs::create_dir_all(&dir)?;
    std::fs::create_dir_all(&decoded)?;
    let old = Db::open(&decoded).await?;
    old.set_config("k", "old").await?;
    old.close().await;
    Ok((dir, decoded))
}

#[tokio::test]
async fn database_left_at_the_decoded_path_is_migrated_once() -> TestResult {
    let root = TempDir::new()?;
    let (dir, decoded) = misplaced_fixture(&root).await?;
    // 上次迁移中途崩溃留下的半份副本。
    std::fs::write(dir.join("flux_down.db.migrating"), b"partial")?;

    let (db, lease) = Db::open_exclusive(&dir).await?;
    assert_eq!(db.get_config("k").await?.as_deref(), Some("old"));
    db.set_config("k", "new").await?;
    db.close().await;
    drop(lease);
    assert!(!dir.join("flux_down.db.migrating").exists());

    // 旧库保留作备份，且不会再次覆盖新库。
    let old = Db::open(&decoded).await?;
    assert_eq!(old.get_config("k").await?.as_deref(), Some("old"));
    old.close().await;
    let (db, _lease) = Db::open_exclusive(&dir).await?;
    assert_eq!(db.get_config("k").await?.as_deref(), Some("new"));
    db.close().await;
    Ok(())
}

/// 旧版崩溃后最近的提交只在 WAL 里，不能只复制主库。
#[tokio::test]
async fn misplaced_database_migration_keeps_commits_still_in_the_wal() -> TestResult {
    let root = TempDir::new()?;
    let (dir, decoded) = misplaced_fixture(&root).await?;
    let live = Db::open(&decoded).await?;
    live.set_config("k", "in-wal").await?;
    let crashed = root.0.join("crashed");
    std::fs::create_dir_all(&crashed)?;
    for name in ["flux_down.db", "flux_down.db-wal"] {
        std::fs::copy(decoded.join(name), crashed.join(name))?;
    }
    live.close().await;
    std::fs::remove_dir_all(&decoded)?;
    std::fs::rename(&crashed, &decoded)?;
    assert!(std::fs::metadata(decoded.join("flux_down.db-wal"))?.len() > 0);

    let (db, _lease) = Db::open_exclusive(&dir).await?;
    assert_eq!(db.get_config("k").await?.as_deref(), Some("in-wal"));
    db.close().await;
    Ok(())
}

/// 无法安全迁移时报错，不得另开空库让用户以为任务丢了，也不动旧库。
#[tokio::test]
async fn misplaced_database_that_is_ambiguous_or_broken_is_never_replaced() -> TestResult {
    for case in ["owned", "stale-wal", "corrupt"] {
        let root = TempDir::new()?;
        let (dir, decoded) = misplaced_fixture(&root).await?;
        match case {
            "owned" => std::fs::write(decoded.join("engine.lock"), b"")?,
            "stale-wal" => std::fs::write(dir.join("flux_down.db-wal"), b"stale")?,
            _ => std::fs::write(decoded.join("flux_down.db"), [0x5a_u8; 8192])?,
        }
        let before = std::fs::read(decoded.join("flux_down.db"))?;

        let error = match Db::open_exclusive(&dir).await {
            Ok(_) => return Err(format!("{case}: opened").into()),
            Err(error) => error,
        };
        assert_eq!(
            matches!(error, DbError::MisplacedDatabase { .. }),
            case != "corrupt",
            "{case}: {error}"
        );
        assert!(!dir.join("flux_down.db").exists(), "{case}");
        assert_eq!(std::fs::read(decoded.join("flux_down.db"))?, before);
    }
    Ok(())
}

async fn insert(db: &Db, id: &str, status: i32) -> Result<(), DbError> {
    db.insert_task(id, "http://e/f", "f", "/tmp", 1, 0, "", "", "", 0)
        .await?;
    db.update_task_status(id, status, "").await
}

#[tokio::test]
async fn startup_resume_list_survives_a_crash_before_resuming() -> TestResult {
    let db = Db::connect("sqlite::memory:").await?;
    insert(&db, "active", 1).await?;
    insert(&db, "finished", 1).await?;
    insert(&db, "manual", 2).await?;
    db.reset_incomplete_tasks_to_paused().await?;

    // 重启前又有任务在跑，上次名单里的一条已经完成。
    insert(&db, "later", 5).await?;
    db.update_task_status("finished", 3, "").await?;
    let mut ids = db.reset_incomplete_tasks_to_paused().await?;
    ids.sort();
    assert_eq!(ids, ["active", "later"]);

    // 等着搬完再恢复的任务留在名单里，被强杀后下次仍会恢复。
    db.keep_startup_resume(&["active".to_owned(), "later".to_owned()])
        .await?;
    db.drop_startup_resume("later").await?;
    assert_eq!(db.reset_incomplete_tasks_to_paused().await?, ["active"]);

    db.keep_startup_resume(&[]).await?;
    assert!(db.reset_incomplete_tasks_to_paused().await?.is_empty());

    db.set_config(STARTUP_RESUME_KEY, "not json").await?;
    assert!(db.reset_incomplete_tasks_to_paused().await?.is_empty());
    Ok(())
}
