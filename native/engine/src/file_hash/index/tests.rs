use super::*;
use std::sync::Arc;
use tokio::sync::Semaphore;

type Result = std::result::Result<(), Box<dyn std::error::Error>>;
const ABC: &str = "sha256=ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

async fn insert(db: &Db, dir: &str, id: &str) -> Result {
    sqlx::query(
        "INSERT INTO tasks(id,url,file_name,save_dir,status,created_at,completed_at,file_hash)
         VALUES($1,'https://example.org/file',$1,$2,3,'start','end','manual')",
    )
    .bind(id)
    .bind(dir)
    .execute(db.pool())
    .await?;
    Ok(())
}

#[tokio::test]
async fn recovery_never_claims_a_replacement_or_private_post() -> Result {
    let root = tempfile::tempdir()?;
    let dir = root.path().to_str().unwrap();
    let db = Db::open(root.path()).await?;
    for id in ["changed", "private"] {
        let path = root.path().join(id);
        std::fs::write(&path, b"abc")?;
        db.insert_task(
            id,
            "https://example.org/download",
            id,
            dir,
            1,
            3,
            "",
            "",
            "",
            0,
        )
        .await?;
        if id == "private" {
            sqlx::query("UPDATE tasks SET request_method='POST' WHERE id=$1")
                .bind(id)
                .execute(db.pool())
                .await?;
        }
        db.update_task_status(id, 3, "").await?;
    }
    let replacement = root.path().join("new");
    std::fs::write(&replacement, b"abc")?;
    std::fs::remove_file(root.path().join("changed"))?;
    std::fs::rename(replacement, root.path().join("changed"))?;
    db.recover_file_outputs().await?;
    let gate = Arc::new(Semaphore::new(1));
    let token = tokio_util::sync::CancellationToken::new();
    assert!(
        db.process_file_hash(gate.clone().acquire_owned().await?, &token)
            .await?
    );
    assert!(
        !db.process_file_hash(gate.acquire_owned().await?, &token)
            .await?
    );
    assert_eq!(db.indexed_paths(ABC).await?, [root.path().join("private")]);
    assert_eq!(db.find_public_hash(ABC, dir).await?, None);
    Ok(())
}

#[tokio::test]
async fn restart_hashes_only_the_registered_file_and_preserves_manual_results() -> Result {
    let work = tempfile::tempdir()?;
    let dir = work.path().to_str().unwrap();
    let db = Db::open(work.path()).await?;
    for id in ["a.bin", "b.bin", "c.bin"] {
        let path = work.path().join(id);
        std::fs::write(&path, b"abc")?;
        insert(&db, dir, id).await?;
        let mut tx = db.begin_write().await?;
        assert!(
            db.register_file_hash(&mut tx, id, "end", (dir, id), &output_version(&path)?, None,)
                .await?
        );
        tx.commit().await?;
    }
    assert!(!db.has_public_hashes(dir).await?);
    db.pool().close().await;
    let db = Db::open(work.path()).await?;
    std::fs::write(work.path().join("a.bin"), b"changed")?;
    let gate = Arc::new(Semaphore::new(1));
    let cancel = CancellationToken::new();
    for _ in 0..3 {
        assert!(
            db.process_file_hash(gate.clone().acquire_owned().await?, &cancel)
                .await?
        );
    }
    assert!(
        !db.process_file_hash(gate.acquire_owned().await?, &cancel)
            .await?
    );
    let b = work.path().join("b.bin");
    let c = work.path().join("c.bin");
    assert_eq!(db.indexed_paths(ABC).await?, [b.clone(), c.clone()]);
    assert_eq!(
        db.indexed_version(&b, ABC).await?,
        Some(output_version(&b)?)
    );
    assert_eq!(
        db.indexed_digest("c.bin", &output_version(&c)?)
            .await?
            .as_deref(),
        Some(ABC)
    );
    assert_eq!(
        db.find_public_hash(ABC, dir).await?.as_deref(),
        Some("b.bin")
    );
    assert_eq!(db.find_public_hash(ABC, "another").await?, None);
    let members: Vec<String> = sqlx::query_scalar(
        "SELECT task_id FROM file_hash_index JOIN tasks ON tasks.id=task_id
         WHERE digest=$1 AND file_hash='manual' ORDER BY task_id",
    )
    .bind(ABC)
    .fetch_all(db.pool())
    .await?;
    assert_eq!(members, ["b.bin", "c.bin"]);
    std::fs::write(work.path().join("b.bin"), b"replacement")?;
    assert_eq!(
        db.indexed_digest("b.bin", &output_version(&b)?).await?,
        None
    );
    assert_eq!(
        db.find_public_hash(ABC, dir).await?.as_deref(),
        Some("c.bin")
    );
    sqlx::query("UPDATE tasks SET completed_at='later' WHERE id='c.bin'")
        .execute(db.pool())
        .await?;
    assert_eq!(db.indexed_version(&c, ABC).await?, None);
    assert_eq!(
        db.indexed_digest("c.bin", &output_version(&c)?).await?,
        None
    );
    assert_eq!(db.find_public_hash(ABC, dir).await?, None);
    Ok(())
}

#[tokio::test]
async fn exact_limit_and_credential_boundaries() -> Result {
    let work = tempfile::tempdir()?;
    let dir = work.path().to_str().unwrap();
    let db = Db::open(work.path()).await?;
    let id = "limit.bin";
    insert(&db, dir, id).await?;
    let path = work.path().join(id);
    std::fs::write(&path, b"abc")?;
    let mut tx = db.begin_write().await?;
    let mut version = output_version(&path)?;
    version.1 = MAX_AUTO_BYTES + 1;
    assert!(
        !db.register_file_hash(
            &mut tx,
            id,
            "end",
            (dir, id),
            &version,
            Some("sha256=broken"),
        )
        .await?
    );
    version.1 = MAX_AUTO_BYTES;
    assert!(
        db.register_file_hash(&mut tx, id, "end", (dir, id), &version, None,)
            .await?
    );
    tx.rollback().await?;
    let mut tx = db.begin_write().await?;
    assert!(
        !db.register_file_hash(
            &mut tx,
            id,
            "end",
            (dir, id),
            &output_version(&path)?,
            Some(ABC),
        )
        .await?
    );
    tx.commit().await?;
    assert!(db.has_public_hashes(dir).await?);
    sqlx::query("UPDATE tasks SET edit_properties=$1 WHERE id=$2")
        .bind(r#"{"authRef":"private"}"#)
        .bind(id)
        .execute(db.pool())
        .await?;
    assert!(!db.has_public_hashes(dir).await?);
    assert_eq!(db.find_public_hash(ABC, dir).await?, None);
    Ok(())
}

#[tokio::test]
async fn unfinished_and_cancelled_work_stays_pending_until_final_publication() -> Result {
    let work = tempfile::tempdir()?;
    let dir = work.path().to_str().unwrap();
    let db = Db::open(work.path()).await?;
    let id = "pending.bin";
    insert(&db, dir, id).await?;
    let path = work.path().join(id);
    std::fs::write(&path, b"abc")?;
    let (_, _, version) = db.file_output(id).await?.unwrap();
    let md5 = "md5=900150983cd24fb0d6963f7d28e17f72";
    assert!(
        db.commit_task_file_hash(id, "end", (dir, id), md5, Some(&version))
            .await?
    );
    let gate = Arc::new(Semaphore::new(1));
    sqlx::query("UPDATE file_hash_index SET finishing=1 WHERE task_id=$1")
        .bind(id)
        .execute(db.pool())
        .await?;
    let token = CancellationToken::new();
    assert!(
        !db.process_file_hash(gate.clone().acquire_owned().await?, &token)
            .await?
    );
    db.finish_file_output(id, "end").await?;
    let cancelled = CancellationToken::new();
    cancelled.cancel();
    assert!(
        !db.process_file_hash(gate.clone().acquire_owned().await?, &cancelled)
            .await?
    );
    assert!(
        db.process_file_hash(gate.clone().acquire_owned().await?, &token)
            .await?
    );
    let visible: String = sqlx::query_scalar("SELECT file_hash FROM tasks WHERE id=$1")
        .bind(id)
        .fetch_one(db.pool())
        .await?;
    assert_eq!(visible, md5);
    assert_eq!(db.indexed_digest(id, &version).await?.as_deref(), Some(ABC));

    sqlx::query("UPDATE file_hash_index SET finishing=1 WHERE task_id=$1")
        .bind(id)
        .execute(db.pool())
        .await?;
    assert!(db.indexed_paths(ABC).await?.is_empty());
    assert_eq!(db.indexed_version(&path, ABC).await?, None);
    assert_eq!(db.indexed_digest(id, &version).await?, None);
    assert!(!db.has_public_hashes(dir).await?);
    let mut tx = db.begin_write().await?;
    assert!(
        !db.register_file_hash(&mut tx, id, "end", (dir, id), &version, None)
            .await?
    );
    tx.commit().await?;
    assert_eq!(db.indexed_digest(id, &version).await?.as_deref(), Some(ABC));
    assert!(
        !db.process_file_hash(gate.acquire_owned().await?, &token)
            .await?
    );
    Ok(())
}

#[tokio::test]
async fn strong_digest_can_index_large_outputs_without_queueing_a_read() -> Result {
    let work = tempfile::tempdir()?;
    let dir = work.path().to_str().unwrap();
    let db = Db::open(work.path()).await?;
    let id = "large.bin";
    insert(&db, dir, id).await?;
    let version = ("large-version".to_owned(), MAX_AUTO_BYTES + 1);
    for (name, width) in [("SHA-256", 64), ("SHA-512", 128)] {
        let digest = format!("{name}={}", "A".repeat(width));
        let mut tx = db.begin_write().await?;
        let mut version = version.clone();
        version.0.push_str(name);
        assert!(
            !db.register_file_hash(&mut tx, id, "end", (dir, id), &version, Some(&digest))
                .await?
        );
        tx.commit().await?;
        let expected = format!("sha{}={}", width * 4, "a".repeat(width));
        assert_eq!(db.indexed_digest(id, &version).await?, Some(expected));
    }
    Ok(())
}

#[tokio::test]
async fn index_failure_rolls_back_the_manual_digest() -> Result {
    let work = tempfile::tempdir()?;
    let dir = work.path().to_str().unwrap();
    let db = Db::open(work.path()).await?;
    let id = "atomic.bin";
    insert(&db, dir, id).await?;
    let path = work.path().join(id);
    std::fs::write(&path, b"abc")?;
    let version = output_version(&path)?;
    sqlx::query(
        "CREATE TRIGGER reject_hash BEFORE INSERT ON file_hash_index
         BEGIN SELECT RAISE(ABORT, 'index write failure'); END",
    )
    .execute(db.pool())
    .await?;
    assert!(
        db.commit_task_file_hash(id, "end", (dir, id), ABC, Some(&version))
            .await
            .is_err()
    );
    let visible: String = sqlx::query_scalar("SELECT file_hash FROM tasks WHERE id=$1")
        .bind(id)
        .fetch_one(db.pool())
        .await?;
    assert_eq!(visible, "manual");
    Ok(())
}
