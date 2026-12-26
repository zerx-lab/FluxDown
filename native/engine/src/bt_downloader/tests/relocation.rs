//! 扁平落盘的搬移与崩溃恢复。

use super::*;

#[test]
fn flat_overwrite_preserves_another_publications_storage_anchor() {
    let root = tempfile::tempdir().unwrap();
    let save = root.path();
    let stage = save.join("stage");
    std::fs::create_dir(&stage).unwrap();
    let storage =
        crate::bt_downloader::flat_paths::FlatPublicationStorage::register(save, &stage, true)
            .unwrap();
    let selected = completion_files(&[crate::naming::FLAT_STORAGE_ANCHOR, "other.bin"]);
    let layout = crate::bt_downloader::completion::compute_completion_layout(
        crate::bt_downloader::completion::CompletionLayoutInput {
            save_dir: save,
            stage_dir: &stage,
            selected_files: &selected,
            all_selected: false,
            is_multi_file_torrent: true,
            custom_name: "",
            torrent_root_name: "Torrent",
            reuse_top: None,
            reuse_flat: None,
            allow_overwrite: true,
            claimed: &HashSet::new(),
        },
    )
    .unwrap()
    .unwrap();
    assert!(!layout.task_owned_container);
    for item in layout.moves {
        std::fs::write(item.dst, b"payload").unwrap();
    }
    assert!(!storage.verify(save, &stage, true).unwrap());
}

#[tokio::test]
async fn move_storage_recovers_only_proven_flat_torrent_publications() {
    use crate::download_manager::{BtMoveStart, DownloadManager, DownloadManagerConfig};
    use std::collections::HashMap;
    use std::sync::Arc;

    let root = tempfile::tempdir().unwrap();
    let old_dir = root.path().join("old");
    let new_dir = root.path().join("new");
    let old_path = old_dir.to_str().unwrap();
    let new_path = new_dir.to_str().unwrap();
    let task_id = "interrupted-flat";
    let stage = super::super::bt_stage_dir(old_path, task_id);
    std::fs::create_dir_all(&stage).unwrap();
    let selected = completion_files_with_len(&[
        ("a.bin", 3),
        ("b.bin", 3),
        ("c.bin", 3),
        ("d.bin", 3),
        ("e.bin", 3),
        ("f.bin", 3),
        ("g.bin", 3),
    ]);
    let moves: Vec<_> = selected
        .iter()
        .map(|file| crate::bt_downloader::completion::CompletionMove {
            src: stage.join(&file.relative_path),
            dst: old_dir.join(&file.relative_path),
            expected_len: file.len,
        })
        .collect();
    for (item, bytes) in moves
        .iter()
        .zip([b"aaa", b"bbb", b"ccc", b"ddd", b"eee", b"fff", b"ggg"])
    {
        std::fs::write(&item.src, bytes).unwrap();
    }

    let db = super::super::Db::connect("sqlite::memory:").await.unwrap();
    db.seed_builtin_queues().await.unwrap();
    db.insert_task(
        task_id,
        "torrent-file://fixture.torrent",
        "c.bin",
        old_path,
        1,
        21,
        "",
        crate::model::MAIN_QUEUE_ID,
        "",
        7,
    )
    .await
    .unwrap();
    db.update_task_status(task_id, 2, "").await.unwrap();
    db.set_config(&format!("bt_completion_top_{task_id}"), "c.bin")
        .await
        .unwrap();
    let mut journal = crate::bt_downloader::flat_paths::FlatCompletionPaths {
        info_hash: "fixture".into(),
        names: selected
            .iter()
            .map(|file| {
                (
                    file.relative_path.clone(),
                    file.relative_path.to_str().unwrap().to_owned(),
                )
            })
            .collect(),
        published_files: HashMap::new(),
        publishing: HashMap::new(),
        direct_storage: None,
        private_publications: HashMap::new(),
        relocation: None,
        move_batch: None,
        stage_purge: None,
        output_retirement: None,
        rejected: HashSet::new(),
    };
    journal.plan_publications(&moves).unwrap();
    journal.save(&db, task_id).await.unwrap();
    let runtime = tokio::runtime::Handle::current();
    let writer_db = db.clone();
    let (partial_copy, parked_source) = tokio::task::spawn_blocking({
        let moves = moves.clone();
        move || {
            let save = |paths: &crate::bt_downloader::flat_paths::FlatCompletionPaths| {
                runtime
                    .block_on(paths.save(&writer_db, task_id))
                    .map_err(std::io::Error::other)
            };
            assert_eq!(
                crate::bt_downloader::flat_paths::publish_flat_completion_item(
                    &moves[0],
                    &mut journal,
                    None,
                    false,
                    &save
                )
                .unwrap(),
                crate::bt_downloader::completion::CompletionMoveOutcome::Moved
            );
            // Stop after the copy's atomic publication but before removing
            // the staged source or recording either as published.
            crate::bt_downloader::flat_paths::copy_flat_completion_item(
                &moves[1],
                &mut journal,
                "b.bin",
                false,
                &save,
            )
            .unwrap();
            // Model a filesystem that changed the file ID at publication.
            // On local NTFS only the creation time can change on rename.
            #[cfg(not(windows))]
            {
                journal
                    .private_publications
                    .get_mut("b.bin")
                    .unwrap()
                    .ready
                    .as_mut()
                    .unwrap()
                    .identity
                    .1 ^= 1;
            }
            let partial_copy = crate::bt_downloader::flat_paths::prepare_private_publication(
                &moves[3],
                &mut journal,
                "d.bin",
                None,
                &save,
            )
            .unwrap();
            std::fs::write(&partial_copy, b"d").unwrap();
            let parked_source = crate::bt_downloader::flat_paths::prepare_private_publication(
                &moves[4],
                &mut journal,
                "e.bin",
                Some("e.bin".into()),
                &save,
            )
            .unwrap();
            std::fs::rename(&moves[4].src, &parked_source).unwrap();
            // An armed but unconsumed source is not proof of publication,
            // even if an unrelated destination has matching metadata.
            std::fs::write(&moves[4].dst, b"eee").unwrap();
            let mut stamp = crate::bt_downloader::flat_paths::FlatFileStamp::read(&moves[4].dst)
                .unwrap()
                .unwrap();
            stamp.identity.1 ^= 1;
            journal.private_publications.get_mut("e.bin").unwrap().ready = Some(stamp);
            for item in &moves[5..] {
                assert_eq!(
                    crate::bt_downloader::flat_paths::publish_flat_completion_item(
                        item,
                        &mut journal,
                        None,
                        false,
                        &save
                    )
                    .unwrap(),
                    crate::bt_downloader::completion::CompletionMoveOutcome::Moved
                );
                journal.record_published(item).unwrap();
            }
            save(&journal).unwrap();
            (partial_copy, parked_source)
        }
    })
    .await
    .unwrap();
    // An unrelated destination can have exactly the same contents and the
    // planned staged file can be gone without ever having been published.
    std::fs::rename(&moves[2].src, stage.join("renamed.bin")).unwrap();
    std::fs::write(&moves[2].dst, b"ccc").unwrap();
    // A real publication can also cease to belong to the task while
    // its journal entry remains, even when the replacement bytes match.
    std::fs::rename(&moves[5].dst, root.path().join("moved-f.bin")).unwrap();
    std::fs::write(&moves[5].dst, b"fff").unwrap();

    let mut manager = DownloadManager::new(
        db.clone(),
        DownloadManagerConfig {
            max_concurrent: 1,
            speed_limit_bps: 0,
            upload_limit_bps: 0,
            default_save_dir: old_path.to_owned(),
            app_data_dir: String::new(),
            data_dir: root.path().to_path_buf(),
            bt_config: Default::default(),
            proxy_config: Default::default(),
            user_agent: String::new(),
        },
        Arc::new(crate::NoopSink),
        Arc::new(crate::NoopSelection),
    )
    .unwrap();
    let BtMoveStart::Started(job) = manager.begin_bt_move(task_id, new_path).await.unwrap() else {
        panic!("the stopped torrent should move immediately");
    };
    // The worker must also revalidate the source after planning the move.
    std::fs::rename(&moves[6].dst, root.path().join("moved-g.bin")).unwrap();
    std::fs::write(&moves[6].dst, b"ggg").unwrap();
    manager.finish_bt_move(job.await).await.unwrap();
    assert!(!moves[0].dst.exists());
    assert!(!moves[1].dst.exists());
    assert!(!moves[3].dst.exists());
    assert!(
        !partial_copy.exists(),
        "the interrupted copy leaked in the old save directory"
    );
    assert_eq!(std::fs::read(&moves[2].dst).unwrap(), b"ccc");
    assert!(!new_dir.join("c.bin").exists());
    assert_eq!(std::fs::read(&moves[4].dst).unwrap(), b"eee");
    assert!(!new_dir.join("e.bin").exists());
    assert_eq!(std::fs::read(&moves[5].dst).unwrap(), b"fff");
    assert!(!new_dir.join("f.bin").exists());
    assert_eq!(std::fs::read(&moves[6].dst).unwrap(), b"ggg");
    assert!(!new_dir.join("g.bin").exists());
    assert_eq!(std::fs::read(new_dir.join("a.bin")).unwrap(), b"aaa");
    assert_eq!(std::fs::read(new_dir.join("b.bin")).unwrap(), b"bbb");
    let new_stage = super::super::bt_stage_dir(new_path, task_id);
    assert_eq!(std::fs::read(new_stage.join("d.bin")).unwrap(), b"ddd");
    assert_eq!(std::fs::read(new_stage.join("b.bin")).unwrap(), b"bbb");
    assert_eq!(std::fs::read(new_stage.join("e.bin")).unwrap(), b"eee");
    assert!(!new_stage.join(parked_source.file_name().unwrap()).exists());
    let reloaded = crate::bt_downloader::flat_paths::FlatCompletionPaths::load(&db, task_id)
        .await
        .unwrap()
        .unwrap();
    let retry = reloaded.retry_paths(&selected, &new_dir, &new_stage, &HashSet::new());
    for name in ["a.bin", "b.bin"] {
        assert_eq!(
            retry.get(&new_stage.join(name)).map(String::as_str),
            Some(name)
        );
    }
    assert!(!retry.contains_key(&new_stage.join("c.bin")));
}

#[cfg(unix)]
#[tokio::test]
async fn direct_flat_publication_survives_offline_retry_and_device_renumbering() {
    let root = tempfile::tempdir().unwrap();
    let save_dir = root.path().join("save");
    let task_id = "offline-direct-publication";
    let stage_dir = super::super::bt_stage_dir(save_dir.to_str().unwrap(), task_id);
    std::fs::create_dir_all(&stage_dir).unwrap();
    let item = crate::bt_downloader::completion::CompletionMove {
        src: stage_dir.join("file.bin"),
        dst: save_dir.join("file.bin"),
        expected_len: 7,
    };
    std::fs::write(&item.src, b"payload").unwrap();
    let mut journal: crate::bt_downloader::flat_paths::FlatCompletionPaths =
        serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
    journal
        .plan_publications(std::slice::from_ref(&item))
        .unwrap();
    crate::bt_downloader::flat_paths::publish_flat_path(&item.src, &item.dst, false).unwrap();
    // Model a reattached Unix volume with a new device number but the
    // original on-disk file inode.
    journal.publishing.get_mut("file.bin").unwrap().identity.0 ^= 1;
    let storage = journal.direct_storage.as_mut().unwrap();
    change_flat_identity(&mut storage.save.identity);
    change_flat_identity(&mut storage.stage.as_mut().unwrap().identity);
    let db = super::super::Db::connect("sqlite::memory:").await.unwrap();
    journal.save(&db, task_id).await.unwrap();
    let key = crate::bt_downloader::flat_paths::FlatCompletionPaths::config_key(task_id);
    let durable = db.get_config(&key).await.unwrap();
    let detached = root.path().join("unmounted");
    std::fs::rename(&save_dir, &detached).unwrap();
    for placeholder in [false, true] {
        if placeholder {
            std::fs::create_dir_all(&stage_dir).unwrap();
            std::fs::write(&item.dst, b"payload").unwrap();
            crate::bt_downloader::flat_paths::FlatPublicationStorage::register(
                &save_dir, &stage_dir, true,
            )
            .unwrap();
        }
        assert!(
            crate::bt_downloader::flat_paths::recover_flat_completion(
                &db,
                task_id,
                save_dir.to_str().unwrap()
            )
            .await
            .is_err()
        );
        assert_eq!(db.get_config(&key).await.unwrap(), durable);
    }
    std::fs::remove_dir_all(&save_dir).unwrap();
    std::fs::rename(&detached, &save_dir).unwrap();
    crate::bt_downloader::flat_paths::recover_flat_completion(
        &db,
        task_id,
        save_dir.to_str().unwrap(),
    )
    .await
    .unwrap();
    assert!(
        crate::bt_downloader::flat_paths::FlatCompletionPaths::load(&db, task_id)
            .await
            .unwrap()
            .unwrap()
            .owns_move_source("file.bin", &item.dst)
    );
    assert_eq!(std::fs::read(&item.dst).unwrap(), b"payload");
    assert!(!item.src.exists());
}

#[cfg(windows)]
#[tokio::test]
async fn flat_completion_windows_recovers_staged_intent_without_volume_flush() {
    for (parked, ambiguous) in [(false, false), (true, false), (false, true), (true, true)] {
        let root = tempfile::tempdir().unwrap();
        let save_dir = root.path();
        let task_id = "windows-staged-intent";
        let stage_dir = super::super::bt_stage_dir(save_dir.to_str().unwrap(), task_id);
        std::fs::create_dir(&stage_dir).unwrap();
        crate::bt_durability::require_local_ntfs(&stage_dir).unwrap();
        let item = crate::bt_downloader::completion::CompletionMove {
            src: stage_dir.join("file.bin"),
            dst: save_dir.join("file.bin"),
            expected_len: 7,
        };
        std::fs::write(&item.src, b"payload").unwrap();
        std::fs::write(&item.dst, b"foreign final file").unwrap();
        let mut journal: crate::bt_downloader::flat_paths::FlatCompletionPaths =
            serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
        let saved = std::cell::RefCell::new(Vec::new());
        let private = crate::bt_downloader::flat_paths::prepare_private_publication(
            &item,
            &mut journal,
            "file.bin",
            Some("file.bin".into()),
            &|journal| {
                *saved.borrow_mut() = serde_json::to_vec(journal).unwrap();
                Ok(())
            },
        )
        .unwrap();
        if parked {
            crate::bt_downloader::flat_paths::publish_flat_path(&item.src, &private, false)
                .unwrap();
        }
        if ambiguous {
            if parked {
                std::fs::write(&item.src, b"foreign staged file").unwrap();
            } else {
                // Keep the original alive to prevent its ID being reused.
                std::fs::rename(&item.src, stage_dir.join("retained.bin")).unwrap();
                std::fs::write(&item.src, b"payload").unwrap();
            }
        }
        let db = super::super::Db::connect("sqlite::memory:").await.unwrap();
        let journal: crate::bt_downloader::flat_paths::FlatCompletionPaths =
            serde_json::from_slice(&saved.into_inner()).unwrap();
        journal.save(&db, task_id).await.unwrap();
        let key = crate::bt_downloader::flat_paths::FlatCompletionPaths::config_key(task_id);
        let before = db.get_config(&key).await.unwrap();
        let result = crate::bt_downloader::flat_paths::recover_flat_completion(
            &db,
            task_id,
            save_dir.to_str().unwrap(),
        )
        .await;
        assert_eq!(std::fs::read(&item.dst).unwrap(), b"foreign final file");
        if ambiguous {
            assert!(result.is_err());
            assert_eq!(db.get_config(&key).await.unwrap(), before);
            if parked {
                assert_eq!(std::fs::read(&item.src).unwrap(), b"foreign staged file");
                assert_eq!(std::fs::read(&private).unwrap(), b"payload");
            } else {
                assert_eq!(std::fs::read(&item.src).unwrap(), b"payload");
                assert_eq!(
                    std::fs::read(stage_dir.join("retained.bin")).unwrap(),
                    b"payload"
                );
                assert!(!private.exists());
            }
        } else {
            result.unwrap();
            let journal = crate::bt_downloader::flat_paths::FlatCompletionPaths::load(&db, task_id)
                .await
                .unwrap()
                .unwrap();
            assert!(journal.private_publications.is_empty());
            assert!(!journal.owns_move_source("file.bin", &item.dst));
            assert_eq!(std::fs::read(&item.src).unwrap(), b"payload");
            assert!(!private.exists());
        }
    }
}

#[cfg(unix)]
#[test]
fn flat_delete_files_proves_consumed_fat_publications_only_on_known_storage() {
    use crate::bt_downloader::flat_paths::FlatCompletionPaths;
    use crate::bt_downloader::flat_paths::FlatFileStamp;
    use crate::bt_downloader::flat_paths::FlatPrivatePublication;

    for (staged, modeled_fat, proof) in [
        (true, true, "valid"),
        (false, true, "valid"),
        (false, false, "valid"),
        (false, true, "missing digest"),
        (false, true, "wrong digest"),
        (false, true, "changed metadata"),
        (true, true, "replaced storage"),
    ] {
        let root = tempfile::tempdir().unwrap();
        let save_dir = root.path();
        let stage_dir = save_dir.join("stage");
        std::fs::create_dir(&stage_dir).unwrap();
        let storage = crate::bt_downloader::flat_paths::FlatPublicationStorage::register(
            save_dir, &stage_dir, staged,
        )
        .unwrap();
        let public = save_dir.join("public.bin");
        std::fs::write(&public, b"payload").unwrap();
        let mut ready = FlatFileStamp::read(&public).unwrap().unwrap();
        let digest = match proof {
            "missing digest" => None,
            "wrong digest" => Some("not the recorded digest".into()),
            _ => Some(crate::bt_downloader::flat_paths::flat_move_digest(&public, &ready).unwrap()),
        };
        // Only the journaled, pre-rename ID differs from the real ID.
        ready.identity.1 ^= 1;
        if proof == "changed metadata" {
            ready.len += 1;
        }
        if proof == "replaced storage" {
            std::fs::remove_file(save_dir.join(crate::naming::FLAT_STORAGE_ANCHOR)).unwrap();
        }
        let mut paths: FlatCompletionPaths =
            serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
        paths.private_publications.insert(
            "public.bin".into(),
            FlatPrivatePublication {
                token: *uuid::Uuid::new_v4().as_bytes(),
                source: staged.then(|| "original.bin".into()),
                staged: None,
                ready: Some(ready),
                deletion_disarmed: false,
                digest,
                storage: Some(storage),
            },
        );
        let result =
            delete_files_with_modeled_rename(paths, save_dir, &stage_dir, modeled_fat, |_| Ok(()));
        if modeled_fat && proof == "valid" {
            result.unwrap();
            assert!(!public.exists() && !stage_dir.exists());
        } else if !modeled_fat && proof == "valid" {
            result.unwrap();
            assert_eq!(std::fs::read(&public).unwrap(), b"payload");
            assert!(!stage_dir.exists());
        } else {
            let expected = if proof == "replaced storage" {
                std::io::ErrorKind::NotFound
            } else {
                std::io::ErrorKind::InvalidData
            };
            assert_eq!(
                result.unwrap_err().kind(),
                expected,
                "{proof}, FAT={modeled_fat}"
            );
            assert_eq!(std::fs::read(&public).unwrap(), b"payload");
            assert!(stage_dir.is_dir());
        }
    }
}

#[tokio::test]
async fn flat_stage_purge_keeps_anchor_when_durable_receipt_fails() {
    use crate::bt_downloader::flat_paths::FlatCompletionPaths;
    use crate::bt_downloader::flat_paths::FlatDeletionDisposition;
    use crate::bt_downloader::flat_paths::FlatPublicationStorage;

    let root = tempfile::tempdir().unwrap();
    let save_dir = root.path().to_str().unwrap();
    let task_id = "purge-receipt";
    let stage = super::super::bt_stage_dir(save_dir, task_id);
    std::fs::create_dir(&stage).unwrap();
    std::fs::write(stage.join("partial"), b"unneeded torrent data").unwrap();
    let storage = FlatPublicationStorage::register(root.path(), &stage, true).unwrap();
    let (anchor, token) = storage.deletion_anchor(&stage).unwrap();
    let mut paths: FlatCompletionPaths =
        serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
    paths.direct_storage = Some(storage);
    let db = super::super::Db::connect("sqlite::memory:").await.unwrap();
    paths.save(&db, task_id).await.unwrap();
    sqlx::query(
        "CREATE TRIGGER reject_purge_receipt BEFORE UPDATE ON config \
             BEGIN SELECT RAISE(ABORT, 'purge receipt write failed'); END",
    )
    .execute(db.pool())
    .await
    .unwrap();

    let error = paths
        .cleanup_for_deletion(&db, task_id, save_dir, FlatDeletionDisposition::KeepOutputs)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("purge receipt write failed"));
    assert_eq!(
        crate::bt_downloader::flat_paths::read_flat_storage_anchor(&anchor).unwrap(),
        Some(token)
    );
    let retry = FlatCompletionPaths::load(&db, task_id)
        .await
        .unwrap()
        .unwrap();
    assert!(retry.stage_purge.is_none());
    let synchronous: i64 = sqlx::query_scalar("PRAGMA synchronous")
        .fetch_one(db.pool())
        .await
        .unwrap();
    assert_eq!(synchronous, 1, "a failed receipt must restore NORMAL");
    sqlx::query("DROP TRIGGER reject_purge_receipt")
        .execute(db.pool())
        .await
        .unwrap();

    retry
        .cleanup_for_deletion(&db, task_id, save_dir, FlatDeletionDisposition::KeepOutputs)
        .await
        .unwrap();
    assert!(!stage.exists());
    assert!(
        FlatCompletionPaths::load(&db, task_id)
            .await
            .unwrap()
            .unwrap()
            .stage_purge
            .is_some()
    );
}

#[cfg(windows)]
#[test]
fn flat_stage_ntfs_replays_pending_rename_without_purging_tombstone_contents() {
    use super::super::FlatDeletionDisposition::KeepOutputs;
    use crate::bt_downloader::flat_paths::FlatCompletionPaths;
    use crate::bt_downloader::flat_paths::FlatPublicationStorage;
    use std::{fs, io::ErrorKind};

    let root = tempfile::tempdir().unwrap();
    let save_dir = root.path();
    let stage = save_dir.join("stage");
    fs::create_dir(&stage).unwrap();
    fs::write(stage.join("content"), b"discard").unwrap();
    let storage = FlatPublicationStorage::register(save_dir, &stage, true).unwrap();
    let (anchor, token) = storage.deletion_anchor(&stage).unwrap();
    let mut paths: FlatCompletionPaths =
        serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
    paths.direct_storage = Some(storage);
    let mut pending = String::new();
    let mut tomb = std::path::PathBuf::new();
    let result = paths.delete_flat_files(save_dir, &stage, KeepOutputs, |paths| {
        let purge = paths.stage_purge.as_ref().unwrap();
        if purge.retirement.as_ref().unwrap().settled {
            assert!(crate::bt_downloader::flat_paths::flat_path_missing(&stage)?);
            assert_eq!(
                crate::bt_downloader::flat_paths::read_flat_storage_anchor(
                    &tomb.join(anchor.file_name().unwrap())
                )?,
                Some(token)
            );
            return Err(ErrorKind::Interrupted.into());
        }
        tomb = purge.tombstone(save_dir);
        assert!(crate::bt_downloader::flat_paths::flat_path_missing(&tomb)?);
        assert!(crate::bt_downloader::flat_paths::flat_path_missing(
            &stage.join("content")
        )?);
        assert_eq!(
            crate::bt_downloader::flat_paths::read_flat_storage_anchor(&anchor)?,
            Some(token)
        );
        pending = paths.encode().unwrap();
        Ok(())
    });
    assert_eq!(result.unwrap_err().kind(), ErrorKind::Interrupted);

    let foreign = tomb.join("unrelated");
    fs::write(&foreign, b"keep").unwrap();
    let mut retry: FlatCompletionPaths = serde_json::from_str(&pending).unwrap();
    // Replaying the armed retirement needs neither the original spelling
    // of the anchor nor any of the publication storage records.
    retry.direct_storage = None;
    let mut settled = String::new();
    retry
        .delete_flat_files(save_dir, &stage, KeepOutputs, |paths| {
            assert!(crate::bt_downloader::flat_paths::flat_path_missing(&stage)?);
            assert_eq!(fs::read(&foreign)?, b"keep");
            assert!(
                paths
                    .stage_purge
                    .as_ref()
                    .unwrap()
                    .retirement
                    .as_ref()
                    .unwrap()
                    .settled
            );
            settled = paths.encode().unwrap();
            Ok(())
        })
        .unwrap();
    assert_eq!(fs::read(&foreign).unwrap(), b"keep");

    fs::remove_file(&foreign).unwrap();
    let replay = || serde_json::from_str::<FlatCompletionPaths>(&settled).unwrap();
    replay()
        .delete_flat_files(save_dir, &stage, KeepOutputs, |_| unreachable!())
        .unwrap();
    assert!(crate::bt_downloader::flat_paths::flat_path_missing(&tomb).unwrap());
    replay()
        .delete_flat_files(save_dir, &stage, KeepOutputs, |_| unreachable!())
        .unwrap();
    fs::create_dir(&tomb).unwrap();
    fs::write(&foreign, b"replacement").unwrap();
    replay()
        .delete_flat_files(save_dir, &stage, KeepOutputs, |_| unreachable!())
        .unwrap();
    assert_eq!(fs::read(&foreign).unwrap(), b"replacement");
}

#[cfg(windows)]
#[test]
fn flat_stage_ntfs_keeps_original_on_tombstone_collision() {
    use super::super::FlatDeletionDisposition::KeepOutputs;
    use crate::bt_downloader::flat_paths::FlatCompletionPaths;
    use std::fs;

    let root = tempfile::tempdir().unwrap();
    let save_dir = root.path();
    let stage = save_dir.join("stage");
    fs::create_dir(&stage).unwrap();
    let paths: FlatCompletionPaths =
        serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
    let mut pending = String::new();
    let mut tomb = std::path::PathBuf::new();
    let result = paths.delete_flat_files(save_dir, &stage, KeepOutputs, |paths| {
        let purge = paths.stage_purge.as_ref().unwrap();
        assert!(!purge.retirement.as_ref().unwrap().settled);
        pending = paths.encode().unwrap();
        tomb = purge.tombstone(save_dir);
        fs::create_dir(&tomb)?;
        fs::write(tomb.join("unrelated"), b"keep")
    });
    assert!(result.is_err());
    assert!(stage.is_dir());
    assert_eq!(fs::read(tomb.join("unrelated")).unwrap(), b"keep");

    let other = save_dir.join("foreign-tombstone");
    fs::rename(&tomb, &other).unwrap();
    let saved_stage = save_dir.join("original-held");
    fs::rename(&stage, &saved_stage).unwrap();
    let retry = || serde_json::from_str::<FlatCompletionPaths>(&pending).unwrap();
    assert!(
        retry()
            .delete_flat_files(save_dir, &stage, KeepOutputs, |_| unreachable!())
            .is_err()
    );
    fs::rename(&saved_stage, &stage).unwrap();
    retry()
        .delete_flat_files(save_dir, &stage, KeepOutputs, |_| Ok(()))
        .unwrap();
    assert!(crate::bt_downloader::flat_paths::flat_path_missing(&stage).unwrap());
    assert!(crate::bt_downloader::flat_paths::flat_path_missing(&tomb).unwrap());
    assert_eq!(fs::read(other.join("unrelated")).unwrap(), b"keep");
}

#[cfg(windows)]
#[test]
fn flat_stage_ntfs_replay_binds_the_link_not_its_target() {
    use super::super::FlatDeletionDisposition::KeepOutputs;
    use crate::bt_downloader::flat_paths::FlatCompletionPaths;
    use crate::bt_downloader::flat_paths::FlatPublicationStorage;
    use std::{fs, io::ErrorKind, os::windows::fs::symlink_dir};
    use windows_sys::Win32::Foundation::ERROR_PRIVILEGE_NOT_HELD;

    let root = tempfile::tempdir().unwrap();
    let save_dir = root.path();
    let stage = save_dir.join("stage");
    let target = save_dir.join("target");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("payload"), b"keep").unwrap();
    match symlink_dir(&target, &stage) {
        Ok(()) => {}
        Err(error) if error.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD as i32) => return,
        Err(error) => panic!("creating stage link: {error}"),
    }
    let mut paths: FlatCompletionPaths =
        serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
    paths.direct_storage = Some(FlatPublicationStorage::register(save_dir, &stage, true).unwrap());
    let mut tomb = std::path::PathBuf::new();
    let mut pending = String::new();
    let result = paths.delete_flat_files(save_dir, &stage, KeepOutputs, |paths| {
        let purge = paths.stage_purge.as_ref().unwrap();
        if purge.retirement.as_ref().unwrap().settled {
            return Err(ErrorKind::Interrupted.into());
        }
        pending = paths.encode().unwrap();
        tomb = purge.tombstone(save_dir);
        Ok(())
    });
    assert_eq!(result.unwrap_err().kind(), ErrorKind::Interrupted);
    assert!(crate::bt_downloader::flat_paths::flat_path_missing(&stage).unwrap());
    assert!(fs::symlink_metadata(&tomb).unwrap().is_symlink());

    let original = save_dir.join("held-link");
    fs::rename(&tomb, &original).unwrap();
    symlink_dir(&target, &tomb).unwrap();
    let replay = || serde_json::from_str::<FlatCompletionPaths>(&pending).unwrap();
    assert!(
        replay()
            .delete_flat_files(save_dir, &stage, KeepOutputs, |_| unreachable!())
            .is_err()
    );
    assert!(fs::symlink_metadata(&tomb).unwrap().is_symlink());
    assert!(crate::bt_downloader::flat_paths::flat_path_missing(&stage).unwrap());
    fs::remove_dir(&tomb).unwrap();
    fs::rename(&original, &tomb).unwrap();
    replay()
        .delete_flat_files(save_dir, &stage, KeepOutputs, |_| Ok(()))
        .unwrap();
    assert!(crate::bt_downloader::flat_paths::flat_path_missing(&tomb).unwrap());
    assert!(crate::bt_downloader::flat_paths::flat_path_missing(&stage).unwrap());
    assert_eq!(fs::read(target.join("payload")).unwrap(), b"keep");
}

#[tokio::test]
async fn flat_publication_waits_for_original_save_storage() {
    let root = tempfile::tempdir().unwrap();
    let save_dir = root.path().join("save");
    let task_id = "offline-flat-publication";
    let stage_dir = super::super::bt_stage_dir(save_dir.to_str().unwrap(), task_id);
    std::fs::create_dir_all(&stage_dir).unwrap();
    let item = |name: &str| crate::bt_downloader::completion::CompletionMove {
        src: stage_dir.join(name),
        dst: save_dir.join(name),
        expected_len: 0,
    };
    let staged = item("staged.bin");
    let copied = item("copied.bin");
    let mut journal: crate::bt_downloader::flat_paths::FlatCompletionPaths =
        serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
    std::fs::write(&staged.src, b"").unwrap();
    let parked = crate::bt_downloader::flat_paths::prepare_private_publication(
        &staged,
        &mut journal,
        "staged.bin",
        Some("staged.bin".to_owned()),
        &|_| Ok(()),
    )
    .unwrap();
    std::fs::rename(&staged.src, &parked).unwrap();
    assert!(super::super::stage_dir_has_real_data(&stage_dir));
    let scratch = crate::bt_downloader::flat_paths::prepare_private_publication(
        &copied,
        &mut journal,
        "copied.bin",
        None,
        &|_| Ok(()),
    )
    .unwrap();
    std::fs::write(&scratch, b"partial").unwrap();
    journal
        .private_publications
        .get_mut("copied.bin")
        .unwrap()
        .ready = crate::bt_downloader::flat_paths::FlatFileStamp::read(&scratch).unwrap();
    for pending in journal.private_publications.values_mut() {
        let storage = pending.storage.as_mut().unwrap();
        change_flat_identity(&mut storage.save.identity);
        if let Some(stage) = &mut storage.stage {
            change_flat_identity(&mut stage.identity);
        }
    }
    let db = super::super::Db::connect("sqlite::memory:").await.unwrap();
    journal.save(&db, task_id).await.unwrap();
    let key = crate::bt_downloader::flat_paths::FlatCompletionPaths::config_key(task_id);
    let durable = db.get_config(&key).await.unwrap();

    let detached = root.path().join("unmounted");
    std::fs::rename(&save_dir, &detached).unwrap();
    for placeholder in [false, true] {
        if placeholder {
            std::fs::create_dir_all(&stage_dir).unwrap();
            std::fs::write(&parked, b"foreign staged file").unwrap();
            std::fs::write(&scratch, b"foreign copy").unwrap();
            crate::bt_downloader::flat_paths::FlatPublicationStorage::register(
                &save_dir, &stage_dir, true,
            )
            .unwrap();
        }
        assert!(
            crate::bt_downloader::flat_paths::recover_flat_completion(
                &db,
                task_id,
                save_dir.to_str().unwrap()
            )
            .await
            .is_err()
        );
        assert_eq!(db.get_config(&key).await.unwrap(), durable);
        assert!(!staged.src.exists());
    }
    assert_eq!(std::fs::read(&parked).unwrap(), b"foreign staged file");
    assert_eq!(std::fs::read(&scratch).unwrap(), b"foreign copy");
    std::fs::remove_dir_all(&save_dir).unwrap();
    std::fs::rename(&detached, &save_dir).unwrap();

    crate::bt_downloader::flat_paths::recover_flat_completion(
        &db,
        task_id,
        save_dir.to_str().unwrap(),
    )
    .await
    .unwrap();
    assert_eq!(std::fs::read(&staged.src).unwrap(), b"");
    assert!(!parked.exists() && !scratch.exists());
    assert!(
        crate::bt_downloader::flat_paths::FlatCompletionPaths::load(&db, task_id)
            .await
            .unwrap()
            .unwrap()
            .private_publications
            .is_empty()
    );
}

#[cfg(windows)]
#[test]
fn flat_move_windows_reasserts_publication_and_retirement_before_settlement() {
    for (copied, interrupt_reassertion) in [(false, false), (false, true), (true, false)] {
        let mut fixture = FlatMoveFixture::new(&["a.bin"]);
        let from = fixture.from.as_path();
        let to = fixture.to.as_path();
        let src = from.join("a.bin");
        let dst = to.join("a.bin");
        let durable = std::cell::RefCell::new(Vec::new());
        let expected = "interrupted before saving settlement";
        let error = fixture
            .journal
            .relocate(
                "a.bin",
                from,
                to,
                false,
                &|journal| {
                    let pending = journal.relocation.as_ref().unwrap();
                    if matches!(
                        pending.proof.as_ref().map(|proof| &proof.phase),
                        Some(crate::bt_downloader::flat_paths::FlatMovePhase::Settled {
                            published: true
                        }),
                    ) {
                        return Err(std::io::Error::other(expected));
                    }
                    *durable.borrow_mut() = serde_json::to_vec(journal).unwrap();
                    Ok(())
                },
                copied,
            )
            .unwrap_err();
        assert_eq!(error.to_string(), expected);
        assert!(!src.exists());
        assert_eq!(std::fs::read(&dst).unwrap(), b"a.bin");

        fixture.journal = serde_json::from_slice(&durable.into_inner()).unwrap();
        let pending = fixture.journal.relocation.as_ref().unwrap();
        let tombstone = pending.source_tombstone(from).unwrap();
        if interrupt_reassertion {
            let private = pending.private.as_ref().unwrap().path(to, from);
            crate::bt_downloader::flat_paths::publish_flat_path(&dst, &private, false).unwrap();
        } else if copied {
            assert_eq!(std::fs::read(&tombstone).unwrap(), b"a.bin");
        }
        assert!(
            fixture
                .journal
                .recover_relocation_with_sync(from, to, &|_| Ok(()), |_| {
                    panic!("ordinary local NTFS replay must not need a volume flush")
                })
                .unwrap()
        );
        assert_eq!(std::fs::read(&dst).unwrap(), b"a.bin");
        assert!(!src.exists() && !tombstone.exists());
    }
}

#[cfg(windows)]
#[test]
fn flat_move_windows_unpublished_scratch_does_not_require_volume_access() {
    for bytes in [None, Some(&b"a"[..]), Some(&b"a.bin"[..])] {
        let mut fixture = FlatMoveFixture::new(&["a.bin"]);
        let from = fixture.from.as_path();
        let to = fixture.to.as_path();
        let saved = std::cell::RefCell::new(None);
        let interrupted = fixture.journal.relocate(
            "a.bin",
            from,
            to,
            false,
            &|journal| {
                if let Some(pending) = &journal.relocation
                    && pending.private.as_ref().is_some_and(|p| p.ready.is_none())
                {
                    *saved.borrow_mut() = Some(serde_json::to_vec(journal).unwrap());
                    return Err(std::io::Error::other("before scratch copy"));
                }
                Ok(())
            },
            true,
        );
        assert!(interrupted.is_err());
        fixture.journal = serde_json::from_slice(&saved.into_inner().unwrap()).unwrap();
        let private = fixture
            .journal
            .relocation
            .as_ref()
            .unwrap()
            .private
            .as_ref()
            .unwrap()
            .path(to, from);
        if let Some(bytes) = bytes {
            std::fs::write(&private, bytes).unwrap();
        }
        assert!(
            !fixture
                .journal
                .recover_relocation_with_sync(from, to, &|_| Ok(()), |_| {
                    Err(std::io::ErrorKind::PermissionDenied.into())
                })
                .unwrap()
        );
        assert_eq!(std::fs::read(from.join("a.bin")).unwrap(), b"a.bin");
        assert!(!private.exists() && !to.join("a.bin").exists());
    }
}

#[cfg(windows)]
#[test]
fn flat_move_windows_write_through_copy_retires_source_without_volume_flush() {
    let mut fixture = FlatMoveFixture::new(&["a.bin"]);
    let from = fixture.from.as_path();
    let to = fixture.to.as_path();
    crate::bt_durability::require_local_ntfs(from).unwrap();
    let src = from.join("a.bin");
    let dst = to.join("a.bin");
    let durable = std::cell::RefCell::new(None);
    assert!(
            fixture
                .journal
                .relocate(
                    "a.bin",
                    from,
                    to,
                    false,
                    &|journal| {
                        let pending = journal.relocation.as_ref().unwrap();
                        if let Some(crate::bt_downloader::flat_paths::FlatMoveProof {
                            phase: crate::bt_downloader::flat_paths::FlatMovePhase::Settled { published: true },
                            ..
                        }) = &pending.proof
                        {
                            let tombstone = pending.source_tombstone(from).unwrap();
                            assert!(!src.exists());
                            assert_eq!(std::fs::read(&tombstone).unwrap(), b"a.bin");
                            *durable.borrow_mut() =
                                Some((serde_json::to_vec(journal).unwrap(), tombstone));
                            return Err(std::io::Error::other("interrupted after settling"));
                        }
                        Ok(())
                    },
                    true,
                )
                .is_err()
        );
    let (durable, tombstone) = durable.into_inner().unwrap();
    fixture.journal = serde_json::from_slice(&durable).unwrap();
    assert!(
        fixture
            .journal
            .recover_relocation_with_sync(from, to, &|_| Ok(()), |_| panic!(
                "durable source retirement must not require a volume flush"
            ),)
            .unwrap()
    );
    assert_eq!(std::fs::read(&dst).unwrap(), b"a.bin");
    assert!(!src.exists() && !tombstone.exists());
}

#[test]
fn resumed_flat_move_verifies_remounted_hard_link_pairs() {
    for parked in [false, true] {
        let mut fixture = FlatMoveFixture::new(&["a.bin"]);
        let src = fixture.from.join("a.bin");
        let dst = fixture.to.join("a.bin");
        let source = crate::bt_downloader::flat_paths::FlatFileStamp::read(&src)
            .unwrap()
            .unwrap();
        let digest = crate::bt_downloader::flat_paths::flat_move_digest(&src, &source).unwrap();
        let mut pending = crate::bt_downloader::flat_paths::FlatRelocation {
            name: "a.bin".to_owned(),
            reverse: false,
            source,
            directories: Some(
                crate::bt_downloader::flat_paths::FlatMoveDirs::read(&fixture.from, &fixture.to)
                    .unwrap(),
            ),
            rename_to_private: true,
            write_through: None,
            private: Some(crate::bt_downloader::flat_paths::FlatPrivatePublication {
                token: *uuid::Uuid::new_v4().as_bytes(),
                source: None,
                staged: None,
                ready: None,
                digest: None,
                storage: None,
                deletion_disarmed: false,
            }),
            proof: Some(crate::bt_downloader::flat_paths::FlatMoveProof {
                digest: Some(digest.clone()),
                phase: crate::bt_downloader::flat_paths::FlatMovePhase::Armed,
            }),
        };
        let private = pending
            .private
            .as_ref()
            .unwrap()
            .path(&fixture.to, &fixture.from);
        let (original, linked) = if parked {
            (&src, &private)
        } else {
            std::fs::rename(&src, &private).unwrap();
            pending.private.as_mut().unwrap().ready =
                crate::bt_downloader::flat_paths::FlatFileStamp::read(&private).unwrap();
            (&private, &dst)
        };
        std::fs::copy(original, linked).unwrap();
        for marker in pending.markers(&fixture.from, &fixture.to).unwrap() {
            std::fs::create_dir(marker).unwrap();
        }
        change_flat_directory_identities(pending.directories.as_mut().unwrap());
        change_flat_identity(&mut pending.source.identity);
        if let Some(ready) = &mut pending.private.as_mut().unwrap().ready {
            change_flat_identity(&mut ready.identity);
        }
        fixture.journal.relocation = Some(pending);
        fn recorded(
            journal: &mut crate::bt_downloader::flat_paths::FlatCompletionPaths,
            parked: bool,
        ) -> &mut crate::bt_downloader::flat_paths::FlatFileStamp {
            let pending = journal.relocation.as_mut().unwrap();
            if parked {
                &mut pending.source
            } else {
                pending.private.as_mut().unwrap().ready.as_mut().unwrap()
            }
        }
        let stamp = recorded(&mut fixture.journal, parked);
        let original_times = (stamp.created, stamp.modified);
        let copied = crate::bt_downloader::flat_paths::FlatFileStamp::read(linked)
            .unwrap()
            .unwrap();
        // Equal metadata and digest must not substitute for a hard link.
        (stamp.created, stamp.modified) = (copied.created, copied.modified);
        let recover = |journal: &mut crate::bt_downloader::flat_paths::FlatCompletionPaths| {
            journal.recover_relocation(&fixture.from, &fixture.to, &|_| Ok(()))
        };
        assert!(recover(&mut fixture.journal).is_err());
        assert_eq!(std::fs::read(original).unwrap(), b"a.bin");
        assert_eq!(std::fs::read(linked).unwrap(), b"a.bin");
        let stamp = recorded(&mut fixture.journal, parked);
        (stamp.created, stamp.modified) = original_times;

        std::fs::remove_file(linked).unwrap();
        if let Err(error) = std::fs::hard_link(original, linked) {
            if error.kind() == std::io::ErrorKind::Unsupported {
                return;
            }
            panic!("hard link fixture: {error}");
        }
        let proof = fixture
            .journal
            .relocation
            .as_mut()
            .unwrap()
            .proof
            .as_mut()
            .unwrap();
        let digest = proof.digest.replace("wrong digest".to_owned()).unwrap();
        assert!(recover(&mut fixture.journal).is_err());
        assert!(original.exists() && linked.exists());

        fixture
            .journal
            .relocation
            .as_mut()
            .unwrap()
            .proof
            .as_mut()
            .unwrap()
            .digest = Some(digest);
        assert!(recover(&mut fixture.journal).unwrap());
        assert_eq!(std::fs::read(&dst).unwrap(), b"a.bin");
        assert!(!private.exists() && !src.exists());
        assert!(fixture.journal.owns_move_source("a.bin", &dst));
    }
}

/// 外接盘重新挂载后设备号会变：已落位的文件仍归任务，首次搬移不漏掉它，
/// 批次写入前被强杀的搬移也能续完；内容改过的同名文件不认领。
#[test]
fn flat_move_accepts_files_from_a_remounted_volume() -> Result<(), Box<dyn std::error::Error>> {
    for resume in [false, true] {
        let mut fixture = FlatMoveFixture::new(&["a.bin"]);
        let (src, dst) = (fixture.from.join("a.bin"), fixture.to.join("a.bin"));
        let stamp = fixture
            .journal
            .published_files
            .get_mut("a.bin")
            .ok_or("published stamp")?;
        stamp.identity.0 ^= 1;
        assert_eq!(fixture.journal.moved_names(&fixture.from)?, ["a.bin"]);
        let moved = fixture.run(resume, &|_| Ok(()));
        assert!(moved.is_ok(), "resume={resume}: {moved:?}");
        assert_eq!(std::fs::read(&dst)?, b"a.bin");
        assert!(!src.exists());
    }

    let mut fixture = FlatMoveFixture::new(&["a.bin"]);
    let stamp = fixture
        .journal
        .published_files
        .get_mut("a.bin")
        .ok_or("published stamp")?;
    stamp.identity.0 ^= 1;
    std::fs::write(fixture.from.join("a.bin"), b"user content")?;
    assert!(fixture.journal.moved_names(&fixture.from)?.is_empty());
    Ok(())
}

/// 重新挂载之后，改保存目录与连文件删除同样认得已落位的文件；用户换过的不删。
#[test]
fn flat_edit_and_delete_accept_files_from_a_remounted_volume()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::bt_downloader::flat_paths::{FlatDeletionDisposition, FlatFileStamp};
    for replaced in [false, true] {
        let mut fixture = FlatMoveFixture::new(&["a.bin"]);
        let src = fixture.from.join("a.bin");
        let current = FlatFileStamp::read(&src)?.ok_or("source stamp")?;
        fixture
            .journal
            .published_files
            .get_mut("a.bin")
            .ok_or("published stamp")?
            .identity
            .0 ^= 1;
        let mut edited: crate::bt_downloader::flat_paths::FlatCompletionPaths =
            serde_json::from_slice(&serde_json::to_vec(&fixture.journal)?)?;
        edited.replace_edit_owner("a.bin", &current, current.clone())?;

        if replaced {
            std::fs::write(&src, b"user content")?;
        }
        fixture.journal.delete_flat_files(
            &fixture.from,
            &fixture.from.join(".stage"),
            FlatDeletionDisposition::Files(["a.bin".into()].into()),
            |_| Ok(()),
        )?;
        assert_eq!(src.exists(), replaced);
    }
    Ok(())
}

/// 写日志从第 n 次起一直失败（停机取消），或随后又留下改名中途的 0 字节占位：
/// 下次启动都要能按最后一份日志搬完。
#[test]
fn flat_move_resumes_after_any_save_stops_landing() -> Result<(), Box<dyn std::error::Error>> {
    for (force_copy, placeholders) in [(true, false), (false, false), (true, true), (false, true)] {
        // Windows 直接用系统的不覆盖改名，不会留下占位。
        if placeholders && cfg!(windows) {
            continue;
        }
        for allowed in 0.. {
            let mut fixture = FlatMoveFixture::new(&["a.bin"]);
            let (src, dst) = (fixture.from.join("a.bin"), fixture.to.join("a.bin"));
            let landed = std::cell::Cell::new(0);
            let disk = std::cell::RefCell::new(serde_json::to_vec(&fixture.journal)?);
            let save = |paths: &crate::bt_downloader::flat_paths::FlatCompletionPaths| {
                if landed.get() == allowed {
                    return Err(std::io::ErrorKind::Interrupted.into());
                }
                landed.set(landed.get() + 1);
                *disk.borrow_mut() = serde_json::to_vec(paths)?;
                Ok(())
            };
            let run = |fixture: &mut FlatMoveFixture,
                       resume,
                       save: &dyn Fn(
                &crate::bt_downloader::flat_paths::FlatCompletionPaths,
            ) -> std::io::Result<()>| {
                crate::bt_move::move_entries_with_flat_journal(
                    &fixture.from,
                    &fixture.to,
                    &fixture.names,
                    resume,
                    None,
                    Some(crate::bt_move::FlatMove {
                        paths: &mut fixture.journal,
                        stage: &fixture.from.join(".stage"),
                        save,
                        force_copy,
                    }),
                    &tokio_util::sync::CancellationToken::new(),
                )
            };
            match run(&mut fixture, false, &save) {
                Ok(_) => break,
                // 还没动过文件就失败：任务原地继续，不锁在日志上。
                Err(crate::bt_move::MoveError::RolledBack(_)) => {
                    assert_eq!(std::fs::read(&src)?, b"a.bin");
                    assert!(!dst.exists());
                    continue;
                }
                Err(_) => assert!(allowed > 0),
            }
            fixture.journal = serde_json::from_slice(&disk.borrow())?;
            if placeholders && let Some(pending) = &fixture.journal.relocation {
                let private = pending
                    .private
                    .as_ref()
                    .map(|private| private.path(&fixture.to, &fixture.from));
                for path in private
                    .filter(|_| pending.rename_to_private && src.exists())
                    .into_iter()
                    .chain([dst.clone()])
                {
                    if !path.exists() {
                        std::fs::write(path, b"")?;
                    }
                }
            }
            let resumed = run(&mut fixture, true, &|_| Ok(()));
            assert!(
                resumed.is_ok(),
                "copy={force_copy} placeholders={placeholders} saves={allowed}: {resumed:?}"
            );
            assert_eq!(std::fs::read(&dst)?, b"a.bin");
            assert!(!src.exists());
        }
    }
    Ok(())
}

#[cfg(not(windows))]
#[test]
fn an_empty_storage_anchor_is_registered_again() -> std::io::Result<()> {
    let root = tempfile::tempdir()?;
    let anchor = root.path().join("anchor");
    std::fs::write(&anchor, b"")?;
    let token =
        crate::bt_downloader::flat_paths::register_flat_storage_anchor(root.path(), &anchor)?;
    assert_eq!(std::fs::read(&anchor)?, token);
    Ok(())
}

#[test]
fn flat_move_renames_without_copy_and_recovers_around_a_collision() {
    let mut fixture = FlatMoveFixture::new(&["a.bin"]);
    let src = fixture.from.join("a.bin");
    let dst = fixture.to.join("a.bin");
    let source = crate::bt_downloader::flat_paths::FlatFileStamp::read(&src)
        .unwrap()
        .unwrap();
    let saved = std::cell::RefCell::new(Vec::new());
    let result = fixture.journal.relocate(
        "a.bin",
        &fixture.from,
        &fixture.to,
        false,
        &|paths| {
            let private = paths.relocation.as_ref().unwrap().private.as_ref().unwrap();
            if let Some(ready) = &private.ready {
                // Stop before publication is armed on disk. This is the
                // original file under a private name, not a second copy.
                assert!(source.same_file(ready));
                assert!(!src.exists());
                return Err(std::io::Error::other(
                    "interrupted after parking the source",
                ));
            }
            *saved.borrow_mut() = serde_json::to_vec(paths).unwrap();
            Ok(())
        },
        false,
    );
    assert!(result.is_err());
    assert!(!src.exists());
    assert!(!dst.exists());
    fixture.journal = serde_json::from_slice(&saved.into_inner()).unwrap();
    std::fs::write(&dst, b"foreign").unwrap();
    assert!(matches!(
        fixture.run(true, &|_| Ok(())),
        Err(crate::bt_move::MoveError::Split(_))
    ));
    assert_eq!(std::fs::read(&dst).unwrap(), b"foreign");
    std::fs::remove_file(&dst).unwrap();
    assert_eq!(fixture.run(true, &|_| Ok(())), Ok(0));
    assert_eq!(std::fs::read(&dst).unwrap(), b"a.bin");
    assert!(!src.exists());
    // NTFS can reuse the deleted collision's creation time on rename.
    // The volume and file IDs, unlike the full stamp, still prove no copy.
    let destination = crate::bt_downloader::flat_paths::FlatFileStamp::read(&dst)
        .unwrap()
        .unwrap();
    assert_eq!(source.identity, destination.identity);
    assert!(fixture.journal.owns_move_source("a.bin", &dst));
}

#[test]
fn resumed_flat_move_recovers_parked_file_after_transient_ids_change() {
    let mut fixture = FlatMoveFixture::new(&["a.bin"]);
    let src = fixture.from.join("a.bin");
    let dst = fixture.to.join("a.bin");
    let saved = std::cell::RefCell::new(Vec::new());
    let result = fixture.journal.relocate(
        "a.bin",
        &fixture.from,
        &fixture.to,
        false,
        &|paths| {
            let pending = paths.relocation.as_ref().unwrap();
            if pending.private.as_ref().unwrap().ready.is_some() {
                return Err(std::io::Error::other("interrupted after parking"));
            }
            *saved.borrow_mut() = serde_json::to_vec(paths).unwrap();
            Ok(())
        },
        false,
    );
    assert!(result.is_err());
    assert!(!src.exists());
    assert!(!dst.exists());
    fixture.journal = serde_json::from_slice(&saved.into_inner()).unwrap();
    let pending = fixture.journal.relocation.as_mut().unwrap();
    let markers = pending.markers(&fixture.from, &fixture.to).unwrap();
    let parked = pending
        .private
        .as_ref()
        .unwrap()
        .path(&fixture.to, &fixture.from);
    let directories = pending.directories.as_mut().unwrap();
    for identity in [
        &mut directories.source.identity,
        &mut directories.destination.identity,
        &mut pending.source.identity,
    ] {
        // exFAT can assign both a new dev and a new ino on remount.
        identity.0 ^= 1;
        identity.1 ^= 1;
    }

    let detached = fixture.to.with_file_name("detached");
    std::fs::rename(&fixture.to, &detached).unwrap();
    std::fs::create_dir(&fixture.to).unwrap();
    // A matching private name and payload alone do not identify a mount.
    std::fs::write(&parked, b"a.bin").unwrap();
    assert!(matches!(
        fixture.run(true, &|_| panic!(
            "replacement must not advance the journal"
        )),
        Err(crate::bt_move::MoveError::Split(_))
    ));
    assert_eq!(std::fs::read(&parked).unwrap(), b"a.bin");
    assert!(!dst.exists());
    std::fs::remove_dir_all(&fixture.to).unwrap();
    std::fs::rename(&detached, &fixture.to).unwrap();

    // Even on the original mount, a matching filename, size and
    // timestamps cannot replace an identity check.
    std::fs::write(&parked, b"other").unwrap();
    fixture.journal.relocation.as_mut().unwrap().source.modified =
        crate::bt_downloader::flat_paths::FlatFileStamp::read(&parked)
            .unwrap()
            .unwrap()
            .modified;
    assert!(matches!(
        fixture.run(true, &|_| panic!(
            "different payload must not advance the journal"
        )),
        Err(crate::bt_move::MoveError::Split(_))
    ));
    assert_eq!(std::fs::read(&parked).unwrap(), b"other");
    assert!(!dst.exists());

    std::fs::write(&parked, b"a.bin").unwrap();
    fixture.journal.relocation.as_mut().unwrap().source.modified =
        crate::bt_downloader::flat_paths::FlatFileStamp::read(&parked)
            .unwrap()
            .unwrap()
            .modified;

    assert_eq!(fixture.run(true, &|_| Ok(())), Ok(0));
    assert_eq!(std::fs::read(&dst).unwrap(), b"a.bin");
    assert!(fixture.journal.owns_move_source("a.bin", &dst));
    assert!(!parked.exists());
    assert!(markers.iter().all(|marker| !marker.exists()));
}

#[test]
fn resumed_flat_move_recovers_copied_identity_after_source_removal() {
    let mut fixture = FlatMoveFixture::new(&["a.bin", "b.bin"]);
    let saved = std::cell::RefCell::new(Vec::new());
    let source_id = fixture.journal.published_files["a.bin"].identity;
    // Leave only the pre-settlement journal after the source name is gone.
    let result = fixture.run(false, &|journal| {
        if matches!(
            journal
                .relocation
                .as_ref()
                .and_then(|pending| pending.proof.as_ref())
                .map(|proof| &proof.phase),
            Some(crate::bt_downloader::flat_paths::FlatMovePhase::Settled { .. }),
        ) {
            return Err(std::io::Error::other("interrupted before confirmation"));
        }
        *saved.borrow_mut() = serde_json::to_vec(journal).unwrap();
        Ok(())
    });
    assert!(matches!(result, Err(crate::bt_move::MoveError::Split(_))));
    assert!(!fixture.from.join("a.bin").exists());
    assert!(fixture.from.join("b.bin").exists());
    let saved = saved.into_inner();
    fixture.journal = serde_json::from_slice(&saved).unwrap();
    // Simulate a remount that changes the destination's directory and file IDs.
    let pending = fixture.journal.relocation.as_mut().unwrap();
    pending.directories.as_mut().unwrap().destination.identity.1 ^= 1;
    pending
        .private
        .as_mut()
        .unwrap()
        .ready
        .as_mut()
        .unwrap()
        .identity
        .1 ^= 1;
    if fixture.uses_local_ntfs() {
        // NTFS retains file IDs. A different ID on the same volume is
        // not proof of publication, even with matching contents.
        assert!(matches!(
            fixture.run(true, &|_| panic!(
                "unverified destination must not advance the journal"
            )),
            Err(crate::bt_move::MoveError::Split(_))
        ));
        assert_eq!(std::fs::read(fixture.to.join("a.bin")).unwrap(), b"a.bin");
        assert!(fixture.from.join("b.bin").exists());
        fixture.journal = serde_json::from_slice(&saved).unwrap();
    }
    assert_eq!(fixture.run(true, &|_| Ok(())), Ok(1));
    let moved = fixture.to.join("a.bin");
    assert_eq!(std::fs::read(&moved).unwrap(), b"a.bin");
    assert_ne!(fixture.journal.published_files["a.bin"].identity, source_id);
    assert!(fixture.journal.owns_move_source("a.bin", &moved));
    assert!(
        fixture
            .journal
            .owns_move_source("b.bin", &fixture.to.join("b.bin"))
    );
}

#[cfg(windows)]
#[test]
fn flat_delete_ntfs_requires_armed_and_settled_output_retirement() {
    use crate::bt_downloader::flat_paths::FlatCompletionPaths;
    use crate::bt_downloader::flat_paths::FlatDeletionDisposition;
    use crate::bt_downloader::flat_paths::FlatFileStamp;

    for fail_after_park in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        crate::bt_durability::require_local_ntfs(dir).unwrap();
        let stage = dir.join("stage");
        let public = dir.join("output.bin");
        std::fs::write(&public, b"torrent payload").unwrap();
        let mut paths: FlatCompletionPaths =
            serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
        paths.published_files.insert(
            "output.bin".into(),
            FlatFileStamp::read(&public).unwrap().unwrap(),
        );
        let files = || FlatDeletionDisposition::Files(["output.bin".into()].into());
        let mut armed = String::new();
        let mut tombstone = super::super::PathBuf::new();
        let result = paths.delete_flat_files(dir, &stage, files(), |paths| {
            let pending = paths.output_retirement.as_ref().unwrap();
            tombstone = pending.tombstone(dir);
            if pending.settled {
                assert!(!public.exists());
                assert_eq!(std::fs::read(&tombstone)?, b"torrent payload");
            } else {
                assert_eq!(std::fs::read(&public)?, b"torrent payload");
                assert!(!tombstone.exists());
                if fail_after_park {
                    armed = paths.encode().unwrap();
                    return Ok(());
                }
            }
            Err(std::io::ErrorKind::Interrupted.into())
        });
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::Interrupted);
        if !fail_after_park {
            assert_eq!(std::fs::read(&public).unwrap(), b"torrent payload");
            assert!(!tombstone.exists());
            continue;
        }
        assert!(!public.exists());
        assert_eq!(std::fs::read(&tombstone).unwrap(), b"torrent payload");

        // A foreign occupant cannot be displaced to reassert retirement.
        std::fs::write(&public, b"foreign").unwrap();
        let load_armed = || serde_json::from_str::<FlatCompletionPaths>(&armed).unwrap();
        assert!(
            load_armed()
                .delete_flat_files(dir, &stage, files(), |_| unreachable!())
                .is_err()
        );
        assert_eq!(std::fs::read(&public).unwrap(), b"foreign");
        assert_eq!(std::fs::read(&tombstone).unwrap(), b"torrent payload");
        std::fs::remove_file(&public).unwrap();

        let mut settled = String::new();
        let result = load_armed().delete_flat_files(dir, &stage, files(), |paths| {
            assert!(paths.output_retirement.as_ref().unwrap().settled);
            assert!(!public.exists());
            assert_eq!(std::fs::read(&tombstone)?, b"torrent payload");
            settled = paths.encode().unwrap();
            Err(std::io::ErrorKind::Interrupted.into())
        });
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::Interrupted);
        std::fs::write(&public, b"new foreign output").unwrap();
        let retry: FlatCompletionPaths = serde_json::from_str(&settled).unwrap();
        retry
            .delete_flat_files(
                dir,
                &stage,
                FlatDeletionDisposition::KeepOutputs,
                |_| Ok(()),
            )
            .unwrap();
        assert_eq!(std::fs::read(&public).unwrap(), b"new foreign output");
        assert!(!tombstone.exists());
    }
}

#[cfg(windows)]
#[test]
fn flat_completion_windows_does_not_park_or_publish_without_saved_proof() {
    use std::cell::Cell;

    for failed_save in [1, 2] {
        let root = tempfile::tempdir().unwrap();
        let stage = root.path().join("stage");
        std::fs::create_dir(&stage).unwrap();
        crate::bt_durability::require_local_ntfs(&stage).unwrap();
        let item = crate::bt_downloader::completion::CompletionMove {
            src: stage.join("test.bin"),
            dst: root.path().join("test.bin"),
            expected_len: 7,
        };
        std::fs::write(&item.src, b"payload").unwrap();
        let mut paths: crate::bt_downloader::flat_paths::FlatCompletionPaths =
            serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
        paths
            .plan_publications(std::slice::from_ref(&item))
            .unwrap();
        let writes = Cell::new(0);
        let err = crate::bt_downloader::flat_paths::publish_flat_completion_item(
            &item,
            &mut paths,
            None,
            false,
            &|p| {
                writes.set(writes.get() + 1);
                let pending = &p.private_publications["test.bin"];
                assert!(!item.dst.exists());
                if writes.get() == 1 {
                    assert_eq!(std::fs::read(&item.src)?, b"payload");
                    assert!(!pending.path(root.path(), &stage).exists());
                }
                if writes.get() >= failed_save {
                    return Err(std::io::ErrorKind::PermissionDenied.into());
                }
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
        assert!(!item.dst.exists());
        let parked = paths.private_publications["test.bin"].path(root.path(), &stage);
        if failed_save == 1 {
            assert_eq!(std::fs::read(&item.src).unwrap(), b"payload");
            assert!(!parked.exists());
        } else {
            assert!(!item.src.exists());
            assert_eq!(std::fs::read(&parked).unwrap(), b"payload");
        }
    }
}

#[cfg(windows)]
#[test]
fn flat_move_windows_rebinds_preparing_and_retires_absent_marker_without_volume_flush() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path();
    crate::bt_durability::require_local_ntfs(dir).unwrap();
    let directory = crate::bt_downloader::flat_paths::FlatMoveDir::read(dir).unwrap();
    let token = *uuid::Uuid::new_v4().as_bytes();
    let path = crate::bt_downloader::flat_paths::flat_move_marker(dir, &token, "from");
    std::fs::create_dir(&path).unwrap();
    let original = crate::bt_downloader::flat_paths::FlatMoveDir::read(&path)
        .unwrap()
        .identity;

    crate::bt_downloader::flat_paths::create_flat_move_marker(dir, &path).unwrap();
    assert_eq!(
        crate::bt_downloader::flat_paths::FlatMoveDir::read(&path)
            .unwrap()
            .identity,
        original
    );
    directory.clean_marker(dir, &token, "from").unwrap();
    assert!(!path.exists());
    directory.clean_marker(dir, &token, "from").unwrap();
    assert!(!path.exists());

    std::fs::write(&path, b"foreign").unwrap();
    assert!(directory.clean_marker(dir, &token, "from").is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"foreign");
}

#[cfg(windows)]
#[test]
fn flat_torrent_publication_does_not_record_identical_ntfs_replacement() {
    let root = tempfile::tempdir().unwrap();
    let stage_dir = root.path().join("stage");
    std::fs::create_dir(&stage_dir).unwrap();
    crate::bt_durability::require_local_ntfs(root.path()).unwrap();
    let item = crate::bt_downloader::completion::CompletionMove {
        src: stage_dir.join("file.bin"),
        dst: root.path().join("file.bin"),
        expected_len: 7,
    };
    let mut paths: crate::bt_downloader::flat_paths::FlatCompletionPaths =
        serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
    let private = crate::bt_downloader::flat_paths::prepare_private_publication(
        &item,
        &mut paths,
        "file.bin",
        None,
        &|_| Ok(()),
    )
    .unwrap();
    std::fs::write(&private, b"payload").unwrap();
    crate::bt_downloader::flat_paths::finish_private_publication(
        &item,
        &mut paths,
        "file.bin",
        &private,
        false,
        &|_| Ok(()),
    )
    .unwrap();
    // Keep the original inode alive and replace the public name with a
    // different file. Model equal metadata without relying on timer precision.
    std::fs::rename(&item.dst, root.path().join("original")).unwrap();
    std::fs::write(&item.dst, b"payload").unwrap();
    let foreign = crate::bt_downloader::flat_paths::FlatFileStamp::read(&item.dst)
        .unwrap()
        .unwrap();
    let ready = paths
        .private_publications
        .get_mut("file.bin")
        .unwrap()
        .ready
        .as_mut()
        .unwrap();
    assert_ne!(ready.identity, foreign.identity);
    ready.created = foreign.created;
    ready.modified = foreign.modified;

    assert_eq!(
        paths.record_published(&item).unwrap_err().kind(),
        std::io::ErrorKind::InvalidData
    );
    assert!(!paths.owns_move_source("file.bin", &item.dst));
    assert_eq!(std::fs::read(&item.dst).unwrap(), b"payload");
}

#[cfg(windows)]
#[test]
fn flat_torrent_publication_accepts_windows_long_paths() {
    use std::collections::HashMap;
    use std::os::windows::ffi::OsStrExt;

    let root = tempfile::tempdir().unwrap();
    let segment = "long".repeat(24);
    let save = root.path().join(&segment).join(&segment).join(&segment);
    let stage = save.join(".stage");
    std::fs::create_dir_all(&stage).unwrap();
    let make_move = |name: &str| {
        let src = stage.join(name);
        let dst = save.join(name);
        assert!(dst.as_os_str().encode_wide().count() > 260);
        std::fs::write(&src, b"payload").unwrap();
        crate::bt_downloader::completion::CompletionMove {
            src,
            dst,
            expected_len: 7,
        }
    };
    let direct = make_move("direct");
    let copied = make_move("copied");
    let mut journal = crate::bt_downloader::flat_paths::FlatCompletionPaths {
        info_hash: "fixture".into(),
        names: HashMap::new(),
        published_files: HashMap::new(),
        publishing: HashMap::new(),
        direct_storage: None,
        private_publications: HashMap::new(),
        relocation: None,
        move_batch: None,
        stage_purge: None,
        output_retirement: None,
        rejected: HashSet::new(),
    };
    journal
        .plan_publications(std::slice::from_ref(&direct))
        .unwrap();
    assert_eq!(
        crate::bt_downloader::flat_paths::publish_flat_completion_item(
            &direct,
            &mut journal,
            None,
            false,
            &|_| Ok(())
        )
        .unwrap(),
        crate::bt_downloader::completion::CompletionMoveOutcome::Moved
    );
    crate::bt_downloader::flat_paths::copy_flat_completion_item(
        &copied,
        &mut journal,
        "copied",
        false,
        &|_| Ok(()),
    )
    .unwrap();
    assert!(!direct.src.exists());
    assert_eq!(std::fs::read(&direct.dst).unwrap(), b"payload");
    assert_eq!(std::fs::read(&copied.dst).unwrap(), b"payload");
}

#[tokio::test]
async fn bt_completion_leases_protect_claim_and_allow_unrelated_publication() {
    let root = unique_test_dir("fresh_completion_claim");
    let stage = root.join(".stage");
    let outputs = ["output.bin", "second.bin"];
    std::fs::create_dir_all(&stage).unwrap();
    for name in outputs {
        std::fs::write(stage.join(name), b"payload").unwrap();
    }
    let db = crate::db::Db::connect("sqlite::memory:").await.unwrap();
    let selected = outputs.map(
        |name| crate::bt_downloader::completion::CompletionFileSpec {
            relative_path: name.into(),
            len: 7,
        },
    );
    let plan = crate::bt_downloader::completion::plan_completion_outputs(
        &db,
        crate::bt_downloader::completion::CompletionLayoutInput {
            save_dir: &root,
            stage_dir: &stage,
            selected_files: &selected,
            all_selected: false,
            is_multi_file_torrent: true,
            custom_name: "",
            torrent_root_name: "output.bin",
            reuse_top: None,
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &HashSet::new(),
        },
    )
    .await
    .unwrap()
    .unwrap();

    // A no-replace move briefly owns an empty claim at its final path.
    for name in outputs {
        std::fs::File::create_new(root.join(name)).unwrap();
    }
    let incoming = root.join("other.part");
    std::fs::write(&incoming, b"other download").unwrap();
    let policy = crate::file_exists::OverwritePolicy::Any;
    let avoid = HashSet::new();
    for name in outputs {
        assert!(matches!(
            crate::downloader::claim_final_name(&db, &incoming, &root, name, &policy, &avoid)
                .await,
            Err(crate::error::DownloadError::Io(error))
                if error.kind() == std::io::ErrorKind::WouldBlock
        ));
    }
    let chosen = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        crate::downloader::claim_final_name(&db, &incoming, &root, "other.bin", &policy, &avoid),
    )
    .await
    .expect("unrelated publisher must not wait for BT completion")
    .unwrap();
    assert_eq!(std::fs::read(root.join(chosen)).unwrap(), b"other download");
    for name in outputs {
        std::fs::rename(stage.join(name), root.join(name)).unwrap();
    }
    drop(plan);
    std::fs::remove_dir_all(root).unwrap();
}
