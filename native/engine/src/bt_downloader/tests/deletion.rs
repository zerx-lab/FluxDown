//! 扁平落盘的删除凭据。

use super::*;

#[test]
fn flat_delete_purges_unarmed_stage_without_claiming_public_name() {
    use crate::bt_downloader::flat_paths::FlatCompletionPaths;
    use crate::bt_downloader::flat_paths::FlatDeletionDisposition;
    use crate::bt_downloader::flat_paths::FlatPrivatePublication;

    for (parked, delete_files) in [(false, false), (true, false), (false, true), (true, true)] {
        let root = tempfile::tempdir().unwrap();
        let save_dir = root.path();
        let stage_dir = save_dir.join("stage");
        std::fs::create_dir(&stage_dir).unwrap();
        let storage = crate::bt_downloader::flat_paths::FlatPublicationStorage::register(
            save_dir, &stage_dir, true,
        )
        .unwrap();
        // FAT/exFAT saves this unarmed state before moving the directory
        // entry and before it can record the post-rename identity.
        let pending = FlatPrivatePublication {
            token: *uuid::Uuid::new_v4().as_bytes(),
            source: Some("staged.bin".into()),
            staged: None,
            ready: None,
            deletion_disarmed: false,
            digest: None,
            storage: Some(storage),
        };
        let staged = if parked {
            pending.path(save_dir, &stage_dir)
        } else {
            stage_dir.join("staged.bin")
        };
        std::fs::write(staged, b"payload").unwrap();
        let public = save_dir.join("public.bin");
        std::fs::write(&public, b"payload").unwrap();
        let mut paths: FlatCompletionPaths =
            serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
        paths
            .private_publications
            .insert("public.bin".into(), pending);
        let disposition = if delete_files {
            FlatDeletionDisposition::Files(["public.bin".into()].into())
        } else {
            FlatDeletionDisposition::KeepOutputs
        };
        paths
            .delete_flat_files(save_dir, &stage_dir, disposition, |_| Ok(()))
            .unwrap();
        assert!(!stage_dir.exists());
        assert_eq!(std::fs::read(&public).unwrap(), b"payload");
    }
}

/// 保存目录整个没了：仅删记录要放行，删除文件仍拒绝（可能只是磁盘没接回）。
#[tokio::test]
async fn a_record_only_delete_survives_a_missing_save_dir() -> Result<(), Box<dyn std::error::Error>>
{
    use crate::bt_downloader::flat_paths::FlatCompletionPaths;
    use crate::bt_downloader::flat_paths::FlatDeletionDisposition;
    use crate::bt_downloader::flat_paths::FlatPublicationStorage;

    let db = super::super::Db::connect("sqlite::memory:").await?;
    for keep in [true, false] {
        let root = tempfile::tempdir()?;
        let save_dir = root.path().join("save");
        let save = save_dir.to_string_lossy();
        let stage_dir = super::super::bt_stage_dir(&save, "gone");
        std::fs::create_dir_all(&stage_dir)?;
        let mut paths: FlatCompletionPaths =
            serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#)?;
        paths.direct_storage = Some(FlatPublicationStorage::register(
            &save_dir, &stage_dir, true,
        )?);
        std::fs::remove_dir_all(&save_dir)?;
        let disposition = if keep {
            FlatDeletionDisposition::KeepOutputs
        } else {
            FlatDeletionDisposition::Files(["public.bin".into()].into())
        };
        let deleted = paths
            .cleanup_for_deletion(&db, "gone", &save, disposition)
            .await;
        assert_eq!(deleted.is_ok(), keep);
    }
    Ok(())
}

#[cfg(unix)]
#[test]
fn flat_delete_files_preserves_foreign_output_after_disarming_live_fat_bindings() {
    use crate::bt_downloader::flat_paths::FlatCompletionPaths;
    use crate::bt_downloader::flat_paths::FlatFileStamp;
    use crate::bt_downloader::flat_paths::FlatPrivatePublication;

    for binding in [
        "parked",
        "original",
        "ready copy",
        "copying",
        "unarmed copy",
    ] {
        let root = tempfile::tempdir().unwrap();
        let save_dir = root.path();
        let stage_dir = save_dir.join("stage");
        std::fs::create_dir(&stage_dir).unwrap();
        let storage = crate::bt_downloader::flat_paths::FlatPublicationStorage::register(
            save_dir, &stage_dir, true,
        )
        .unwrap();
        let public = save_dir.join("public.bin");
        std::fs::write(&public, b"foreign").unwrap();
        let mut pending = FlatPrivatePublication {
            token: *uuid::Uuid::new_v4().as_bytes(),
            source: matches!(binding, "parked" | "original").then(|| "original.bin".into()),
            staged: None,
            ready: None,
            deletion_disarmed: false,
            digest: None,
            storage: Some(storage),
        };
        let private = pending.path(save_dir, &stage_dir);
        let live = match binding {
            "original" => stage_dir.join("original.bin"),
            "copying" => private.with_extension("copying"),
            _ => private,
        };
        std::fs::write(&live, b"payload").unwrap();
        if binding == "copying" {
            // Model a matching foreign collision while the scratch copy
            // is still at its initial name.
            let mut ready = FlatFileStamp::read(&public).unwrap().unwrap();
            pending.digest =
                Some(crate::bt_downloader::flat_paths::flat_move_digest(&public, &ready).unwrap());
            ready.identity.1 ^= 1;
            pending.ready = Some(ready);
        } else if binding != "unarmed copy" {
            let ready = FlatFileStamp::read(&live).unwrap().unwrap();
            pending.digest =
                Some(crate::bt_downloader::flat_paths::flat_move_digest(&live, &ready).unwrap());
            pending.ready = Some(ready);
        }
        let mut paths: FlatCompletionPaths =
            serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
        paths
            .private_publications
            .insert("public.bin".into(), pending);

        let mut receipt = None;
        delete_files_with_modeled_rename(paths, save_dir, &stage_dir, true, |paths| {
            if receipt.is_none() {
                if binding != "unarmed copy" {
                    assert!(
                        live.exists(),
                        "{binding} was retired before saving its receipt"
                    );
                }
                receipt = Some(paths.encode().unwrap());
            }
            Ok(())
        })
        .unwrap();
        assert_eq!(std::fs::read(&public).unwrap(), b"foreign");
        if binding == "copying" {
            // Only Windows uses and purges the initial `.copying` name.
            std::fs::remove_file(&live).unwrap();
        }
        assert!(!live.exists());
        let retry = serde_json::from_str(&receipt.unwrap()).unwrap();
        delete_files_with_modeled_rename(retry, save_dir, &stage_dir, true, |_| Ok(())).unwrap();
        assert_eq!(std::fs::read(&public).unwrap(), b"foreign");
        assert!(!stage_dir.exists());
    }
}

#[test]
fn settled_flat_move_keeps_markers_when_clearing_intent_fails() {
    let mut fixture = FlatMoveFixture::new(&["a.bin"]);
    let durable = std::cell::RefCell::new(Vec::new());
    let result = fixture.journal.relocate(
        "a.bin",
        &fixture.from,
        &fixture.to,
        false,
        &|journal| {
            if journal.relocation.is_none() {
                return Err(std::io::Error::other(
                    "interrupted before clearing settlement",
                ));
            }
            *durable.borrow_mut() = journal.encode().unwrap().into_bytes();
            Ok(())
        },
        false,
    );
    assert!(result.is_err());
    fixture.journal = serde_json::from_slice(&durable.into_inner()).unwrap();
    let pending = fixture.journal.relocation.as_mut().unwrap();
    let markers = pending.markers(&fixture.from, &fixture.to).unwrap();
    assert!(markers.iter().all(|marker| marker.is_dir()));
    change_flat_directory_identities(pending.directories.as_mut().unwrap());
    let stamp = fixture.journal.published_files.get_mut("a.bin").unwrap();
    change_flat_identity(&mut stamp.identity);
    assert_eq!(fixture.run(true, &|_| Ok(())), Ok(0));
    assert!(markers.iter().all(|marker| !marker.exists()));
    let dst = fixture.to.join("a.bin");
    assert_eq!(std::fs::read(&dst).unwrap(), b"a.bin");
    assert!(fixture.journal.owns_move_source("a.bin", &dst));
}

#[cfg(windows)]
#[tokio::test]
async fn flat_delete_ntfs_keeps_each_cleanup_receipt_after_task_erasure() {
    use crate::bt_downloader::flat_paths::FLAT_OUTPUT_CLEANUP_PREFIX;
    use crate::bt_downloader::flat_paths::FlatCompletionPaths;
    use crate::bt_downloader::flat_paths::FlatDeletionDisposition;
    use crate::bt_downloader::flat_paths::FlatFileStamp;
    use crate::bt_downloader::flat_paths::FlatOutputCleanup;
    use crate::bt_downloader::flat_paths::flat_output_tombstone;
    use crate::bt_downloader::flat_paths::recover_flat_output_cleanups_with;

    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    crate::bt_durability::require_local_ntfs(dir).unwrap();
    let save_dir = dir.to_str().unwrap();
    let id = "multiple-output-retirements";
    let names = ["first.bin", "second.bin"];
    let mut paths: FlatCompletionPaths =
        serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
    let mut links = Vec::new();
    for name in names {
        let public = dir.join(name);
        let link = public.with_extension("keep");
        std::fs::write(&public, b"torrent payload").unwrap();
        std::fs::hard_link(&public, &link).unwrap();
        paths.published_files.insert(
            name.to_owned(),
            FlatFileStamp::read(&public).unwrap().unwrap(),
        );
        links.push(link);
    }
    let files = || FlatDeletionDisposition::Files(names.into_iter().map(str::to_owned).collect());
    let db = super::super::Db::connect("sqlite::memory:").await.unwrap();
    db.seed_builtin_queues().await.unwrap();
    db.insert_task(
        id,
        "torrent-file://fixture.torrent",
        names[0],
        save_dir,
        1,
        0,
        "",
        crate::model::MAIN_QUEUE_ID,
        "",
        0,
    )
    .await
    .unwrap();
    paths.save(&db, id).await.unwrap();
    sqlx::query(
        "CREATE TRIGGER reject_output_handoff BEFORE INSERT ON config
             WHEN NEW.key GLOB 'bt_flat_output_cleanup_*'
             BEGIN SELECT RAISE(ABORT, 'injected cleanup handoff failure'); END",
    )
    .execute(db.pool())
    .await
    .unwrap();
    let error = paths
        .cleanup_for_deletion(&db, id, save_dir, files())
        .await
        .unwrap_err();
    assert!(
        error
            .to_string()
            .contains("injected cleanup handoff failure")
    );
    let retry = FlatCompletionPaths::load(&db, id).await.unwrap().unwrap();
    let pending = retry.output_retirement.as_ref().unwrap();
    assert!(!pending.settled);
    assert_eq!(
        std::fs::read(pending.tombstone(dir)).unwrap(),
        b"torrent payload"
    );
    assert!(
        db.list_config_with_prefix(FLAT_OUTPUT_CLEANUP_PREFIX)
            .await
            .unwrap()
            .is_empty()
    );

    sqlx::query("DROP TRIGGER reject_output_handoff")
        .execute(db.pool())
        .await
        .unwrap();
    retry
        .cleanup_for_deletion(&db, id, save_dir, files())
        .await
        .unwrap();
    for name in names {
        assert!(!dir.join(name).exists());
    }
    db.delete_task(id).await.unwrap();
    assert!(FlatCompletionPaths::load(&db, id).await.unwrap().is_none());
    let receipts = db
        .list_config_with_prefix(FLAT_OUTPUT_CLEANUP_PREFIX)
        .await
        .unwrap();
    let [(owned_key, owned), (foreign_key, foreign)] = receipts.as_slice() else {
        panic!("both outputs must retain independent receipts");
    };
    let owned: FlatOutputCleanup<'_> = serde_json::from_str(owned).unwrap();
    let foreign: FlatOutputCleanup<'_> = serde_json::from_str(foreign).unwrap();
    let owned_tombstone = flat_output_tombstone(dir, owned.proof.token);
    let foreign_tombstone = flat_output_tombstone(dir, foreign.proof.token);
    let link = links
        .iter()
        .find(|link| {
            let current = FlatFileStamp::read(link).unwrap().unwrap();
            owned.proof.entry.same_owner(&current)
        })
        .unwrap();

    // Recreate the exact underlying file as if its unlink had not
    // survived, and put an unrelated object at the other recorded name.
    std::fs::hard_link(link, &owned_tombstone).unwrap();
    std::fs::write(&foreign_tombstone, b"foreign").unwrap();
    recover_flat_output_cleanups_with(&db, |_| Err(std::io::ErrorKind::PermissionDenied.into()))
        .await
        .unwrap();
    assert!(!owned_tombstone.exists());
    assert_eq!(std::fs::read(link).unwrap(), b"torrent payload");
    assert_eq!(std::fs::read(&foreign_tombstone).unwrap(), b"foreign");
    assert!(db.get_config(owned_key).await.unwrap().is_some());
    assert!(db.get_config(foreign_key).await.unwrap().is_some());

    std::fs::hard_link(link, &owned_tombstone).unwrap();
    recover_flat_output_cleanups_with(&db, |_| Ok(()))
        .await
        .unwrap();
    assert!(!owned_tombstone.exists());
    assert_eq!(std::fs::read(link).unwrap(), b"torrent payload");
    assert_eq!(std::fs::read(&foreign_tombstone).unwrap(), b"foreign");
    assert!(db.get_config(owned_key).await.unwrap().is_none());
    assert!(db.get_config(foreign_key).await.unwrap().is_some());
}
