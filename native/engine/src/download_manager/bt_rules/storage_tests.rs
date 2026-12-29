use super::super::tests::{bt_test_config, bt_test_manager};
use super::{Db, DbError, Identity, KEY, Outcome, Policy, Snapshot, admission, new_state};
use crate::selection::BtFileChoice;
use futures_util::FutureExt;
use sqlx::{AssertSqlSafe, Connection};
use std::path::Path;

#[tokio::test]
async fn sqlite_bt_rule_upgrade_and_retry() {
    let work = tempfile::tempdir().unwrap();
    let url = crate::db::sqlite_url(&work.path().join("tasks.db"));
    exercise_storage(&url, work.path()).await;
    work.close().unwrap();
}

#[tokio::test]
#[ignore = "requires PG_TEST_URL with permission to create a disposable database (PostgreSQL 13+)"]
async fn pg_smoke_bt_rule_upgrade_and_retry() {
    let work = tempfile::tempdir().unwrap();
    let mut url = url::Url::parse(&std::env::var("PG_TEST_URL").unwrap()).unwrap();
    assert!(!url.query_pairs().any(|(key, _)| key == "dbname"));
    let mut admin = sqlx::PgConnection::connect(url.as_str()).await.unwrap();
    // Never remove a column from the caller's database, even for a disposable test URL.
    let name = format!("bt_rules_{}", uuid::Uuid::new_v4().simple());
    url.set_path(&name);
    sqlx::raw_sql(AssertSqlSafe(format!("CREATE DATABASE {name}")))
        .execute(&mut admin)
        .await
        .unwrap();
    let result = std::panic::AssertUnwindSafe(exercise_storage(url.as_str(), work.path()))
        .catch_unwind()
        .await;
    sqlx::raw_sql(AssertSqlSafe(format!("DROP DATABASE {name} WITH (FORCE)")))
        .execute(&mut admin)
        .await
        .unwrap();
    admin.close().await.unwrap();
    work.close().unwrap();
    if let Err(panic) = result {
        std::panic::resume_unwind(panic);
    }
}

async fn exercise_storage(url: &str, work: &Path) {
    let db = Db::connect(url).await.unwrap();
    sqlx::query("ALTER TABLE tasks DROP COLUMN bt_rule_state")
        .execute(db.pool())
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO tasks (id,url,file_name,save_dir,created_at,status,bt_selected_files)
         VALUES ('legacy','torrent-file://local','old.bin',$1,'2026-01-01',2,'0,3,0,x'),
                ('import','torrent-file://local','new.bin',$1,'2026-01-02',0,'')",
    )
    .bind(work.to_string_lossy().as_ref())
    .execute(db.pool())
    .await
    .unwrap();
    db.close().await;

    let db = Db::connect(url).await.unwrap();
    let legacy = admission(&db, "legacy").await.unwrap();
    // 旧记录里的重复和非数字不能让普通任务无法恢复。
    assert_eq!(legacy.indices, [0, 3]);
    assert_eq!(
        db.load_bt_selected_files("legacy").await.unwrap(),
        Some(vec![0, 3])
    );
    assert!(!legacy.all && !legacy.needs_decision());
    let task = db.load_task_by_id("legacy").await.unwrap().unwrap();
    assert_eq!(task.file_name, "old.bin");
    assert_eq!(task.status, 2);
    for (corrupt, kept) in [
        ("1,bad,3", vec![1, 3]),
        ("0,0", vec![0]),
        ("1,", vec![1]),
        ("2,2147483648", vec![2]),
    ] {
        sqlx::query("UPDATE tasks SET bt_selected_files=$1 WHERE id='legacy'")
            .bind(corrupt)
            .execute(db.pool())
            .await
            .unwrap();
        assert_eq!(
            db.load_bt_selected_files("legacy").await.unwrap(),
            Some(kept.clone())
        );
        assert_eq!(admission(&db, "legacy").await.unwrap().indices, kept);
        // 规则任务的同一份值说明状态损坏。
        assert!(matches!(
            Db::decode_bt_indices(corrupt),
            Err(DbError::InvalidConfig(_))
        ));
    }

    let policy = Policy::parse(
        r#"{"enabled":true,"includeExtensions":["mkv"],"excludeExtensions":[],"minSizeMiB":0,"keepSubtitles":true}"#,
    )
    .unwrap();
    db.set_config(KEY, &serde_json::to_string(&policy).unwrap())
        .await
        .unwrap();
    let canonical = new_state(Some(&policy), true).unwrap();
    let before = canonical.replace("\"formatVersion\":1,", "");
    assert_ne!(before, canonical);
    // Both the snapshot and the embedded policy predate formatVersion. Read
    // without rewriting; CAS below must still match these exact legacy bytes.
    for invalid in [
        canonical.replacen("\"formatVersion\":1", "\"formatVersion\":2", 1),
        canonical
            .replace("\"policy\":{", "\"policy\":{\"formatVersion\":2,")
            .replace(
                "\"formatVersion\":2,\"formatVersion\":1",
                "\"formatVersion\":2",
            ),
        canonical.replacen("\"formatVersion\":1", "\"formatVersion\":null", 1),
        canonical.replacen(
            "\"formatVersion\":1",
            "\"formatVersion\":1,\"formatVersion\":1",
            1,
        ),
        r#"[1,{},true,1,null,"Pending"]"#.to_owned(),
    ] {
        sqlx::query("UPDATE tasks SET bt_rule_state=$1 WHERE id='import'")
            .bind(&invalid)
            .execute(db.pool())
            .await
            .unwrap();
        assert!(admission(&db, "import").await.is_err());
    }
    sqlx::query("UPDATE tasks SET bt_rule_state=$1 WHERE id='import'")
        .bind(&before)
        .execute(db.pool())
        .await
        .unwrap();
    // Retry goes through resume_task. Keep the scheduler offline while testing its receipt.
    let manager = |db: &Db| {
        let mut config = bt_test_config(0);
        config.enabled = false;
        bt_test_manager(db.clone(), work, config)
    };
    let identity = || Identity {
        v1: Some("ab".repeat(20)),
        v2: None,
    };
    let no_match = BtFileChoice {
        indices: vec![],
        save_dir: None,
        custom_name: None,
    };
    assert!(
        !manager(&db)
            .store_bt_rule("import", &before, identity(), Some(&no_match))
            .await
            .unwrap()
    );
    db.close().await;

    let db = Db::connect(url).await.unwrap();
    let mut first = manager(&db);
    let task = db.load_task_by_id("import").await.unwrap().unwrap();
    assert_eq!(task.status, 4);
    assert_eq!(task.error_message, "bt_rule_no_match");
    assert_eq!(
        first.bt_rule_rejection("import").await.unwrap(),
        Some((1, "bt_rule_no_match"))
    );
    assert!(matches!(
        admission(&db, "import").await,
        Err(DbError::InvalidConfig(reason)) if reason == "bt_rule_no_match"
    ));
    let next = Policy::parse(
        r#"{"enabled":true,"includeExtensions":["mp4"],"excludeExtensions":[],"minSizeMiB":0,"keepSubtitles":true}"#,
    )
    .unwrap();
    db.set_config(KEY, &serde_json::to_string(&next).unwrap())
        .await
        .unwrap();
    let mut second = manager(&db);
    let (a, b) = tokio::join!(
        first.retry_bt_rule_import("import", 1),
        second.retry_bt_rule_import("import", 1)
    );
    assert_ne!(a.unwrap(), b.unwrap(), "only one receipt may be consumed");
    let raw: String = sqlx::query_scalar("SELECT bt_rule_state FROM tasks WHERE id='import'")
        .fetch_one(db.pool())
        .await
        .unwrap();
    let encoded: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(encoded["formatVersion"], 1);
    assert_eq!(encoded["policy"]["formatVersion"], 1);
    assert_eq!(encoded["revision"], 2);
    let pending: Snapshot = serde_json::from_str(&raw).unwrap();
    assert_eq!(pending.policy, next);
    assert_eq!(pending.revision, 2);
    assert_eq!(pending.verified, Some(identity()));
    assert!(matches!(pending.result, Outcome::Pending));
    assert!(admission(&db, "import").await.unwrap().needs_decision());
    let mut active = bt_test_manager(db.clone(), work, bt_test_config(0));
    for (result, selection) in [
        ("Pending", ""),
        ("Selected", "all"),
        ("Selected", "1"),
        ("NoMatch", ""),
    ] {
        let mut future = encoded.clone();
        future["formatVersion"] = 99.into();
        future["result"] = result.into();
        let raw_future = future.to_string();
        sqlx::query(
            "UPDATE tasks SET bt_rule_state=$1,bt_selected_files=$2,status=2 WHERE id='import'",
        )
        .bind(&raw_future)
        .bind(selection)
        .execute(db.pool())
        .await
        .unwrap();
        active.resume_task("import").await;
        let failed = active.receipts.try_next().expect("start rejection");
        active.on_task_done(failed).await;
        assert!(!active.bt_port_status().running);
        assert!(active.retry_bt_rule_import("import", 2).await.is_err());
        let values: (String, String) =
            sqlx::query_as("SELECT bt_rule_state,bt_selected_files FROM tasks WHERE id='import'")
                .fetch_one(db.pool())
                .await
                .unwrap();
        assert_eq!(values, (raw_future, selection.to_owned()));
        assert_eq!(
            db.load_task_by_id("import").await.unwrap().unwrap().status,
            4
        );
    }
    db.update_task_status("import", 3, "").await.unwrap();
    db.update_task_seeding_status(
        "import",
        crate::bt_seeding::SeedingStopReason::RatioReached.as_i32(),
        "limit",
    )
    .await
    .unwrap();
    let task = db.load_task_by_id("import").await.unwrap().unwrap();
    assert!(active.try_resume_seeding("import", &task).await);
    assert!(db.list_seed_limits_exempt_ids().await.unwrap().is_empty());
    assert!(active.auto_reseed_on_start(vec![task]).await.is_empty());
    assert_eq!(
        db.load_task_by_id("import")
            .await
            .unwrap()
            .unwrap()
            .seeding_status,
        crate::model::SEEDING_STATUS_QUEUED
    );
    assert!(!active.bt_port_status().running);
    active.shutdown().await;
    sqlx::query(
        "UPDATE tasks SET bt_rule_state=$1,bt_selected_files='',seeding_status=0 WHERE id='import'",
    )
    .bind(&raw)
    .execute(db.pool())
    .await
    .unwrap();

    // The old worker must not overwrite the new revision, even after it becomes active.
    db.update_task_status("import", 1, "").await.unwrap();
    assert!(matches!(
        first
            .store_bt_rule("import", &before, identity(), Some(&no_match))
            .await,
        Err(DbError::InvalidConfig(_))
    ));
    db.set_config(KEY, &serde_json::to_string(&policy).unwrap())
        .await
        .unwrap();
    let matched = BtFileChoice {
        indices: vec![1],
        ..no_match
    };
    assert!(
        !first
            .store_bt_rule("import", &raw, identity(), Some(&matched))
            .await
            .unwrap()
    );
    assert!(!second.retry_bt_rule_import("import", 1).await.unwrap());
    assert_eq!(
        first.bt_rule_rejection("import").await.unwrap(),
        Some((2, "bt_rule_changed"))
    );
    assert_eq!(db.load_bt_selected_files("import").await.unwrap(), None);
    db.close().await;
}
