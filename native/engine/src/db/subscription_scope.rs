//! Directory subscriptions keep history independently of the last complete listing.
use super::{
    Db,
    subscriptions::{Config, is_local},
};
use crate::{
    error::DbError,
    model::{ParsedItem, REASON_SEED_SKIPPED, RssItemStatus, RssSourceInfo},
};
use sqlx::{Any, AssertSqlSafe, Transaction};
use std::{
    collections::{HashMap, HashSet},
    fmt::Write as _,
};

async fn clear_members(tx: &mut Transaction<'_, Any>, id: &str) -> Result<(), DbError> {
    sqlx::query("DELETE FROM subscription_members WHERE source_id = $1")
        .bind(id)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

/// 换订阅地址时给旧条目 GUID 加的前缀，后接随机编号。
const ARCHIVED_GUID: &str = "urn:fluxdown:history:";

/// 换订阅地址后归档的旧条目（见 [`configure`]）。
/// 它们都来自内置 RSS，与订阅现在的来源类型无关。
pub(crate) fn is_archived(guid: &str) -> bool {
    guid.starts_with(ARCHIVED_GUID)
}

/// Called before replacing the source row, so an installation predating scopes
/// can be distinguished from a newly created recursive subscription.
pub(crate) async fn configure(
    tx: &mut Transaction<'_, Any>,
    source: &RssSourceInfo,
) -> Result<(), DbError> {
    let id = &source.source_id;
    let previous = sqlx::query_as::<_, (String, String, i32)>(
        "SELECT r.provider_id, r.url, COALESCE(s.recursive_enabled, -1) FROM rss_sources r \
         LEFT JOIN subscription_scopes s ON s.source_id = r.id WHERE r.id = $1",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    if let Some((provider, url, _)) = &previous
        && provider == crate::model::RSS_PROVIDER_ID
        && (provider != &source.provider_id || url != &source.url)
    {
        // Archive on departure, even when the next provider is a directory.
        // A later feed must not inherit GUIDs or supply credentials for old URLs.
        let prefix = format!("{ARCHIVED_GUID}{}:", uuid::Uuid::new_v4());
        sqlx::query(
            "UPDATE rss_items SET guid=$2 || guid, episode_key='',
             reason=CASE WHEN status=0 THEN $3 ELSE reason END,
             status=CASE WHEN status=0 THEN $4 ELSE status END
             WHERE source_id=$1 AND guid NOT LIKE 'urn:fluxdown:history:%'",
        )
        .bind(id)
        .bind(prefix)
        .bind(REASON_SEED_SKIPPED)
        .bind(RssItemStatus::SeedSkipped.as_i32())
        .execute(&mut **tx)
        .await?;
    }
    if !is_local(&source.provider_id) {
        if let Some((provider, url, scope)) = previous {
            // Removing the scope makes every New row dispatchable, even children
            // missing from the latest listing. Legacy directories had no scope.
            if scope != -1 || provider != source.provider_id || url != source.url {
                sqlx::query(
                    "UPDATE rss_items SET status = $2, reason = $3 WHERE source_id = $1 AND status = 0",
                )
                .bind(id)
                .bind(RssItemStatus::SeedSkipped.as_i32())
                .bind(REASON_SEED_SKIPPED)
                .execute(&mut **tx)
                .await?;
            }
            if scope != -1 {
                clear_members(tx, id).await?;
                sqlx::query("DELETE FROM subscription_scopes WHERE source_id = $1")
                    .bind(id)
                    .execute(&mut **tx)
                    .await?;
            }
        }
        return Ok(());
    }
    let recursive = Config::parse(&source.provider_config)
        .map_err(DbError::InvalidConfig)?
        .recursive;
    let same_root = previous
        .as_ref()
        .is_some_and(|(provider, url, _)| *provider == source.provider_id && *url == source.url);
    let old = previous.map_or(-1, |(_, _, enabled)| enabled);
    if same_root && old == i32::from(recursive) {
        // In particular, an unrelated edit must not consume a pending baseline.
        return Ok(());
    }
    let expanding = same_root && recursive;
    if !same_root {
        if old != -1 {
            clear_members(tx, id).await?;
        }
    } else if old == -1 {
        // Before the first scoped scan every historical entry was root-level.
        sqlx::query(
            "INSERT INTO subscription_members (source_id, guid, nested) \
             SELECT source_id, guid, 0 FROM rss_items WHERE source_id = $1",
        )
        .bind(id)
        .execute(&mut **tx)
        .await?;
    } else if !recursive {
        sqlx::query("DELETE FROM subscription_members WHERE source_id = $1 AND nested = 1")
            .bind(id)
            .execute(&mut **tx)
            .await?;
    }
    sqlx::query(
        "INSERT INTO subscription_scopes (source_id, recursive_enabled, generation, baseline_pending) \
         VALUES ($1, $2, $3, $4) ON CONFLICT (source_id) DO UPDATE SET \
         recursive_enabled = excluded.recursive_enabled, generation = subscription_scopes.generation + 1, \
         baseline_pending = excluded.baseline_pending",
    )
    .bind(id)
    .bind(i32::from(recursive))
    .bind(if expanding { 2_i64 } else { 1_i64 })
    .bind(i32::from(expanding))
    .execute(&mut **tx)
    .await?;
    Ok(())
}

pub(crate) async fn baseline(db: &Db, id: &str) -> Result<bool, DbError> {
    let pending = sqlx::query_scalar::<_, i32>(
        "SELECT baseline_pending FROM subscription_scopes WHERE source_id = $1",
    )
    .bind(id)
    .fetch_optional(db.pool())
    .await?;
    Ok(pending == Some(1))
}

/// Replace visibility only within the successful poll's item transaction. A
/// missing scope row means a legacy root-only source that has never been edited.
pub(crate) async fn publish(
    tx: &mut Transaction<'_, Any>,
    source: &RssSourceInfo,
    items: &[ParsedItem],
) -> Result<(), DbError> {
    if !is_local(&source.provider_id) {
        return Ok(());
    }
    let id = &source.source_id;
    let scope = sqlx::query_as::<_, (i32, i32)>(
        "SELECT recursive_enabled, baseline_pending FROM subscription_scopes WHERE source_id = $1",
    )
    .bind(id)
    .fetch_optional(&mut **tx)
    .await?;
    let (recursive, pending) = match scope {
        Some(scope) => scope,
        None => {
            sqlx::query(
                "INSERT INTO subscription_scopes (source_id, recursive_enabled, generation, baseline_pending) \
                 VALUES ($1, 0, 1, 0)",
            )
            .bind(id)
            .execute(&mut **tx)
            .await?;
            (0, 0)
        }
    };
    let mut members = HashMap::with_capacity(items.len());
    for item in items {
        if !item.guid.is_empty() && (!item.nested || recursive != 0) {
            members
                .entry(item.guid.as_str())
                .and_modify(|nested| *nested &= item.nested)
                .or_insert(item.nested);
        }
    }
    clear_members(tx, id).await?;
    let mut entries = members.into_iter();
    while entries.len() != 0 {
        // One source parameter and two per member; keep below SQLite's 999 limit.
        let count = entries.len().min(499);
        let mut sql = String::with_capacity(68 + 16 * count);
        sql.push_str("INSERT INTO subscription_members (source_id, guid, nested) VALUES ");
        for i in 0..count {
            if i != 0 {
                sql.push(',');
            }
            write!(sql, "($1,${},${})", 2 * i + 2, 2 * i + 3).map_err(std::io::Error::other)?;
        }
        let mut query = sqlx::query(AssertSqlSafe(sql)).bind(id);
        for (guid, nested) in entries.by_ref().take(count) {
            query = query.bind(guid).bind(i32::from(nested));
        }
        query.execute(&mut **tx).await?;
    }
    if pending != 0 {
        // Re-expansion can also expose old, deferred children skipped by the
        // actor's history lookup. Never drain that backlog as new downloads.
        sqlx::query(
            "UPDATE rss_items SET status = $2, reason = $3 WHERE source_id = $1 AND status = 0 \
             AND guid IN (SELECT guid FROM subscription_members WHERE source_id = $1 AND nested = 1)",
        )
        .bind(id)
        .bind(RssItemStatus::SeedSkipped.as_i32())
        .bind(REASON_SEED_SKIPPED)
        .execute(&mut **tx)
        .await?;
        sqlx::query("UPDATE subscription_scopes SET baseline_pending = 0 WHERE source_id = $1")
            .bind(id)
            .execute(&mut **tx)
            .await?;
    }
    Ok(())
}

/// Read history for just this poll, including entries absent from the last listing.
pub(crate) async fn known(
    db: &Db,
    id: &str,
    items: &[ParsedItem],
) -> Result<HashSet<String>, DbError> {
    let mut known = HashSet::new();
    for chunk in items.chunks(500) {
        let mut sql = String::with_capacity(65 + 5 * chunk.len());
        sql.push_str("SELECT guid FROM rss_items WHERE source_id = $1 AND guid IN ($2");
        for i in 3..=chunk.len() + 1 {
            write!(sql, ",${i}").map_err(std::io::Error::other)?;
        }
        sql.push(')');
        let mut query = sqlx::query_scalar::<Any, String>(AssertSqlSafe(sql)).bind(id);
        for item in chunk {
            query = query.bind(item.guid.as_str());
        }
        known.extend(query.fetch_all(db.pool()).await?);
    }
    Ok(known)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::subscriptions::FTP;

    fn source(recursive: bool) -> RssSourceInfo {
        RssSourceInfo {
            source_id: "s".into(),
            provider_id: FTP.into(),
            provider_config: format!(r#"{{"recursive":{recursive}}}"#),
            url: "ftp://example.org/files/".into(),
            include_existing: true,
            ..Default::default()
        }
    }

    fn item(guid: &str, nested: bool) -> ParsedItem {
        ParsedItem {
            guid: guid.into(),
            nested,
            ..Default::default()
        }
    }

    async fn listing(db: &Db, source: &RssSourceInfo, items: &[ParsedItem]) -> Result<(), DbError> {
        let mut tx = db.pool().begin().await?;
        publish(&mut tx, source, items).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn pending(db: &Db) -> Result<Vec<String>, DbError> {
        Ok(db
            .rss_dispatchable_items("s", 1, i64::MAX)
            .await?
            .into_iter()
            .map(|row| row.guid)
            .collect())
    }

    #[tokio::test]
    async fn narrowing_preserves_root_and_reexpansion_seeds_only_children() -> Result<(), DbError> {
        let db = Db::connect("sqlite::memory:").await?;
        let tree = source(true);
        db.insert_rss_source(&tree).await?;
        assert!(!baseline(&db, "s").await?);
        sqlx::query("INSERT INTO rss_items (source_id, guid) VALUES ('s','a'), ('s','z')")
            .execute(db.pool())
            .await?;
        let items = [item("a", true), item("z", true), item("z", false)];
        listing(&db, &tree, &items).await?;
        assert_eq!(pending(&db).await?, ["a"]);
        db.update_rss_source(&source(false), None).await?;
        assert_eq!(pending(&db).await?, ["z"]);
        db.update_rss_source(&tree, None).await?;
        db.update_rss_source(&tree, None).await?;
        assert!(baseline(&db, "s").await?);
        let mut tx = db.pool().begin().await?;
        publish(&mut tx, &tree, &items).await?;
        tx.rollback().await?;
        assert!(baseline(&db, "s").await?);
        assert_eq!(pending(&db).await?, ["z"]);
        listing(&db, &tree, &items).await?;
        assert!(!baseline(&db, "s").await?);
        assert_eq!(pending(&db).await?, ["z"]);
        assert_eq!(
            db.rss_item("s", "a").await?.map(|row| row.status),
            Some(RssItemStatus::SeedSkipped)
        );
        listing(&db, &tree, &[]).await?;
        assert!(pending(&db).await?.is_empty());
        assert!(known(&db, "s", &items).await?.contains("z"));
        db.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn feed_history_is_archived_before_a_directory_detour() -> Result<(), DbError> {
        let db = Db::connect("sqlite::memory:").await?;
        let mut feed = RssSourceInfo {
            source_id: "s".into(),
            provider_id: crate::model::RSS_PROVIDER_ID.into(),
            url: "https://example.org/a".into(),
            ..Default::default()
        };
        db.insert_rss_source(&feed).await?;
        sqlx::query("INSERT INTO rss_items (source_id,guid,status,episode_key) VALUES ('s','same',0,'episode')")
            .execute(db.pool()).await?;
        db.update_rss_source(&source(false), None).await?;
        feed.url = "https://example.org/b".into();
        db.update_rss_source(&feed, None).await?;
        assert!(!db.rss_known_guids("s").await?.contains("same"));
        let history = db.load_rss_items("s", 10).await?;
        assert!(history[0].guid.starts_with("urn:fluxdown:history:"));
        assert_eq!(history[0].status, RssItemStatus::SeedSkipped);
        assert!(history[0].episode_key.is_empty());
        db.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn switching_to_feed_retires_directory_backlog_atomically() -> Result<(), DbError> {
        let db = Db::connect("sqlite::memory:").await?;
        let tree = source(true);
        db.insert_rss_source(&tree).await?;
        sqlx::query(
            "INSERT INTO rss_items (source_id, guid, status) VALUES \
             ('s','root',0), ('s','child',0), ('s','done',1)",
        )
        .execute(db.pool())
        .await?;
        listing(&db, &tree, &[item("root", false), item("child", true)]).await?;
        db.update_rss_source(&source(false), None).await?;
        let feed = RssSourceInfo {
            source_id: "s".into(),
            provider_id: crate::model::RSS_PROVIDER_ID.into(),
            url: "https://example.org/feed".into(),
            ..Default::default()
        };
        let mut tx = db.pool().begin().await?;
        configure(&mut tx, &feed).await?;
        tx.rollback().await?;
        assert_eq!(pending(&db).await?, ["root"]);

        db.update_rss_source(&feed, None).await?;
        assert!(pending(&db).await?.is_empty());
        for guid in ["root", "child"] {
            assert_eq!(
                db.rss_item("s", guid).await?.map(|item| item.status),
                Some(RssItemStatus::SeedSkipped)
            );
        }
        assert_eq!(
            db.rss_item("s", "done").await?.map(|item| item.status),
            Some(RssItemStatus::Downloaded)
        );
        sqlx::query("INSERT INTO rss_items (source_id, guid) VALUES ('s','fresh')")
            .execute(db.pool())
            .await?;
        db.update_rss_source(&feed, None).await?;
        assert_eq!(pending(&db).await?, ["fresh"]);
        let mut edited = feed;
        edited.cookies = "changed".into();
        db.update_rss_source(&edited, None).await?;
        assert_eq!(pending(&db).await?, ["fresh"]);
        edited.url.push_str("/other");
        db.update_rss_source(&edited, None).await?;
        assert!(pending(&db).await?.is_empty());
        let history = db.load_rss_items("s", 10).await?;
        assert!(history.iter().any(|row| row.guid.ends_with(":fresh")
            && row.status == RssItemStatus::SeedSkipped));
        let incoming = crate::model::RssItemInfo {
            source_id: "s".into(),
            guid: "fresh".into(),
            enclosure_url: "https://example.org/other-file".into(),
            ..Default::default()
        };
        assert_eq!(db.insert_rss_items(&[incoming]).await?, 1);
        let next = db.rss_dispatchable_items("s", 10, i64::MAX).await?;
        assert_eq!(next.len(), 1);
        assert_eq!(next[0].download_url(), "https://example.org/other-file");
        db.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn cancelled_expansion_and_empty_success_advance_only_scope_edits() -> Result<(), DbError>
    {
        let db = Db::connect("sqlite::memory:").await?;
        let root = source(false);
        let tree = source(true);
        db.insert_rss_source(&root).await?;
        db.update_rss_source(&tree, None).await?;
        assert!(baseline(&db, "s").await?);
        db.update_rss_source(&root, None).await?;
        assert!(!baseline(&db, "s").await?);
        db.update_rss_source(&tree, None).await?;
        db.update_rss_source(&tree, None).await?;
        listing(&db, &tree, &[]).await?;
        assert!(!baseline(&db, "s").await?);
        let generation: i64 =
            sqlx::query_scalar("SELECT generation FROM subscription_scopes WHERE source_id = 's'")
                .fetch_one(db.pool())
                .await?;
        assert_eq!(generation, 4);
        sqlx::query("INSERT INTO rss_items (source_id, guid) VALUES ('s','new')")
            .execute(db.pool())
            .await?;
        listing(&db, &tree, &[item("new", true)]).await?;
        assert_eq!(pending(&db).await?, ["new"]);
        db.close().await;
        Ok(())
    }

    #[tokio::test]
    async fn legacy_upgrade_and_batched_visibility_are_source_scoped() -> Result<(), DbError> {
        let db = Db::connect("sqlite::memory:").await?;
        sqlx::query(
            "INSERT INTO rss_sources (id, provider_id, url, include_existing) VALUES \
             ('s', $1, $2, 1), ('other', 'rss', 'https://example.org/feed', 0)",
        )
        .bind(FTP)
        .bind(&source(false).url)
        .execute(db.pool())
        .await?;
        sqlx::query(
            "INSERT INTO rss_items (source_id, guid) VALUES \
             ('s','0'), ('s','500'), ('s','absent'), ('other','1')",
        )
        .execute(db.pool())
        .await?;
        let tree = source(true);
        db.update_rss_source(&tree, None).await?;
        assert!(baseline(&db, "s").await?);
        assert_eq!(pending(&db).await?, ["0"]);
        let items: Vec<_> = (0..=500).map(|i| item(&i.to_string(), i != 500)).collect();
        assert_eq!(
            known(&db, "s", &items).await?,
            HashSet::from(["0".to_owned(), "500".to_owned()])
        );
        listing(&db, &tree, &items).await?;
        assert_eq!(pending(&db).await?, ["500"]);
        db.delete_rss_source("s").await?;
        db.insert_rss_source(&tree).await?;
        assert!(!baseline(&db, "s").await?);
        db.close().await;
        Ok(())
    }
}
