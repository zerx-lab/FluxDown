//! Run under the SQLite writer lease, before recovery, snapshots and file scans.

use std::path::Path;

use serde_json::Value;
use sqlx::{Any, Transaction};

use super::Db;
use super::config::CONFIG_UPSERT;
use crate::error::DbError;
#[path = "../../../ios_documents.rs"]
mod ios_documents;
use ios_documents::Documents;

const MARKER: &str = "migration_ios_documents";

pub(super) async fn migrate(db: &Db, dir: &Path) -> Result<(), DbError> {
    let Some(documents) = Documents::from_data_dir(dir) else {
        return Ok(());
    };
    if db.get_config(MARKER).await?.as_deref() == Some(&documents.root) {
        return Ok(());
    }

    let mut tx = db.pool.begin().await?;
    migrate_tasks(&mut tx, &documents).await?;
    for (select, update) in [
        (
            "SELECT rowid, default_save_dir FROM queues",
            "UPDATE queues SET default_save_dir = $1 WHERE rowid = $2",
        ),
        (
            "SELECT rowid, save_dir FROM task_groups",
            "UPDATE task_groups SET save_dir = $1 WHERE rowid = $2",
        ),
        (
            "SELECT rowid, base_dir FROM task_groups",
            "UPDATE task_groups SET base_dir = $1 WHERE rowid = $2",
        ),
        (
            "SELECT rowid, save_dir FROM rss_sources",
            "UPDATE rss_sources SET save_dir = $1 WHERE rowid = $2",
        ),
    ] {
        let rows: Vec<(i64, String)> = sqlx::query_as(select).fetch_all(&mut *tx).await?;
        for (id, dir) in rows {
            if let Some(new) = documents.rebase(&dir) {
                sqlx::query(update)
                    .bind(new)
                    .bind(id)
                    .execute(&mut *tx)
                    .await?;
            }
        }
    }
    let saved: Option<String> =
        sqlx::query_scalar("SELECT value FROM config WHERE key = 'default_save_dir'")
            .fetch_optional(&mut *tx)
            .await?;
    if let Some(new) = saved.and_then(|dir| documents.rebase(&dir)) {
        sqlx::query("UPDATE config SET value = $1 WHERE key = 'default_save_dir'")
            .bind(new)
            .execute(&mut *tx)
            .await?;
        let revision = Db::stored_config_revision(&mut tx)
            .await
            .map_err(|e| DbError::InvalidConfig(e.to_string()))?
            .checked_add(1)
            .ok_or_else(|| DbError::InvalidConfig("config revision overflow".into()))?;
        Db::store_config_revision(&mut tx, revision)
            .await
            .map_err(|e| DbError::InvalidConfig(e.to_string()))?;
    }
    sqlx::query(CONFIG_UPSERT)
        .bind(MARKER)
        .bind(documents.root)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(())
}

impl Db {
    /// Where a directory named by a client is now. Drafts kept outside the
    /// database still name the container of the version that saved them.
    pub async fn current_documents_dir(&self, dir: String) -> Result<String, DbError> {
        let Some(root) = self.get_config(MARKER).await? else {
            return Ok(dir);
        };
        let Some(home) = root.strip_suffix("/Documents") else {
            return Ok(dir);
        };
        let data = format!("{home}/Library/Application Support/fluxdown");
        Ok(Documents::from_data_dir(Path::new(&data))
            .and_then(|documents| documents.rebase(&dir))
            .unwrap_or(dir))
    }
}

// Bound memory for large histories. Only the ordinary startup scan may reconcile
// missing flags, since it also protects active downloads and explicit clears.
async fn migrate_tasks(
    tx: &mut Transaction<'_, Any>,
    documents: &Documents<'_>,
) -> Result<(), DbError> {
    let mut cursor = i64::MIN;
    loop {
        let rows: Vec<(i64, String, String)> = sqlx::query_as(
            "SELECT rowid, save_dir, category_route FROM tasks WHERE rowid > $1 ORDER BY rowid LIMIT 256",
        ).bind(cursor).fetch_all(&mut **tx).await?;
        if rows.is_empty() {
            return Ok(());
        }
        for (id, dir, route) in rows {
            cursor = id;
            let new_dir = documents.rebase(&dir);
            let new_route = rebase_route(documents, &route);
            if new_dir.is_some() || new_route.is_some() {
                sqlx::query("UPDATE tasks SET save_dir = $1, category_route = $2 WHERE rowid = $3")
                    .bind(new_dir.unwrap_or(dir))
                    .bind(new_route.unwrap_or(route))
                    .bind(id)
                    .execute(&mut **tx)
                    .await?;
            }
        }
    }
}

fn rebase_route(documents: &Documents<'_>, raw: &str) -> Option<String> {
    if raw.is_empty() {
        return None;
    }
    let mut route = match serde_json::from_str::<Value>(raw) {
        Ok(route) => route,
        Err(error) => {
            tracing::warn!(%error, "preserving invalid category route during iOS migration");
            return None;
        }
    };
    let mut changed = false;
    for key in [
        "/baseDir",
        "/otherDir",
        "/archive/categoryDir",
        "/archive/baseDir",
    ] {
        if let Some(path) = route.pointer_mut(key) {
            changed |= documents.rebase_value(path);
        }
    }
    if let Some(rules) = route.get_mut("rules") {
        changed |= documents.rebase_categories(rules);
    }
    if let Some(Value::Object(categories)) = route.get_mut("archiveCategories") {
        for path in categories.values_mut() {
            changed |= documents.rebase_value(path);
        }
    }
    changed.then(|| route.to_string())
}

#[cfg(test)]
mod tests {
    use super::{Db, Documents, MARKER, Path, Value, migrate};
    use serde_json::json;

    const OLD: &str = "/private/var/mobile/Containers/Data/Application/11111111-1111-1111-1111-111111111111/Documents";
    const HOME: &str =
        "/var/mobile/Containers/Data/Application/22222222-2222-2222-2222-222222222222";

    #[test]
    fn accepts_only_sandbox_documents_and_preserves_the_relative_path() {
        let data = format!("{HOME}/Library/Application Support/fluxdown");
        let docs = Documents::from_data_dir(Path::new(&data)).expect("sandbox");
        assert_eq!(docs.rebase(OLD), Some(format!("{HOME}/Documents")));
        for path in [
            format!("{OLD}Backup/test"),
            format!("{OLD}/../Library"),
            format!("{HOME}/Documents/目录"),
            format!("{HOME}/Library/Documents"),
            "/var/mobile/Containers/Data/Application/other/Documents".into(),
            "/mnt/share/Documents/video".into(),
            "Documents/video".into(),
        ] {
            assert_eq!(docs.rebase(&path), None);
        }
    }

    #[tokio::test]
    async fn a_directory_from_an_older_container_is_found_after_the_migration()
    -> Result<(), Box<dyn std::error::Error>> {
        let db = Db::connect("sqlite::memory:").await?;
        let kept = format!("{OLD}/Movies");
        assert_eq!(db.current_documents_dir(kept.clone()).await?, kept);

        let data = format!("{HOME}/Library/Application Support/fluxdown");
        migrate(&db, Path::new(&data)).await?;
        let now = format!("{HOME}/Documents/Movies");
        assert_eq!(db.current_documents_dir(kept).await?, now);
        for path in [now, "/mnt/share/Documents/video".into(), String::new()] {
            assert_eq!(db.current_documents_dir(path.clone()).await?, path);
        }
        Ok(())
    }

    #[tokio::test]
    async fn migration_rolls_back_and_retries_all_destinations()
    -> Result<(), Box<dyn std::error::Error>> {
        let db = Db::connect("sqlite::memory:").await?;
        let data = format!("{HOME}/Library/Application Support/fluxdown");
        let current = format!("{HOME}/Documents");
        db.set_config("default_save_dir", OLD).await?;
        let route = json!({
            "baseDir": OLD, "otherDir": OLD, "rules": [{"saveDir": OLD, "urlPattern": OLD}],
            "archive": {"categoryDir": OLD, "baseDir": OLD}, "archiveCategories": {"video": OLD},
            "future": OLD
        });
        sqlx::query(
            "INSERT INTO tasks (id, url, file_name, save_dir, created_at, category_route)
                     VALUES ('t', 'url', 'test', $1, '', $2)",
        )
        .bind(OLD)
        .bind(route.to_string())
        .execute(&db.pool)
        .await?;
        for sql in [
            "INSERT INTO queues (id, name, default_save_dir) VALUES ('q', 'queue', $1)",
            "INSERT INTO task_groups (id, name, save_dir, base_dir, created_at) VALUES ('g', 'group', $1, $1, '')",
            "INSERT INTO rss_sources (id, url, save_dir) VALUES ('s', 'url', $1)",
        ] {
            sqlx::query(sql).bind(OLD).execute(&db.pool).await?;
        }
        sqlx::query("CREATE TRIGGER fail BEFORE UPDATE ON rss_sources BEGIN SELECT RAISE(ABORT, 'fail'); END")
            .execute(&db.pool).await?;
        assert!(migrate(&db, Path::new(&data)).await.is_err());
        assert_eq!(db.get_config(MARKER).await?, None);
        assert_eq!(db.load_task_by_id("t").await?.ok_or("task")?.save_dir, OLD);
        sqlx::query("DROP TRIGGER fail").execute(&db.pool).await?;
        migrate(&db, Path::new(&data)).await?;
        migrate(&db, Path::new(&data)).await?;
        assert_eq!(
            db.get_config("daemon_config_revision").await?.as_deref(),
            Some("1")
        );
        let paths: Vec<String> = sqlx::query_scalar(
            "SELECT default_save_dir FROM queues WHERE id = 'q' UNION ALL
             SELECT save_dir FROM task_groups UNION ALL SELECT base_dir FROM task_groups UNION ALL
             SELECT save_dir FROM rss_sources UNION ALL SELECT save_dir FROM tasks UNION ALL
             SELECT value FROM config WHERE key = 'default_save_dir'",
        )
        .fetch_all(&db.pool)
        .await?;
        assert_eq!(paths, vec![current.clone(); 6]);
        let saved: Value = serde_json::from_str(&db.load_task_category_route("t").await?)?;
        assert_eq!(
            saved,
            json!({
                "baseDir": current, "otherDir": current, "rules": [{"saveDir": current, "urlPattern": OLD}],
                "archive": {"categoryDir": current, "baseDir": current}, "archiveCategories": {"video": current},
                "future": OLD
            })
        );
        Ok(())
    }
}
