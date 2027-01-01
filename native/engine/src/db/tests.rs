use super::*;
use crate::db::config::CONFIG_UPSERT;
use crate::db::schema::POSTGRES_SCHEMA;
use crate::db::schema::SQLITE_SCHEMA;
use crate::model::MAIN_QUEUE_ID;
use crate::model::RssSourceInfo;
use crate::model::SourceBytes;
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU32, Ordering};
use tokio_util::sync::CancellationToken;

static TEST_COUNTER: AtomicU32 = AtomicU32::new(0);

/// Open a fresh Db in a unique temporary directory.
/// Returns (Db, dir_path) — caller should clean up via [`close_test_db`].
///
/// 目录名带纳秒时间戳：nextest 每测试一个进程（计数器恒 0），唯一性不能
/// 押在 pid 上——Windows 激进复用 pid，历史上残留库（见 close_test_db）
/// 会被 pid 复用后的测试进程继承，产生「多出陈旧任务行」的偶发失败。
async fn open_test_db() -> (Db, std::path::PathBuf) {
    let n = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let dir = std::env::temp_dir().join(format!(
        "fluxdown_test_{}_{}_{}",
        std::process::id(),
        nanos,
        n
    ));
    // 双保险：目录已存在（极端命名碰撞/上次清理失败）时先清空。

    if let Err(error) = std::fs::remove_dir_all(&dir) {
        assert_eq!(
            error.kind(),
            std::io::ErrorKind::NotFound,
            "clean test path: {error}"
        );
    }
    std::fs::create_dir_all(&dir).expect("create temp dir");
    let db = Db::open(&dir).await.expect("open test db");
    (db, dir)
}

/// 关闭连接池后再删除测试目录。Windows 上 sqlite 文件句柄未释放时
/// `remove_dir_all` 会静默失败——残留目录曾在 temp 累积 1400+ 个，且是
/// 历史 flaky（陈旧库被继承）的根因，必须先 close 再删。
async fn close_test_db(db: &Db, dir: std::path::PathBuf) {
    db.close().await;

    if let Err(error) = std::fs::remove_dir_all(dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("best-effort test directory cleanup: {error}");
    }
}

async fn insert_task(db: &Db, id: &str) {
    db.insert_task(
        id,
        "http://example.com/file.bin",
        "file.bin",
        "/tmp",
        1,
        0,
        "",
        "",
        "",
        0,
    )
    .await
    .expect("insert task");
}

/// 空闲收缩只关多余的空闲连接：留下的那条继续可用，WAL 不被 checkpoint 删除
/// （否则下次查询重建 `-wal` / `-shm`，空闲时唤醒 NAS 硬盘）。
#[tokio::test]
async fn release_idle_memory_keeps_one_connection_and_the_wal() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "before").await;
    let held = futures_util::future::join_all((0..3).map(|_| db.pool.acquire()))
        .await
        .into_iter()
        .collect::<Result<Vec<_>, _>>()
        .expect("three concurrent connections");
    drop(held);
    let size = db.pool.size();
    assert!(size >= 3, "pool grew to {size}");
    // 归还连接池是 drop 后异步完成的。
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while db.pool.num_idle() < size as usize {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("connections return to the pool");

    let closed = db.release_idle_memory().await.expect("release");
    assert!(closed >= 2, "closed {closed}");
    assert_eq!(db.pool.size(), 1);
    assert!(
        dir.join("flux_down.db-wal").exists(),
        "the last connection stays open, so the WAL is not checkpointed away"
    );
    assert_eq!(db.release_idle_memory().await.expect("second release"), 0);

    insert_task(&db, "after").await;
    assert!(db.load_task_by_id("before").await.expect("read").is_some());
    assert!(db.load_task_by_id("after").await.expect("read").is_some());
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn settle_ftp_source_change_resets_whenever_the_file_differs() {
    let (db, dir) = open_test_db().await;
    for id in ["swapped", "same", "untouched", "rewritten"] {
        insert_task(&db, id).await;
        db.set_task_validator(id, "", "old").await.expect("mtime");
        db.update_task_total_bytes(id, 1_000_000)
            .await
            .expect("total");
        db.insert_segments(id, &[(0, 0, 499_999), (1, 500_000, 999_999)])
            .await
            .expect("segments");
    }
    db.update_task_url("swapped", "ftp://example.com/other.bin")
        .await
        .expect("swap url");
    db.update_task_url("same", "ftp://cdn.example.com/file.bin?sig=new")
        .await
        .expect("refresh url");

    // 新文件只大 1 KB：在 CDN 漂移容差内，换源后仍必须判为另一个文件。
    assert!(
        db.settle_ftp_source_change("swapped", 1_001_024, "old")
            .await
            .expect("settle")
    );
    assert!(db.load_segments("swapped").await.expect("segs").is_empty());
    let swapped = db
        .load_task_by_id("swapped")
        .await
        .expect("load")
        .expect("exists");
    assert_eq!(
        (swapped.total_bytes, swapped.downloaded_bytes),
        (1_001_024, 0)
    );
    // 重置后按新大小续传。
    assert!(
        !db.settle_ftp_source_change("swapped", 1_001_024, "old")
            .await
            .expect("settle")
    );

    // 镜像的修改时间可以不同，换链接后大小相同就续传。
    assert!(
        !db.settle_ftp_source_change("same", 1_000_000, "new")
            .await
            .expect("settle")
    );
    assert_eq!(db.load_segments("same").await.expect("segs").len(), 2);

    // 探测不到大小和时间时无从判断，保留进度。
    assert!(
        !db.settle_ftp_source_change("untouched", 0, "")
            .await
            .expect("settle")
    );
    assert_eq!(db.load_segments("untouched").await.expect("segs").len(), 2);
    // 链接没变，服务器上的文件被替换：旧残片同样不能续传。
    assert!(
        db.settle_ftp_source_change("untouched", 2_000_000, "")
            .await
            .expect("settle")
    );
    assert!(
        db.load_segments("untouched")
            .await
            .expect("segs")
            .is_empty()
    );
    assert!(
        db.settle_ftp_source_change("rewritten", 1_000_000, "new")
            .await
            .expect("settle")
    );
    assert!(
        db.load_segments("rewritten")
            .await
            .expect("segs")
            .is_empty()
    );

    close_test_db(&db, dir).await;
}
#[tokio::test]
async fn confirmed_file_replacement_only_resets_pending_hls() {
    let (db, dir) = open_test_db().await;
    for id in ["swapped", "same", "untouched"] {
        insert_task(&db, id).await;
        db.update_task_total_bytes(id, 1_000_000)
            .await
            .expect("total");
        db.insert_segments(id, &[(0, 0, 499_999), (1, 500_000, 999_999)])
            .await
            .expect("segments");
    }
    db.set_config("hls_resume_swapped", "2:700:0")
        .await
        .expect("checkpoint");
    db.update_task_url("swapped", "http://example.com/other.bin")
        .await
        .expect("swap url");
    db.update_task_url("same", "http://cdn.example.com/file.bin?sig=new")
        .await
        .expect("refresh url");

    // 即使大小相同也不能将 HLS 分片当作文件前缀。
    assert!(
        db.settle_source_change("swapped", 1_000_000)
            .await
            .expect("settle")
    );
    assert!(db.load_segments("swapped").await.expect("segs").is_empty());
    let swapped = db
        .load_task_by_id("swapped")
        .await
        .expect("load")
        .expect("exists");
    assert_eq!(
        (swapped.total_bytes, swapped.downloaded_bytes),
        (1_000_000, 0)
    );
    assert!(
        db.get_config("hls_resume_swapped")
            .await
            .expect("checkpoint")
            .is_none()
    );
    assert!(
        !db.settle_source_change("swapped", 2_000_000)
            .await
            .expect("settle")
    );

    assert!(
        !db.settle_source_change("same", 1_000_000)
            .await
            .expect("settle")
    );
    assert_eq!(db.load_segments("same").await.expect("segs").len(), 2);

    assert!(
        !db.settle_source_change("untouched", 2_000_000)
            .await
            .expect("settle")
    );
    assert_eq!(db.load_segments("untouched").await.expect("segs").len(), 2);

    close_test_db(&db, dir).await;
}
fn activity(task_id: &str, message: &str, timestamp_ms: i64) -> crate::model::TaskActivity {
    crate::model::TaskActivity {
        id: 0,
        task_id: task_id.to_owned(),
        timestamp_ms,
        kind: "retry".to_owned(),
        message: message.to_owned(),
        status: None,
    }
}

#[tokio::test]
async fn activity_pagination_reopen_and_delete_preserve_monotonic_ids() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "a").await;
    insert_task(&db, "b").await;
    let now = crate::model::timestamp_ms();
    let mut ids = Vec::new();
    for (task_id, text) in [
        ("a", "first"),
        ("b", "other"),
        ("a", "second"),
        ("a", "third"),
        ("a", "fourth"),
    ] {
        ids.push(
            db.append_task_activity(&activity(task_id, text, now))
                .await
                .expect("append")
                .expect("task exists")
                .id,
        );
    }
    let query = crate::model::TaskActivityQuery {
        task_id: "a".into(),
        limit: 2,
        ..Default::default()
    };
    let latest = db.query_task_activity(&query).await.expect("latest");
    assert_eq!(
        latest.entries.iter().map(|a| a.id).collect::<Vec<_>>(),
        vec![ids[3], ids[4]]
    );
    assert!(latest.has_more);
    assert_eq!(
        (latest.oldest_id, latest.newest_id),
        (Some(ids[0]), Some(ids[4]))
    );
    assert!(!latest.truncated);
    let older = db
        .query_task_activity(&crate::model::TaskActivityQuery {
            before_id: Some(ids[3]),
            ..query.clone()
        })
        .await
        .expect("older");
    assert_eq!(
        older.entries.iter().map(|a| a.id).collect::<Vec<_>>(),
        vec![ids[0], ids[2]]
    );
    assert!(!older.has_more);
    let catchup = db
        .query_task_activity(&crate::model::TaskActivityQuery {
            after_id: Some(ids[0]),
            ..query.clone()
        })
        .await
        .expect("catchup");
    assert_eq!(
        catchup.entries.iter().map(|a| a.id).collect::<Vec<_>>(),
        vec![ids[2], ids[3]]
    );
    assert!(catchup.has_more);
    assert!(matches!(
        db.query_task_activity(&crate::model::TaskActivityQuery {
            before_id: Some(ids[4]),
            after_id: Some(ids[0]),
            ..query
        })
        .await,
        Err(DbError::InvalidActivityQuery(_))
    ));
    db.pool.close().await;
    let reopened = Db::open(&dir).await.expect("reopen");
    let page = reopened
        .query_task_activity(&crate::model::TaskActivityQuery {
            task_id: "a".into(),
            ..Default::default()
        })
        .await
        .expect("persisted history");
    assert_eq!(page.entries.len(), 4);
    reopened.delete_task("a").await.expect("delete");
    assert!(
        reopened
            .query_task_activity(&crate::model::TaskActivityQuery {
                task_id: "a".into(),
                ..Default::default()
            })
            .await
            .expect("history after deletion")
            .entries
            .is_empty()
    );
    insert_task(&reopened, "a").await;
    let new_id = reopened
        .append_task_activity(&activity("a", "new", now))
        .await
        .expect("append after delete")
        .expect("exists")
        .id;
    assert!(new_id > ids[4]);
    reopened
        .delete_tasks_batch(&["b".to_owned()])
        .await
        .expect("batch delete");
    assert!(
        reopened
            .query_task_activity(&crate::model::TaskActivityQuery {
                task_id: "b".into(),
                ..Default::default()
            })
            .await
            .expect("history after batch deletion")
            .entries
            .is_empty()
    );
    close_test_db(&reopened, dir).await;
}

#[tokio::test]
async fn activity_retention_reports_real_per_task_boundary() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "a").await;
    insert_task(&db, "b").await;
    let now = crate::model::timestamp_ms();
    let expired = db
        .append_task_activity(&activity(
            "a",
            "expired",
            now - TASK_ACTIVITY_MAX_AGE_MS - 1,
        ))
        .await
        .expect("append old")
        .expect("exists")
        .id;
    let first = db
        .append_task_activity(&activity("a", "first", now))
        .await
        .expect("append")
        .expect("exists")
        .id;
    let unrelated = db
        .append_task_activity(&activity("b", "unrelated", now))
        .await
        .expect("append")
        .expect("exists")
        .id;
    let second = db
        .append_task_activity(&activity("a", "second", now))
        .await
        .expect("append")
        .expect("exists")
        .id;
    {
        let _guard = db.activity_lock.lock().await;
        let mut tx = db.pool.begin().await.expect("retention transaction");
        prune_task_activity(&mut tx, now - TASK_ACTIVITY_MAX_AGE_MS, 2)
            .await
            .expect("prune capacity");
        tx.commit().await.expect("commit");
    }
    let page = db
        .query_task_activity(&crate::model::TaskActivityQuery {
            task_id: "a".into(),
            after_id: Some(expired),
            ..Default::default()
        })
        .await
        .expect("after expired cursor");
    assert_eq!(
        page.entries.iter().map(|a| a.id).collect::<Vec<_>>(),
        vec![second]
    );
    assert!(page.truncated);
    assert_eq!(
        (page.oldest_id, page.newest_id),
        (Some(second), Some(second))
    );
    let other = db
        .query_task_activity(&crate::model::TaskActivityQuery {
            task_id: "b".into(),
            ..Default::default()
        })
        .await
        .expect("other task");
    assert_eq!(other.entries[0].id, unrelated);
    assert!(!other.truncated);
    assert!(second > first);
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn activity_capacity_prune_has_hysteresis_and_aggregates_retention_per_task() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "a").await;
    insert_task(&db, "b").await;
    let now = crate::model::timestamp_ms();
    let cutoff = now - TASK_ACTIVITY_MAX_AGE_MS;
    // 容量 20 → 高水位 22；a/b 交替写入，共 22 条正好停在高水位，不清理。
    let first: Vec<_> = (0..22)
        .map(|i| activity(if i % 2 == 0 { "a" } else { "b" }, "m", now))
        .collect();
    let saved = db
        .append_task_activities_pruning(&first, cutoff, 20)
        .await
        .expect("append to high water");
    let ids: Vec<i64> = saved
        .iter()
        .map(|s| s.as_ref().expect("saved").id)
        .collect();
    let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM task_activity")
        .fetch_one(&db.pool)
        .await
        .expect("count");
    assert_eq!(count, 22, "未超过高水位不得清理");
    let retention_rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM task_activity_retention")
        .fetch_one(&db.pool)
        .await
        .expect("retention count");
    assert_eq!(retention_rows, 0);

    // 预置 b 的水位高于即将清理的边界，验证 upsert 取较大值而非被覆盖。
    let b_preset = ids[21] + 1_000;
    sqlx::query(
        "INSERT INTO task_activity_retention (task_id, pruned_through_id) VALUES ('b', $1)",
    )
    .bind(b_preset)
    .execute(&db.pool)
    .await
    .expect("preset retention");

    // 第 23 条越过高水位：一次清回 20 条，即删除最旧 3 条（ids[0..3]）。
    db.append_task_activities_pruning(&[activity("a", "m", now)], cutoff, 20)
        .await
        .expect("cross high water");
    let remaining: Vec<i64> = sqlx::query_scalar("SELECT id FROM task_activity ORDER BY id")
        .fetch_all(&db.pool)
        .await
        .expect("remaining");
    assert_eq!(remaining.len(), 20);
    assert_eq!(remaining[0], ids[3]);
    // 被删：ids[0]=a, ids[1]=b, ids[2]=a → a 的边界是 ids[2]，b 的是 ids[1] 但预置更大。
    let a_through: i64 = sqlx::query_scalar(
        "SELECT pruned_through_id FROM task_activity_retention WHERE task_id = 'a'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("a retention");
    assert_eq!(a_through, ids[2]);
    let b_through: i64 = sqlx::query_scalar(
        "SELECT pruned_through_id FROM task_activity_retention WHERE task_id = 'b'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("b retention");
    assert_eq!(b_through, b_preset, "retention 不得回退");
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn activity_batch_is_one_ordered_transaction_with_one_prune_and_no_orphans() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "a").await;
    insert_task(&db, "b").await;
    let now = crate::model::timestamp_ms();
    let batch = [
        activity("a", "a1", now),
        activity("ghost", "orphan", now),
        activity("b", "b1", now),
        activity("a", "a2", now),
        activity("a", "a3", now),
    ];
    // 容量 3：批内 4 条有效行，裁剪边界落在批内最早的一条（a1）上。
    let saved = db
        .append_task_activities_pruning(&batch, now - TASK_ACTIVITY_MAX_AGE_MS, 3)
        .await
        .expect("batch append");
    assert_eq!(saved.len(), batch.len());
    assert!(
        saved[1].is_none(),
        "deleted task must not get an orphan row"
    );
    let ids: Vec<i64> = [0, 2, 3, 4]
        .iter()
        .map(|&i| saved[i].as_ref().expect("task exists").id)
        .collect();
    assert!(
        ids.windows(2).all(|w| w[0] < w[1]),
        "ids follow batch order"
    );
    assert_eq!(saved[0].as_ref().map(|a| a.message.as_str()), Some("a1"));

    let remaining: Vec<i64> = sqlx::query_scalar("SELECT id FROM task_activity ORDER BY id")
        .fetch_all(&db.pool)
        .await
        .expect("remaining rows");
    assert_eq!(remaining, ids[1..].to_vec());
    let pruned_through: i64 = sqlx::query_scalar(
        "SELECT pruned_through_id FROM task_activity_retention WHERE task_id = 'a'",
    )
    .fetch_one(&db.pool)
    .await
    .expect("retention row for a");
    assert_eq!(pruned_through, ids[0]);
    let b_retention: Option<i64> = sqlx::query_scalar(
        "SELECT pruned_through_id FROM task_activity_retention WHERE task_id = 'b'",
    )
    .fetch_optional(&db.pool)
    .await
    .expect("retention row for b");
    assert_eq!(b_retention, None);

    assert!(
        db.append_task_activities(&[])
            .await
            .expect("empty batch")
            .is_empty()
    );
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn activity_batch_rolls_back_entirely_when_the_store_fails() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "a").await;
    let now = crate::model::timestamp_ms();
    sqlx::query("DROP TABLE task_activity_retention")
        .execute(&db.pool)
        .await
        .expect("break retention bookkeeping");
    // 容量 1 的裁剪必然删除行并写 retention 表 → 失败 → 批内已插入的行必须回滚。
    let batch = [activity("a", "x", now), activity("a", "y", now)];
    assert!(
        db.append_task_activities_pruning(&batch, now - TASK_ACTIVITY_MAX_AGE_MS, 1)
            .await
            .is_err()
    );
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM task_activity")
        .fetch_one(&db.pool)
        .await
        .expect("count");
    assert_eq!(rows, 0);
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn activity_journal_backlog_is_persisted_in_order_and_published_one_by_one() {
    struct RecordingSink(std::sync::Mutex<Vec<crate::model::TaskActivity>>);
    impl crate::events::EventSink for RecordingSink {
        fn emit(&self, event: crate::events::EngineEvent) {
            if let crate::events::EngineEvent::TaskActivityAdded(activity) = event {
                self.0
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .push(activity);
            }
        }
    }
    let (db, dir) = open_test_db().await;
    insert_task(&db, "a").await;
    let sink = std::sync::Arc::new(RecordingSink(std::sync::Mutex::new(Vec::new())));
    let journal = crate::task_activity::JournalSink::start(db.clone(), sink.clone());
    // 积压远超单批上限：必须分批落库，且发布顺序 = 入队顺序。
    let total: i32 = 700;
    for index in 0..total {
        crate::events::EventSink::emit(
            journal.as_ref(),
            crate::events::EngineEvent::SegmentSplit {
                task_id: "a".to_owned(),
                parent_index: index,
                parent_new_end: 0,
                child_index: index + 1,
                child_start: 0,
                child_end: 0,
                is_proactive: true,
                total_segments: 2,
            },
        );
    }
    journal.flush().await.expect("flush backlog");
    let published = sink
        .0
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .clone();
    assert_eq!(published.len(), total as usize);
    assert!(published.windows(2).all(|w| w[0].id < w[1].id));
    for (index, entry) in published.iter().enumerate() {
        assert!(
            entry
                .message
                .starts_with(&format!("segment {index} split ")),
            "entry {index}: {}",
            entry.message
        );
    }
    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM task_activity")
        .fetch_one(&db.pool)
        .await
        .expect("count");
    assert_eq!(rows, i64::from(total));
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn activity_db_failure_does_not_commit_or_report_success() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "a").await;
    struct RecordingSink(std::sync::Mutex<Vec<crate::model::TaskActivity>>);
    impl crate::events::EventSink for RecordingSink {
        fn emit(&self, event: crate::events::EngineEvent) {
            if let crate::events::EngineEvent::TaskActivityAdded(entry) = event {
                self.0
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .push(entry);
            }
        }
    }
    let sink = RecordingSink(std::sync::Mutex::new(Vec::new()));
    let saved = crate::task_activity::record(&db, &sink, "a", "retry", "HTTP 503", None)
        .await
        .expect("first record")
        .expect("task exists");
    assert_eq!(
        sink.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .as_slice(),
        &[saved]
    );

    sqlx::query("DROP TABLE task_activity")
        .execute(&db.pool)
        .await
        .expect("simulate broken activity store");
    assert!(
        crate::task_activity::record(&db, &sink, "a", "retry", "disk failure", None)
            .await
            .is_err()
    );
    assert_eq!(
        sink.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .len(),
        1
    );
    close_test_db(&db, dir).await;
}
#[tokio::test]
async fn activity_closed_pool_flush_returns_error_without_publishing_false_success() {
    struct RecordingSink(std::sync::Mutex<Vec<crate::model::TaskActivity>>);
    impl crate::events::EventSink for RecordingSink {
        fn emit(&self, event: crate::events::EngineEvent) {
            if let crate::events::EngineEvent::TaskActivityAdded(activity) = event {
                self.0
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .push(activity);
            }
        }
    }
    let (db, dir) = open_test_db().await;
    insert_task(&db, "a").await;
    let sink = std::sync::Arc::new(RecordingSink(std::sync::Mutex::new(Vec::new())));
    let journal = crate::task_activity::JournalSink::start(db.clone(), sink.clone());
    db.pool.close().await;
    crate::events::EventSink::emit(
        journal.as_ref(),
        crate::events::EngineEvent::SegmentSplit {
            task_id: "a".to_owned(),
            parent_index: 0,
            parent_new_end: 99,
            child_index: 1,
            child_start: 100,
            child_end: 199,
            is_proactive: true,
            total_segments: 2,
        },
    );
    let error = tokio::time::timeout(std::time::Duration::from_secs(3), journal.flush())
        .await
        .expect("flush must not hang on closed pool")
        .expect_err("storage failure must be reported");
    assert!(!error.is_empty());
    assert!(
        sink.0
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_empty()
    );
    close_test_db(&db, dir).await;
}
#[tokio::test]
async fn activity_status_edges_do_not_persist_periodic_progress_and_keep_full_error() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "a").await;
    let journal =
        crate::task_activity::JournalSink::start(db.clone(), std::sync::Arc::new(crate::NoopSink));
    let emit = |bytes, status, error: &str| {
        crate::events::EventSink::emit(
            journal.as_ref(),
            crate::events::EngineEvent::TaskProgress {
                task_id: "a".to_owned(),
                status,
                downloaded_bytes: bytes,
                total_bytes: 10_000,
                speed: 100,
                file_name: "a.bin".to_owned(),
                save_dir: "/tmp".to_owned(),
                url: "https://example.test/a.bin".to_owned(),
                error_message: error.to_owned(),
                upload_speed_bps: 0,
                uploaded_bytes: 0,
                seeding_status: 0,
                seeding_message: String::new(),
                seeding_time_secs: 0,
            },
        );
    };
    for i in 0..20 {
        emit(i * 100, 1, "");
    }
    let full_error = format!("HTTP 503: {}", "x".repeat(1024));
    emit(2_000, 4, &full_error);
    journal.flush().await.expect("persist all state edges");
    let page = db
        .query_task_activity(&crate::model::TaskActivityQuery {
            task_id: "a".into(),
            ..Default::default()
        })
        .await
        .expect("history");
    assert_eq!(
        page.entries.len(),
        2,
        "periodic progress must not be journaled"
    );
    assert_eq!(page.entries[0].kind, "status");
    assert_eq!(page.entries[0].status, Some(1));
    assert!(
        page.entries[0].message.is_empty(),
        "status label belongs to localized UI"
    );
    assert_eq!(page.entries[1].kind, "error");
    assert_eq!(page.entries[1].message, full_error);
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn group_crud_roundtrip() {
    let (db, dir) = open_test_db().await;
    db.insert_group(
        "g1",
        "我的相册",
        "https://pan.example.com/s/x",
        "/tmp/我的相册",
        "/tmp",
    )
    .await
    .expect("insert group");
    let groups = db.load_all_groups().await.expect("load groups");
    assert_eq!(groups.len(), 1);
    assert_eq!(groups[0].group_id, "g1");
    assert_eq!(groups[0].name, "我的相册");

    let loaded = db.load_group_by_id("g1").await.expect("load by id");
    assert!(loaded.is_some());
    assert!(
        db.load_group_by_id("missing")
            .await
            .expect("load missing")
            .is_none()
    );

    db.rename_group("g1", "新名字").await.expect("rename");
    let renamed = db
        .load_group_by_id("g1")
        .await
        .expect("load renamed")
        .expect("exists");
    assert_eq!(renamed.name, "新名字");

    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn seed_upload_limit_column_roundtrip() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "t-seed").await;
    // 新库/迁移库默认 0（无单任务限制）。
    let task = db
        .load_task_by_id("t-seed")
        .await
        .expect("load task")
        .expect("task exists");
    assert_eq!(task.seed_upload_limit_bps, 0);

    db.set_task_seed_limits("t-seed", 1500, -1, -2, 30, 256_000)
        .await
        .expect("set seed limits");
    let task = db
        .load_task_by_id("t-seed")
        .await
        .expect("load task")
        .expect("task exists");
    assert_eq!(task.seed_ratio_limit_milli, 1500);
    assert_eq!(task.seed_inactive_time_limit_minutes, 30);
    assert_eq!(task.seed_upload_limit_bps, 256_000);

    // 负值钳到 0（无限制）；比率哨兵钳到 -2。
    db.set_task_seed_limits("t-seed", -9, -2, -2, -2, -5)
        .await
        .expect("set seed limits");
    let task = db
        .load_task_by_id("t-seed")
        .await
        .expect("load task")
        .expect("task exists");
    assert_eq!(task.seed_ratio_limit_milli, -2);
    assert_eq!(task.seed_upload_limit_bps, 0);

    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn piece_picking_update_leaves_the_omitted_option_alone() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "t-bt").await;
    let load = || async {
        let task = db
            .load_task_by_id("t-bt")
            .await
            .expect("load task")
            .expect("task exists");
        (task.bt_sequential, task.bt_first_last_pieces_first)
    };
    assert_eq!(load().await, (false, false), "rarest first by default");

    db.set_task_piece_picking("t-bt", Some(true), None)
        .await
        .expect("set sequential");
    assert_eq!(load().await, (true, false));
    db.set_task_piece_picking("t-bt", None, Some(true))
        .await
        .expect("set first and last");
    assert_eq!(load().await, (true, true));
    db.set_task_piece_picking("t-bt", Some(false), None)
        .await
        .expect("clear sequential");
    assert_eq!(load().await, (false, true));

    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn bt_limits_update_only_the_given_direction() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "t-bt").await;
    let load = || async {
        let task = db
            .load_task_by_id("t-bt")
            .await
            .expect("load task")
            .expect("task exists");
        (task.bt_download_limit_bps, task.seed_upload_limit_bps)
    };
    assert_eq!(load().await, (0, 0), "unlimited by default");

    db.set_task_bt_limits("t-bt", Some(512_000), None)
        .await
        .expect("set download limit");
    assert_eq!(load().await, (512_000, 0));
    db.set_task_bt_limits("t-bt", None, Some(64_000))
        .await
        .expect("set upload limit");
    assert_eq!(load().await, (512_000, 64_000));
    // 上传限速与做种限制表单共用一列：经做种限制写入后这里读到同一个值。
    db.set_task_seed_limits("t-bt", -2, -2, -2, -2, 128_000)
        .await
        .expect("seed limits");
    assert_eq!(load().await, (512_000, 128_000));
    // 负值 = 不限；超过 4 GiB/s 的值不被截断（PG 列是 BIGINT）。
    db.set_task_bt_limits("t-bt", Some(-5), Some(6_000_000_000))
        .await
        .expect("clamp");
    assert_eq!(load().await, (0, 6_000_000_000));

    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn super_seeding_and_file_state_round_trip() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "t-bt").await;
    let super_seeding = || async {
        db.load_task_by_id("t-bt")
            .await
            .expect("load task")
            .expect("task exists")
            .bt_super_seeding
    };
    assert!(!super_seeding().await);
    db.set_task_super_seeding("t-bt", true)
        .await
        .expect("enable");
    assert!(super_seeding().await);
    db.set_task_super_seeding("t-bt", false)
        .await
        .expect("disable");
    assert!(!super_seeding().await);

    assert_eq!(
        db.get_task_bt_file_state("t-bt").await.expect("state"),
        Some((String::new(), String::new())),
        "nothing set for a new task"
    );
    db.set_task_bt_file_priorities("t-bt", "1,0,7")
        .await
        .expect("priorities");
    db.set_task_bt_file_renames("t-bt", r#"{"2":"字幕/第 1 集.srt"}"#)
        .await
        .expect("renames");
    assert_eq!(
        db.get_task_bt_file_state("t-bt").await.expect("state"),
        Some(("1,0,7".to_owned(), r#"{"2":"字幕/第 1 集.srt"}"#.to_owned()))
    );
    assert_eq!(
        db.get_task_bt_file_state("missing").await.expect("state"),
        None
    );

    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn set_task_group_and_resolver_item_roundtrip() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "t1").await;
    db.insert_group("g1", "组", "", "/tmp/g1", "/tmp")
        .await
        .expect("insert group");
    db.set_task_group("t1", "g1").await.expect("set group");
    db.set_task_resolver_item("t1", "item1@1080p")
        .await
        .expect("set resolver item");

    let task = db
        .load_task_by_id("t1")
        .await
        .expect("load")
        .expect("exists");
    assert_eq!(task.group_id, "g1");
    assert_eq!(
        db.get_task_resolver_item("t1").await.expect("get item"),
        "item1@1080p"
    );
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn group_member_ids_orders_by_queue_order() {
    let (db, dir) = open_test_db().await;
    db.insert_group("g1", "组", "", "/tmp/g1", "/tmp")
        .await
        .expect("insert group");
    insert_task(&db, "second").await;
    insert_task(&db, "first").await;
    db.set_task_group("second", "g1").await.expect("set group");
    db.set_task_group("first", "g1").await.expect("set group");
    // 显式 queue_order：first(1) 排在 second(2) 前面，即使插入顺序相反。
    db.reorder_queue_tasks("", &["first".to_string(), "second".to_string()])
        .await
        .expect("reorder");
    let ids = db.group_member_ids("g1").await.expect("member ids");
    assert_eq!(ids, vec!["first".to_string(), "second".to_string()]);
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn gc_empty_groups_deletes_orphan_group_rows_only() {
    let (db, dir) = open_test_db().await;
    db.insert_group("empty", "空组", "", "/tmp/empty", "/tmp")
        .await
        .expect("insert empty group");
    db.insert_group("populated", "有成员组", "", "/tmp/populated", "/tmp")
        .await
        .expect("insert populated group");
    insert_task(&db, "member").await;
    db.set_task_group("member", "populated")
        .await
        .expect("set group");

    let deleted = db.gc_empty_groups().await.expect("gc");
    assert_eq!(deleted, 1);
    assert!(db.load_group_by_id("empty").await.expect("load").is_none());
    assert!(
        db.load_group_by_id("populated")
            .await
            .expect("load")
            .is_some()
    );

    // 幂等：无孤儿组时返回 0。
    assert_eq!(db.gc_empty_groups().await.expect("gc again"), 0);
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn rewrite_task_for_item_overwrites_target_and_clears_checksum() {
    let (db, dir) = open_test_db().await;
    db.insert_task(
        "t1",
        "http://example.com/orig",
        "orig.bin",
        "/tmp",
        1,
        0,
        "",
        "",
        "sha256=deadbeef",
        0,
    )
    .await
    .expect("insert task");

    db.rewrite_task_for_item("t1", "/tmp/group/sub", "item.mp4", 12345, "")
        .await
        .expect("rewrite");

    let task = db
        .load_task_by_id("t1")
        .await
        .expect("load")
        .expect("exists");
    assert_eq!(task.save_dir, "/tmp/group/sub");
    assert_eq!(task.file_name, "item.mp4");
    assert_eq!(task.total_bytes, 12345);
    assert_eq!(task.checksum, "");
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn manifest_singletons_only_reuse_their_selected_destination() {
    let (db, dir) = open_test_db().await;
    let digest = format!("sha256={}", "ab".repeat(32));
    let cancel = tokio_util::sync::CancellationToken::new();
    for (id, resolver_item, manifest_singleton) in
        [("resolved", "episode@audio", false), ("direct", "", true)]
    {
        db.insert_new_tasks(
            &[NewTaskRow {
                id,
                url: "https://example.com/item",
                file_name: "episode.m4a",
                save_dir: "/archive/series",
                resolver_item,
                manifest_singleton,
                ..Default::default()
            }],
            None,
        )
        .await
        .expect("create singleton");
        for (save_dir, file_name) in [
            ("/elsewhere", "episode.m4a"),
            ("/archive/series", "other.m4a"),
        ] {
            assert!(
                !db.complete_reused_file(
                    id,
                    (save_dir, file_name),
                    42,
                    &digest,
                    crate::file_exists::ExistsDecision::None,
                    &cancel,
                )
                .await
                .expect("reject relocation")
            );
        }
        assert!(
            db.complete_reused_file(
                id,
                ("/archive/series", "episode.m4a"),
                42,
                &digest,
                crate::file_exists::ExistsDecision::None,
                &cancel,
            )
            .await
            .expect("allow reuse of the selected path")
        );
    }
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn peer_segments_join_and_reset_without_touching_origin_progress() {
    let (db, dir) = open_test_db().await;
    assert_peer_segments(&db).await;
    close_test_db(&db, dir).await;
}

#[tokio::test]
#[ignore = "requires a running PostgreSQL instance (set PG_TEST_URL)"]
async fn pg_smoke_peer_segments() {
    let url =
        std::env::var("PG_TEST_URL").expect("set PG_TEST_URL to a disposable PostgreSQL database");
    let db = Db::connect(&url).await.expect("connect pg");
    assert_peer_segments(&db).await;
}

async fn assert_peer_segments(db: &Db) {
    // 超过 4 GiB 的偏移：字节列与参数在 pg 上都须是 BIGINT。
    const BASE: i64 = 5 << 30;
    let id = uuid::Uuid::new_v4().to_string();
    db.insert_task(
        &id,
        "https://a.example/f",
        "f",
        "",
        4,
        BASE + 400,
        "",
        "",
        "",
        0,
    )
    .await
    .expect("insert task");
    db.insert_segments(
        &id,
        &[
            (0, 0, BASE - 1),
            (1, BASE, BASE + 99),
            (2, BASE + 100, BASE + 199),
            (3, BASE + 200, BASE + 399),
        ],
    )
    .await
    .expect("insert segments");
    db.flush_segments_progress(&id, vec![(0, BASE), (1, 100), (2, 100)])
        .await
        .expect("progress");
    for index in [1, 2, 3] {
        db.mark_segment_from_peer(&id, index, "c")
            .await
            .expect("mark");
    }
    db.unmark_peer_segments(&id, Some(3)).await.expect("unmark");
    db.join_peer_segments(&id, 1, BASE + 199, 2)
        .await
        .expect("join");
    let rows = |rows: Vec<crate::db::SegmentInfo>| {
        rows.into_iter()
            .map(|r| (r.index, r.end_byte, r.downloaded_bytes, r.from_peer))
            .collect::<Vec<_>>()
    };
    assert_eq!(
        rows(db.load_segments(&id).await.expect("load")),
        [
            (0, BASE - 1, BASE, false),
            (1, BASE + 199, 200, true),
            (3, BASE + 399, 0, false),
        ]
    );
    db.reset_peer_segments(&id).await.expect("reset");
    assert!(db.peer_segments(&id).await.expect("marks").is_empty());
    assert_eq!(
        rows(db.load_segments(&id).await.expect("load"))[1],
        (1, BASE + 199, 0, false)
    );
    let task = db.load_task_by_id(&id).await.expect("load").expect("task");
    assert_eq!(task.downloaded_bytes, BASE);
    db.mark_segment_from_peer(&id, 1, "c").await.expect("mark");
    db.unmark_peer_segments(&id, None)
        .await
        .expect("unmark all");
    assert!(db.peer_segments(&id).await.expect("marks").is_empty());
}

#[tokio::test]
async fn fission_into_group_creates_group_and_copies_mother_context() {
    let (db, dir) = open_test_db().await;
    assert_fission_copies_mother_context(&db).await;
    close_test_db(&db, dir).await;
}

#[tokio::test]
#[ignore = "requires a running PostgreSQL instance (set PG_TEST_URL)"]
async fn pg_smoke_fission_into_group_copies_mother_context() {
    let url =
        std::env::var("PG_TEST_URL").expect("set PG_TEST_URL to a disposable PostgreSQL database");
    let db = Db::connect(&url).await.expect("connect pg");
    assert_fission_copies_mother_context(&db).await;
}

async fn assert_fission_copies_mother_context(db: &Db) {
    let group_id = uuid::Uuid::new_v4().to_string();
    let mother_id = format!("{group_id}-mother");
    let sibling_id = format!("{group_id}-sibling");
    let mother_properties = crate::model::TaskProperties {
        fresh_download: true,
        user_agent: "mother-only".into(),
        ..Default::default()
    };
    db.insert_task_with_tls_policy(
        &mother_id,
        "https://pan.example.com/s/x",
        "share.bin",
        "/tmp",
        2,
        0,
        "",
        "",
        "",
        true,
        0,
    )
    .await
    .expect("insert mother");
    sqlx::query("UPDATE tasks SET edit_properties = $1 WHERE id = $2")
        .bind(serde_json::to_string(&mother_properties).expect("encode properties"))
        .bind(&mother_id)
        .execute(&db.pool)
        .await
        .expect("set properties");
    db.set_task_request_context(
        &mother_id,
        "k=v",
        "https://ref.example",
        "{\"X-Test\":\"1\"}",
    )
    .await
    .expect("set request context");
    db.set_task_resolver(&mother_id, "test@plugin")
        .await
        .expect("set resolver");
    sqlx::query("UPDATE tasks SET edit_properties = $1 WHERE id = 'mother'")
        .bind(r#"{"freshDownload":true,"category":"private-parent-setting"}"#)
        .execute(db.pool())
        .await
        .expect("set mother's download intent");

    let spec = FissionSpec {
        group_id: group_id.clone(),
        group_name: "我的相册".to_string(),
        group_save_dir: "/tmp/我的相册".to_string(),
        group_base_dir: "/tmp".to_string(),
        group_source_url: "https://pan.example.com/s/x".to_string(),
        mother_task_id: mother_id.clone(),
        mother_resolver_item: "f1".to_string(),
        mother_file_name: "a.mp4".to_string(),
        mother_save_dir: "/tmp/我的相册/a".to_string(),
        mother_total_bytes: 1000,
        mother_status: 0,
        siblings: vec![GroupSiblingSpec {
            id: sibling_id.clone(),
            file_name: "b.mp4".to_string(),
            save_dir: "/tmp/我的相册/b".to_string(),
            resolver_item: "f2".to_string(),
            total_bytes: 2000,
            status: 0,
        }],
    };
    db.fission_into_group(&spec).await.expect("fission");

    assert!(
        db.load_group_by_id(&group_id)
            .await
            .expect("load group")
            .is_some()
    );

    let mother = db
        .load_task_by_id(&mother_id)
        .await
        .expect("load mother")
        .expect("exists");
    assert_eq!(mother.group_id, group_id);
    assert_eq!(mother.file_name, "a.mp4");
    assert_eq!(mother.save_dir, "/tmp/我的相册/a");
    assert_eq!(mother.total_bytes, 1000);
    assert_eq!(mother.checksum, "");
    assert_eq!(mother.properties, mother_properties);
    assert_eq!(
        db.get_task_resolver_item(&mother_id)
            .await
            .expect("mother item"),
        "f1"
    );

    let sibling = db
        .load_task_by_id(&sibling_id)
        .await
        .expect("load sibling")
        .expect("exists");
    assert_eq!(sibling.group_id, group_id);
    assert_eq!(sibling.file_name, "b.mp4");
    assert_eq!(sibling.total_bytes, 2000);
    assert_eq!(sibling.url, "https://pan.example.com/s/x");
    assert!(sibling.ignore_tls_errors);
    assert_eq!(sibling.segments, 2);
    assert!(sibling.properties.fresh_download);
    assert!(sibling.properties.category.is_empty());
    assert_eq!(
        sibling.properties,
        crate::model::TaskProperties {
            fresh_download: true,
            ..Default::default()
        }
    );
    assert_eq!(
        db.get_task_resolver_item(&sibling_id)
            .await
            .expect("sib item"),
        "f2"
    );
    assert_eq!(
        db.get_task_resolver(&sibling_id)
            .await
            .expect("sib resolver"),
        "test@plugin"
    );
    let (cookies, referrer, headers) = db
        .load_task_request_context(&sibling_id)
        .await
        .expect("sib ctx")
        .expect("exists");
    assert_eq!(cookies, "k=v");
    assert_eq!(referrer, "https://ref.example");
    assert_eq!(headers, "{\"X-Test\":\"1\"}");

    let ids = db.group_member_ids(&group_id).await.expect("member ids");
    assert_eq!(ids, [mother_id, sibling_id]);

    db.delete_tasks_batch(&ids).await.expect("clean tasks");
    sqlx::query("DELETE FROM task_groups WHERE id = $1")
        .bind(group_id)
        .execute(&db.pool)
        .await
        .expect("clean group");
}

#[tokio::test]
async fn fission_into_group_rolls_back_on_missing_mother() {
    let (db, dir) = open_test_db().await;
    let spec = FissionSpec {
        group_id: "g1".to_string(),
        group_name: "组".to_string(),
        group_save_dir: "/tmp/g1".to_string(),
        mother_task_id: "does-not-exist".to_string(),
        ..Default::default()
    };
    assert!(db.fission_into_group(&spec).await.is_err());
    assert!(db.load_group_by_id("g1").await.expect("load").is_none());
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn task_tls_policy_is_strict_by_default_and_persists_explicit_opt_in() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "strict").await;
    db.insert_task_with_tls_policy(
        "insecure",
        "https://self-signed.example/file.bin",
        "file.bin",
        "/tmp",
        1,
        0,
        "",
        "",
        "",
        true,
        0,
    )
    .await
    .expect("insert task with explicit TLS opt-in");

    let strict = db
        .load_task_by_id("strict")
        .await
        .expect("load strict task")
        .expect("strict task exists");
    let insecure = db
        .load_task_by_id("insecure")
        .await
        .expect("load insecure task")
        .expect("insecure task exists");
    assert!(!strict.ignore_tls_errors);
    assert!(insecure.ignore_tls_errors);
    close_test_db(&db, dir).await;
}

// -----------------------------------------------------------------------
// Correctness: delete_task removes all three tables
// -----------------------------------------------------------------------

#[tokio::test]
async fn delete_task_removes_from_tasks_table() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "t1").await;

    db.delete_task("t1").await.expect("delete task");

    let result = db.load_task_by_id("t1").await.expect("load after delete");
    assert!(result.is_none(), "task must be absent after delete");
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn delete_task_not_present_in_load_all() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "keep").await;
    insert_task(&db, "delete-me").await;

    db.delete_task("delete-me").await.expect("delete task");

    let all = db.load_all_tasks().await.expect("load all");
    assert_eq!(all.len(), 1);
    assert_eq!(all[0].task_id, "keep");
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn delete_nonexistent_task_succeeds() {
    let (db, dir) = open_test_db().await;
    // Deleting an ID that was never inserted must not return an error.
    let result = db.delete_task("phantom-id").await;
    assert!(result.is_ok(), "delete of missing task must succeed");
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn delete_same_task_twice_is_idempotent() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "t1").await;

    db.delete_task("t1").await.expect("first delete");
    let result = db.delete_task("t1").await;
    assert!(
        result.is_ok(),
        "second delete of already-deleted task must succeed"
    );
    close_test_db(&db, dir).await;
}

// 删除任务只解除回链，不应让曾经下载的条目重新进入自动派发。
#[tokio::test]
async fn delete_task_keeps_linked_rss_item_read_without_task() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "t1").await;
    let source = crate::model::RssSourceInfo {
        source_id: "s1".to_string(),
        ..Default::default()
    };
    db.insert_rss_source(&source).await.expect("insert source");
    let item = crate::model::RssItemInfo {
        source_id: "s1".to_string(),
        guid: "g1".to_string(),
        title: "ep1".to_string(),
        status: crate::model::RssItemStatus::Downloaded,
        task_id: "t1".to_string(),
        ..Default::default()
    };
    db.insert_rss_items(&[item]).await.expect("insert item");

    db.delete_task("t1").await.expect("delete task");

    let loaded = db
        .rss_item("s1", "g1")
        .await
        .expect("load item")
        .expect("item must still exist");
    assert_eq!(
        loaded.status,
        crate::model::RssItemStatus::Ignored,
        "deleted download must remain read rather than auto-dispatched again"
    );
    assert!(
        loaded.task_id.is_empty(),
        "stale task_id back-link must be cleared"
    );
    close_test_db(&db, dir).await;
}

// 批量删除保持同样的已读语义。
#[tokio::test]
async fn delete_tasks_batch_keeps_linked_rss_items_read_without_tasks() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "t1").await;
    insert_task(&db, "t2").await;
    let source = crate::model::RssSourceInfo {
        source_id: "s1".to_string(),
        ..Default::default()
    };
    db.insert_rss_source(&source).await.expect("insert source");
    for source_id in ["s2", "unaffected"] {
        db.insert_rss_source(&crate::model::RssSourceInfo {
            source_id: source_id.to_string(),
            ..Default::default()
        })
        .await
        .expect("insert source");
    }
    db.insert_rss_items(&[
        crate::model::RssItemInfo {
            source_id: "s1".to_string(),
            guid: "g1".to_string(),
            status: crate::model::RssItemStatus::Downloaded,
            task_id: "t1".to_string(),
            ..Default::default()
        },
        crate::model::RssItemInfo {
            source_id: "s1".to_string(),
            guid: "g2".to_string(),
            status: crate::model::RssItemStatus::Downloaded,
            task_id: "t2".to_string(),
            ..Default::default()
        },
        crate::model::RssItemInfo {
            source_id: "s1".to_string(),
            guid: "ignored".to_string(),
            status: crate::model::RssItemStatus::Ignored,
            task_id: "t1".to_string(),
            ..Default::default()
        },
        crate::model::RssItemInfo {
            source_id: "s2".to_string(),
            guid: "filtered".to_string(),
            status: crate::model::RssItemStatus::Filtered,
            reason: "excluded".to_string(),
            task_id: "t2".to_string(),
            ..Default::default()
        },
        crate::model::RssItemInfo {
            source_id: "unaffected".to_string(),
            guid: "untouched".to_string(),
            status: crate::model::RssItemStatus::Downloaded,
            task_id: "other-task".to_string(),
            ..Default::default()
        },
    ])
    .await
    .expect("insert items");

    assert_eq!(
        db.delete_tasks_batch(&["t1".to_string(), "t2".to_string()])
            .await
            .expect("batch delete"),
        vec!["s1", "s2"]
    );

    for guid in ["g1", "g2"] {
        let loaded = db
            .rss_item("s1", guid)
            .await
            .expect("load item")
            .expect("item must still exist");
        assert_eq!(loaded.status, crate::model::RssItemStatus::Ignored);
        assert!(loaded.task_id.is_empty());
    }
    let ignored = db
        .rss_item("s1", "ignored")
        .await
        .expect("load")
        .expect("item");
    assert_eq!(ignored.status, crate::model::RssItemStatus::Ignored);
    assert!(ignored.task_id.is_empty());
    let filtered = db
        .rss_item("s2", "filtered")
        .await
        .expect("load")
        .expect("item");
    assert_eq!(filtered.status, crate::model::RssItemStatus::Filtered);
    assert_eq!(filtered.reason, "excluded");
    assert!(filtered.task_id.is_empty());
    let untouched = db
        .rss_item("unaffected", "untouched")
        .await
        .expect("load")
        .expect("item");
    assert_eq!(untouched.status, crate::model::RssItemStatus::Downloaded);
    assert_eq!(untouched.task_id, "other-task");
    close_test_db(&db, dir).await;
}

// 种子抓取失败进入指数退避：退避期内不参与自动派发，到期后回到派发队列并排在
// 没失败过的条目之后；清零（成功/手动下载）后立即恢复。
#[tokio::test]
async fn rss_fetch_failure_backs_off_dispatch_until_due() {
    let (db, dir) = open_test_db().await;
    db.insert_rss_source(&crate::model::RssSourceInfo {
        source_id: "s1".to_string(),
        ..Default::default()
    })
    .await
    .expect("insert source");
    let item = |guid: &str, pub_date: i64| crate::model::RssItemInfo {
        source_id: "s1".to_string(),
        guid: guid.to_string(),
        pub_date,
        ..Default::default()
    };
    db.insert_rss_items(&[item("bad", 1), item("fresh", 2)])
        .await
        .expect("insert items");
    let ids = |items: Vec<crate::model::RssItemInfo>| -> Vec<String> {
        items.into_iter().map(|i| i.guid).collect()
    };
    let now = 1_000_000;

    assert_eq!(
        ids(db.rss_dispatchable_items("s1", 10, now).await.expect("q")),
        vec!["bad", "fresh"]
    );

    let failures = db
        .record_rss_fetch_failure("s1", "bad", "torrent_fetch_failed", now, |n| 100 * n)
        .await
        .expect("record failure");
    assert_eq!(failures, 1);
    assert_eq!(
        ids(db
            .rss_dispatchable_items("s1", 10, now + 50)
            .await
            .expect("q")),
        vec!["fresh"],
        "item in backoff must not be dispatched"
    );
    assert_eq!(
        ids(db
            .rss_dispatchable_items("s1", 10, now + 100)
            .await
            .expect("q")),
        vec!["fresh", "bad"],
        "due item returns behind items that never failed"
    );

    let failures = db
        .record_rss_fetch_failure("s1", "bad", "torrent_fetch_failed", now, |n| 100 * n)
        .await
        .expect("record failure");
    assert_eq!(failures, 2);
    assert_eq!(
        ids(db
            .rss_dispatchable_items("s1", 10, now + 150)
            .await
            .expect("q")),
        vec!["fresh"],
        "second failure doubles the backoff"
    );

    db.clear_rss_item_backoff("s1", "bad").await.expect("clear");
    assert_eq!(
        ids(db.rss_dispatchable_items("s1", 10, now).await.expect("q")),
        vec!["fresh", "bad"]
    );
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn task_artifacts_roundtrip_and_cascade() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "a1").await;

    // 幂等登记：同名产物重复登记不报错、不重复。
    db.add_task_artifact("a1", "file.mp4").await.expect("add");
    db.add_task_artifact("a1", "file.mp4")
        .await
        .expect("add idempotent");
    db.add_task_artifact("a1", "file.srt").await.expect("add 2");

    let mut names = db.load_task_artifacts("a1").await.expect("load");
    names.sort();
    assert_eq!(names, vec!["file.mp4".to_string(), "file.srt".to_string()]);

    // 未登记任务读取为空。
    assert!(
        db.load_task_artifacts("phantom")
            .await
            .expect("load phantom")
            .is_empty()
    );

    // 删除任务后登记行随任务清理。
    db.delete_task("a1").await.expect("delete");
    assert!(
        db.load_task_artifacts("a1")
            .await
            .expect("load after delete")
            .is_empty(),
        "artifact rows must be removed with the task"
    );
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn task_artifacts_batch_delete_cleans_rows() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "b1").await;
    insert_task(&db, "b2").await;
    db.add_task_artifact("b1", "x.mp4").await.expect("add b1");
    db.add_task_artifact("b2", "y.mp4").await.expect("add b2");

    db.delete_tasks_batch(&["b1".to_string()])
        .await
        .expect("batch delete");

    assert!(
        db.load_task_artifacts("b1")
            .await
            .expect("load b1")
            .is_empty()
    );
    assert_eq!(
        db.load_task_artifacts("b2").await.expect("load b2"),
        vec!["y.mp4".to_string()],
        "unrelated task's artifacts must survive"
    );
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn delete_task_does_not_affect_other_tasks() {
    let (db, dir) = open_test_db().await;
    for i in 0..5 {
        insert_task(&db, &format!("task-{i}")).await;
    }

    db.delete_task("task-2").await.expect("delete task-2");

    let all = db.load_all_tasks().await.expect("load all");
    assert_eq!(all.len(), 4, "four tasks must remain after one delete");
    assert!(
        all.iter().all(|t| t.task_id != "task-2"),
        "deleted task must not appear in load_all"
    );
    close_test_db(&db, dir).await;
}

// -----------------------------------------------------------------------
// Correctness: foreign-key cascade (task_segments / torrent_files)
// -----------------------------------------------------------------------

#[tokio::test]
async fn delete_task_cascades_to_segments() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "seg-task").await;

    // Insert a segment row directly via the pool.
    sqlx::query(
        "INSERT INTO task_segments (task_id, segment_index, start_byte, end_byte)
             VALUES ($1, 0, 0, 1024)",
    )
    .bind("seg-task")
    .execute(&db.pool)
    .await
    .expect("insert segment");

    db.delete_task("seg-task").await.expect("delete");

    // Verify no orphan segment rows.
    let count: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM task_segments WHERE task_id = 'seg-task'")
            .fetch_one(&db.pool)
            .await
            .expect("query count");

    assert_eq!(count, 0, "task_segments must be empty after task delete");
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn persist_merge_extends_parent_and_deletes_absorbed() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "merge-task").await;
    // 布局：父段 #0 [0,999]，被吸收段 #1/#2，无关段 #3（必须原样保留）。
    db.insert_segments(
        "merge-task",
        &[
            (0, 0, 999),
            (1, 1000, 1999),
            (2, 2000, 2999),
            (3, 3000, 3999),
        ],
    )
    .await
    .expect("insert segments");

    db.persist_merge("merge-task", 0, 2999, &[1, 2])
        .await
        .expect("persist merge");

    let segs = db.load_segments("merge-task").await.expect("load");
    assert_eq!(segs.len(), 2, "absorbed rows must be deleted");
    assert_eq!(segs[0].index, 0);
    assert_eq!(segs[0].end_byte, 2999, "parent end_byte must extend");
    assert_eq!(segs[1].index, 3, "unrelated segment must survive");
    assert_eq!(segs[1].end_byte, 3999);
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn task_request_context_roundtrip() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "ctx-task").await;

    // 新任务：三列由 DEFAULT '' 兜底，读取为空上下文。
    let empty = db
        .load_task_request_context("ctx-task")
        .await
        .expect("load empty");
    assert_eq!(empty, Some((String::new(), String::new(), String::new())));

    db.set_task_request_context(
        "ctx-task",
        "fnos-token=abc; session=xyz",
        "http://nas.example.com/",
        r#"{"Authorization":"Bearer t"}"#,
    )
    .await
    .expect("set context");

    let ctx = db
        .load_task_request_context("ctx-task")
        .await
        .expect("load context");
    assert_eq!(
        ctx,
        Some((
            "fnos-token=abc; session=xyz".to_string(),
            "http://nas.example.com/".to_string(),
            r#"{"Authorization":"Bearer t"}"#.to_string(),
        ))
    );

    // 不存在的任务 → None（区别于空上下文）。
    let missing = db
        .load_task_request_context("phantom")
        .await
        .expect("load missing");
    assert_eq!(missing, None);
    close_test_db(&db, dir).await;
}

// -----------------------------------------------------------------------
// Performance benchmark: expose the N×WAL-checkpoint bottleneck
//
// Run with:  cargo test -p fluxdown_engine -- --nocapture delete_benchmark
// -----------------------------------------------------------------------

/// Insert N completed tasks (no active handles) and delete them one by one.
/// Prints elapsed time so the per-delete overhead stays visible.
#[tokio::test]
async fn delete_benchmark_sequential_500_tasks() {
    const N: usize = 500;
    let (db, dir) = open_test_db().await;

    for i in 0..N {
        insert_task(&db, &format!("bench-{i}")).await;
    }

    let start = std::time::Instant::now();
    for i in 0..N {
        db.delete_task(&format!("bench-{i}")).await.expect("delete");
    }
    let elapsed = start.elapsed();

    // Verify all deleted.
    let remaining = db.load_all_tasks().await.expect("load all");
    assert!(remaining.is_empty(), "all tasks must be gone");

    eprintln!(
        "\n[benchmark] sequential delete of {N} tasks: {elapsed:?} \
             ({:.1} ms/task)",
        elapsed.as_secs_f64() * 1000.0 / N as f64
    );

    // Soft performance assertion: each delete should take < 50 ms on average.
    // This detects catastrophic regression (e.g. 5 s per task) but is
    // intentionally generous to avoid CI flakiness on slow machines.
    let ms_per_task = elapsed.as_secs_f64() * 1000.0 / N as f64;
    assert!(
        ms_per_task < 50.0,
        "average delete latency {ms_per_task:.1} ms exceeds 50 ms — \
             check for WAL-checkpoint or transaction overhead"
    );

    close_test_db(&db, dir).await;
}

// -----------------------------------------------------------------------
// WAL checkpoint
// -----------------------------------------------------------------------

#[tokio::test]
async fn wal_checkpoint_succeeds_on_empty_db() {
    let (db, dir) = open_test_db().await;
    let result = db.wal_checkpoint().await;
    assert!(result.is_ok(), "wal_checkpoint must succeed on empty DB");
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn wal_checkpoint_succeeds_after_writes() {
    let (db, dir) = open_test_db().await;
    for i in 0..10 {
        insert_task(&db, &format!("cp-{i}")).await;
    }
    let result = db.wal_checkpoint().await;
    assert!(result.is_ok(), "wal_checkpoint must succeed after writes");
    close_test_db(&db, dir).await;
}

// -----------------------------------------------------------------------
// update_task_file_info_resume
// -----------------------------------------------------------------------

/// Helper: insert a task with a specific total_bytes value.
async fn insert_task_with_size(db: &Db, id: &str, total_bytes: i64) {
    db.insert_task(
        id,
        "http://example.com/file.bin",
        "file.bin",
        "/tmp",
        1,
        total_bytes,
        "",
        "",
        "",
        0,
    )
    .await
    .expect("insert task with size");
}

/// CDN drift within 1 % tolerance must NOT update total_bytes.
#[tokio::test]
async fn resume_file_info_cdn_drift_within_tolerance_preserves_total_bytes() {
    let (db, dir) = open_test_db().await;
    let stored: i64 = 100_000_000; // 100 MB
    insert_task_with_size(&db, "r1", stored).await;

    // Probe returns stored + 500 KB — well within 1 % (= 1 MB).
    let probed = stored + 512_000;
    let (effective, updated) = db
        .update_task_file_info_resume("r1", "file.bin", probed)
        .await
        .expect("resume update");

    assert!(!updated, "updated flag must be false for CDN drift");
    assert_eq!(
        effective, stored,
        "effective total_bytes must equal stored value, not probed"
    );

    // DB must still hold the original value.
    let task = db
        .load_task_by_id("r1")
        .await
        .expect("load")
        .expect("task exists");
    assert_eq!(
        task.total_bytes, stored,
        "DB total_bytes must be unchanged after CDN drift"
    );

    close_test_db(&db, dir).await;
}

/// A delta exceeding 1 % must update total_bytes (genuine file change).
#[tokio::test]
async fn resume_file_info_genuine_size_change_updates_total_bytes() {
    let (db, dir) = open_test_db().await;
    let stored: i64 = 100_000_000; // 100 MB
    insert_task_with_size(&db, "r2", stored).await;

    // Probe returns stored + 5 MB — exceeds 1 % (= 1 MB).
    let probed = stored + 5_000_000;
    let (effective, updated) = db
        .update_task_file_info_resume("r2", "file.bin", probed)
        .await
        .expect("resume update");

    assert!(updated, "updated flag must be true for genuine size change");
    assert_eq!(
        effective, probed,
        "effective total_bytes must equal probed value after genuine change"
    );

    let task = db
        .load_task_by_id("r2")
        .await
        .expect("load")
        .expect("task exists");
    assert_eq!(
        task.total_bytes, probed,
        "DB total_bytes must be updated after genuine file size change"
    );

    close_test_db(&db, dir).await;
}

/// When stored total_bytes is 0 (first probe), always update.
#[tokio::test]
async fn resume_file_info_zero_stored_always_updates() {
    let (db, dir) = open_test_db().await;
    insert_task_with_size(&db, "r3", 0).await;

    let probed: i64 = 50_000_000;
    let (effective, updated) = db
        .update_task_file_info_resume("r3", "file.bin", probed)
        .await
        .expect("resume update");

    assert!(updated, "must update when stored total_bytes is 0");
    assert_eq!(effective, probed);

    let task = db
        .load_task_by_id("r3")
        .await
        .expect("load")
        .expect("task exists");
    assert_eq!(task.total_bytes, probed);

    close_test_db(&db, dir).await;
}

/// Even when total_bytes is preserved, file_name must always be updated.
#[tokio::test]
async fn resume_file_info_always_updates_file_name() {
    let (db, dir) = open_test_db().await;
    let stored: i64 = 100_000_000;
    insert_task_with_size(&db, "r4", stored).await;

    // Probe returns same size — no total_bytes update.
    let (_, updated) = db
        .update_task_file_info_resume("r4", "renamed_file.bin", stored)
        .await
        .expect("resume update");

    assert!(
        !updated,
        "total_bytes update flag must be false for same size"
    );

    let task = db
        .load_task_by_id("r4")
        .await
        .expect("load")
        .expect("task exists");
    assert_eq!(
        task.file_name, "renamed_file.bin",
        "file_name must be updated even when total_bytes is preserved"
    );
    assert_eq!(
        task.total_bytes, stored,
        "total_bytes must remain unchanged"
    );

    close_test_db(&db, dir).await;
}

/// 做种 tick 批量落库：上传增量累加到各任务、做种时长整体写入，返回累计值。
#[tokio::test]
async fn apply_seeding_tick_accumulates_uploads_and_times_in_one_call() {
    let (db, dir) = open_test_db().await;
    insert_task_with_size(&db, "s1", 100).await;
    insert_task_with_size(&db, "s2", 100).await;
    db.add_task_uploaded_bytes("s1", 50)
        .await
        .expect("seed upload");

    let totals = db
        .apply_seeding_tick(
            &[("s1".to_string(), 25), ("ghost".to_string(), 9)],
            &[("s1".to_string(), 600), ("s2".to_string(), 30)],
        )
        .await
        .expect("tick");

    // 不存在的任务不产出累计值；已有任务在原累计上叠加。
    assert_eq!(totals, vec![("s1".to_string(), 75)]);
    let s1 = db.load_task_by_id("s1").await.expect("load").expect("s1");
    let s2 = db.load_task_by_id("s2").await.expect("load").expect("s2");
    assert_eq!((s1.uploaded_bytes, s1.seeding_time_secs), (75, 600));
    assert_eq!((s2.uploaded_bytes, s2.seeding_time_secs), (0, 30));

    close_test_db(&db, dir).await;
}

/// Exact byte-for-byte equality → no update, returns stored value.
#[tokio::test]
async fn resume_file_info_exact_match_no_update() {
    let (db, dir) = open_test_db().await;
    let stored: i64 = 42_000_000;
    insert_task_with_size(&db, "r5", stored).await;

    let (effective, updated) = db
        .update_task_file_info_resume("r5", "file.bin", stored)
        .await
        .expect("resume update");

    assert!(!updated);
    assert_eq!(effective, stored);

    close_test_db(&db, dir).await;
}

/// Probe returns a *smaller* value beyond tolerance — must update.
#[tokio::test]
async fn resume_file_info_server_reports_smaller_file_updates() {
    let (db, dir) = open_test_db().await;
    let stored: i64 = 100_000_000;
    insert_task_with_size(&db, "r6", stored).await;

    // Server now reports 80 MB — 20 % smaller, well beyond tolerance.
    let probed: i64 = 80_000_000;
    let (effective, updated) = db
        .update_task_file_info_resume("r6", "file.bin", probed)
        .await
        .expect("resume update");

    assert!(
        updated,
        "must update when server reports genuinely smaller file"
    );
    assert_eq!(effective, probed);

    let task = db
        .load_task_by_id("r6")
        .await
        .expect("load")
        .expect("task exists");
    assert_eq!(task.total_bytes, probed);

    close_test_db(&db, dir).await;
}

/// Tolerance cap: for a 10 GB file the threshold is capped at 1 MiB,
/// so a 2 MiB drift must be treated as a genuine change.
#[tokio::test]
async fn resume_file_info_threshold_capped_at_1mib_for_large_files() {
    let (db, dir) = open_test_db().await;
    let stored: i64 = 10 * 1024 * 1024 * 1024; // 10 GiB
    insert_task_with_size(&db, "r7", stored).await;

    // 1 % of 10 GiB = 100 MiB, but threshold is capped at 1 MiB.
    // A 2 MiB drift must trigger an update.
    let probed = stored + 2 * 1024 * 1024;
    let (effective, updated) = db
        .update_task_file_info_resume("r7", "file.bin", probed)
        .await
        .expect("resume update");

    assert!(
        updated,
        "2 MiB drift on 10 GiB file must exceed the 1 MiB cap and trigger update"
    );
    assert_eq!(effective, probed);

    close_test_db(&db, dir).await;
}

/// A drift of exactly 1 byte beyond the threshold floor must update.
#[tokio::test]
async fn resume_file_info_small_file_1byte_drift_updates() {
    let (db, dir) = open_test_db().await;
    // For a 100-byte file, threshold = max(1, min(1, 1_048_576)) = 1 byte.
    // A delta of 2 bytes must trigger an update.
    let stored: i64 = 100;
    insert_task_with_size(&db, "r8", stored).await;

    let probed = stored + 2;
    let (effective, updated) = db
        .update_task_file_info_resume("r8", "file.bin", probed)
        .await
        .expect("resume update");

    assert!(
        updated,
        "2-byte drift on 100-byte file must exceed 1-byte floor threshold"
    );
    assert_eq!(effective, probed);

    close_test_db(&db, dir).await;
}

// -----------------------------------------------------------------------
// update_task_progress_monotonic (F009)
// -----------------------------------------------------------------------

/// 单调写入只前进：先写大值再写小值，DB 须保留大值（MAX 钳制）。
/// 复现 F009 的核心场景——陈旧的 status=1 中途写入晚于完成写入落库时，
/// 不得把已落库的 100% 覆盖回中途值。
#[tokio::test]
async fn progress_monotonic_does_not_regress() {
    let (db, dir) = open_test_db().await;
    insert_task_with_size(&db, "m1", 1000).await;

    // 完成写入：最终权威值。
    db.update_task_progress_monotonic("m1", 1000)
        .await
        .expect("monotonic write 1000");
    // 陈旧的中途写入晚到——必须被钳制为 no-op。
    db.update_task_progress_monotonic("m1", 300)
        .await
        .expect("monotonic write 300");

    let task = db
        .load_task_by_id("m1")
        .await
        .expect("load")
        .expect("task exists");
    assert_eq!(
        task.downloaded_bytes, 1000,
        "陈旧的较小进度写入不得覆盖已落库的较大值"
    );

    close_test_db(&db, dir).await;
}

// -----------------------------------------------------------------------
// update_task_status: completed_at 维护
// -----------------------------------------------------------------------

/// completed_at 生命周期契约：
/// - status→3 首次写入时间戳；重复写 3 不覆盖首次记录（幂等竞态）；
/// - 暂停/错误（2/4）保持不变；
/// - 重新下载（0/1/5）清空，供重下后重新记录。
#[tokio::test]
async fn update_task_status_maintains_completed_at() {
    let (db, dir) = open_test_db().await;
    insert_task_with_size(&db, "c1", 1000).await;

    let load = |db: Db| async move {
        db.load_task_by_id("c1")
            .await
            .expect("load")
            .expect("task exists")
    };

    // 初始为空。
    assert_eq!(load(db.clone()).await.completed_at, "");

    // 下载中不记录。
    db.update_task_status("c1", 1, "").await.expect("status 1");
    assert_eq!(load(db.clone()).await.completed_at, "");

    // 完成 → 记录当前 Unix 秒。
    db.update_task_status("c1", 3, "").await.expect("status 3");
    let first = load(db.clone()).await.completed_at;
    assert!(
        first.parse::<u64>().is_ok_and(|v| v > 0),
        "完成时必须记录非空 Unix 秒时间戳，got {first:?}"
    );

    // 重复写 3（幂等竞态）不覆盖首次记录。
    db.update_task_status("c1", 3, "")
        .await
        .expect("status 3 again");
    assert_eq!(load(db.clone()).await.completed_at, first);

    // 错误态保持不变。
    db.update_task_status("c1", 4, "boom")
        .await
        .expect("status 4");
    assert_eq!(load(db.clone()).await.completed_at, first);

    // 重新下载 → 清空。
    db.update_task_status("c1", 1, "").await.expect("restart");
    assert_eq!(load(db.clone()).await.completed_at, "");

    close_test_db(&db, dir).await;
}

/// file_hash 生命周期契约：
/// - 下载中由校验和校验写入的记录在完成（→3）后保留；暂停/错误（2/4）保持；
/// - 重新下载（0/1/5，单任务与批量）清空；
/// - 完成后的计算结果只在任务仍是同一次完成（status=3 且 completed_at 未变）时写回。
#[tokio::test]
async fn file_hash_survives_completion_and_clears_on_restart() {
    let (db, dir) = open_test_db().await;
    insert_task_with_size(&db, "h1", 1000).await;
    let load = |db: Db| async move {
        db.load_task_by_id("h1")
            .await
            .expect("load")
            .expect("task exists")
    };

    db.update_task_status("h1", 1, "")
        .await
        .expect("downloading");
    db.set_task_file_hash("h1", "md5=aa")
        .await
        .expect("verified");
    db.update_task_status("h1", 3, "").await.expect("completed");
    let done = load(db.clone()).await;
    assert_eq!(done.file_hash, "md5=aa");
    db.update_task_status("h1", 4, "boom").await.expect("error");
    assert_eq!(load(db.clone()).await.file_hash, "md5=aa");

    db.update_task_status("h1", 3, "")
        .await
        .expect("completed again");
    assert!(
        !db.commit_task_file_hash(
            "h1",
            "stale-generation",
            (&done.save_dir, &done.file_name),
            "sha1=bb",
        )
        .await
        .expect("commit stale"),
        "a different completion must not be overwritten"
    );
    assert!(
        db.commit_task_file_hash(
            "h1",
            &done.completed_at,
            (&done.save_dir, &done.file_name),
            "sha1=bb",
        )
        .await
        .expect("commit"),
    );
    assert_eq!(load(db.clone()).await.file_hash, "sha1=bb");
    db.add_task_artifact("h1", "sidecar.bin").await.unwrap();
    assert!(
        !db.commit_task_file_hash(
            "h1",
            &done.completed_at,
            (&done.save_dir, &done.file_name),
            "sha1=cc",
        )
        .await
        .unwrap(),
        "a late companion invalidates single-file verification"
    );

    db.update_task_status("h1", 1, "").await.expect("restart");
    assert_eq!(load(db.clone()).await.file_hash, "");
    assert!(
        !db.commit_task_file_hash(
            "h1",
            &done.completed_at,
            (&done.save_dir, &done.file_name),
            "sha1=bb",
        )
        .await
        .expect("commit after restart"),
        "results of a restarted task must be discarded"
    );

    db.update_task_status("h1", 3, "")
        .await
        .expect("completed third");
    db.set_task_file_hash("h1", "md5=cc").await.expect("set");
    db.update_tasks_status_batch(&["h1".to_owned()], 0)
        .await
        .expect("batch requeue");
    assert_eq!(load(db.clone()).await.file_hash, "");

    close_test_db(&db, dir).await;
}

/// update_tasks_status_batch：一条（分块）SQL 批量置状态——
/// - 列出的任务全部更新、error_message 统一清空；
/// - completed_at 维护规则与单任务 update_task_status 一致
///   （→2 保持、→0 清空）；
/// - 未列出的任务不受影响。
#[tokio::test]
async fn update_tasks_status_batch_updates_all_listed_tasks() {
    let (db, dir) = open_test_db().await;
    insert_task_with_size(&db, "b1", 100).await;
    insert_task_with_size(&db, "b2", 100).await;
    insert_task_with_size(&db, "b3", 100).await;
    db.update_task_status("b1", 4, "boom")
        .await
        .expect("seed b1 error");
    db.update_task_status("b2", 3, "")
        .await
        .expect("seed b2 completed");
    let b3_before = db
        .load_task_by_id("b3")
        .await
        .expect("load")
        .expect("b3 exists");

    // b1(error) + b2(completed) → paused；b3 未列出必须不受影响。
    let ids = vec!["b1".to_string(), "b2".to_string()];
    db.update_tasks_status_batch(&ids, 2)
        .await
        .expect("batch pause");

    let b1 = db.load_task_by_id("b1").await.expect("load").expect("b1");
    assert_eq!(b1.status, 2);
    assert_eq!(b1.error_message, "", "批量置状态必须清空 error_message");
    let b2 = db.load_task_by_id("b2").await.expect("load").expect("b2");
    assert_eq!(b2.status, 2);
    assert_ne!(b2.completed_at, "", "→2 不得清空 completed_at");
    let b3 = db.load_task_by_id("b3").await.expect("load").expect("b3");
    assert_eq!(b3.status, b3_before.status, "未列出的任务不得被改动");

    // →0（批量恢复排队）清空 completed_at，与单任务规则一致。
    db.update_tasks_status_batch(&ids, 0)
        .await
        .expect("batch pending");
    let b2 = db.load_task_by_id("b2").await.expect("load").expect("b2");
    assert_eq!(b2.status, 0);
    assert_eq!(b2.completed_at, "", "→0 必须清空 completed_at");

    close_test_db(&db, dir).await;
}

/// 单调写入对更大的值仍正常前进。
#[tokio::test]
async fn progress_monotonic_advances_forward() {
    let (db, dir) = open_test_db().await;
    insert_task_with_size(&db, "m2", 1000).await;

    db.update_task_progress_monotonic("m2", 200)
        .await
        .expect("monotonic write 200");
    db.update_task_progress_monotonic("m2", 800)
        .await
        .expect("monotonic write 800");

    let task = db
        .load_task_by_id("m2")
        .await
        .expect("load")
        .expect("task exists");
    assert_eq!(task.downloaded_bytes, 800, "更大的进度值必须正常写入");

    close_test_db(&db, dir).await;
}

/// 非单调的 `update_task_progress` 必须仍能复位到 0（验证两方法语义不同：
/// downloader/ftp 的从头重下依赖此行为，不可被 MAX 语义破坏）。
#[tokio::test]
async fn plain_progress_can_reset_to_zero() {
    let (db, dir) = open_test_db().await;
    insert_task_with_size(&db, "m3", 1000).await;

    db.update_task_progress_monotonic("m3", 900)
        .await
        .expect("monotonic write 900");
    // 普通写入复位到 0（切多段→单流重下场景）。
    db.update_task_progress("m3", 0)
        .await
        .expect("plain reset to 0");

    let task = db
        .load_task_by_id("m3")
        .await
        .expect("load")
        .expect("task exists");
    assert_eq!(
        task.downloaded_bytes, 0,
        "update_task_progress 必须能把进度复位到 0（不被 MAX 钳制）"
    );

    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn discarded_segment_plan_can_learn_a_validator_for_its_new_bytes() {
    let (db, dir) = open_test_db().await;
    let id = "clean-validator";
    insert_task_with_size(&db, id, 2000).await;
    db.insert_segments(id, &[(0, 0, 1999)]).await.unwrap();
    db.record_http_resume_identity(id, "!", false)
        .await
        .unwrap();
    db.update_segment_progress(id, 0, 500).await.unwrap();

    db.delete_segments(id).await.unwrap();
    db.insert_segments(id, &[(0, 0, 1999)]).await.unwrap();
    let new_identity = r#"["https://example.test/file","\"v2\""]"#;
    db.record_http_resume_identity(id, new_identity, false)
        .await
        .unwrap();
    db.update_segment_progress(id, 0, 300).await.unwrap();
    assert_eq!(db.http_resume_identity(id).await.unwrap(), new_identity);
    close_test_db(&db, dir).await;
}

/// 暂停时分段已落库而任务级进度仍是旧周期值：回写后必须等于分段之和，
/// 且不会把更大的已有值拉低（暂停帧不能显示 0% / 倒退）。
#[tokio::test]
async fn task_progress_syncs_from_segments_monotonically() {
    let (db, dir) = open_test_db().await;
    insert_task_with_size(&db, "seg-sync", 2000).await;
    db.insert_segments("seg-sync", &[(0, 0, 999), (1, 1000, 1999)])
        .await
        .expect("insert segments");
    db.set_segments_epoch("seg-sync", 1)
        .await
        .expect("set epoch");
    db.update_segment_progress_bounded("seg-sync", 0, 600, 0, 1)
        .await
        .expect("segment 0");
    db.update_segment_progress_bounded("seg-sync", 1, 300, 1000, 1)
        .await
        .expect("segment 1");

    // 已被新 spawn 夺权的旧下载器：0 行生效。
    db.sync_task_progress_from_segments("seg-sync", 0)
        .await
        .expect("stale sync");
    let task = db
        .load_task_by_id("seg-sync")
        .await
        .expect("load")
        .expect("task exists");
    assert_eq!(task.downloaded_bytes, 0, "旧世代回写必须被 epoch 拦截");

    db.sync_task_progress_from_segments("seg-sync", 1)
        .await
        .expect("sync");
    let task = db
        .load_task_by_id("seg-sync")
        .await
        .expect("load")
        .expect("task exists");
    assert_eq!(task.downloaded_bytes, 900, "任务进度必须对齐分段之和");

    db.update_task_progress("seg-sync", 1500)
        .await
        .expect("newer progress");
    db.sync_task_progress_from_segments("seg-sync", 1)
        .await
        .expect("sync again");
    let task = db
        .load_task_by_id("seg-sync")
        .await
        .expect("load")
        .expect("task exists");
    assert_eq!(task.downloaded_bytes, 1500, "回写不得拉低已有进度");

    // restart 的删段归零之后，迟到回写不得复活旧进度。
    db.delete_segments("seg-sync")
        .await
        .expect("delete segments");
    db.sync_task_progress_from_segments("seg-sync", 1)
        .await
        .expect("sync after delete");
    let task = db
        .load_task_by_id("seg-sync")
        .await
        .expect("load")
        .expect("task exists");
    assert_eq!(task.downloaded_bytes, 0, "删段后回写必须保持 0");

    close_test_db(&db, dir).await;
}

// -----------------------------------------------------------------------
// ED2K blocks / hashset
// -----------------------------------------------------------------------

#[tokio::test]
async fn ed2k_blocks_init_load_roundtrip() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "e1").await;
    db.init_ed2k_blocks("e1", 3).await.expect("init blocks");
    let blocks = db.load_ed2k_blocks("e1").await.expect("load blocks");
    assert_eq!(blocks.len(), 3);
    // (block_index, state, downloaded_bytes, retry_count) 全默认。
    assert_eq!(blocks[0], (0, 0, 0, 0));
    assert_eq!(blocks[2].0, 2);
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn ed2k_block_update_and_retry_bump() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "e2").await;
    db.init_ed2k_blocks("e2", 2).await.expect("init");
    // 标记 block 0 verified（state=3），不 bump。
    db.update_ed2k_block("e2", 0, 3, 100, false)
        .await
        .expect("update");
    // block 1 置 missing 并 bump retry 两次。
    db.update_ed2k_block("e2", 1, 0, 0, true)
        .await
        .expect("bump1");
    db.update_ed2k_block("e2", 1, 0, 0, true)
        .await
        .expect("bump2");
    let blocks = db.load_ed2k_blocks("e2").await.expect("load");
    assert_eq!(blocks[0], (0, 3, 100, 0), "verified, retry 未变");
    assert_eq!(blocks[1], (1, 0, 0, 2), "retry_count 自增两次");
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn ed2k_batches_preserve_resume_state_across_reopen() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "e-batch").await;
    db.init_ed2k_blocks("e-batch", 300).await.expect("init");
    let updates: Vec<_> = (0..300)
        .map(|index| {
            if index == 299 {
                (index, 0, 0, true)
            } else {
                (index, 3, 1000 + index as i64, false)
            }
        })
        .collect();
    db.update_ed2k_blocks("e-batch", &updates)
        .await
        .expect("batch");
    db.init_ed2k_blocks("e-batch", 302)
        .await
        .expect("idempotent init");
    db.pool.close().await;
    let reopened = Db::open(&dir).await.expect("reopen");
    let rows = reopened.load_ed2k_blocks("e-batch").await.expect("load");
    assert_eq!(rows[0], (0, 3, 1000, 0));
    assert_eq!(rows[127], (127, 3, 1127, 0));
    assert_eq!(rows[128], (128, 3, 1128, 0));
    assert_eq!(rows[255], (255, 3, 1255, 0));
    assert_eq!(rows[256], (256, 3, 1256, 0));
    assert_eq!(rows[299], (299, 0, 0, 1));
    assert_eq!(rows[300], (300, 0, 0, 0));
    assert_eq!(rows[301], (301, 0, 0, 0));
    reopened.reset_ed2k_blocks("e-batch").await.expect("reset");
    let rows = reopened
        .load_ed2k_blocks("e-batch")
        .await
        .expect("load reset");
    assert!(
        rows.iter()
            .all(|(_, state, bytes, _)| *state == 0 && *bytes == 0)
    );
    assert_eq!(rows[299].3, 1, "reset preserves retry history");
    close_test_db(&reopened, dir).await;
}

#[tokio::test]
async fn ed2k_batch_failure_rolls_back_earlier_chunks() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "e-rollback").await;
    db.init_ed2k_blocks("e-rollback", 129).await.expect("init");
    sqlx::query(
        "CREATE TRIGGER reject_ed2k_update BEFORE UPDATE ON ed2k_blocks
            WHEN NEW.block_index = 128 BEGIN SELECT RAISE(FAIL, 'reject update'); END",
    )
    .execute(&db.pool)
    .await
    .expect("trigger");
    let updates: Vec<_> = (0..129).map(|index| (index, 3, 100, false)).collect();
    assert!(db.update_ed2k_blocks("e-rollback", &updates).await.is_err());
    let rows = db.load_ed2k_blocks("e-rollback").await.expect("load");
    assert_eq!(rows[0], (0, 0, 0, 0));
    assert_eq!(rows[127], (127, 0, 0, 0));
    assert_eq!(rows[128], (128, 0, 0, 0));
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn ed2k_hashset_blob_roundtrip() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "e3").await;
    assert!(db.load_ed2k_hashset("e3").await.expect("empty").is_none());
    // 2 个块哈希 = 32 字节（part_count 个，不含 phantom）。
    let blob: Vec<u8> = (0u8..32).collect();
    db.save_ed2k_hashset("e3", &blob).await.expect("save");
    let got = db
        .load_ed2k_hashset("e3")
        .await
        .expect("load")
        .expect("some");
    assert_eq!(got, blob);
    assert_eq!(got.len(), 32, "存 part_count 个块哈希，不含 phantom 追加");
    close_test_db(&db, dir).await;
}

#[cfg(feature = "ed2k")]
#[tokio::test]
async fn ed2k_server_list_default_parseable() {
    let (db, dir) = open_test_db().await;
    db.init_default_config("/tmp").await.expect("init config");
    let list = db
        .get_config("ed2k_server_list")
        .await
        .expect("get config")
        .expect("default present");
    // 与 server.rs 的解析函数同规则：逗号分隔、每项 host:port。
    let servers: Vec<&str> = list.split(',').filter(|s| !s.is_empty()).collect();
    assert!(!servers.is_empty(), "默认列表非空");
    for s in servers {
        assert!(s.contains(':'), "每项须 host:port: {s}");
        let port = s.rsplit(':').next().expect("has port");
        assert!(port.parse::<u16>().is_ok(), "端口须合法 u16: {s}");
    }
    close_test_db(&db, dir).await;
}

// -----------------------------------------------------------------------
// sqlx 双后端专项
// -----------------------------------------------------------------------

/// `sqlite::memory:` 路径（服务器测试常用）——须建库成功且读写一致。
#[tokio::test]
async fn connect_in_memory_sqlite_works() {
    let db = Db::connect("sqlite::memory:").await.expect("connect mem");
    insert_task(&db, "mem1").await;
    let task = db
        .load_task_by_id("mem1")
        .await
        .expect("load")
        .expect("present");
    assert_eq!(task.task_id, "mem1");
}

/// 不支持的 URL scheme 必须返回 UnsupportedUrl 而非 panic/挂起。
#[tokio::test]
async fn connect_unsupported_scheme_rejected() {
    let err = Db::connect("mysql://root@localhost/db").await;
    assert!(matches!(err, Err(DbError::UnsupportedUrl(_))));
}

/// 重复 open 同一目录（模拟 App 重启）：迁移幂等、数据保留。
#[tokio::test]
async fn reopen_same_dir_is_idempotent() {
    let n = TEST_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!("fluxdown_reopen_{}_{}", std::process::id(), n));
    std::fs::create_dir_all(&dir).expect("create temp dir");
    {
        let db = Db::open(&dir).await.expect("first open");
        insert_task(&db, "persist-1").await;
        db.pool.close().await;
    }
    {
        let db = Db::open(&dir).await.expect("second open");
        let task = db
            .load_task_by_id("persist-1")
            .await
            .expect("load")
            .expect("survives reopen");
        assert_eq!(task.task_id, "persist-1");
        close_test_db(&db, dir).await;
    }
}

/// PostgreSQL 冒烟（仅在一次性测试库串行执行；使用同一 schema）：
/// `PG_TEST_URL=postgres://localhost/fluxdown_smoke_disposable \
///  cargo test -p fluxdown_engine --lib pg_smoke -- --ignored --test-threads=1`
#[tokio::test]
#[ignore = "requires a running PostgreSQL instance (set PG_TEST_URL)"]
async fn pg_smoke_roundtrip() -> anyhow::Result<()> {
    let url =
        std::env::var("PG_TEST_URL").expect("set PG_TEST_URL to a disposable PostgreSQL database");
    let db = Db::connect(&url).await.expect("connect pg");
    let id = format!("pg-smoke-{}", std::process::id());
    // 清理上次残留（幂等）。
    db.delete_task(&id).await.expect("pre-clean");

    db.insert_task(
        &id,
        "http://example.com/big.bin",
        "big.bin",
        "/tmp",
        8,
        5_000_000_000, // >2GB，验证 BIGINT 列不截断
        "",
        "",
        "",
        0,
    )
    .await
    .expect("insert");
    db.update_task_progress(&id, 3_000_000_000)
        .await
        .expect("progress");
    db.update_task_progress_monotonic(&id, 2_000_000_000)
        .await
        .expect("monotonic no-regress");

    let task = db
        .load_task_by_id(&id)
        .await
        .expect("load")
        .expect("present");
    assert_eq!(task.total_bytes, 5_000_000_000);
    assert_eq!(task.downloaded_bytes, 3_000_000_000, "GREATEST 钳制生效");
    assert!(!db.has_resume_checkpoint(&id).await.expect("no checkpoint"));

    // 分段 + 配置 upsert。
    db.insert_segments(
        &id,
        &[(0, 0, 2_499_999_999), (1, 2_500_000_000, 4_999_999_999)],
    )
    .await
    .expect("segments");
    let segs = db.load_segments(&id).await.expect("load segs");
    assert_eq!(segs.len(), 2);
    assert_eq!(segs[1].end_byte, 4_999_999_999);
    let mut groups = db
        .segment_distributions([id.as_str(), "absent"].into_iter())
        .await?;
    let group = groups
        .remove(&id)
        .ok_or_else(|| anyhow::anyhow!("missing segment group"))??;
    assert!(groups.is_empty());
    assert_eq!(group.segments[1].end_byte, 4_999_999_999);
    assert!(db.pause_all_task_ids().await?.contains(&id));
    assert!(
        db.has_resume_checkpoint(&id)
            .await
            .expect("resume checkpoint")
    );
    assert!(
        db.has_segment_checkpoint(&id)
            .await
            .expect("segment checkpoint")
    );
    db.record_audio_partial(&id, "big.audio.m4a.fdownloading")
        .await
        .expect("register audio partial");
    let facts = db
        .load_deletion_facts(std::slice::from_ref(&id))
        .await
        .expect("deletion facts");
    let [task] = facts.tasks.as_slice() else {
        panic!("expected one task in deletion facts");
    };
    assert!(task.has_checkpoint);
    assert_eq!(task.audio_partial_name, "big.audio.m4a.fdownloading");
    assert!(facts.file_owners["/tmp"][&task.audio_partial_name].contains(&id));
    db.update_task_status(&id, 2, "").await?;
    assert!(!db.pause_all_task_ids().await?.contains(&id));
    assert_eq!(
        db.unfinished_cleanup_ids(std::slice::from_ref(&id))
            .await
            .expect("cleanup eligibility"),
        std::slice::from_ref(&id)
    );
    db.set_config("pg_smoke_key", "v1").await.expect("set");
    db.set_config("pg_smoke_key", "v2").await.expect("upsert");
    assert_eq!(
        db.get_config("pg_smoke_key").await.expect("get").as_deref(),
        Some("v2")
    );
    let entry = db
        .append_task_activity(&activity(
            &id,
            "retry after HTTP 503",
            crate::model::timestamp_ms(),
        ))
        .await
        .expect("pg append activity")
        .expect("pg task exists");
    let page = db
        .query_task_activity(&crate::model::TaskActivityQuery {
            task_id: id.clone(),
            ..Default::default()
        })
        .await
        .expect("pg page");
    assert_eq!(page.entries, vec![entry]);
    assert!(!page.truncated);

    db.update_task_status(&id, 0, "")
        .await
        .expect("restart fixture");
    assert!(
        db.complete_reused_file(
            &id,
            ("/tmp", "big.bin"),
            5,
            &format!("sha256={}", "0".repeat(64)),
            crate::file_exists::ExistsDecision::None,
            &CancellationToken::new(),
        )
        .await
        .expect("associate copy")
    );
    assert!(
        db.reset_missing_task_for_restart(&id, true)
            .await
            .expect("reset shared copy")
    );
    assert!(
        db.bind_missing_task_restart(&id, "big (1).bin")
            .await
            .expect("bind exclusive name")
    );
    let restarted = db
        .load_task_by_id(&id)
        .await
        .expect("load")
        .expect("present");
    assert!(!restarted.duplicate_download);
    assert!(restarted.properties.fresh_download);
    assert_eq!(
        db.get_exists_decision(&id).await.expect("decision"),
        "rename"
    );

    db.delete_task(&id).await.expect("clean");
    assert!(
        db.query_task_activity(&crate::model::TaskActivityQuery {
            task_id: id.clone(),
            ..Default::default()
        })
        .await
        .expect("pg activity cascade")
        .entries
        .is_empty()
    );
    db.delete_config("pg_smoke_key").await?;
    Ok(())
}

#[tokio::test]
async fn task_file_ownership_upgrade_sqlite() -> Result<(), DbError> {
    let db = Db::connect_uninitialized("sqlite::memory:").await?;
    task_file_ownership_upgrade(&db, SQLITE_SCHEMA).await
}

#[tokio::test]
#[ignore = "requires an empty, disposable PostgreSQL database (set PG_OWNERSHIP_UPGRADE_URL)"]
async fn pg_ownership_upgrade() -> anyhow::Result<()> {
    let url = std::env::var("PG_OWNERSHIP_UPGRADE_URL")?;
    anyhow::ensure!(url.starts_with("postgres://") || url.starts_with("postgresql://"));
    let db = Db::connect_uninitialized(&url).await?;
    let empty: i32 =
        sqlx::query_scalar("SELECT CASE WHEN to_regclass('tasks') IS NULL THEN 1 ELSE 0 END")
            .fetch_one(&db.pool)
            .await?;
    anyhow::ensure!(
        empty == 1,
        "ownership upgrade requires a fresh disposable database"
    );
    task_file_ownership_upgrade(&db, POSTGRES_SCHEMA).await?;
    Ok(())
}

async fn task_file_ownership_upgrade(db: &Db, schema: &str) -> Result<(), DbError> {
    let legacy = [
        "http_partial_name",
        "audio_partial_name",
        "audio_output_name",
    ]
    .into_iter()
    .fold(schema.to_owned(), |ddl, name| {
        ddl.replace(&format!("    {name} TEXT NOT NULL DEFAULT '',\n"), "")
    });
    sqlx::raw_sql(AssertSqlSafe(legacy))
        .execute(&db.pool)
        .await?;
    sqlx::query(
        "INSERT INTO tasks (id, url, file_name, save_dir, status, created_at)
             VALUES ('legacy-audio', 'https://example.com/v.mpd', 'v.mp4', '/tmp', 3, '1')",
    )
    .execute(&db.pool)
    .await?;
    db.init_schema().await?;
    let id = "legacy-audio";
    let task = db
        .load_cleanup_task(id)
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;
    assert_eq!((task.file_name.as_str(), task.status), ("v.mp4", 3));
    assert!(task.http_partial_name.is_empty());
    assert!(task.audio_partial_name.is_empty());
    assert!(
        task.audio_output_name.is_empty(),
        "upgrade must not guess ownership"
    );
    db.record_audio_output(id, "v.audio.m4a").await?;
    let ids = [id.to_owned()];
    let facts = db.load_deletion_facts(&ids).await?;
    assert_eq!(
        facts.file_owners["/tmp"]["v.audio.m4a"].as_slice(),
        ids.as_slice()
    );

    // 移到一半的种子：file_name 已被续跑写回原名，仍要认领移出的名字。
    sqlx::query(
        "INSERT INTO tasks (id, url, file_name, save_dir, status, created_at)
             VALUES ('torrent', 'magnet:?xt=urn:btih:0', 'Movie', '/tmp', 4, '1')",
    )
    .execute(&db.pool)
    .await?;
    db.set_config("bt_completion_top_torrent", "Movie (1)")
        .await?;
    db.set_config(
        "bt_completion_flat_torrent",
        r#"{"info_hash":"","names":{"a.mkv":"a (1).mkv"}}"#,
    )
    .await?;
    let facts = db.load_deletion_facts(&ids).await?;
    for (name, owned) in [("Movie (1)", true), ("a (1).mkv", true), ("Movie", false)] {
        let owners = db.list_file_owners("/tmp", name).await?;
        assert_eq!(owners.contains(&"torrent".to_owned()), owned, "{name}");
        assert_eq!(
            facts.file_owners["/tmp"].contains_key(name),
            owned,
            "{name}"
        );
    }
    db.delete_task("torrent").await?;
    db.delete_task(id).await?;
    Ok(())
}

#[tokio::test]
async fn single_resume_checkpoint_migration_does_not_backfill_live_progress() -> Result<(), DbError>
{
    let db = Db::connect_uninitialized("sqlite::memory:").await?;
    let legacy = SQLITE_SCHEMA.replace(
        "    http_single_resume_bytes BIGINT NOT NULL DEFAULT 0,\n",
        "",
    );
    sqlx::raw_sql(AssertSqlSafe(legacy))
        .execute(&db.pool)
        .await?;
    sqlx::query(
        "INSERT INTO tasks (id, url, file_name, save_dir, created_at,
                 http_partial_name, downloaded_bytes, total_bytes)
             VALUES ('legacy', 'http://example.com/f', 'f', '', '', 'f.fdownloading', 200, 400)",
    )
    .execute(&db.pool)
    .await?;

    db.init_schema().await?;
    let task = db
        .load_task_by_id("legacy")
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;
    assert_eq!(task.downloaded_bytes, 200);
    assert_eq!(db.http_single_resume_bytes("legacy").await?, 0);
    Ok(())
}

#[tokio::test]
async fn rss_images_upgrade_sqlite() -> Result<(), DbError> {
    rss_images_upgrade("sqlite::memory:", SQLITE_SCHEMA).await
}

#[tokio::test]
#[ignore = "requires an empty, disposable PostgreSQL database (set PG_RSS_UPGRADE_URL)"]
async fn rss_images_upgrade_postgres() -> anyhow::Result<()> {
    let url = std::env::var("PG_RSS_UPGRADE_URL")?;
    anyhow::ensure!(url.starts_with("postgres://") || url.starts_with("postgresql://"));
    rss_images_upgrade(&url, POSTGRES_SCHEMA).await?;
    Ok(())
}

async fn rss_images_upgrade(url: &str, schema: &str) -> Result<(), DbError> {
    let db = Db::connect_uninitialized(url).await?;
    // Run the old table definitions before production initialization performs the migration.
    let legacy_schema = schema.replace("    image_urls TEXT,\n", "");
    sqlx::raw_sql(AssertSqlSafe(legacy_schema))
        .execute(&db.pool)
        .await?;
    db.insert_rss_source(&RssSourceInfo {
        source_id: "rss-image-migration".into(),
        ..Default::default()
    })
    .await?;
    let source = "rss-image-migration";
    sqlx::query(
            "INSERT INTO rss_items (source_id, guid, status, task_id) VALUES ($1, 'known', 1, 'task'), ($1, 'expired', 2, '')",
        )
        .bind(source)
        .execute(&db.pool)
        .await?;

    db.init_schema().await?;
    let before = db
        .rss_item(source, "known")
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;
    assert_eq!(before.image_urls, None);
    let refs = ["https://example.com/cover.png".to_owned()];
    assert!(db.backfill_rss_images(source, &[("known", &refs)]).await?);
    let after = db
        .rss_item(source, "known")
        .await?
        .ok_or(sqlx::Error::RowNotFound)?;
    assert_eq!(after.image_urls.as_deref(), Some(refs.as_slice()));
    assert_eq!(after.status, before.status);
    assert_eq!(after.task_id, before.task_id);
    assert!(!db.backfill_rss_images(source, &[("known", &[])]).await?);
    assert_eq!(
        db.rss_item(source, "expired")
            .await?
            .ok_or(sqlx::Error::RowNotFound)?
            .image_urls,
        None
    );
    Ok(())
}

/// pg 版 bt_guard 往返：BIGINT（> 4 GiB）/ BYTEA / NULL 过期 / ON CONFLICT upsert / 事件环。
/// 用时间戳派生的唯一 id / infohash / 规则名，对共享库无副作用（事件行除外，受环形上限约束）。
#[tokio::test]
#[ignore = "requires a running PostgreSQL instance (set PG_TEST_URL)"]
async fn pg_smoke_bt_guard_roundtrip() {
    let url =
        std::env::var("PG_TEST_URL").expect("set PG_TEST_URL to a disposable PostgreSQL database");
    let db = Db::connect(&url).await.expect("connect pg");
    let tag = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let id_base = 9_000_000_000_000_i64 + i64::try_from(tag % 1_000_000_000).unwrap_or(0) * 4;
    let hash = format!("{tag:040x}");
    let rule = format!("pg_smoke_{tag}");
    let row = |id: i64, expires: Option<i64>| BtGuardEntryRow {
        id,
        layer: "manual".to_owned(),
        cidr: "203.0.113.7/32".to_owned(),
        action: "ban".to_owned(),
        rule: rule.clone(),
        reason: format!("pg smoke {tag}"),
        evidence: "{}".to_owned(),
        source: "user".to_owned(),
        created_at: 1_800_000_000,
        expires_at: expires,
    };
    let bits: Vec<u8> = (0..=255u8).collect();
    let batch = BtGuardBatch {
        entry_ops: vec![
            BtGuardEntryOp::Upsert(row(id_base, None)),
            BtGuardEntryOp::Upsert(row(id_base + 1, Some(4_000_000_000))),
            BtGuardEntryOp::Upsert(row(id_base, Some(5_000_000_000))),
        ],
        strikes: vec![BtGuardStrikeRow {
            ip_group: format!("pg-smoke-{tag}"),
            strikes: 2,
            last_strike_at: 1_800_000_000,
            last_ban_until: 1_800_086_400,
        }],
        ledgers: vec![BtGuardLedgerRow {
            info_hash: hash.clone(),
            ip_group: "203.0.113.7".to_owned(),
            delivered_bytes: 5_000_000_000,
            dup_bytes: 4_999_999_999,
            delivered_bits: bits.clone(),
            claimed_bits: vec![0xff, 0x00],
            rerequests: 2,
            probed_at: 0,
            first_seen: 1_800_000_000,
            last_seen: 1_800_000_000,
            lag_cleared_at: 1_800_000_500,
            excess_baseline: 4_000_000_000,
        }],
        events: (0..3)
            .map(|i| BtGuardEventRow {
                id: 0,
                at: 1_800_000_000 + i,
                kind: "enforced".to_owned(),
                ip_group: "203.0.113.7".to_owned(),
                info_hash: hash.clone(),
                rule: rule.clone(),
                mode: "enforce".to_owned(),
                action: "ban".to_owned(),
                detail: "{}".to_owned(),
            })
            .collect(),
        ..BtGuardBatch::default()
    };
    db.bt_guard_apply_batch(&batch).await.expect("apply");

    let (total, rows) = db
        .bt_guard_list_entries(&BtGuardEntryQuery {
            rule: Some(rule.clone()),
            limit: 10,
            ..BtGuardEntryQuery::default()
        })
        .await
        .expect("list entries");
    assert_eq!(total, 2, "upsert on the same id must not duplicate");
    assert_eq!(
        rows[1].expires_at,
        Some(5_000_000_000),
        "second upsert wins"
    );
    assert_eq!(rows[0].expires_at, Some(4_000_000_000));
    let none_expiry = db
        .bt_guard_apply_batch(&BtGuardBatch {
            entry_ops: vec![BtGuardEntryOp::Upsert(row(id_base + 2, None))],
            ..BtGuardBatch::default()
        })
        .await;
    none_expiry.expect("NULL expires_at");
    let (_, rows) = db
        .bt_guard_list_entries(&BtGuardEntryQuery {
            query: Some(format!("PG SMOKE {tag}")),
            limit: 10,
            ..BtGuardEntryQuery::default()
        })
        .await
        .expect("ilike query");
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].expires_at, None);

    let ledger = db
        .bt_guard_load_ledger(1_800_000_000)
        .await
        .expect("ledger");
    let mine = ledger
        .iter()
        .find(|r| r.info_hash == hash)
        .expect("my ledger row");
    assert_eq!(mine.delivered_bytes, 5_000_000_000);
    assert_eq!(mine.delivered_bits, bits);
    assert_eq!(mine.lag_cleared_at, 1_800_000_500);
    assert_eq!(mine.excess_baseline, 4_000_000_000);
    let strikes = db.bt_guard_load_strikes().await.expect("strikes");
    assert!(
        strikes
            .iter()
            .any(|s| s.ip_group == format!("pg-smoke-{tag}") && s.strikes == 2)
    );
    let (events, _) = db
        .bt_guard_list_events(&BtGuardEventQuery {
            rule: Some(rule.clone()),
            limit: 10,
            ..BtGuardEventQuery::default()
        })
        .await
        .expect("events");
    assert_eq!(events, 3);

    db.bt_guard_apply_batch(&BtGuardBatch {
        entry_ops: (0..3)
            .map(|i| BtGuardEntryOp::Delete(id_base + i))
            .collect(),
        strike_deletes: vec![format!("pg-smoke-{tag}")],
        ledger_deletes: vec![(hash, "203.0.113.7".to_owned())],
        ..BtGuardBatch::default()
    })
    .await
    .expect("clean");
}

/// flush 失败（连接池已关）必须保留待办写入，换一个可用库重试后全部落盘。
#[cfg(feature = "bt")]
#[tokio::test]
async fn bt_guard_flush_failure_requeues_pending_writes() {
    use crate::bt_guard::{BtGuard, BtGuardConfig, FilterAction, NewEntry};
    let (broken, broken_dir) = open_test_db().await;
    let guard = BtGuard::new(BtGuardConfig::default());
    guard
        .add_entry(NewEntry {
            cidr: "5.5.5.5".to_owned(),
            action: FilterAction::Ban,
            duration_secs: None,
            reason: "t".to_owned(),
        })
        .expect("add");
    guard.apply_filter_file("https://f.example/a", "7.7.7.0/24\n");
    assert!(guard.needs_flush());
    broken.pool.close().await;
    let waker = Arc::new(tokio::sync::Notify::new());
    guard.set_waker(Arc::clone(&waker));
    assert!(guard.flush(&broken).await.is_err());
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), waker.notified())
            .await
            .is_ok(),
        "a failed flush re-queues work and wakes the host"
    );
    assert!(
        guard.needs_flush(),
        "a failed flush must keep the pending writes"
    );

    let (healthy, healthy_dir) = open_test_db().await;
    guard.flush(&healthy).await.expect("retry");
    assert!(!guard.needs_flush());
    let rows = healthy.bt_guard_load_entries(0).await.expect("entries");
    assert_eq!(rows.len(), 2, "manual ban + file entry both landed");
    let (events, _) = healthy
        .bt_guard_list_events(&BtGuardEventQuery {
            limit: 10,
            ..BtGuardEventQuery::default()
        })
        .await
        .expect("events");
    assert_eq!(events, 2, "events queued before the failure are not lost");
    close_test_db(&broken, broken_dir).await;
    close_test_db(&healthy, healthy_dir).await;
}

/// 加载失败（账本表不可读）但库内最大条目 id 可查：新条目的 id 必须接在库内最大 id 之后，
/// 不得从 1 重新分配而覆盖库内已有条目。
#[cfg(feature = "bt")]
#[tokio::test]
async fn bt_guard_failed_load_still_allocates_ids_past_stored_entries() {
    use crate::bt_guard::{BtGuard, BtGuardConfig, FilterAction, NewEntry};
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    let rows = (1..=5)
        .map(|id| BtGuardEntryRow {
            id,
            layer: "manual".to_owned(),
            cidr: format!("203.0.113.{id}/32"),
            action: "ban".to_owned(),
            rule: "manual".to_owned(),
            reason: format!("stored {id}"),
            evidence: String::new(),
            source: "user".to_owned(),
            created_at: 1_800_000_000,
            expires_at: None,
        })
        .map(BtGuardEntryOp::Upsert)
        .collect();
    db.bt_guard_apply_batch(&BtGuardBatch {
        entry_ops: rows,
        ..BtGuardBatch::default()
    })
    .await
    .expect("seed");
    sqlx::query("DROP TABLE bt_guard_ledger")
        .execute(&db.pool)
        .await
        .expect("break the ledger table");

    let guard = BtGuard::new(BtGuardConfig::default());
    assert!(
        guard.load(&db).await.is_err(),
        "load must report the failure"
    );
    let added = guard
        .add_entry(NewEntry {
            cidr: "198.51.100.9".to_owned(),
            action: FilterAction::Ban,
            duration_secs: None,
            reason: "new".to_owned(),
        })
        .expect("ids are still safe: the stored max id is known");
    assert!(
        added.id > 5,
        "new id {} must not collide with stored ids",
        added.id
    );
    sqlx::query(
        "CREATE TABLE bt_guard_ledger (info_hash TEXT NOT NULL, ip_group TEXT NOT NULL, \
             delivered_bytes BIGINT NOT NULL, dup_bytes BIGINT NOT NULL, \
             delivered_bits BLOB NOT NULL, claimed_bits BLOB NOT NULL, rerequests BIGINT NOT NULL, \
             probed_at BIGINT NOT NULL DEFAULT 0, first_seen BIGINT NOT NULL, \
             last_seen BIGINT NOT NULL, lag_cleared_at BIGINT NOT NULL DEFAULT 0, \
             excess_baseline BIGINT NOT NULL DEFAULT 0, PRIMARY KEY (info_hash, ip_group))",
    )
    .execute(&db.pool)
    .await
    .expect("repair the ledger table");
    guard.flush(&db).await.expect("flush");
    let stored = db.bt_guard_load_entries(0).await.expect("entries");
    assert_eq!(stored.len(), 6, "no stored entry was overwritten");
    assert!(stored.iter().any(|r| r.id == 3 && r.reason == "stored 3"));
}

/// 加载失败且连库内最大条目 id 也确认不了：禁止产生需落库的新条目，`add_entry` 返回错误，
/// flush 不写条目表（不会覆盖库内行）。
#[cfg(feature = "bt")]
#[tokio::test]
async fn bt_guard_failed_load_without_known_max_id_blocks_entry_writes() {
    use crate::bt_guard::{BtGuard, BtGuardConfig, FilterAction, GuardError, NewEntry};
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    sqlx::query("DROP TABLE bt_guard_entries")
        .execute(&db.pool)
        .await
        .expect("break the entries table");

    let guard = BtGuard::new(BtGuardConfig::default());
    assert!(guard.load(&db).await.is_err());
    let result = guard.add_entry(NewEntry {
        cidr: "198.51.100.9".to_owned(),
        action: FilterAction::Ban,
        duration_secs: None,
        reason: "new".to_owned(),
    });
    assert!(
        matches!(result, Err(GuardError::StoreUnavailable(_))),
        "{result:?}"
    );
    assert_eq!(guard.counts().manual, 0, "nothing was added in memory");

    // 自动封禁 / 订阅等内部路径产生的条目只留在内存：flush 丢弃条目写入、不覆盖库内行，
    // 其余内容（事件）照常落库。
    sqlx::query(
        "CREATE TABLE bt_guard_entries (id INTEGER PRIMARY KEY, layer TEXT NOT NULL, \
             cidr TEXT NOT NULL, action TEXT NOT NULL, rule TEXT NOT NULL, \
             reason TEXT NOT NULL, evidence TEXT NOT NULL DEFAULT '', source TEXT NOT NULL, \
             created_at BIGINT NOT NULL, expires_at BIGINT)",
    )
    .execute(&db.pool)
    .await
    .expect("repair");
    guard.apply_filter_file("https://f.example/a", "7.7.7.0/24\n");
    guard
        .flush(&db)
        .await
        .expect("entry writes are dropped, the rest of the batch still lands");
    assert!(!guard.needs_flush());
    assert!(
        db.bt_guard_load_entries(0)
            .await
            .expect("entries")
            .is_empty(),
        "no entry row was written while ids are unknown"
    );
    let (events, _) = db
        .bt_guard_list_events(&BtGuardEventQuery {
            limit: 10,
            ..BtGuardEventQuery::default()
        })
        .await
        .expect("events");
    assert_eq!(events, 1, "the filter_applied event still landed");

    // 成功的重新加载解除封锁。
    guard.load(&db).await.expect("reload");
    guard
        .add_entry(NewEntry {
            cidr: "198.51.100.9".to_owned(),
            action: FilterAction::Ban,
            duration_secs: None,
            reason: "new".to_owned(),
        })
        .expect("writes are allowed again");
}

/// 启动加载失败期间：内存里的账本 / strike 不是库内状态的延续，不得覆盖库内记录
/// （事件照常落库）；重新加载成功后状态以库为准并解除门控。
#[cfg(feature = "bt")]
#[tokio::test]
async fn bt_guard_failed_load_gates_ledger_and_strike_writes_until_reload() {
    use crate::bt_guard::{BtGuard, BtGuardConfig, GuardCtx, GuardEvent, IpGroup, RuleMode};
    const NOW: i64 = 1_800_000_000;
    let hash = [7u8; 20];
    let ctx = |ip: &str| GuardCtx {
        info_hash: hash,
        addr: std::net::SocketAddr::new(ip.parse().expect("ip"), 6881),
        private: false,
        total_length: 100 << 20,
        piece_length: 1 << 20,
        num_pieces: 100,
        we_are_seeding: true,
    };
    let request = |piece: u32| GuardEvent::Request {
        piece,
        begin: 0,
        length: 16384,
        peer_claims_piece: true,
    };
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    db.bt_guard_apply_batch(&BtGuardBatch {
        strikes: vec![BtGuardStrikeRow {
            ip_group: "1.2.3.4".to_owned(),
            strikes: 3,
            last_strike_at: NOW - 10,
            last_ban_until: NOW + 100,
        }],
        ledgers: vec![BtGuardLedgerRow {
            info_hash: hex::encode(hash),
            ip_group: "1.2.3.4".to_owned(),
            delivered_bytes: 5_000_000,
            dup_bytes: 0,
            delivered_bits: vec![0xff],
            claimed_bits: vec![0xff],
            rerequests: 0,
            probed_at: 0,
            first_seen: NOW - 100,
            last_seen: NOW - 10,
            lag_cleared_at: 0,
            excess_baseline: 0,
        }],
        ..BtGuardBatch::default()
    })
    .await
    .expect("seed");
    // load 的最后一个查询失败：此时内存状态尚未被替换。
    sqlx::query("DROP TABLE bt_guard_cloud_meta")
        .execute(&db.pool)
        .await
        .expect("break the meta table");

    let cfg = BtGuardConfig {
        rule_rerequest: RuleMode::Enforce,
        ..BtGuardConfig::default()
    };
    let guard = BtGuard::with_clock(cfg, Arc::new(|| NOW));
    assert!(guard.load(&db).await.is_err());
    assert!(guard.load_failed());
    // 加载失败期间同一个组再犯：内存里 strike=1、账本从零开始。
    let bad = ctx("1.2.3.4");
    guard.on_event_at(&bad, request(1), NOW);
    guard.on_event_at(&bad, request(2), NOW);
    assert!(guard.is_banned("1.2.3.4".parse().expect("ip")));
    sqlx::query("CREATE TABLE bt_guard_cloud_meta (id INTEGER PRIMARY KEY, data TEXT NOT NULL)")
        .execute(&db.pool)
        .await
        .expect("repair");
    guard.flush_all(&db).await.expect("flush");
    let strikes = db.bt_guard_load_strikes().await.expect("strikes");
    assert_eq!(strikes.len(), 1);
    assert_eq!(strikes[0].strikes, 3, "stored strike is not overwritten");
    let ledgers = db.bt_guard_load_ledger(0).await.expect("ledger");
    assert_eq!(ledgers.len(), 1);
    assert_eq!(
        ledgers[0].delivered_bytes, 5_000_000,
        "stored ledger is not overwritten"
    );
    let (events, _) = db
        .bt_guard_list_events(&BtGuardEventQuery {
            limit: 10,
            ..BtGuardEventQuery::default()
        })
        .await
        .expect("events");
    assert!(events >= 1, "events are still persisted");
    assert!(!guard.needs_flush_all(), "gated marks are discarded");

    // 重新加载成功：状态来自库，门控解除。
    guard.load(&db).await.expect("reload");
    assert!(!guard.load_failed());
    let group: IpGroup = "1.2.3.4".parse().expect("group");
    assert_eq!(guard.strikes_of(&group), 3);
    assert_eq!(guard.group_delivered_bytes(&hash, &group), Some(5_000_000));
    let other = ctx("5.6.7.8");
    guard.on_event_at(
        &other,
        GuardEvent::Uploaded {
            piece: 0,
            begin: 0,
            length: 16384,
        },
        NOW,
    );
    guard.flush_all(&db).await.expect("flush after reload");
    let ledgers = db.bt_guard_load_ledger(0).await.expect("ledger");
    assert!(
        ledgers.iter().any(|r| r.ip_group == "5.6.7.8"),
        "ledger writes resume after a successful load"
    );
}

/// 账本被 LRU 淘汰（排队删除）后又重建，期间一次落库失败被还原：最终库中必须有新账本。
#[cfg(feature = "bt")]
#[tokio::test]
async fn bt_guard_rebuilt_ledger_survives_a_failed_flush_restore() {
    use crate::bt_guard::{BtGuard, BtGuardConfig, GuardCtx, GuardEvent};
    const NOW: i64 = 1_800_000_000;
    let ip = |i: u32| format!("23.0.{}.{}", i / 256, i % 256);
    let ctx = |i: u32| GuardCtx {
        info_hash: [9u8; 20],
        addr: std::net::SocketAddr::new(ip(i).parse().expect("ip"), 6881),
        private: false,
        total_length: 100_000 << 20,
        piece_length: 1 << 20,
        num_pieces: 100_000,
        we_are_seeding: true,
    };
    let upload = |length: u32| GuardEvent::Uploaded {
        piece: 0,
        begin: 0,
        length,
    };
    let healthy = Db::connect("sqlite::memory:").await.expect("healthy db");
    let broken = Db::connect("sqlite::memory:").await.expect("broken db");
    let guard = BtGuard::with_clock(BtGuardConfig::default(), Arc::new(|| NOW + 5000));
    // 332 组 = 该规模种子的账本上限；全部落库后干净。
    for i in 0..332u32 {
        guard.on_event_at(&ctx(i), upload(16384), NOW + i64::from(i));
    }
    guard.flush_all(&healthy).await.expect("flush");
    // 组 0 被淘汰（干净 → 排队删除），本次落库在坏库上失败并被还原。
    guard.on_event_at(&ctx(332), upload(16384), NOW + 1000);
    broken.pool.close().await;
    assert!(guard.flush_all(&broken).await.is_err());
    // 组 0 回来，账本从零重建；再向好库落库。
    guard.on_event_at(&ctx(0), upload(32768), NOW + 1001);
    guard.flush_all(&healthy).await.expect("retry");
    let rows = healthy.bt_guard_load_ledger(0).await.expect("ledger");
    let rebuilt = rows
        .iter()
        .find(|r| r.ip_group == ip(0))
        .expect("rebuilt ledger exists");
    assert_eq!(rebuilt.delivered_bytes, 32768);
}

// -----------------------------------------------------------------------
// 文件跟踪（FluxDown #11）：update_task_file_missing / file_missing 读回一致性
// -----------------------------------------------------------------------

/// 对 completed(status=3) 任务落库 file_missing=true 必须成功（返回
/// true）且能读回。
#[tokio::test]
async fn update_task_file_missing_marks_completed_task() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    insert_task(&db, "t1").await;
    db.update_task_status("t1", 3, "")
        .await
        .expect("mark completed");

    let changed = db
        .update_task_file_missing("t1", true)
        .await
        .expect("update file_missing");
    assert!(
        changed,
        "update on a completed task must report a changed row"
    );

    let task = db
        .load_task_by_id("t1")
        .await
        .expect("load")
        .expect("task present");
    assert!(
        task.file_missing,
        "file_missing must read back true after update"
    );
}

/// 对非 completed 任务（status=1，下载中）更新必须是空操作：WHERE 子句
/// 的 `AND status = 3` 保护带竞态窗口的调用方，绝不误改活跃任务的标志。
#[tokio::test]
async fn update_task_file_missing_noop_for_non_completed_task() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    insert_task(&db, "t1").await;
    db.update_task_status("t1", 1, "")
        .await
        .expect("mark downloading");

    let changed = db
        .update_task_file_missing("t1", true)
        .await
        .expect("update attempt");
    assert!(!changed, "update must be a no-op for tasks not in status=3");

    let task = db
        .load_task_by_id("t1")
        .await
        .expect("load")
        .expect("task present");
    assert!(
        !task.file_missing,
        "file_missing must remain unchanged for a non-completed task"
    );
}

fn observed_missing(id: &str, save_dir: &str) -> crate::db::FileTrackingRow {
    crate::db::FileTrackingRow {
        task_id: id.to_owned(),
        save_dir: save_dir.to_owned(),
        file_name: "file.bin".to_owned(),
        file_missing: true,
        is_directory: false,
        status: 3,
    }
}

/// 批量版与单条版语义一致：completed 行写入并出现在返回值里，非 completed
/// 行被 `AND status = 3` 挡下且不进返回值——调用方正是据此过滤下发的事件
/// 与自动清理批次。扫描期间搬走的任务也不写：探测的是旧目录。
#[tokio::test]
async fn update_tasks_file_missing_applies_only_to_completed_rows() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    insert_task(&db, "done").await;
    insert_task(&db, "busy").await;
    insert_task(&db, "moved").await;
    for id in ["done", "moved"] {
        db.update_task_status(id, 3, "")
            .await
            .expect("mark completed");
    }
    db.update_task_status("busy", 1, "")
        .await
        .expect("mark downloading");

    let applied = db
        .update_tasks_file_missing(&[
            observed_missing("done", "/tmp"),
            observed_missing("busy", "/tmp"),
            observed_missing("moved", "/before-the-move"),
        ])
        .await
        .expect("batch update");
    assert_eq!(applied, vec![("done".to_string(), true)]);

    let done = db
        .load_task_by_id("done")
        .await
        .expect("load")
        .expect("task present");
    let busy = db
        .load_task_by_id("busy")
        .await
        .expect("load")
        .expect("task present");
    assert!(done.file_missing, "completed 行必须写入");
    assert!(!busy.file_missing, "非 completed 行必须原样不动");
}

#[tokio::test]
async fn directory_scan_update_is_guarded_by_completed_status_and_observed_path() {
    let db = Db::connect("sqlite::memory:").await.unwrap();
    insert_task(&db, "done").await;
    insert_task(&db, "busy").await;
    db.update_task_status("done", 3, "").await.unwrap();
    let update = |id: &str, directory: &str| crate::events::TaskDirectoryUpdate {
        task_id: id.into(),
        save_dir: directory.into(),
        file_name: "file.bin".into(),
        is_directory: true,
    };
    let updates = vec![update("done", "/changed"), update("busy", "/tmp")];
    assert!(db.update_tasks_directory(updates).await.unwrap().is_empty());
    let changed = db
        .update_tasks_directory(vec![update("done", "/tmp")])
        .await
        .unwrap();
    assert_eq!(
        changed
            .iter()
            .map(|update| update.task_id.as_str())
            .collect::<Vec<_>>(),
        ["done"]
    );
    assert!(
        db.load_task_by_id("done")
            .await
            .unwrap()
            .unwrap()
            .is_directory
    );
    assert!(
        db.update_tasks_directory(vec![update("done", "/tmp")])
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        !db.load_task_by_id("busy")
            .await
            .unwrap()
            .unwrap()
            .is_directory
    );
    db.pool.close().await;
}

/// 文件跟踪投影只取扫描真正要用的行：活跃（0/1/5，用于目标路径占用判定）
/// 与已完成（3，待探测）。paused/error 不参与扫描，必须在 SQL 里就被滤掉。
#[tokio::test]
async fn load_file_tracking_rows_returns_active_and_completed_only() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    for (id, status) in [("done", 3), ("busy", 1), ("paused", 2), ("failed", 4)] {
        insert_task(&db, id).await;
        db.update_task_status(id, status, "")
            .await
            .expect("set status");
    }
    db.update_tasks_file_missing(&[observed_missing("done", "/tmp")])
        .await
        .expect("mark missing");

    let mut rows = db.load_file_tracking_rows().await.expect("load rows");
    rows.sort_by(|a, b| a.task_id.cmp(&b.task_id));
    let ids: Vec<&str> = rows.iter().map(|r| r.task_id.as_str()).collect();
    assert_eq!(ids, vec!["busy", "done"]);

    let done = &rows[1];
    assert_eq!(done.status, 3);
    assert!(done.file_missing, "投影必须带上库中的 file_missing 现值");
    assert_eq!(done.save_dir, "/tmp");
    assert_eq!(done.file_name, "file.bin");
}

/// 不存在的任务 id：更新必须是空操作而不是报错。
#[tokio::test]
async fn update_task_file_missing_noop_for_unknown_task_id() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");

    let changed = db
        .update_task_file_missing("no-such-task", true)
        .await
        .expect("update attempt");
    assert!(!changed, "update on a nonexistent id must report no change");
}

/// `load_all_tasks` 与 `load_task_by_id` 共用 `task_from_row` 映射
/// `file_missing` 列；两条读路径在更新前后必须始终一致，防止迁移新增列
/// 的防御性映射（`unwrap_or_default`）在某一条路径上失配。
#[tokio::test]
async fn load_all_and_load_by_id_agree_on_file_missing_across_states() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("connect mem db");
    insert_task(&db, "t1").await;
    db.update_task_status("t1", 3, "")
        .await
        .expect("mark completed");

    let by_id = db
        .load_task_by_id("t1")
        .await
        .expect("load by id")
        .expect("task present");
    let all = db.load_all_tasks().await.expect("load all");
    let by_all = all
        .iter()
        .find(|t| t.task_id == "t1")
        .expect("task present in load_all");
    assert_eq!(
        by_id.file_missing, by_all.file_missing,
        "both load paths must agree before any scan has run"
    );

    db.update_task_file_missing("t1", true)
        .await
        .expect("mark missing");

    let by_id = db
        .load_task_by_id("t1")
        .await
        .expect("load by id")
        .expect("task present");
    let all = db.load_all_tasks().await.expect("load all");
    let by_all = all
        .iter()
        .find(|t| t.task_id == "t1")
        .expect("task present in load_all");
    assert!(
        by_id.file_missing,
        "load_task_by_id must reflect the update"
    );
    assert!(
        by_all.file_missing,
        "load_all_tasks must reflect the same update"
    );
}

/// 新插入的普通任务默认没有音频轨：`audio_url` 列默认空串，
/// load_audio_url 必须归一化为 None，否则恢复逻辑会把单 URL 任务误当轨对任务处理。
#[tokio::test]
async fn load_audio_url_returns_none_for_plain_task_without_audio_track() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "plain1").await;

    let audio_url = db.load_audio_url("plain1").await.expect("load audio_url");
    assert_eq!(
        audio_url, None,
        "plain task must not be mistaken for a paired-track task"
    );

    close_test_db(&db, dir).await;
}

/// save_audio_url 写入非空 URL 后，load_audio_url 必须原样读回，
/// 这是重启恢复重建轨对下载所依赖的往返一致性。
#[tokio::test]
async fn save_audio_url_then_load_returns_same_value() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "pair1").await;

    db.save_audio_url("pair1", "http://example.com/audio.m4a")
        .await
        .expect("save audio_url");
    let audio_url = db.load_audio_url("pair1").await.expect("load audio_url");
    assert_eq!(audio_url, Some("http://example.com/audio.m4a".to_string()));

    close_test_db(&db, dir).await;
}

/// 先写入非空音频轨、再写入空串：表达“取消轨对”，load 必须回到 None
/// 而不是残留成 Some("")——这是空串归一化分支的边界行为。
#[tokio::test]
async fn save_audio_url_with_empty_string_clears_back_to_none() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "pair2").await;

    db.save_audio_url("pair2", "http://example.com/audio.m4a")
        .await
        .expect("save audio_url");
    db.save_audio_url("pair2", "")
        .await
        .expect("clear audio_url");

    let audio_url = db.load_audio_url("pair2").await.expect("load audio_url");
    assert_eq!(
        audio_url, None,
        "clearing the audio track must fall back to the default state"
    );

    close_test_db(&db, dir).await;
}

/// 段行布局属主令牌守卫：持有旧 epoch 的迟到写入必须 0 行生效（含
/// start_byte 恒为 0 的段 0——单靠边界匹配无法拦截的那一类），持有
/// 当前 epoch 的写入正常生效且被钳制到段长。
#[tokio::test]
async fn stale_epoch_segment_write_is_dropped() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "epoch1").await;
    db.insert_segments("epoch1", &[(0, 0, 999), (1, 1000, 1999)])
        .await
        .expect("insert segments");

    // 新 spawn 夺权（epoch=2）。
    db.set_segments_epoch("epoch1", 2).await.expect("set epoch");

    // 旧 spawn（epoch=1）迟到写段 0：必须被丢弃。
    db.update_segment_progress_bounded("epoch1", 0, 5000, 0, 1)
        .await
        .expect("stale write");
    let segs = db.load_segments("epoch1").await.expect("load");
    assert_eq!(
        segs[0].downloaded_bytes, 0,
        "stale-epoch write on segment 0 must affect zero rows"
    );

    // 当前 spawn（epoch=2）写入：生效且钳制到段长（1000）。
    db.update_segment_progress_bounded("epoch1", 0, 5000, 0, 2)
        .await
        .expect("current write");
    let segs = db.load_segments("epoch1").await.expect("load");
    assert_eq!(
        segs[0].downloaded_bytes, 1000,
        "current-epoch write must land, clamped to the segment span"
    );

    // 边界不匹配（start_byte 错位）在同 epoch 下仍被拒。
    db.update_segment_progress_bounded("epoch1", 1, 500, 999, 2)
        .await
        .expect("mismatched-start write");
    let segs = db.load_segments("epoch1").await.expect("load");
    assert_eq!(
        segs[1].downloaded_bytes, 0,
        "start_byte-mismatched write must affect zero rows"
    );

    close_test_db(&db, dir).await;
}

/// 批量段进度：多行一次事务写回；epoch 不匹配 0 生效；空批 no-op。
#[tokio::test]
async fn update_segments_progress_batch_writes_and_guards_epoch() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "batch1").await;
    db.insert_segments("batch1", &[(0, 0, 999), (1, 1000, 1999), (2, 2000, 2999)])
        .await
        .expect("insert segments");
    db.set_segments_epoch("batch1", 3).await.expect("set epoch");

    // 空批：no-op，不报错。
    db.update_segments_progress_batch("batch1", 3, &[])
        .await
        .expect("empty batch");

    // 当前 epoch 批量写：生效且段长钳制。
    db.update_segments_progress_batch("batch1", 3, &[(0, 500, 0), (1, 5000, 1000), (2, 100, 2000)])
        .await
        .expect("batch write");
    let segs = db.load_segments("batch1").await.expect("load");
    assert_eq!(segs[0].downloaded_bytes, 500);
    assert_eq!(
        segs[1].downloaded_bytes, 1000,
        "must clamp to segment span (1000)"
    );
    assert_eq!(segs[2].downloaded_bytes, 100);

    // 旧 epoch：0 行生效，水位保持。
    db.update_segments_progress_batch("batch1", 1, &[(0, 900, 0)])
        .await
        .expect("stale epoch batch");
    let segs = db.load_segments("batch1").await.expect("load after stale");
    assert_eq!(
        segs[0].downloaded_bytes, 500,
        "stale-epoch batch must affect zero rows"
    );

    // start_byte 错位：0 行生效。
    db.update_segments_progress_batch("batch1", 3, &[(1, 200, 999)])
        .await
        .expect("mismatched start batch");
    let segs = db
        .load_segments("batch1")
        .await
        .expect("load after mismatch");
    assert_eq!(
        segs[1].downloaded_bytes, 1000,
        "start_byte-mismatched batch row must affect zero rows"
    );

    close_test_db(&db, dir).await;
}

/// 重新下载已完成的任务从零计起，不带上次的来源字节。
#[tokio::test]
async fn restarting_a_finished_task_clears_every_source_counter() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "again").await;
    db.set_segments_epoch("again", 1).await.expect("epoch");
    let sources = SourceBytes {
        cdn: 1,
        proxy: 2,
        nic: 3,
        peer: 4,
    };
    db.add_task_source_bytes("again", 1, sources)
        .await
        .expect("sources");
    db.update_task_status("again", 3, "").await.expect("done");
    assert!(
        db.reset_missing_task_for_restart("again", true)
            .await
            .expect("reset")
    );
    assert_eq!(
        db.load_task_source_bytes("again").await.expect("load"),
        SourceBytes::default()
    );
    close_test_db(&db, dir).await;
}

/// 加速来源累计：多次增量累加、旧 epoch 迟到写入被拒、`load_task_by_id`
/// 与专用 getter 读到一致的值；进度复位（`update_task_progress(_, 0)` /
/// `reset_segments_progress` / `delete_segments`）同步清零，非 0 进度写入不动它。
#[tokio::test]
async fn task_source_bytes_accumulate_guard_epoch_and_reset_with_progress() {
    let (db, dir) = open_test_db().await;
    insert_task(&db, "src1").await;
    db.set_segments_epoch("src1", 5).await.expect("set epoch");
    assert_eq!(
        db.load_task_source_bytes("src1").await.expect("load"),
        SourceBytes::default()
    );

    let first = SourceBytes {
        cdn: 100,
        proxy: 20,
        nic: 3,
        peer: 5,
    };
    let second = SourceBytes {
        cdn: 50,
        proxy: 0,
        nic: 7,
        peer: 5,
    };
    db.add_task_source_bytes("src1", 5, first)
        .await
        .expect("first delta");
    db.add_task_source_bytes("src1", 5, second)
        .await
        .expect("second delta");
    let expected = first.saturating_add(second);
    assert_eq!(
        db.load_task_source_bytes("src1").await.expect("load"),
        expected
    );
    let info = db
        .load_task_by_id("src1")
        .await
        .expect("load task")
        .expect("task exists");
    assert_eq!(info.source_bytes, expected, "TaskInfo must round-trip");

    // 被新 spawn 夺权后，旧 coordinator 迟到写入 0 行生效。
    db.add_task_source_bytes("src1", 4, first)
        .await
        .expect("stale delta");
    assert_eq!(
        db.load_task_source_bytes("src1").await.expect("load"),
        expected,
        "stale-epoch delta must affect zero rows"
    );

    // 非 0 进度写入不清零计数。
    db.update_task_progress("src1", 4096)
        .await
        .expect("progress");
    assert_eq!(
        db.load_task_source_bytes("src1").await.expect("load"),
        expected
    );

    // 三条进度复位路径各自清零。
    db.update_task_progress("src1", 0).await.expect("reset");
    assert_eq!(
        db.load_task_source_bytes("src1").await.expect("load"),
        SourceBytes::default(),
        "update_task_progress(_, 0) must clear counters"
    );
    db.add_task_source_bytes("src1", 5, first)
        .await
        .expect("delta");
    db.reset_segments_progress("src1")
        .await
        .expect("reset segs");
    assert_eq!(
        db.load_task_source_bytes("src1").await.expect("load"),
        SourceBytes::default(),
        "reset_segments_progress must clear counters"
    );
    db.add_task_source_bytes("src1", 5, first)
        .await
        .expect("delta");
    db.delete_segments("src1").await.expect("delete segs");
    assert_eq!(
        db.load_task_source_bytes("src1").await.expect("load"),
        SourceBytes::default(),
        "delete_segments must clear counters"
    );

    // 不存在的任务按全 0 处理。
    assert_eq!(
        db.load_task_source_bytes("missing").await.expect("load"),
        SourceBytes::default()
    );

    close_test_db(&db, dir).await;
}

// -----------------------------------------------------------------------
// 队列控制：播种 / 启停与定时持久化 / 队列内顺序 / 全局恢复候选
// -----------------------------------------------------------------------

#[tokio::test]
async fn seed_builtin_queues_is_idempotent_and_migrates_legacy() {
    let (db, dir) = open_test_db().await;
    // 播种前的存量数据：queue_id='' 任务 + 一个自定义队列（position 0）。
    insert_task(&db, "legacy").await;
    db.insert_queue("custom", "我的队列", 0, 0, 0, "", 0, 0, "")
        .await
        .expect("insert custom queue");

    db.seed_builtin_queues().await.expect("seed");
    db.seed_builtin_queues().await.expect("seed twice");

    let queues = db.load_all_queues().await.expect("load queues");
    assert_eq!(queues.len(), 3, "main + later + custom");
    assert_eq!(queues[0].queue_id, MAIN_QUEUE_ID);
    assert!(queues[0].is_running, "main seeds running");
    assert_eq!(queues[1].queue_id, crate::model::LATER_QUEUE_ID);
    assert!(!queues[1].is_running, "later seeds stopped");
    assert_eq!(
        queues[2].queue_id, "custom",
        "existing queues shift behind the builtins"
    );

    let t = db
        .load_task_by_id("legacy")
        .await
        .expect("load")
        .expect("row");
    assert_eq!(t.queue_id, MAIN_QUEUE_ID, "'' tasks migrate to main");
    assert_eq!(
        db.get_config("default_queue_id")
            .await
            .expect("cfg")
            .as_deref(),
        Some(MAIN_QUEUE_ID)
    );
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn queue_upload_limit_column_roundtrip() {
    let (db, dir) = open_test_db().await;
    // 建队列时写入两级限速；新库/迁移库缺省 0（不限）。
    db.insert_queue("q-up", "上传限速", 100, 512, 0, "", 0, 0, "")
        .await
        .expect("insert queue");
    let q = db
        .load_all_queues()
        .await
        .expect("load queues")
        .into_iter()
        .find(|q| q.queue_id == "q-up")
        .expect("queue exists");
    assert_eq!(q.speed_limit_kbps, 100);
    assert_eq!(q.upload_limit_kbps, 512);

    // 更新路径独立持久化上传限速；0 回落为「不限」。
    db.update_queue("q-up", "上传限速", 100, 0, 0, "", 0, "")
        .await
        .expect("update queue");
    let q = db
        .load_all_queues()
        .await
        .expect("load queues")
        .into_iter()
        .find(|q| q.queue_id == "q-up")
        .expect("queue exists");
    assert_eq!(q.upload_limit_kbps, 0, "0 persists as unlimited");

    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn seed_does_not_override_existing_default_queue_config() {
    let (db, dir) = open_test_db().await;
    db.set_config("default_queue_id", "mine")
        .await
        .expect("cfg");
    db.seed_builtin_queues().await.expect("seed");
    assert_eq!(
        db.get_config("default_queue_id")
            .await
            .expect("cfg")
            .as_deref(),
        Some("mine"),
        "an explicit default queue must survive seeding"
    );
    close_test_db(&db, dir).await;
}

/// 默认队列指向已删除的队列时改回主队列并推进配置 revision；有效值与空值不动、不写库。
#[tokio::test]
async fn repair_default_queue_resets_only_dangling_ids() {
    let (db, dir) = open_test_db().await;
    db.seed_builtin_queues().await.expect("seed");
    db.insert_queue("custom", "Custom", 0, 0, 0, "", 2, 0, "")
        .await
        .expect("insert custom queue");
    let default_queue = || async {
        db.get_config("default_queue_id")
            .await
            .expect("cfg")
            .unwrap_or_default()
    };

    for valid in ["custom", crate::model::LATER_QUEUE_ID, ""] {
        db.set_config("default_queue_id", valid).await.expect("cfg");
        assert_eq!(db.repair_default_queue().await.expect("repair"), None);
        assert_eq!(default_queue().await, valid);
    }
    assert_eq!(
        db.get_config("daemon_config_revision").await.expect("cfg"),
        None,
        "a no-op repair must not touch the revision"
    );

    db.set_config("default_queue_id", "custom")
        .await
        .expect("cfg");
    db.delete_queue("custom").await.expect("delete queue");
    assert_eq!(db.repair_default_queue().await.expect("repair"), Some(1));
    assert_eq!(default_queue().await, MAIN_QUEUE_ID);
    assert_eq!(db.repair_default_queue().await.expect("repair twice"), None);

    // 新 revision 与配置补丁共用一条序列：旧 revision 的补丁冲突，新 revision 的通过。
    let patch = BTreeMap::from([("default_queue_id".to_owned(), "later".to_owned())]);
    assert!(matches!(
        db.apply_config_patch_atomic(0, &patch).await,
        Err(ConfigPatchError::RevisionConflict { current: 1, .. })
    ));
    assert_eq!(
        db.apply_config_patch_atomic(1, &patch)
            .await
            .expect("patch at repaired revision"),
        2
    );
    close_test_db(&db, dir).await;
}

/// 旧版本允许停止 / 定时主队列：升级后再次播种必须把主队列收敛为运行中、无定时，
/// 其他队列的启停与定时原样保留。
#[tokio::test]
async fn reseeding_migrates_stopped_or_scheduled_main_queue() {
    let (db, dir) = open_test_db().await;
    db.seed_builtin_queues().await.expect("seed");
    for id in [MAIN_QUEUE_ID, crate::model::LATER_QUEUE_ID] {
        db.set_queue_running(id, false).await.expect("stop");
        db.set_queue_schedule(id, true, "08:30", "23:00", 0b001_1111)
            .await
            .expect("schedule");
    }
    db.seed_builtin_queues().await.expect("reseed");
    let queues = db.load_all_queues().await.expect("load");
    let find = |id: &str| queues.iter().find(|q| q.queue_id == id).expect("queue row");
    let main = find(MAIN_QUEUE_ID);
    assert!(main.is_running);
    assert!(!main.schedule_enabled);
    assert!(main.schedule_start.is_empty() && main.schedule_stop.is_empty());
    assert_eq!(main.schedule_days, 127);
    let later = find(crate::model::LATER_QUEUE_ID);
    assert!(!later.is_running);
    assert!(later.schedule_enabled);
    assert_eq!(later.schedule_start, "08:30");
    assert_eq!(later.schedule_stop, "23:00");
    assert_eq!(later.schedule_days, 0b001_1111);
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn appended_queue_order_uses_covering_index() {
    let db = Db::connect("sqlite::memory:")
        .await
        .expect("memory database");
    let plan = sqlx::query(
            "EXPLAIN QUERY PLAN SELECT CAST(COALESCE(MAX(queue_order), 0) + 1 AS BIGINT) FROM tasks WHERE queue_id = $1",
        )
        .bind(MAIN_QUEUE_ID)
        .fetch_all(&db.pool)
        .await
        .expect("queue append query plan");
    assert!(
        plan.iter().any(|row| row
            .get::<String, _>("detail")
            .contains("COVERING INDEX idx_tasks_queue_order")),
        "appending a task must not scan all historical task rows"
    );
}

/// 插入任务自动追加 queue_order；startable 顺序 = queue_order → created_at；
/// 完成态任务不参与启动。
#[tokio::test]
async fn queue_startable_ids_follow_explicit_order() {
    let (db, dir) = open_test_db().await;
    for id in ["a", "b", "c"] {
        db.insert_task(id, "http://e/f", "f", "/tmp", 1, 0, "", "q", "", 2)
            .await
            .expect("insert");
    }
    let c = db.load_task_by_id("c").await.expect("load").expect("row");
    assert_eq!(c.queue_order, 3, "inserts append to the queue tail");

    db.reorder_queue_tasks("q", &["c".into(), "a".into(), "b".into()])
        .await
        .expect("reorder");
    let ids = db.queue_startable_task_ids("q").await.expect("startable");
    assert_eq!(ids, vec!["c", "a", "b"]);

    db.update_task_status("a", 3, "").await.expect("complete");
    let ids = db.queue_startable_task_ids("q").await.expect("startable");
    assert_eq!(ids, vec!["c", "b"], "completed tasks drop out");
    close_test_db(&db, dir).await;
}

/// 全局恢复候选排除停止队列内的任务；孤儿 queue_id 视作运行中。
#[tokio::test]
async fn eligible_resume_skips_stopped_queues() {
    let (db, dir) = open_test_db().await;
    db.seed_builtin_queues().await.expect("seed");
    for (id, q) in [
        ("m", MAIN_QUEUE_ID),
        ("l", crate::model::LATER_QUEUE_ID),
        ("o", "ghost"),
    ] {
        db.insert_task(id, "http://e/f", "f", "/tmp", 1, 0, "", q, "", 2)
            .await
            .expect("insert");
    }
    let mut ids = db.eligible_resume_task_ids().await.expect("eligible");
    ids.sort();
    assert_eq!(
        ids,
        vec!["m", "o"],
        "tasks inside the stopped later queue must be excluded"
    );
    close_test_db(&db, dir).await;
}

/// 移动任务追加到目标队列尾部；删除队列把任务归还主队列并清除显式顺序。
#[tokio::test]
async fn move_and_delete_queue_maintain_order() {
    let (db, dir) = open_test_db().await;
    db.seed_builtin_queues().await.expect("seed");
    db.insert_task("x", "http://e/f", "f", "/tmp", 1, 0, "", "q2", "", 0)
        .await
        .expect("insert x");
    db.insert_task("y", "http://e/f", "f", "/tmp", 1, 0, "", "q2", "", 0)
        .await
        .expect("insert y");

    db.move_task_to_queue("x", "q3").await.expect("move");
    let x = db.load_task_by_id("x").await.expect("load").expect("row");
    assert_eq!(x.queue_id, "q3");
    assert_eq!(x.queue_order, 1, "first task in the target queue");

    db.insert_queue("q2", "Q2", 0, 0, 0, "", 9, 0, "")
        .await
        .expect("queue row");
    assert_eq!(db.delete_queue("q2").await.expect("delete"), vec!["y"]);
    let y = db.load_task_by_id("y").await.expect("load").expect("row");
    assert_eq!(y.queue_id, MAIN_QUEUE_ID);
    assert_eq!(y.queue_order, 0, "explicit order resets on reassignment");
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn exclusive_open_rejects_second_writer_until_guard_drops() {
    let dir = std::env::temp_dir().join(format!(
        "fluxdown_writer_{}_{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir).expect("create writer test dir");

    let (first_db, first_guard) = Db::open_exclusive(&dir).await.expect("first writer");
    let second = Db::open_exclusive(&dir).await;
    assert!(matches!(second, Err(DbError::WriterLeaseHeld(_))));

    first_db.pool.close().await;
    drop(first_db);
    drop(first_guard);

    let (next_db, next_guard) = Db::open_exclusive(&dir)
        .await
        .expect("writer after release");
    next_db.pool.close().await;
    drop(next_db);
    drop(next_guard);

    if let Err(error) = std::fs::remove_dir_all(dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("best-effort test directory cleanup: {error}");
    }
}

#[tokio::test]
async fn config_patch_is_atomic_and_revision_guarded() {
    let (db, dir) = open_test_db().await;
    let values = BTreeMap::from([
        ("max_concurrent_tasks".to_owned(), "7".to_owned()),
        ("default_segments".to_owned(), "8".to_owned()),
    ]);
    let revision = db
        .apply_config_patch_atomic(0, &values)
        .await
        .expect("first config patch");
    assert_eq!(revision, 1);
    assert_eq!(
        db.get_config("max_concurrent_tasks").await.expect("read"),
        Some("7".to_owned())
    );

    let stale = BTreeMap::from([("speed_limit_bytes".to_owned(), "100".to_owned())]);
    assert!(matches!(
        db.apply_config_patch_atomic(0, &stale).await,
        Err(ConfigPatchError::RevisionConflict {
            expected: 0,
            current: 1
        })
    ));
    assert_eq!(
        db.get_config("speed_limit_bytes").await.expect("read"),
        None
    );
    close_test_db(&db, dir).await;
}

fn new_row<'a>(id: &'a str, queue_id: &'a str) -> NewTaskRow<'a> {
    NewTaskRow {
        id,
        url: "http://example.test/a.bin",
        file_name: "a.bin",
        save_dir: "/tmp",
        status: 2,
        queue_id,
        ..Default::default()
    }
}

#[tokio::test]
async fn insert_new_tasks_appends_order_per_queue_and_keeps_input_order() {
    let (db, dir) = open_test_db().await;
    let rows = [new_row("a", "q1"), new_row("b", "q2"), new_row("c", "q1")];
    let tasks = db.insert_new_tasks(&rows, None).await.expect("insert");
    let order: Vec<_> = tasks
        .iter()
        .map(|task| (task.task_id.as_str(), task.queue_order))
        .collect();
    assert_eq!(order, [("a", 1), ("b", 1), ("c", 2)]);
    let more = db
        .insert_new_tasks(&[new_row("d", "q1")], None)
        .await
        .expect("append");
    assert_eq!(more[0].queue_order, 3, "a later call continues the tail");
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn insert_new_tasks_rolls_back_rows_when_the_batch_record_conflicts() {
    let (db, dir) = open_test_db().await;
    let record = || {
        Some(CreateBatchRecord {
            batch_id: "dup",
            results: "[]",
        })
    };
    db.insert_new_tasks(&[new_row("a", "q")], record())
        .await
        .expect("first");
    assert_eq!(
        db.load_create_batch_results("dup").await.expect("read"),
        Some("[]".to_owned())
    );
    let err = db.insert_new_tasks(&[new_row("b", "q")], record()).await;
    assert!(
        err.is_err(),
        "a committed batch id cannot be recorded twice"
    );
    assert!(
        db.load_task_by_id("b").await.expect("load").is_none(),
        "the whole transaction rolled back"
    );
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn create_batch_records_expire_after_retention_in_the_same_transaction() {
    let (db, dir) = open_test_db().await;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("clock")
        .as_secs() as i64;
    for (batch_id, age) in [
        ("old", CREATE_BATCH_RETENTION_SECS + 60),
        ("fresh", CREATE_BATCH_RETENTION_SECS - 3600),
    ] {
        sqlx::query(
            "INSERT INTO task_create_batches (batch_id, results, created_at) VALUES ($1, '[]', $2)",
        )
        .bind(batch_id)
        .bind(now - age)
        .execute(&db.pool)
        .await
        .expect("seed record");
    }
    db.insert_new_tasks(
        &[],
        Some(CreateBatchRecord {
            batch_id: "new",
            results: "[]",
        }),
    )
    .await
    .expect("record only");
    assert_eq!(
        db.load_create_batch_results("old").await.expect("read"),
        None
    );
    assert!(
        db.load_create_batch_results("fresh")
            .await
            .expect("read")
            .is_some()
    );
    assert!(
        db.load_create_batch_results("new")
            .await
            .expect("read")
            .is_some()
    );
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn sqlite_connections_use_synchronous_normal() {
    let (db, dir) = open_test_db().await;
    let level: i64 = sqlx::query_scalar("PRAGMA synchronous")
        .fetch_one(&db.pool)
        .await
        .expect("read pragma");
    assert_eq!(level, 1, "NORMAL = 1");
    close_test_db(&db, dir).await;
}

#[cfg(feature = "bt")]
#[tokio::test]
async fn sqlite_durable_storage_transaction_scopes_full_sync_to_its_write() {
    let (db, dir) = open_test_db().await;
    let mut write = db.durable_storage_write().await.unwrap();
    let result = async {
        let mut tx = write.begin().await?;
        let level: i64 = sqlx::query_scalar("PRAGMA synchronous")
            .fetch_one(&mut *tx)
            .await?;
        assert_eq!(level, 2, "storage handoff needs FULL before commit");
        sqlx::query(CONFIG_UPSERT)
            .bind("durable-storage-test")
            .bind("receipt")
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    }
    .await;
    write.finish(result).await.unwrap();
    assert_eq!(
        db.get_config("durable-storage-test")
            .await
            .unwrap()
            .as_deref(),
        Some("receipt")
    );
    let level: i64 = sqlx::query_scalar("PRAGMA synchronous")
        .fetch_one(&db.pool)
        .await
        .unwrap();
    assert_eq!(level, 1, "ordinary writes remain NORMAL");
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn cdn_lease_peek_and_ack_preserve_matching_batch() {
    let (db, dir) = open_test_db().await;
    let first = r#"{"batchId":"batch-1","samples":[{"ok":true}]}"#;
    let second = r#"{"batchId":"batch-2","samples":[{"ok":false}]}"#;
    assert_eq!(
        db.lease_cdn_reports(first).await.expect("first lease"),
        first
    );
    assert_eq!(
        db.lease_cdn_reports(second).await.expect("existing lease"),
        first
    );
    assert!(!db.ack_cdn_report_lease("batch-2").await.expect("wrong ack"));
    assert_eq!(
        db.get_config("cdn_report_lease").await.expect("read"),
        Some(first.to_owned())
    );
    assert!(
        db.ack_cdn_report_lease("batch-1")
            .await
            .expect("matching ack")
    );
    assert_eq!(
        db.get_config("cdn_report_lease").await.expect("read"),
        Some(String::new())
    );
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn peek_cdn_lease_caches_empty_and_tracks_lease_changes() {
    let (db, dir) = open_test_db().await;
    assert_eq!(db.peek_cdn_report_lease().await.expect("peek"), None);
    // 已缓存为空：即便绕过 Db API 直接写库，peek 也不再读库。
    db.set_config("cdn_report_lease", "{\"batchId\":\"x\"}")
        .await
        .expect("raw write");
    assert_eq!(db.peek_cdn_report_lease().await.expect("cached"), None);
    // 经 lease API 写入后缓存失效。
    db.set_config("cdn_report_lease", "").await.expect("reset");
    let lease = r#"{"batchId":"b1","samples":[]}"#;
    db.lease_cdn_reports(lease).await.expect("lease");
    assert_eq!(
        db.peek_cdn_report_lease().await.expect("peek"),
        Some(lease.to_owned())
    );
    assert!(db.ack_cdn_report_lease("b1").await.expect("ack"));
    assert_eq!(db.peek_cdn_report_lease().await.expect("peek"), None);
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn default_listen_ports_survive_database_reopen() {
    let (db, dir) = open_test_db().await;
    db.init_default_config("/tmp").await.expect("init");
    let config = db.get_all_config().await.expect("config");
    #[cfg(feature = "bt")]
    {
        let port = config["bt_port_start"].parse::<u16>().expect("BT port");
        assert!(port >= 1024, "default port must not require privileges");
        assert_eq!(config["bt_port_start"], config["bt_port_end"]);
    }
    #[cfg(not(feature = "bt"))]
    {
        assert!(!config.contains_key("bt_port_start"));
        assert!(!config.contains_key("bt_port_end"));
    }
    #[cfg(feature = "ed2k")]
    {
        let port = config["ed2k_listen_port"]
            .parse::<u16>()
            .expect("eD2K port");
        assert!(port >= 1024, "default port must be fixed and unprivileged");
        #[cfg(feature = "bt")]
        assert_ne!(config["ed2k_listen_port"], config["bt_port_start"]);
    }
    #[cfg(not(feature = "ed2k"))]
    assert!(!config.contains_key("ed2k_listen_port"));
    db.pool.close().await;
    let reopened = Db::open(&dir).await.expect("reopen");
    reopened.init_default_config("/tmp").await.expect("restart");
    let after = reopened.get_all_config().await.expect("config");
    // 端口与数据纪元都只在建库时生成，重启不得改变。
    assert!(!config["data_epoch"].is_empty());
    for key in [
        "bt_port_start",
        "bt_port_end",
        "ed2k_listen_port",
        "data_epoch",
    ] {
        assert_eq!(config.get(key), after.get(key), "{key} changed on restart");
    }
    close_test_db(&reopened, dir).await;
}

#[tokio::test]
async fn default_listen_ports_preserve_existing_configuration() {
    let (db, dir) = open_test_db().await;
    for (start, end, ed2k) in [
        ("6881", "6891", "0"),
        ("16881", "56891", "0"),
        ("52000", "52000", "53000"),
    ] {
        for (key, value) in [
            ("bt_port_start", start),
            ("bt_port_end", end),
            ("ed2k_listen_port", ed2k),
        ] {
            db.set_config(key, value).await.expect("existing setting");
        }
        db.init_default_config("/tmp").await.expect("init");
        let config = db.get_all_config().await.expect("config");
        assert_eq!(config["bt_port_start"], start);
        assert_eq!(config["bt_port_end"], end);
        assert_eq!(config["ed2k_listen_port"], ed2k);
    }
    close_test_db(&db, dir).await;
}

#[cfg(feature = "bt")]
#[tokio::test]
async fn default_listen_ports_complete_partial_bt_range() {
    let (db, dir) = open_test_db().await;
    for (present, missing) in [
        ("bt_port_start", "bt_port_end"),
        ("bt_port_end", "bt_port_start"),
    ] {
        db.delete_config(missing).await.expect("missing boundary");
        db.set_config(present, "52000")
            .await
            .expect("existing port");
        db.init_default_config("/tmp").await.expect("init");
        assert_eq!(
            db.get_config(missing).await.expect("read"),
            Some("52000".to_owned())
        );
    }
    close_test_db(&db, dir).await;
}

#[cfg(feature = "bt")]
#[tokio::test]
async fn default_listen_ports_roll_back_incomplete_bt_range() {
    let (db, dir) = open_test_db().await;
    sqlx::query(
        "CREATE TRIGGER reject_bt_port BEFORE INSERT ON config
             WHEN NEW.key = 'bt_port_end' BEGIN SELECT RAISE(FAIL, 'reject port'); END",
    )
    .execute(&db.pool)
    .await
    .expect("trigger");
    assert!(db.init_default_config("/tmp").await.is_err());
    assert_eq!(db.get_config("bt_port_start").await.expect("read"), None);
    assert_eq!(db.get_config("bt_port_end").await.expect("read"), None);
    sqlx::query("DROP TRIGGER reject_bt_port")
        .execute(&db.pool)
        .await
        .expect("drop trigger");
    db.init_default_config("/tmp").await.expect("retry init");
    let config = db.get_all_config().await.expect("config");
    assert_eq!(config["bt_port_start"], config["bt_port_end"]);
    close_test_db(&db, dir).await;
}

#[tokio::test]
async fn idle_file_scan_legacy_seed_migrates_once() {
    let (db, dir) = open_test_db().await;
    // 新库：默认关闭。
    db.init_default_config("/tmp").await.expect("init");
    assert_eq!(
        db.get_config("idle_file_scan").await.expect("read"),
        Some("0".to_owned())
    );
    // 模拟旧库：值为 "1" 且尚无迁移标记。
    db.delete_config("migration_idle_file_scan_off")
        .await
        .expect("drop marker");
    db.set_config("idle_file_scan", "1").await.expect("legacy");
    db.init_default_config("/tmp").await.expect("migrate");
    assert_eq!(
        db.get_config("idle_file_scan").await.expect("read"),
        Some("0".to_owned())
    );
    // 迁移后用户自行开启，再次启动不得被改回。
    db.set_config("idle_file_scan", "true").await.expect("user");
    db.init_default_config("/tmp").await.expect("restart");
    assert_eq!(
        db.get_config("idle_file_scan").await.expect("read"),
        Some("true".to_owned())
    );
    close_test_db(&db, dir).await;
}

#[cfg(feature = "ed2k")]
#[tokio::test]
async fn ed2k_server_sub_legacy_http_migrates_once() {
    let (db, dir) = open_test_db().await;
    db.init_default_config("/tmp").await.expect("init");
    let fresh = db
        .get_config("ed2k_server_sub_urls")
        .await
        .expect("read")
        .unwrap_or_default();
    assert!(
        !fresh.contains("http://"),
        "default must be https only: {fresh}"
    );
    // 模拟旧库：明文默认值 + 用户追加的其他地址，尚无迁移标记。
    db.delete_config("migration_ed2k_server_sub_https")
        .await
        .expect("drop marker");
    db.set_config(
        "ed2k_server_sub_urls",
        "http://upd.emule-security.org/server.met\nhttp://example.com/server.met",
    )
    .await
    .expect("legacy");
    db.init_default_config("/tmp").await.expect("migrate");
    assert_eq!(
        db.get_config("ed2k_server_sub_urls").await.expect("read"),
        Some("https://upd.emule-security.org/server.met\nhttp://example.com/server.met".to_owned())
    );
    // 迁移后用户自行改回 http，再次启动不得被改写。
    let user = "http://upd.emule-security.org/server.met";
    db.set_config("ed2k_server_sub_urls", user)
        .await
        .expect("user");
    db.init_default_config("/tmp").await.expect("restart");
    assert_eq!(
        db.get_config("ed2k_server_sub_urls").await.expect("read"),
        Some(user.to_owned())
    );
    close_test_db(&db, dir).await;
}

/// 直接设置测试行的 status / completed_at / seeding_status。
async fn set_completion(db: &Db, id: &str, status: i32, completed_at: &str, seeding: i32) {
    sqlx::query(
        "UPDATE tasks SET status = $1, completed_at = $2, seeding_status = $3 WHERE id = $4",
    )
    .bind(status)
    .bind(completed_at)
    .bind(seeding)
    .bind(id)
    .execute(&db.pool)
    .await
    .expect("set completion");
}

/// 保留期查询契约：只选 status=3、completed_at 非空且严格早于 cutoff、
/// 非做种（1/8）的任务；其余（较新、空时间戳、未完成、做种中）一律不选。
#[tokio::test]
async fn list_expired_completed_selects_only_old_non_seeding_rows() {
    let (db, dir) = open_test_db().await;
    for id in [
        "old", "boundary", "new", "blank", "paused", "seed1", "seed8", "seedstop",
    ] {
        insert_task_with_size(&db, id, 10).await;
    }
    set_completion(&db, "old", 3, "1000", 0).await;
    set_completion(&db, "boundary", 3, "5000", 0).await;
    set_completion(&db, "new", 3, "9000", 0).await;
    set_completion(&db, "blank", 3, "", 0).await;
    set_completion(&db, "paused", 2, "1000", 0).await;
    set_completion(&db, "seed1", 3, "1000", 1).await;
    set_completion(&db, "seed8", 3, "1000", 8).await;
    // 其他做种终态（用户停止等）不是在做种，可清理。
    set_completion(&db, "seedstop", 3, "2000", 2).await;

    let ids = db
        .list_expired_completed_task_ids(5000, 100)
        .await
        .expect("list");
    assert_eq!(ids, ["old", "seedstop"]);

    let limited = db
        .list_expired_completed_task_ids(5000, 1)
        .await
        .expect("limit");
    assert_eq!(limited, ["old"]);
    let page = db
        .list_expired_completed_task_ids_after(5000, 1, None)
        .await
        .expect("page");
    assert_eq!(page, vec![("old".to_string(), "1000".to_string())]);
    let next = db
        .list_expired_completed_task_ids_after(5000, 10, Some(("1000", "old")))
        .await
        .expect("next page");
    assert_eq!(next, vec![("seedstop".to_string(), "2000".to_string())]);
    close_test_db(&db, dir).await;
}

/// 迁移契约：已完成但无时间戳的遗留行仅在首次迁移时被补写；
/// 其他状态与已有时间戳不动，迁移后新出现的空时间戳行不再被改写。
#[tokio::test]
async fn completed_at_backfill_migrates_once() {
    let (db, dir) = open_test_db().await;
    db.init_default_config("/tmp").await.expect("init");
    insert_task_with_size(&db, "legacy", 10).await;
    insert_task_with_size(&db, "stamped", 10).await;
    insert_task_with_size(&db, "running", 10).await;
    set_completion(&db, "legacy", 3, "", 0).await;
    set_completion(&db, "stamped", 3, "1234", 0).await;
    set_completion(&db, "running", 1, "", 0).await;

    db.delete_config("migration_completed_at_backfill")
        .await
        .expect("drop marker");
    db.init_default_config("/tmp").await.expect("migrate");
    let load = |id: &'static str| {
        let db = db.clone();
        async move { db.load_task_by_id(id).await.expect("load").expect("row") }
    };
    let legacy = load("legacy").await.completed_at;
    assert!(
        legacy.parse::<u64>().is_ok_and(|v| v > 1_000_000),
        "遗留行必须补写当前时间，got {legacy:?}"
    );
    assert_eq!(load("stamped").await.completed_at, "1234");
    assert_eq!(load("running").await.completed_at, "");

    // 迁移后再次启动：新出现的空时间戳行不得被改写。
    set_completion(&db, "legacy", 3, "", 0).await;
    db.init_default_config("/tmp").await.expect("restart");
    assert_eq!(load("legacy").await.completed_at, "");
    close_test_db(&db, dir).await;
}
