#![cfg(test)]
use super::{Consent, Db, Receipt};
use crate::db::NewTaskRow;
use crate::drop_input::{DropItem, digest};

fn item(key: &str) -> DropItem {
    DropItem {
        url: "https://example.test/a".into(),
        key: key.into(),
        secondary_key: None,
        bt: false,
        torrent: Vec::new(),
    }
}

#[cfg(feature = "bt")]
pub(in crate::download_manager) async fn insert_pending(
    db: &Db,
    id: &str,
    item: &DropItem,
    directory: &str,
    snapshot: &str,
) {
    let row = NewTaskRow {
        id,
        url: &item.url,
        file_name: "pending",
        save_dir: directory,
        queue_id: "main",
        unattended: true,
        bt_rule_state: snapshot,
        ..Default::default()
    };
    let receipt = Receipt {
        label: "123abc456def",
        line: 7,
        target: "out",
        item: &item.key,
        alias: None,
        task: row.id,
        bt: true,
        replacing: None,
    };
    db.insert_with_drop_receipt(&[row], None, Some(receipt), None)
        .await
        .unwrap();
}

async fn insert(
    db: &Db,
    target: &str,
    key: &str,
    task: &str,
    replacing: Option<&str>,
) -> Result<(), crate::error::DbError> {
    let row = NewTaskRow {
        id: task,
        url: "https://example.test/a",
        file_name: "a",
        save_dir: "/out",
        queue_id: "main",
        status: 2,
        ..Default::default()
    };
    db.insert_with_drop_receipt(
        &[row],
        None,
        Some(Receipt {
            label: if replacing.is_some() {
                "abcdef123456"
            } else {
                "123abc456def"
            },
            line: if replacing.is_some() { 9 } else { 0 },
            target,
            item: key,
            alias: None,
            task,
            bt: true,
            replacing,
        }),
        None,
    )
    .await?;
    Ok(())
}

#[tokio::test]
async fn http_receipt_rejects_cross_directory_reuse() -> Result<(), crate::error::DbError> {
    let db = Db::connect("sqlite::memory:").await?;
    let row = NewTaskRow {
        id: "http",
        url: "https://example.test/a",
        file_name: "a",
        save_dir: "/out",
        queue_id: "main",
        status: 1,
        ..Default::default()
    };
    db.insert_with_drop_receipt(
        &[row],
        None,
        Some(Receipt {
            label: "123abc456def",
            line: 1,
            target: "out",
            item: "item",
            alias: None,
            task: "http",
            bt: false,
            replacing: None,
        }),
        None,
    )
    .await?;
    assert!(
        !db.complete_reused_file(
            "http",
            ("/elsewhere", "a"),
            1,
            "",
            crate::file_exists::ExistsDecision::None,
            &tokio_util::sync::CancellationToken::new()
        )
        .await?
    );
    assert_eq!(
        db.load_task_by_id("http").await?.expect("task").save_dir,
        "/out"
    );
    Ok(())
}

#[tokio::test]
async fn permanent_receipts_survive_deletion_old_batches_and_restart() {
    let work = tempfile::tempdir().unwrap();
    let db = Db::open(work.path()).await.unwrap();
    // Reopen a pre-feature database without any of the new tables.
    sqlx::raw_sql("DROP TABLE drop_folder_keys; DROP TABLE drop_folder_receipts; DROP TABLE drop_folder_settings; INSERT INTO task_create_batches VALUES ('old','[]',0);").execute(db.pool()).await.unwrap();
    db.close().await;
    let db = Db::open(work.path()).await.unwrap();
    assert!(!db.drop_consent().await.unwrap().enabled);
    db.store_drop_consent(&Consent {
        identity: "grant".into(),
        generation: 2,
        enabled: true,
        bt_enabled: false,
    })
    .await
    .unwrap();
    let key = digest(b"https://example.test/a");
    insert(&db, "out", &key, "a", None).await.unwrap();
    assert!(insert(&db, "out", &key, "b", None).await.is_err());
    assert!(db.load_task_by_id("b").await.unwrap().is_none());
    insert(&db, "other", &key, "c", None).await.unwrap();
    db.delete_task("a").await.unwrap();
    sqlx::query("DELETE FROM task_create_batches")
        .execute(db.pool())
        .await
        .unwrap();
    db.close().await;
    let db = Db::open(work.path()).await.unwrap();
    assert!(db.drop_consent().await.unwrap().enabled);
    assert!(
        db.imported_keys("out", &[(1, item(&key))])
            .await
            .unwrap()
            .contains(&key)
    );
    assert!(db.drop_conflict("out", "a").await.unwrap().is_none());
    assert!(insert(&db, "out", &key, "d", Some("a")).await.is_err());
    assert!(db.load_task_by_id("d").await.unwrap().is_none());
    db.close().await;
}

#[cfg(feature = "bt")]
#[tokio::test]
async fn rescan_keeps_the_fourth_slot_during_retry_backoff() {
    let work = tempfile::tempdir().unwrap();
    let db = Db::open(work.path()).await.unwrap();
    let mut manager =
        super::super::tests::bt_test_manager(db.clone(), work.path(), Default::default());
    for id in ["a", "b", "c", "d"] {
        insert(&db, "out", &digest(id.as_bytes()), id, None)
            .await
            .unwrap();
    }
    db.update_task_status("d", 4, "timeout").await.unwrap();
    manager.retry_schedule("d", String::new(), std::time::Duration::from_secs(60));
    assert_eq!(manager.available_drop_slots().await.unwrap(), 0);
    manager.pause_task("d").await;
    assert_eq!(db.load_task_by_id("d").await.unwrap().unwrap().status, 2);
    assert!(!manager.retry.is_scheduled("d"));
    assert_eq!(manager.available_drop_slots().await.unwrap(), 0);
    manager.retry_schedule("d", String::new(), std::time::Duration::from_secs(60));
    db.update_task_status("d", 5, "").await.unwrap();
    assert_eq!(manager.available_drop_slots().await.unwrap(), 0);
    manager.retry_unschedule("d");
    assert_eq!(manager.available_drop_slots().await.unwrap(), 0);
    db.update_task_status("d", 4, "terminal").await.unwrap();
    manager.retry_schedule(
        "unrelated",
        String::new(),
        std::time::Duration::from_secs(60),
    );
    assert_eq!(manager.available_drop_slots().await.unwrap(), 1);
    insert(&db, "out", &digest(b"e"), "e", None).await.unwrap();
    assert!(!manager.may_resume_drop("d").await.unwrap());
    sqlx::query("UPDATE tasks SET url='magnet:?xt=urn:btih:0123456789012345678901234567890123456789' WHERE id='d'")
        .execute(db.pool()).await.unwrap();
    manager.pause_selected(&["d".into()]).await;
    manager.pause_task("d").await;
    manager.resume_task("d").await;
    assert_eq!(db.load_task_by_id("d").await.unwrap().unwrap().status, 4);
    assert!(!manager.may_resume_drop("d").await.unwrap());
    assert!(manager.may_resume_drop("e").await.unwrap());
    db.delete_task("e").await.unwrap();
    assert!(manager.may_resume_drop("d").await.unwrap());
    manager.shutdown().await;
    db.close().await;
}

#[cfg(feature = "bt")]
#[tokio::test]
async fn hybrid_magnets_have_one_winner_and_paused_refusals_release_capacity() {
    let work = tempfile::tempdir().unwrap();
    let db = Db::open(work.path()).await.unwrap();
    let one = digest(b"v1:first");
    let two = digest(b"v2:second");
    insert(&db, "out", &two, "v2", None).await.unwrap();
    let mut torrent = item(&one);
    torrent.secondary_key = Some(two.clone());
    assert!(
        db.imported_keys("out", &[(0, torrent)])
            .await
            .unwrap()
            .contains(&two)
    );
    insert(&db, "out", &one, "v1", None).await.unwrap();
    sqlx::query("UPDATE tasks SET bt_rule_state='pending'")
        .execute(db.pool())
        .await
        .unwrap();
    let mut tx = db.begin_write().await.unwrap();
    for (id, winner) in [("v1", true), ("v2", false), ("v1", true)] {
        assert_eq!(
            super::super::import_receipt::verify_aliases(
                &mut tx,
                id,
                Some("first"),
                Some("second")
            )
            .await
            .unwrap(),
            winner
        );
    }
    tx.commit().await.unwrap();
    assert_eq!(db.occupied_drop_slots().await.unwrap().len(), 2);
    sqlx::query("UPDATE drop_folder_receipts SET conflict=2 WHERE task_id='v2'")
        .execute(db.pool())
        .await
        .unwrap();
    assert_eq!(db.occupied_drop_slots().await.unwrap().len(), 1);
    db.delete_task("v1").await.unwrap();
    let manager = super::super::tests::bt_test_manager(db.clone(), work.path(), Default::default());
    assert!(manager.drop_refusals("out", None).await.unwrap().is_empty());
    assert!(!manager.may_resume_drop("v2").await.unwrap());
    drop(manager);
    let mut tx = db.begin_write().await.unwrap();
    assert!(
        !super::super::import_receipt::verify_aliases(&mut tx, "v2", Some("first"), Some("second"))
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    db.close().await;
}

#[cfg(feature = "bt")]
#[tokio::test]
async fn aliases_require_verified_primary_and_conflict_retry_is_single_use() {
    let work = tempfile::tempdir().unwrap();
    let db = Db::open(work.path()).await.unwrap();
    let key = digest(b"v1:first");
    let other = digest(b"v2:other");
    let alias = digest(b"v2:alias");
    insert(&db, "out", &key, "a", None).await.unwrap();
    insert(&db, "out", &other, "b", None).await.unwrap();
    let mut tx = db.begin_write().await.unwrap();
    assert!(
        !super::super::import_receipt::verify_aliases(&mut tx, "a", Some("wrong"), Some("alias"))
            .await
            .unwrap()
    );
    assert!(
        !super::super::import_receipt::verify_aliases(&mut tx, "a", Some("first"), Some("other"))
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    assert!(
        db.imported_keys("out", &[(1, item(&alias))])
            .await
            .unwrap()
            .is_empty()
    );
    let mut tx = db.begin_write().await.unwrap();
    assert!(
        super::super::import_receipt::verify_aliases(&mut tx, "a", Some("first"), Some("alias"))
            .await
            .unwrap()
    );
    tx.commit().await.unwrap();
    assert!(
        db.imported_keys("out", &[(1, item(&alias))])
            .await
            .unwrap()
            .contains(&alias)
    );
    db.delete_duplicate_torrent_task("a").await.unwrap();
    assert_eq!(
        db.drop_conflict("out", "a").await.unwrap().as_ref(),
        Some(&key)
    );
    insert(&db, "out", &key, "new", Some("a")).await.unwrap();
    assert!(insert(&db, "out", &key, "again", Some("a")).await.is_err());
    assert!(db.load_task_by_id("again").await.unwrap().is_none());
    let source: (String, i64) = sqlx::query_as(
        "SELECT source_label, source_line FROM drop_folder_receipts WHERE task_id='new'",
    )
    .fetch_one(db.pool())
    .await
    .unwrap();
    assert_eq!(source, ("abcdef123456".into(), 9));
    db.close().await;
}
