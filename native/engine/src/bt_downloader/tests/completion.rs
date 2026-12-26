//! 完成布局与暂存搬移。

use super::*;

#[test]
fn urlencoding_decode_incomplete_percent_tail_keeps_literal() {
    // A trailing incomplete `%` followed by literal multi-byte must not
    // panic and must not mangle the literal sequence.
    assert_eq!(
        crate::bt_downloader::magnet::urlencoding_decode("ab%中"),
        "ab%中"
    );
}

#[test]
fn flat_retry_rechecks_the_version_before_retiring_staging() {
    let root = tempfile::tempdir().unwrap();
    let item = crate::bt_downloader::completion::CompletionMove {
        src: root.path().join("stage"),
        dst: root.path().join("published"),
        expected_len: 4,
    };
    std::fs::write(&item.src, b"good").unwrap();
    std::fs::write(&item.dst, b"good").unwrap();
    let mut paths: crate::bt_downloader::flat_paths::FlatCompletionPaths =
        serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
    paths.published_files.insert(
        "published".into(),
        crate::bt_downloader::flat_paths::FlatFileStamp::read(&item.dst)
            .unwrap()
            .unwrap(),
    );
    let verified = paths.verification_stamp(&item).unwrap();
    std::fs::write(&item.dst, b"edit").unwrap();
    std::fs::File::options()
        .write(true)
        .open(&item.dst)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_000))
        .unwrap();
    assert!(
        crate::bt_downloader::flat_paths::publish_flat_completion_item(
            &item,
            &mut paths,
            Some(&verified),
            true,
            &|_| Ok(())
        )
        .is_err()
    );
    assert_eq!(std::fs::read(item.src).unwrap(), b"good");
}

/// 落盘后被强杀：只搬回能确认属于本任务的扁平文件，同名同长的外来文件不动。
#[tokio::test]
async fn an_unfinished_flat_completion_takes_back_only_its_own_files()
-> Result<(), Box<dyn std::error::Error>> {
    use crate::bt_downloader::flat_paths::{FlatCompletionPaths, FlatFileStamp};
    use crate::bt_partfile::{PartsFileMeta, SidecarWriteRequest, write_sidecar};

    let root = tempfile::tempdir()?;
    let (save, stage) = (root.path().join("save"), root.path().join("save/.stage"));
    std::fs::create_dir_all(&stage)?;
    let sidecar = root.path().join("task.parts");
    let file = |name: &str, index: u32| PartsFileMeta {
        relative_path: std::path::Path::new("sub").join(name),
        original_path: std::path::Path::new("sub").join(name),
        len: 4,
        offset_in_torrent: u64::from(index) * 4,
        piece_range: index..index + 1,
        padding: false,
    };
    write_sidecar(&SidecarWriteRequest {
        sidecar_path: sidecar.clone(),
        info_hash_hex: "abcd".into(),
        piece_length: 4,
        total_length: 12,
        files: ["own.bin", "foreign.bin", "dropped.bin"]
            .iter()
            .zip(0..)
            .map(|(name, index)| file(name, index))
            .collect(),
        selected: ["own.bin", "foreign.bin", "dropped.bin"]
            .iter()
            .enumerate()
            .map(|(id, name)| (id, save.join(name)))
            .collect(),
        save_dir: save.clone(),
        stage_dir: stage.clone(),
    })?;
    std::fs::write(save.join("own.bin"), b"mine")?;
    std::fs::write(save.join("foreign.bin"), b"user")?;
    std::fs::write(save.join("dropped.bin"), b"keep")?;
    let mut journal: FlatCompletionPaths =
        serde_json::from_str(r#"{"info_hash":"abcd","names":{}}"#)?;
    for name in ["own.bin", "dropped.bin"] {
        let stamp = FlatFileStamp::read(&save.join(name))?.ok_or("stamp")?;
        journal.published_files.insert(name.into(), stamp);
    }

    let db = super::super::Db::connect("sqlite::memory:").await?;
    let dir = save.to_string_lossy();
    db.insert_task(
        "t",
        "magnet:?xt=urn:btih:abcd",
        "own.bin",
        &dir,
        0,
        0,
        "",
        "",
        "",
        0,
    )
    .await?;
    // 强杀之后：第三个文件被取消勾选，第一个在文件列表里改了名。
    db.save_bt_selected_files("t", &[0, 1], false).await?;
    db.set_task_bt_file_renames("t", r#"{"0":"sub/renamed.bin"}"#)
        .await?;
    journal.save(&db, "t").await?;
    let restore = |hash: &'static str| {
        crate::bt_downloader::completion::restore_unfinished_completion(
            &db,
            "t",
            (&save, &stage),
            sidecar.clone(),
            hash,
            None,
        )
    };
    assert_eq!(restore("abcd").await?, 0, "no completion was in progress");
    db.set_config("bt_completion_top_t", "own.bin").await?;
    assert_eq!(restore("ffff").await?, 0, "another torrent");
    assert_eq!(restore("ABCD").await?, 1);
    assert_eq!(std::fs::read(stage.join("sub/renamed.bin"))?, b"mine");
    assert_eq!(std::fs::read(save.join("dropped.bin"))?, b"keep");
    assert!(!save.join("own.bin").exists());
    assert_eq!(std::fs::read(save.join("foreign.bin"))?, b"user");
    assert_eq!(restore("abcd").await?, 0);
    Ok(())
}

#[test]
fn flat_bt_completion_retry_keeps_the_exact_prior_destination() {
    use std::path::PathBuf;

    let save = unique_test_dir("flat_retry_path");
    let stage = save.join(".stage");
    std::fs::create_dir_all(&stage).unwrap();
    std::fs::write(save.join("a.bin"), b"other download").unwrap();
    std::fs::write(stage.join("a.bin"), b"already moved").unwrap();
    std::fs::write(stage.join("b.bin"), b"still staged").unwrap();
    let selected = completion_files_with_len(&[("a.bin", 13), ("b.bin", 12)]);
    let mut paths = crate::bt_downloader::flat_paths::FlatCompletionPaths {
        info_hash: "fixture".into(),
        names: [
            (PathBuf::from("a.bin"), "a (3).bin".to_owned()),
            (PathBuf::from("b.bin"), "b.bin".to_owned()),
        ]
        .into(),
        published_files: Default::default(),
        publishing: std::collections::HashMap::new(),
        direct_storage: None,
        private_publications: Default::default(),
        relocation: None,
        move_batch: None,
        stage_purge: None,
        output_retirement: None,
        rejected: Default::default(),
    };
    let mut record = serde_json::to_value(&paths).unwrap();
    record["published"] = serde_json::json!(["a.bin"]);
    let legacy_paths: crate::bt_downloader::flat_paths::FlatCompletionPaths =
        serde_json::from_value(record).unwrap();
    assert_eq!(
        legacy_paths.moved_names(&save).unwrap(),
        Vec::<String>::new(),
        "legacy published basenames confer no ownership"
    );

    let published = save.join("a (3).bin");
    let item = crate::bt_downloader::completion::CompletionMove {
        src: stage.join("a.bin"),
        dst: published.clone(),
        expected_len: 13,
    };
    paths
        .plan_publications(std::slice::from_ref(&item))
        .unwrap();
    assert_eq!(
        crate::bt_downloader::flat_paths::publish_flat_completion_item(
            &item,
            &mut paths,
            None,
            false,
            &|_| Ok(())
        )
        .unwrap(),
        crate::bt_downloader::completion::CompletionMoveOutcome::Moved
    );
    paths.record_published(&item).unwrap();
    let blocked = save.join("b.bin");
    std::fs::write(&blocked, b"blocks overwrite").unwrap();
    assert!(
        crate::bt_downloader::completion::move_completion_item(
            &stage.join("b.bin"),
            &blocked,
            12,
            false,
            false,
            false,
        )
        .is_err()
    );
    // The user can rename a staged file after the publish failure. Its
    // absence must not cause Move storage to pick up the unrelated file.
    std::fs::rename(stage.join("b.bin"), stage.join("renamed.bin")).unwrap();
    let record = serde_json::to_string(&paths).unwrap();
    let paths: crate::bt_downloader::flat_paths::FlatCompletionPaths =
        serde_json::from_str(&record).unwrap();
    assert_eq!(paths.moved_names(&save).unwrap(), ["a (3).bin"]);

    std::fs::remove_file(blocked).unwrap();
    std::fs::rename(stage.join("renamed.bin"), stage.join("b.bin")).unwrap();
    let paths: crate::bt_downloader::flat_paths::FlatCompletionPaths =
        serde_json::from_str(&record).unwrap();
    let claimed = HashSet::new();
    let reuse_flat = paths.retry_paths(&selected, &save, &stage, &claimed);
    let layout = crate::bt_downloader::completion::compute_completion_layout(
        crate::bt_downloader::completion::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &selected,
            torrent_root_name: "unused",
            all_selected: false,
            is_multi_file_torrent: true,
            custom_name: "",
            reuse_top: Some("a (3).bin"),
            reuse_flat: Some(&reuse_flat),
            allow_overwrite: false,
            claimed: &claimed,
        },
    )
    .unwrap()
    .unwrap();
    assert_eq!(layout.moves[0].dst, save.join("a (3).bin"));
    assert_eq!(layout.moves[1].dst, save.join("b.bin"));
    std::fs::remove_dir_all(save).unwrap();
}

#[cfg(windows)]
#[tokio::test]
async fn flat_completion_windows_replays_owned_tunneled_name_not_foreign_copy() {
    for interrupted_while_parked in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let save_dir = root.path();
        let task_id = "windows-tunneled-publication";
        let stage_dir = super::super::bt_stage_dir(save_dir.to_str().unwrap(), task_id);
        std::fs::create_dir(&stage_dir).unwrap();
        let item = crate::bt_downloader::completion::CompletionMove {
            src: stage_dir.join("file.bin"),
            dst: save_dir.join("file.bin"),
            expected_len: 7,
        };
        std::fs::write(&item.src, b"payload").unwrap();
        let mut journal: crate::bt_downloader::flat_paths::FlatCompletionPaths =
            serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
        let private = crate::bt_downloader::flat_paths::prepare_private_publication(
            &item,
            &mut journal,
            "file.bin",
            Some("file.bin".into()),
            &|_| Ok(()),
        )
        .unwrap();
        crate::bt_downloader::flat_paths::publish_flat_path(&item.src, &private, false).unwrap();
        // Reuse a recently deleted final name. The foreground path must
        // record the actual file stamp, regardless of tunneling policy.
        std::fs::write(&item.dst, b"old file").unwrap();
        std::fs::remove_file(&item.dst).unwrap();
        let armed = std::cell::RefCell::new(Vec::new());
        crate::bt_downloader::flat_paths::finish_private_publication(
            &item,
            &mut journal,
            "file.bin",
            &private,
            false,
            &|p| {
                *armed.borrow_mut() = serde_json::to_vec(p).unwrap();
                Ok(())
            },
        )
        .unwrap();
        journal.record_published(&item).unwrap();
        assert!(journal.owns_move_source("file.bin", &item.dst));

        let armed = armed.into_inner();
        let mut state: crate::bt_downloader::flat_paths::FlatCompletionPaths =
            serde_json::from_slice(&armed).unwrap();
        if !interrupted_while_parked {
            let retained = save_dir.join("retained.bin");
            std::fs::rename(&item.dst, &retained).unwrap();
            std::fs::copy(&retained, &item.dst).unwrap();
            let foreign = crate::bt_downloader::flat_paths::FlatFileStamp::read(&item.dst)
                .unwrap()
                .unwrap();
            let mut unowned: crate::bt_downloader::flat_paths::FlatCompletionPaths =
                serde_json::from_slice(&armed).unwrap();
            let ready = unowned
                .private_publications
                .get_mut("file.bin")
                .unwrap()
                .ready
                .as_mut()
                .unwrap();
            ready.created = foreign.created;
            ready.modified = foreign.modified;
            assert!(
                unowned
                    .replay_windows_publications(save_dir, &stage_dir)
                    .is_err()
            );
            assert!(
                foreign.same_file(
                    &crate::bt_downloader::flat_paths::FlatFileStamp::read(&item.dst)
                        .unwrap()
                        .unwrap()
                )
            );
            std::fs::remove_file(&item.dst).unwrap();
            std::fs::rename(retained, &item.dst).unwrap();
        } else {
            crate::bt_downloader::flat_paths::publish_flat_path(&item.dst, &private, false)
                .unwrap();
        }
        // Model a changed creation time independent of the Windows host's
        // tunneling cache settings. ID and content still prove the file.
        let current =
            crate::bt_downloader::flat_paths::FlatFileStamp::read(if interrupted_while_parked {
                &private
            } else {
                &item.dst
            })
            .unwrap()
            .unwrap();
        let ready = state
            .private_publications
            .get_mut("file.bin")
            .unwrap()
            .ready
            .as_mut()
            .unwrap();
        ready.created = current.created.is_none().then_some(std::time::UNIX_EPOCH);
        let partial = crate::bt_downloader::flat_paths::prepare_private_publication(
            &crate::bt_downloader::completion::CompletionMove {
                src: stage_dir.join("partial.bin"),
                dst: save_dir.join("partial.bin"),
                expected_len: 7,
            },
            &mut state,
            "partial.bin",
            None,
            &|_| Ok(()),
        )
        .unwrap()
        .with_extension("copying");
        std::fs::write(&partial, b"part").unwrap();
        let db = super::super::Db::connect("sqlite::memory:").await.unwrap();
        state.save(&db, task_id).await.unwrap();
        crate::bt_downloader::flat_paths::recover_flat_completion(
            &db,
            task_id,
            save_dir.to_str().unwrap(),
        )
        .await
        .unwrap();
        let reloaded = crate::bt_downloader::flat_paths::FlatCompletionPaths::load(&db, task_id)
            .await
            .unwrap()
            .unwrap();
        assert!(reloaded.owns_move_source("file.bin", &item.dst));
        assert!(reloaded.private_publications.is_empty());
        assert_eq!(std::fs::read(&item.dst).unwrap(), b"payload");
        assert!(!private.exists() && !item.src.exists());
        assert!(!partial.exists());
    }
}

/// 只在 Windows 上非法的种子原名：发布途中被杀后仍要认出已发布的文件，任务才能继续。
#[cfg(not(windows))]
#[tokio::test]
async fn interrupted_publication_recovers_names_only_windows_forbids()
-> Result<(), Box<dyn std::error::Error>> {
    let root = tempfile::tempdir()?;
    let save_dir = root.path();
    let save = save_dir.to_str().ok_or("save dir")?;
    let task_id = "colon-name";
    let stage_dir = super::super::bt_stage_dir(save, task_id);
    std::fs::create_dir(&stage_dir)?;
    let name = "Movie: What?.mkv";
    let item = crate::bt_downloader::completion::CompletionMove {
        src: stage_dir.join(name),
        dst: save_dir.join(name),
        expected_len: 7,
    };
    std::fs::write(&item.src, b"payload")?;
    let mut journal: crate::bt_downloader::flat_paths::FlatCompletionPaths =
        serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#)?;
    journal.plan_publications(std::slice::from_ref(&item))?;
    let db = super::super::Db::connect("sqlite::memory:").await?;
    journal.save(&db, task_id).await?;
    std::fs::rename(&item.src, &item.dst)?;

    crate::bt_downloader::flat_paths::recover_flat_completion(&db, task_id, save).await?;
    let recovered = crate::bt_downloader::flat_paths::FlatCompletionPaths::load(&db, task_id)
        .await?
        .ok_or("journal")?;
    assert_eq!(recovered.moved_names(save_dir)?, [name]);
    Ok(())
}

#[cfg(windows)]
#[tokio::test]
async fn flat_completion_windows_restores_armed_cross_volume_source() {
    use std::io::{Error, ErrorKind};
    use windows_sys::Win32::Foundation::ERROR_NOT_SAME_DEVICE;

    for foreign in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let save_dir = root.path();
        let task_id = "windows-cross-volume-staged";
        let stage_dir = super::super::bt_stage_dir(save_dir.to_str().unwrap(), task_id);
        std::fs::create_dir(&stage_dir).unwrap();
        let item = crate::bt_downloader::completion::CompletionMove {
            src: stage_dir.join("file.bin"),
            dst: save_dir.join("file.bin"),
            expected_len: 7,
        };
        std::fs::write(&item.src, b"payload").unwrap();
        let original = crate::bt_downloader::flat_paths::FlatFileStamp::read(&item.src)
            .unwrap()
            .unwrap();
        let mut journal: crate::bt_downloader::flat_paths::FlatCompletionPaths =
            serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
        let private = crate::bt_downloader::flat_paths::prepare_private_publication(
            &item,
            &mut journal,
            "file.bin",
            Some("file.bin".into()),
            &|_| Ok(()),
        )
        .unwrap();
        crate::bt_downloader::flat_paths::publish_flat_path(&item.src, &private, false).unwrap();
        journal
            .private_publications
            .get_mut("file.bin")
            .unwrap()
            .ready = crate::bt_downloader::flat_paths::FlatFileStamp::read(&private).unwrap();
        let db = super::super::Db::connect("sqlite::memory:").await.unwrap();
        journal.save(&db, task_id).await.unwrap();

        if foreign {
            std::fs::write(&item.dst, b"foreign final file").unwrap();
        } else {
            let error = journal
                .replay_windows_publications_with_rename(save_dir, &stage_dir, |_, _, _| {
                    Err(ErrorKind::PermissionDenied.into())
                })
                .unwrap_err();
            assert_eq!(error.kind(), ErrorKind::PermissionDenied);
            assert_eq!(std::fs::read(&private).unwrap(), b"payload");
            assert!(!item.src.exists() && !item.dst.exists());

            // A reported cross-device error is not a decline if the
            // handle actually moved. Keep the armed record for retry.
            assert!(
                journal
                    .replay_windows_publications_with_rename(
                        save_dir,
                        &stage_dir,
                        |file, dst, replace| {
                            crate::bt_durability::rename_open_file(file, dst, replace)?;
                            Err(Error::from_raw_os_error(ERROR_NOT_SAME_DEVICE as i32))
                        },
                    )
                    .is_err()
            );
            assert!(journal.private_publications["file.bin"].ready.is_some());
            assert_eq!(std::fs::read(&item.dst).unwrap(), b"payload");
            assert!(!private.exists() && !item.src.exists());
            crate::bt_downloader::flat_paths::publish_flat_path(&item.dst, &private, false)
                .unwrap();
        }

        let attempted = std::cell::Cell::new(false);
        journal
            .replay_windows_publications_with_rename(save_dir, &stage_dir, |_, dst, replace| {
                assert_eq!(dst, item.dst.as_path());
                assert!(!replace);
                attempted.set(true);
                Err(Error::from_raw_os_error(ERROR_NOT_SAME_DEVICE as i32))
            })
            .unwrap();
        assert_eq!(attempted.get(), !foreign);
        assert!(journal.private_publications.is_empty());
        assert!(!journal.owns_move_source("file.bin", &item.dst));
        assert!(!private.exists());
        assert_eq!(std::fs::read(&item.src).unwrap(), b"payload");
        assert_eq!(
            crate::bt_downloader::flat_paths::FlatFileStamp::read(&item.src)
                .unwrap()
                .unwrap()
                .identity,
            original.identity
        );

        // Recover the still-armed on-disk record as if the process died
        // after the write-through restore but before saving the clear.
        crate::bt_downloader::flat_paths::recover_flat_completion(
            &db,
            task_id,
            save_dir.to_str().unwrap(),
        )
        .await
        .unwrap();
        let mut reloaded =
            crate::bt_downloader::flat_paths::FlatCompletionPaths::load(&db, task_id)
                .await
                .unwrap()
                .unwrap();
        assert!(reloaded.private_publications.is_empty());
        assert!(!reloaded.owns_move_source("file.bin", &item.dst));
        if foreign {
            assert_eq!(std::fs::read(&item.dst).unwrap(), b"foreign final file");
        } else {
            assert!(!item.dst.exists());
            crate::bt_downloader::flat_paths::copy_flat_completion_item(
                &item,
                &mut reloaded,
                "file.bin",
                false,
                &|_| Ok(()),
            )
            .unwrap();
            reloaded.record_published(&item).unwrap();
            assert!(reloaded.owns_move_source("file.bin", &item.dst));
            assert_eq!(std::fs::read(&item.dst).unwrap(), b"payload");
        }
    }
}

#[test]
fn flat_stage_purge_retries_after_anchor_unlink_and_rejects_replacement() {
    use crate::bt_downloader::flat_paths::FlatCompletionPaths;
    use crate::bt_downloader::flat_paths::FlatDeletionDisposition;
    use crate::bt_downloader::flat_paths::FlatFileStamp;
    use crate::bt_downloader::flat_paths::FlatMoveDir;

    for (replace_stage, delete_files) in
        [(false, false), (true, false), (false, true), (true, true)]
    {
        let root = tempfile::tempdir().unwrap();
        let save_dir = root.path();
        let stage_dir = save_dir.join("stage");
        std::fs::create_dir_all(stage_dir.join("nested")).unwrap();
        std::fs::write(stage_dir.join("nested/torrent"), b"staged").unwrap();
        let storage = crate::bt_downloader::flat_paths::FlatPublicationStorage::register(
            save_dir, &stage_dir, true,
        )
        .unwrap();
        let (anchor, token) = storage.deletion_anchor(&stage_dir).unwrap();
        let mut paths: FlatCompletionPaths =
            serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
        paths.direct_storage = Some(storage);
        let public = save_dir.join("public.bin");
        std::fs::write(&public, b"public").unwrap();
        paths.published_files.insert(
            "public.bin".into(),
            FlatFileStamp::read(&public).unwrap().unwrap(),
        );
        let disposition = || {
            if delete_files {
                FlatDeletionDisposition::Files(["public.bin".into()].into())
            } else {
                FlatDeletionDisposition::KeepOutputs
            }
        };
        let mut receipt = String::new();
        let result = paths.delete_flat_files(save_dir, &stage_dir, disposition(), |paths| {
            if paths.stage_purge.is_none() {
                return Ok(());
            }
            // Exercise the legacy no-anchor retry on both platforms.
            let mut legacy: FlatCompletionPaths =
                serde_json::from_str(&paths.encode().unwrap()).unwrap();
            legacy.stage_purge.as_mut().unwrap().retirement = None;
            receipt = legacy.encode().unwrap();
            assert_eq!(
                crate::bt_downloader::flat_paths::read_flat_storage_anchor(&anchor)?,
                Some(token)
            );
            assert!(!stage_dir.join("nested").exists());
            Err(std::io::ErrorKind::Interrupted.into())
        });
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::Interrupted);
        std::fs::remove_file(&anchor).unwrap();

        let mut retry: FlatCompletionPaths = serde_json::from_str(&receipt).unwrap();
        if replace_stage {
            // Keep the original object alive to force a distinct identity.
            std::fs::rename(&stage_dir, save_dir.join("detached")).unwrap();
            std::fs::create_dir(&stage_dir).unwrap();
            let foreign = stage_dir.join("foreign.bin");
            std::fs::write(&foreign, b"unrelated").unwrap();
            assert!(
                serde_json::from_str::<FlatCompletionPaths>(&receipt)
                    .unwrap()
                    .delete_flat_files(save_dir, &stage_dir, disposition(), |_| unreachable!())
                    .is_err()
            );
            // Even an exact recycled identity cannot authorize deleting
            // any files now that the original anchor has been removed.
            retry.stage_purge.as_mut().unwrap().directory = FlatMoveDir::read(&stage_dir).unwrap();
            assert!(
                retry
                    .delete_flat_files(save_dir, &stage_dir, disposition(), |_| Ok(()))
                    .is_err()
            );
            assert_eq!(std::fs::read(&foreign).unwrap(), b"unrelated");
        } else {
            retry
                .delete_flat_files(save_dir, &stage_dir, disposition(), |_| Ok(()))
                .unwrap();
            assert!(!stage_dir.exists());
        }
        assert_eq!(public.exists(), !delete_files);
    }
}

#[test]
fn flat_stage_purge_refreshes_receipt_from_anchor_after_remount() {
    use crate::bt_downloader::flat_paths::FlatCompletionPaths;
    use crate::bt_downloader::flat_paths::FlatDeletionDisposition;
    use crate::bt_downloader::flat_paths::FlatMoveDir;
    use crate::bt_downloader::flat_paths::FlatPublicationStorage;

    let root = tempfile::tempdir().unwrap();
    let save = root.path();
    let stage = save.join("stage");
    std::fs::create_dir(&stage).unwrap();
    let mut paths: FlatCompletionPaths =
        serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
    let storage = FlatPublicationStorage::register(save, &stage, true).unwrap();
    let (anchor, token) = storage.deletion_anchor(&stage).unwrap();
    paths.direct_storage = Some(storage);

    let mut receipt = String::new();
    let result = paths.delete_flat_files(
        save,
        &stage,
        FlatDeletionDisposition::KeepOutputs,
        |paths| {
            receipt = paths.encode().unwrap();
            Err(std::io::ErrorKind::Interrupted.into())
        },
    );
    assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::Interrupted);
    let mut retry: FlatCompletionPaths = serde_json::from_str(&receipt).unwrap();
    let storage = retry.direct_storage.as_mut().unwrap();
    storage.save.identity.0 ^= 1;
    storage.stage.as_mut().unwrap().identity.0 ^= 1;
    let previous = retry.stage_purge.as_mut().unwrap();
    // Legacy receipts can refresh from the live anchor after a remount.
    previous.retirement = None;
    previous.directory.identity.0 ^= 1;
    let directory = FlatMoveDir::read(&stage).unwrap();

    retry
        .delete_flat_files(
            save,
            &stage,
            FlatDeletionDisposition::KeepOutputs,
            |paths| {
                let current = paths.stage_purge.as_ref().unwrap();
                assert!(current.directory == directory);
                if current
                    .retirement
                    .as_ref()
                    .is_some_and(|state| state.settled)
                {
                    assert!(crate::bt_downloader::flat_paths::flat_path_missing(&stage)?);
                } else {
                    assert_eq!(
                        crate::bt_downloader::flat_paths::read_flat_storage_anchor(&anchor)?,
                        Some(token)
                    );
                }
                Ok(())
            },
        )
        .unwrap();
    assert!(!stage.exists());
}

#[cfg(unix)]
#[test]
fn flat_stage_purge_replays_cross_volume_link_without_following_target() {
    use crate::bt_downloader::flat_paths::FlatCompletionPaths;
    use crate::bt_downloader::flat_paths::FlatDeletionDisposition;
    use crate::bt_downloader::flat_paths::FlatPublicationStorage;

    let root = tempfile::tempdir().unwrap();
    let save = root.path();
    let stage = save.join("stage");
    let target = save.join("target");
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join("payload"), b"keep target").unwrap();
    std::os::unix::fs::symlink(&target, &stage).unwrap();
    let mut storage = FlatPublicationStorage::register(save, &stage, true).unwrap();
    // Model a mount on another device without requiring a second disk.
    storage.stage.as_mut().unwrap().identity.0 ^= 1;
    let (anchor, token) = storage.deletion_anchor(&stage).unwrap();
    let mut paths: FlatCompletionPaths =
        serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
    paths.direct_storage = Some(storage);

    let mut receipt = String::new();
    paths
        .delete_flat_files(
            save,
            &stage,
            FlatDeletionDisposition::KeepOutputs,
            |paths| {
                assert_eq!(
                    crate::bt_downloader::flat_paths::read_flat_storage_anchor(&anchor)?,
                    Some(token)
                );
                let mut simulated: FlatCompletionPaths =
                    serde_json::from_str(&paths.encode().unwrap()).unwrap();
                simulated.stage_purge.as_mut().unwrap().same_save_volume = false;
                receipt = simulated.encode().unwrap();
                Ok(())
            },
        )
        .unwrap();
    assert!(!stage.exists());
    assert_eq!(
        std::fs::read(target.join("payload")).unwrap(),
        b"keep target"
    );
    let replacement = save.join("unrelated");
    std::fs::create_dir(&replacement).unwrap();
    std::os::unix::fs::symlink(&replacement, &stage).unwrap();
    let retry = || serde_json::from_str::<FlatCompletionPaths>(&receipt).unwrap();
    assert!(
        retry()
            .delete_flat_files(save, &stage, FlatDeletionDisposition::KeepOutputs, |_| {
                unreachable!()
            })
            .is_err()
    );
    assert_eq!(std::fs::read_link(&stage).unwrap(), replacement);
    std::fs::remove_file(&stage).unwrap();
    retry()
        .delete_flat_files(
            save,
            &stage,
            FlatDeletionDisposition::KeepOutputs,
            |_| unreachable!(),
        )
        .unwrap();
}

#[cfg(unix)]
#[test]
fn flat_stage_purge_requires_parent_barrier_after_unlink_and_on_absent_replay() {
    use crate::bt_downloader::flat_paths::FlatCompletionPaths;
    use crate::bt_downloader::flat_paths::FlatPublicationStorage;
    use crate::bt_downloader::flat_paths::FlatStagePurge;
    use std::{fs, io::ErrorKind};

    for link in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let save_dir = root.path();
        let stage = save_dir.join("stage");
        if link {
            let target = save_dir.join("target");
            fs::create_dir(&target).unwrap();
            fs::write(target.join("unrelated"), b"keep").unwrap();
            std::os::unix::fs::symlink(&target, &stage).unwrap();
        } else {
            fs::create_dir(&stage).unwrap();
        }
        let storage = FlatPublicationStorage::register(save_dir, &stage, true).unwrap();
        let anchor = storage.deletion_anchor(&stage).unwrap();
        let mut paths: FlatCompletionPaths =
            serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
        paths.direct_storage = Some(storage);
        let mut receipt = String::new();
        let cleanup = FlatStagePurge::inspect(None, save_dir, &stage, Some(&anchor)).unwrap();
        let unlink = paths.finish_stage_unlink(
            cleanup,
            save_dir,
            &stage,
            Some(&anchor),
            |paths| {
                assert!(!crate::bt_downloader::flat_paths::flat_path_missing(
                    &stage
                )?);
                receipt = paths.encode().unwrap();
                Ok(())
            },
            || {
                assert!(crate::bt_downloader::flat_paths::flat_path_missing(&stage)?);
                Err(ErrorKind::Interrupted.into())
            },
        );
        assert_eq!(unlink.unwrap_err().kind(), ErrorKind::Interrupted);

        let mut retry: FlatCompletionPaths = serde_json::from_str(&receipt).unwrap();
        for fail in [true, false] {
            let cleanup = FlatStagePurge::inspect(
                retry.stage_purge.as_ref(),
                save_dir,
                &stage,
                Some(&anchor),
            )
            .unwrap();
            let replay = retry.finish_stage_unlink(
                cleanup,
                save_dir,
                &stage,
                Some(&anchor),
                |_| unreachable!(),
                || {
                    assert!(crate::bt_downloader::flat_paths::flat_path_missing(&stage)?);
                    if fail {
                        Err(ErrorKind::Interrupted.into())
                    } else {
                        crate::bt_durability::sync_dir(save_dir)
                    }
                },
            );
            if fail {
                assert_eq!(replay.unwrap_err().kind(), ErrorKind::Interrupted);
            } else {
                replay.unwrap();
            }
        }
        if link {
            assert_eq!(
                fs::read(save_dir.join("target/unrelated")).unwrap(),
                b"keep"
            );
        }
    }
}

#[cfg(unix)]
#[test]
fn resumed_flat_move_syncs_unlinks_before_settlement_even_on_replay() {
    let mut fixture = FlatMoveFixture::new(&["a.bin"]);
    let from = fixture.from.as_path();
    let to = fixture.to.as_path();
    let src = from.join("a.bin");
    let dst = to.join("a.bin");
    let source = crate::bt_downloader::flat_paths::FlatFileStamp::read(&src)
        .unwrap()
        .unwrap();
    let digest = crate::bt_downloader::flat_paths::flat_move_digest(&src, &source).unwrap();
    let mut publication = crate::bt_downloader::flat_paths::FlatPrivatePublication {
        token: *uuid::Uuid::new_v4().as_bytes(),
        source: None,
        staged: None,
        ready: None,
        digest: None,
        storage: None,
        deletion_disarmed: false,
    };
    let private = publication.path(to, from);
    crate::bt_downloader::flat_paths::copy_flat_private(&src, &private).unwrap();
    if let Err(error) = std::fs::hard_link(&private, &dst) {
        if error.kind() == std::io::ErrorKind::Unsupported {
            return;
        }
        panic!("hard link fixture: {error}");
    }
    publication.ready = crate::bt_downloader::flat_paths::FlatFileStamp::read(&private).unwrap();
    let pending = crate::bt_downloader::flat_paths::FlatRelocation {
        name: "a.bin".into(),
        reverse: false,
        source,
        directories: Some(crate::bt_downloader::flat_paths::FlatMoveDirs::read(from, to).unwrap()),
        rename_to_private: false,
        write_through: None,
        private: Some(publication),
        proof: Some(crate::bt_downloader::flat_paths::FlatMoveProof {
            digest: Some(digest),
            phase: crate::bt_downloader::flat_paths::FlatMovePhase::Armed,
        }),
    };
    for marker in pending.markers(from, to).unwrap() {
        std::fs::create_dir(marker).unwrap();
    }
    fixture.journal.relocation = Some(pending);
    let durable = serde_json::to_vec(&fixture.journal).unwrap();
    let denied = fixture.journal.recover_relocation_with_sync(
        from,
        to,
        &|_| panic!("must not settle when durability is unavailable"),
        |_| Err(std::io::ErrorKind::PermissionDenied.into()),
    );
    assert_eq!(
        denied.unwrap_err().kind(),
        std::io::ErrorKind::PermissionDenied
    );
    assert!(src.exists() && private.exists() && dst.exists());
    assert_eq!(serde_json::to_vec(&fixture.journal).unwrap(), durable);

    let observed = std::cell::RefCell::new(Vec::new());
    let sync = |dir: &std::path::Path| {
        observed
            .borrow_mut()
            .push((dir == from, src.exists(), private.exists()));
        crate::bt_durability::sync_dir(dir)
    };
    let result = fixture.journal.recover_relocation_with_sync(
        from,
        to,
        &|_| panic!("must not settle before both unlinks are synced"),
        |dir| {
            if dir == from {
                assert!(!src.exists());
                return Err(std::io::Error::other("interrupted before source sync"));
            }
            sync(dir)
        },
    );
    assert!(result.is_err());
    assert!(!src.exists() && !private.exists());
    assert_eq!(observed.take(), [(false, true, true), (false, true, false)]);

    fixture.journal = serde_json::from_slice(&durable).unwrap();
    assert!(
        fixture
            .journal
            .recover_relocation_with_sync(
                from,
                to,
                &|_| {
                    assert_eq!(
                        *observed.borrow(),
                        [(false, false, false), (true, false, false)]
                    );
                    Ok(())
                },
                sync,
            )
            .unwrap()
    );
    assert_eq!(std::fs::read(&dst).unwrap(), b"a.bin");
    assert!(!fixture.journal.relocation_pending());
}

#[test]
fn resumed_flat_move_revalidates_moved_unmoved_and_in_flight_siblings() {
    let mut fixture = FlatMoveFixture::new(&["moved", "in-flight", "unmoved"]);
    let simulate_transient_ids = !fixture.uses_local_ntfs();
    let durable = std::cell::RefCell::new(Vec::new());
    assert!(matches!(
        fixture.run(false, &|journal| {
            if journal.relocation.as_ref().is_some_and(|pending| {
                pending.name == "in-flight"
                    && pending.proof.as_ref().is_some_and(|proof| {
                        proof.phase
                            == (crate::bt_downloader::flat_paths::FlatMovePhase::Settled {
                                published: true,
                            })
                    })
            }) {
                return Err(std::io::Error::other("interrupted before settlement"));
            }
            *durable.borrow_mut() = journal.encode().unwrap().into_bytes();
            Ok(())
        }),
        Err(crate::bt_move::MoveError::Split(_))
    ));
    assert_eq!(std::fs::read(fixture.to.join("moved")).unwrap(), b"moved");
    assert_eq!(
        std::fs::read(fixture.to.join("in-flight")).unwrap(),
        b"in-flight"
    );
    assert_eq!(
        std::fs::read(fixture.from.join("unmoved")).unwrap(),
        b"unmoved"
    );
    fixture.journal = serde_json::from_slice(&durable.into_inner()).unwrap();
    if simulate_transient_ids {
        // Local NTFS preserves file IDs, including the retired source's.
        for stamp in fixture.journal.published_files.values_mut() {
            change_flat_identity(&mut stamp.identity);
        }
        let batch = fixture.journal.move_batch.as_mut().unwrap();
        change_flat_directory_identities(&mut batch.directories);
        let pending = fixture.journal.relocation.as_mut().unwrap();
        change_flat_directory_identities(pending.directories.as_mut().unwrap());
        change_flat_identity(&mut pending.source.identity);
        let ready = pending.private.as_mut().unwrap().ready.as_mut().unwrap();
        change_flat_identity(&mut ready.identity);
    }

    let occupied = fixture.to.join("unmoved");
    std::fs::write(&occupied, b"foreign").unwrap();
    assert!(matches!(
        fixture.run(true, &|_| Ok(())),
        Err(crate::bt_move::MoveError::Split(message)) if message.contains("unmoved")
    ));
    for name in ["moved", "in-flight"] {
        assert!(
            fixture
                .journal
                .owns_move_source(name, &fixture.to.join(name))
        );
    }
    assert!(
        fixture
            .journal
            .owns_move_source("unmoved", &fixture.from.join("unmoved"))
    );
    assert_eq!(std::fs::read(&occupied).unwrap(), b"foreign");
    std::fs::remove_file(&occupied).unwrap();
    assert_eq!(fixture.run(true, &|_| Ok(())), Ok(1));
    assert_eq!(std::fs::read(occupied).unwrap(), b"unmoved");
    assert!(!fixture.from.join("unmoved").exists());

    // The worker finished, but the outer journal can still be replayed
    // if the process stops before committing the new task location.
    if simulate_transient_ids {
        let batch = fixture.journal.move_batch.as_mut().unwrap();
        change_flat_directory_identities(&mut batch.directories);
        for stamp in fixture.journal.published_files.values_mut() {
            change_flat_identity(&mut stamp.identity);
        }
    }
    assert_eq!(fixture.run(true, &|_| Ok(())), Ok(0));
    for name in &fixture.names {
        let path = fixture.to.join(name);
        assert!(fixture.journal.owns_move_source(name, &path));
        assert_eq!(std::fs::read(path).unwrap(), name.as_bytes());
    }
}

#[cfg(unix)]
#[test]
fn resumed_flat_move_rejects_directory_alias_without_unlinking() {
    let mut fixture = FlatMoveFixture::new(&["a.bin"]);
    let src = fixture.from.join("a.bin");
    // The older hard-link intent is also unsafe if the target directory
    // is replaced after the intent was written, but before linking.
    fixture.journal.relocation = Some(crate::bt_downloader::flat_paths::FlatRelocation {
        name: "a.bin".into(),
        reverse: false,
        source: crate::bt_downloader::flat_paths::FlatFileStamp::read(&src)
            .unwrap()
            .unwrap(),
        directories: None,
        rename_to_private: false,
        write_through: None,
        private: None,
        proof: None,
    });
    std::fs::remove_dir(&fixture.to).unwrap();
    std::os::unix::fs::symlink(&fixture.from, &fixture.to).unwrap();
    assert!(
        fixture
            .journal
            .recover_relocation(&fixture.from, &fixture.to, &|_| Ok(()))
            .is_err()
    );
    assert_eq!(std::fs::read(&src).unwrap(), b"a.bin");
    std::fs::remove_file(&fixture.to).unwrap();
    std::fs::create_dir(&fixture.to).unwrap();
    assert_eq!(fixture.run(true, &|_| Ok(())), Ok(1));
    assert_eq!(std::fs::read(fixture.to.join("a.bin")).unwrap(), b"a.bin");
}

#[test]
fn resumed_flat_move_waits_for_the_original_destination() {
    for published in [false, true] {
        let mut fixture = FlatMoveFixture::new(&["a.bin"]);
        let src = fixture.from.join("a.bin");
        let dst = fixture.to.join("a.bin");
        let mut private = crate::bt_downloader::flat_paths::FlatPrivatePublication {
            token: *uuid::Uuid::new_v4().as_bytes(),
            source: None,
            staged: None,
            ready: None,
            digest: None,
            storage: None,
            deletion_disarmed: false,
        };
        let scratch = private.path(&fixture.to, &fixture.from);
        std::fs::write(&scratch, if published { b"a.bin" } else { b"short" }).unwrap();
        if published {
            private.ready =
                crate::bt_downloader::flat_paths::FlatFileStamp::read(&scratch).unwrap();
            std::fs::rename(&scratch, &dst).unwrap();
        }
        fixture.journal.relocation = Some(crate::bt_downloader::flat_paths::FlatRelocation {
            name: "a.bin".into(),
            reverse: false,
            source: crate::bt_downloader::flat_paths::FlatFileStamp::read(&src)
                .unwrap()
                .unwrap(),
            directories: Some(
                crate::bt_downloader::flat_paths::FlatMoveDirs::read(&fixture.from, &fixture.to)
                    .unwrap(),
            ),
            rename_to_private: false,
            write_through: None,
            private: Some(private),
            proof: None,
        });
        let saved = serde_json::to_vec(&fixture.journal).unwrap();
        let detached = fixture.to.with_file_name("detached");
        std::fs::rename(&fixture.to, &detached).unwrap();
        for replacement in [false, true] {
            if replacement {
                // An unrelated directory can occupy the mount path while
                // the original volume is disconnected.
                std::fs::create_dir(&fixture.to).unwrap();
                std::fs::write(&scratch, b"foreign").unwrap();
            }
            fixture.journal = serde_json::from_slice(&saved).unwrap();
            assert!(matches!(
                fixture.run(true, &|_| panic!(
                    "offline recovery must preserve the journal"
                )),
                Err(crate::bt_move::MoveError::Split(_))
            ));
            assert_eq!(std::fs::read(&src).unwrap(), b"a.bin");
        }
        assert_eq!(std::fs::read(&scratch).unwrap(), b"foreign");
        std::fs::remove_dir_all(&fixture.to).unwrap();
        std::fs::rename(&detached, &fixture.to).unwrap();
        assert_eq!(fixture.run(true, &|_| Ok(())), Ok(usize::from(!published)));
        assert_eq!(std::fs::read(&dst).unwrap(), b"a.bin");
        assert!(!src.exists());
        assert!(!scratch.exists());
    }
}

#[test]
fn resumed_flat_move_keeps_unverifiable_sibling_at_its_source() {
    let mut fixture = FlatMoveFixture::new(&["a.bin", "b.bin"]);
    let src = fixture.from.join("b.bin");
    let dst = fixture.to.join("b.bin");
    fixture
        .journal
        .published_files
        .get_mut("b.bin")
        .unwrap()
        .identity
        .1 ^= 1;
    assert!(matches!(
        fixture.run(true, &|_| Ok(())),
        Err(crate::bt_move::MoveError::Split(message)) if message.contains("b.bin")
    ));
    assert_eq!(std::fs::read(&src).unwrap(), b"b.bin");
    assert!(!dst.exists());
    assert_eq!(std::fs::read(fixture.from.join("a.bin")).unwrap(), b"a.bin");
    assert!(!fixture.to.join("a.bin").exists());
}

#[test]
fn resumed_flat_move_preserves_unrelated_destination() {
    let mut fixture = FlatMoveFixture::new(&["a.bin"]);
    let dst = fixture.to.join("a.bin");
    std::fs::write(&dst, b"other").unwrap();
    assert!(matches!(
        fixture.run(true, &|_| Ok(())),
        Err(crate::bt_move::MoveError::Split(_))
    ));
    assert_eq!(std::fs::read(dst).unwrap(), b"other");
    assert_eq!(std::fs::read(fixture.from.join("a.bin")).unwrap(), b"a.bin");
}

#[test]
fn resumed_flat_move_discards_partial_copy_without_touching_foreign_target() {
    let mut fixture = FlatMoveFixture::new(&["a.bin"]);
    let copy = crate::bt_downloader::flat_paths::FlatPrivatePublication {
        token: *uuid::Uuid::new_v4().as_bytes(),
        source: None,
        staged: None,
        ready: None,
        digest: None,
        storage: None,
        deletion_disarmed: false,
    };
    let scratch = copy.path(&fixture.to, &fixture.from);
    let src = fixture.from.join("a.bin");
    let dst = fixture.to.join("a.bin");
    fixture.journal.relocation = Some(crate::bt_downloader::flat_paths::FlatRelocation {
        name: "a.bin".into(),
        reverse: false,
        source: crate::bt_downloader::flat_paths::FlatFileStamp::read(&src)
            .unwrap()
            .unwrap(),
        directories: Some(
            crate::bt_downloader::flat_paths::FlatMoveDirs::read(&fixture.from, &fixture.to)
                .unwrap(),
        ),
        rename_to_private: false,
        write_through: None,
        private: Some(copy),
        proof: None,
    });
    std::fs::write(&scratch, b"partial").unwrap();
    std::fs::write(&dst, b"other").unwrap();
    assert!(matches!(
        fixture.run(true, &|_| Ok(())),
        Err(crate::bt_move::MoveError::Split(_))
    ));
    assert_eq!(std::fs::read(&src).unwrap(), b"a.bin");
    assert_eq!(std::fs::read(&dst).unwrap(), b"other");
    assert!(!scratch.exists());
    std::fs::remove_file(&dst).unwrap();
    assert_eq!(fixture.run(true, &|_| Ok(())), Ok(1));
    assert_eq!(std::fs::read(dst).unwrap(), b"a.bin");
}

#[test]
fn flat_move_rollback_persists_the_restored_copy_identity() {
    let mut fixture = FlatMoveFixture::new(&["a.bin", "b.bin"]);
    // Keep the original inode live so its ID cannot be recycled.
    std::fs::hard_link(fixture.from.join("a.bin"), fixture.from.join("original")).unwrap();
    let original = fixture.journal.published_files["a.bin"].identity;
    let foreign = fixture.to.join("b.bin");
    std::fs::write(&foreign, b"other").unwrap();
    let saved = std::cell::RefCell::new(Vec::new());
    let result = fixture.run(false, &|journal| {
        *saved.borrow_mut() = serde_json::to_vec(journal).unwrap();
        Ok(())
    });
    assert!(matches!(
        result,
        Err(crate::bt_move::MoveError::RolledBack(_))
    ));
    assert!(!fixture.to.join("a.bin").exists());
    assert_eq!(std::fs::read(foreign).unwrap(), b"other");
    let restored = fixture.from.join("a.bin");
    assert_eq!(std::fs::read(&restored).unwrap(), b"a.bin");
    let reloaded: crate::bt_downloader::flat_paths::FlatCompletionPaths =
        serde_json::from_slice(&saved.into_inner()).unwrap();
    assert_ne!(reloaded.published_files["a.bin"].identity, original);
    assert!(reloaded.owns_move_source("a.bin", &restored));
}

// -------------------------------------------------------------------------
// compute_completion_layout — dedup must not stack underscores (F038).
// -------------------------------------------------------------------------

#[test]
fn completion_layout_dedup_uses_numeric_suffix() {
    // Two top-level selected files whose basenames only differ by case
    // collide (case-insensitive filesystems / Windows) once folded to
    // lowercase, and must be deduped as "File.txt" + "file (1).txt",
    // not "_file.txt". (Previously this test used two same-basename
    // files in different sub-dirs to force the collision, but #543 made
    // a partial multi-file selection containing a sub-directory take the
    // container branch instead, where the sub-dirs no longer collide —
    // so the case-fold collision below is used to keep exercising this
    // in-batch numeric-suffix dedup path.)
    let save = unique_test_dir("dedup_numeric_suffix");
    let stage = save.join(".stage");
    std::fs::create_dir_all(&stage)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

    let selected = completion_files(&["File.txt", "file.txt"]);
    let claims = HashSet::new();
    let layout = crate::bt_downloader::completion::compute_completion_layout(
        crate::bt_downloader::completion::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &selected,
            all_selected: false,
            is_multi_file_torrent: true,
            custom_name: "",
            torrent_root_name: "Torrent",
            reuse_top: None,
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        },
    )
    .expect("read completion destination");
    if let Err(error) = std::fs::remove_dir_all(&save)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }

    let moves = match layout {
        Some(layout) => layout.moves,
        None => panic!("layout should be Some"),
    };
    assert_eq!(moves.len(), 2);
    let dst0 = moves[0]
        .dst
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    let dst1 = moves[1]
        .dst
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("");
    assert_eq!(dst0, "File.txt");
    assert_eq!(dst1, "file (1).txt");
    // No underscore-prefixed name should ever be produced.
    assert!(!dst1.starts_with('_'), "must not stack underscore prefixes");
}

/// #543: a *partial* multi-file selection that still contains a
/// sub-directory must preserve that sub-directory under the task's
/// container, not flatten it to a bare basename.
#[test]
fn completion_layout_partial_selection_with_subdir_preserves_container() {
    let save = unique_test_dir("partial_subdir_container");
    let stage = save.join(".stage");
    std::fs::create_dir_all(&stage)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    // Torrent has 3 files; user only selected 2, one of which sits under
    // "sub/dir/".
    let selected = completion_files(&["top.txt", "sub/dir/inner.bin"]);

    let claims = HashSet::new();
    let layout = crate::bt_downloader::completion::compute_completion_layout(
        crate::bt_downloader::completion::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &selected,
            all_selected: false,
            is_multi_file_torrent: true,
            custom_name: "",
            torrent_root_name: "Pack",
            reuse_top: None,
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        },
    )
    .expect("read completion destination");
    let layout = match layout {
        Some(v) => v,
        None => panic!("layout should be Some"),
    };

    assert_eq!(layout.top_level_name, "Pack");
    assert!(
        layout.task_owned_container,
        "partial selection with a sub-dir must still own its container"
    );
    assert_eq!(layout.moves.len(), 2);
    assert_eq!(layout.moves[0].dst, save.join("Pack").join("top.txt"));
    assert_eq!(
        layout.moves[1].dst,
        save.join("Pack").join("sub").join("dir").join("inner.bin")
    );

    if let Err(error) = std::fs::remove_dir_all(&save)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

/// 多文件种子改了名：只勾了顶层文件（一个或几个）也建以新名字命名的外层目录，
/// 名字不会被丢掉，单个文件也不会被改成没有扩展名的名字。
#[test]
fn completion_layout_renamed_multi_file_always_uses_the_new_container() {
    let save = unique_test_dir("renamed_multi_file_container");
    let stage = save.join(".stage");
    std::fs::create_dir_all(&stage)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let claims = HashSet::new();
    for picked in [&["a.mkv", "b.mkv"][..], &["a.mkv"][..]] {
        let selected = completion_files(picked);
        let layout = crate::bt_downloader::completion::compute_completion_layout(
            crate::bt_downloader::completion::CompletionLayoutInput {
                save_dir: &save,
                stage_dir: &stage,
                selected_files: &selected,
                all_selected: false,
                is_multi_file_torrent: true,
                custom_name: "我的剧集",
                torrent_root_name: "Pack",
                reuse_top: None,
                reuse_flat: None,
                allow_overwrite: false,
                claimed: &claims,
            },
        )
        .expect("read completion destination");
        let Some(layout) = layout else {
            panic!("layout should be Some");
        };
        assert_eq!(layout.top_level_name, "我的剧集");
        assert!(layout.task_owned_container);
        let destinations: Vec<_> = layout.moves.iter().map(|m| m.dst.clone()).collect();
        let expected: Vec<_> = picked
            .iter()
            .map(|name| save.join("我的剧集").join(name))
            .collect();
        assert_eq!(destinations, expected);
    }

    if let Err(error) = std::fs::remove_dir_all(&save)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

#[test]
fn completion_layout_single_file_rename_keeps_the_extension() {
    let save = unique_test_dir("single_file_rename_extension");
    let stage = save.join(".stage");
    std::fs::create_dir_all(&stage)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let claims = HashSet::new();
    let selected = completion_files(&["movie.mkv"]);
    for (typed, expected) in [
        ("My Movie", "My Movie.mkv"),
        ("My Movie.mp4", "My Movie.mp4"),
    ] {
        let layout = crate::bt_downloader::completion::compute_completion_layout(
            crate::bt_downloader::completion::CompletionLayoutInput {
                save_dir: &save,
                stage_dir: &stage,
                selected_files: &selected,
                all_selected: true,
                is_multi_file_torrent: false,
                custom_name: typed,
                torrent_root_name: "movie.mkv",
                reuse_top: None,
                reuse_flat: None,
                allow_overwrite: false,
                claimed: &claims,
            },
        )
        .expect("read completion destination");
        let Some(layout) = layout else {
            panic!("layout should be Some");
        };
        assert_eq!(layout.top_level_name, expected, "{typed:?}");
    }

    if let Err(error) = std::fs::remove_dir_all(&save)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

#[test]
fn accepted_custom_name_trims_sanitizes_and_ignores_blank() {
    assert_eq!(
        crate::bt_downloader::completion::accepted_custom_name(None),
        None
    );
    assert_eq!(
        crate::bt_downloader::completion::accepted_custom_name(Some("   ")),
        None
    );
    assert_eq!(
        crate::bt_downloader::completion::accepted_custom_name(Some("  我的剧集  ")),
        Some("我的剧集".to_owned())
    );
    assert_eq!(
        crate::bt_downloader::completion::accepted_custom_name(Some("a/b:c")),
        Some("a_b_c".to_owned())
    );
}

#[test]
fn completion_layout_sanitizes_illegal_custom_name_and_discards_dirty_reuse_top() {
    let save = unique_test_dir("sanitize_custom_and_reuse");
    let stage = save.join(".stage");
    std::fs::create_dir_all(&stage)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let claims = HashSet::new();

    // 1. 多文件容器分支：未清洗 custom_name + 存量脏 reuse_top（模拟 0.6.10 升级重试）
    let dirty_name = "Resident Evil Requiem: Deluxe Edition (3 DLCs/Bonuses)";
    let expected_clean = crate::naming::sanitize_filename(dirty_name);
    let multi = completion_files(&["fg-01.bin", "MD5/fitgirl-bins.md5"]);
    let layout = crate::bt_downloader::completion::compute_completion_layout(
        crate::bt_downloader::completion::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &multi,
            all_selected: true,
            is_multi_file_torrent: true,
            custom_name: dirty_name,
            torrent_root_name: dirty_name,
            reuse_top: Some(dirty_name),
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        },
    )
    .expect("compute layout")
    .expect("layout should be Some");
    assert_eq!(layout.top_level_name, expected_clean);
    assert_eq!(
        layout.moves[0].dst,
        save.join(&expected_clean).join("fg-01.bin")
    );

    // 2. 合法去重 reuse_top 仍被正常复用。
    let layout_reuse = crate::bt_downloader::completion::compute_completion_layout(
        crate::bt_downloader::completion::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &multi,
            all_selected: true,
            is_multi_file_torrent: true,
            custom_name: "",
            torrent_root_name: "Movie Pack",
            reuse_top: Some("Movie Pack (1)"),
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        },
    )
    .expect("compute layout")
    .expect("layout should be Some");
    assert_eq!(layout_reuse.top_level_name, "Movie Pack (1)");

    // 3. 单文件分支：非法 custom_name 经清洗且保留扩展名。
    let single = completion_files(&["installer.iso"]);
    let layout_single = crate::bt_downloader::completion::compute_completion_layout(
        crate::bt_downloader::completion::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &single,
            all_selected: true,
            is_multi_file_torrent: false,
            custom_name: "Game: Edition/v2",
            torrent_root_name: "installer.iso",
            reuse_top: Some("Game: Edition/v2.iso"),
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        },
    )
    .expect("compute layout")
    .expect("layout should be Some");
    assert_eq!(layout_single.top_level_name, "Game_ Edition_v2.iso");

    if let Err(error) = std::fs::remove_dir_all(&save)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

#[test]
fn preflight_completion_destinations_rejects_file_collision_and_cleans_up() {
    let save = unique_test_dir("preflight_destinations");
    std::fs::create_dir_all(&save)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let blocker = save.join("occupied");
    std::fs::write(&blocker, b"file")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

    let moves = vec![
        crate::bt_downloader::completion::CompletionMove {
            src: save.join(".stage").join("a.bin"),
            dst: save.join("new_dir").join("a.bin"),
            expected_len: 1,
        },
        crate::bt_downloader::completion::CompletionMove {
            src: save.join(".stage").join("b.bin"),
            dst: blocker.join("b.bin"),
            expected_len: 1,
        },
    ];
    let empty_overwrites = HashSet::new();
    let err = crate::bt_downloader::completion::preflight_completion_destinations(
        &moves,
        &empty_overwrites,
    )
    .expect_err("file blocking parent directory must fail preflight");
    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
    // 失败时必须回滚已新建的空目录。
    assert!(!save.join("new_dir").exists());

    // overwrite 模式下，待删旧普通文件由 move 阶段先移除，预检不误报。
    let mut overwrites = HashSet::new();
    overwrites.insert(blocker.clone());
    let created =
        crate::bt_downloader::completion::preflight_completion_destinations(&moves, &overwrites)
            .expect("overwrite blocker should pass preflight");
    assert!(save.join("new_dir").is_dir());
    super::super::cleanup_preflight_dirs(&created);
    assert!(!save.join("new_dir").exists());

    if let Err(error) = std::fs::remove_dir_all(&save)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

#[test]
fn staging_snapshot_and_error_formatting_behave_as_expected() {
    let save = unique_test_dir("staging_snapshot");
    std::fs::create_dir_all(&save)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let file = save.join("payload.bin");
    std::fs::write(&file, b"hello")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let moves = vec![crate::bt_downloader::completion::CompletionMove {
        src: file.clone(),
        dst: save.join("out.bin"),
        expected_len: 5,
    }];

    let snap1 =
        crate::bt_downloader::completion::capture_staging_snapshot(&moves).expect("valid snapshot");
    let snap2 = crate::bt_downloader::completion::capture_staging_snapshot(&moves)
        .expect("unchanged snapshot");
    assert_eq!(snap1, snap2);

    // 长度变化即判定失效。
    std::fs::write(&file, b"hello!")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    assert!(crate::bt_downloader::completion::capture_staging_snapshot(&moves).is_none());

    let with_reason = crate::bt_downloader::completion::format_completion_move_error(
        &save,
        Some("create output directory 'X': os error 123"),
    );
    assert!(with_reason.contains("os error 123"));
    assert!(with_reason.contains(&save.display().to_string()));

    let without_reason =
        crate::bt_downloader::completion::format_completion_move_error(&save, None);
    assert!(without_reason.starts_with("已完成但部分文件移动失败;数据保留在 "));

    if let Err(error) = std::fs::remove_dir_all(&save)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

#[test]
fn completion_layout_all_selected_flat_multi_file_uses_torrent_root() {
    let save = unique_test_dir("flat_multi_root");
    let stage = save.join(".stage");
    std::fs::create_dir_all(&stage)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let selected = completion_files(&["movie.mkv", "subs/en.srt"]);

    let claims = HashSet::new();
    let layout = crate::bt_downloader::completion::compute_completion_layout(
        crate::bt_downloader::completion::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &selected,
            all_selected: true,
            is_multi_file_torrent: true,
            custom_name: "",
            torrent_root_name: "Movie Pack",
            reuse_top: None,
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        },
    )
    .expect("read completion destination");
    let layout = match layout {
        Some(v) => v,
        None => panic!("layout should be Some"),
    };
    let moves = layout.moves;
    let top = layout.top_level_name;

    assert_eq!(top, "Movie Pack");
    assert_eq!(moves.len(), 2);
    assert_eq!(moves[0].src, stage.join("movie.mkv"));
    assert_eq!(moves[0].dst, save.join("Movie Pack").join("movie.mkv"));
    assert_eq!(moves[1].src, stage.join("subs").join("en.srt"));
    assert_eq!(
        moves[1].dst,
        save.join("Movie Pack").join("subs").join("en.srt")
    );

    if let Err(error) = std::fs::remove_dir_all(&save)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

#[test]
fn completion_layout_all_selected_common_subdir_stays_under_torrent_root() {
    let save = unique_test_dir("common_subdir_root");
    let stage = save.join(".stage");
    std::fs::create_dir_all(&stage)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let selected = completion_files(&["Disc 1/a.bin", "Disc 1/b.bin"]);

    let claims = HashSet::new();
    let layout = crate::bt_downloader::completion::compute_completion_layout(
        crate::bt_downloader::completion::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &selected,
            all_selected: true,
            is_multi_file_torrent: true,
            custom_name: "",
            torrent_root_name: "Movie Pack",
            reuse_top: None,
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        },
    )
    .expect("read completion destination");
    let layout = match layout {
        Some(v) => v,
        None => panic!("layout should be Some"),
    };
    let moves = layout.moves;
    let top = layout.top_level_name;

    assert_eq!(top, "Movie Pack");
    assert_eq!(moves.len(), 2);
    assert_eq!(moves[0].src, stage.join("Disc 1").join("a.bin"));
    assert_eq!(
        moves[0].dst,
        save.join("Movie Pack").join("Disc 1").join("a.bin")
    );
    assert_eq!(
        moves[1].dst,
        save.join("Movie Pack").join("Disc 1").join("b.bin")
    );

    if let Err(error) = std::fs::remove_dir_all(&save)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

#[test]
fn completion_layout_keeps_inner_dir_named_like_torrent_root() {
    let save = unique_test_dir("same_named_inner_root");
    let stage = save.join(".stage");
    std::fs::create_dir_all(&stage)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let selected = completion_files(&["Torrent/a.bin", "Torrent/b.bin"]);

    let claims = HashSet::new();
    let layout = crate::bt_downloader::completion::compute_completion_layout(
        crate::bt_downloader::completion::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &selected,
            all_selected: true,
            is_multi_file_torrent: true,
            custom_name: "",
            torrent_root_name: "Torrent",
            reuse_top: None,
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        },
    )
    .expect("read completion destination");
    let layout = match layout {
        Some(v) => v,
        None => panic!("layout should be Some"),
    };
    let moves = layout.moves;
    let top = layout.top_level_name;

    assert_eq!(top, "Torrent");
    assert_eq!(
        moves[0].dst,
        save.join("Torrent").join("Torrent").join("a.bin")
    );
    assert_eq!(
        moves[1].dst,
        save.join("Torrent").join("Torrent").join("b.bin")
    );

    if let Err(error) = std::fs::remove_dir_all(&save)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

#[test]
fn completion_layout_all_selected_flat_multi_file_sanitizes_torrent_root() {
    let save = unique_test_dir("flat_multi_root_sanitize");
    let stage = save.join(".stage");
    std::fs::create_dir_all(&stage)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let selected = completion_files(&["a.bin", "b.bin"]);

    let claims = HashSet::new();
    let layout = crate::bt_downloader::completion::compute_completion_layout(
        crate::bt_downloader::completion::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &selected,
            all_selected: true,
            is_multi_file_torrent: true,
            custom_name: "",
            torrent_root_name: "Bad/Name:01",
            reuse_top: None,
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        },
    )
    .expect("read completion destination");
    let top = match layout {
        Some(v) => v.top_level_name,
        None => panic!("layout should be Some"),
    };

    assert_eq!(top, "Bad_Name_01");
    if let Err(error) = std::fs::remove_dir_all(&save)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

#[test]
fn completion_layout_multi_file_metainfo_with_one_real_file_keeps_torrent_root() {
    let save = unique_test_dir("multi_meta_one_real_file");
    let stage = save.join(".stage");
    std::fs::create_dir_all(&stage)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let selected = completion_files_with_len(&[("data.bin", 42)]);

    let claims = HashSet::new();
    let layout = crate::bt_downloader::completion::compute_completion_layout(
        crate::bt_downloader::completion::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &selected,
            all_selected: true,
            is_multi_file_torrent: true,
            custom_name: "",
            torrent_root_name: "Torrent",
            reuse_top: None,
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        },
    )
    .expect("read completion destination");
    let layout = match layout {
        Some(v) => v,
        None => panic!("layout should be Some"),
    };

    assert_eq!(layout.top_level_name, "Torrent");
    assert_eq!(layout.moves.len(), 1);
    assert_eq!(layout.moves[0].src, stage.join("data.bin"));
    assert_eq!(layout.moves[0].dst, save.join("Torrent").join("data.bin"));
    assert_eq!(layout.moves[0].expected_len, 42);
    assert!(layout.task_owned_container);

    if let Err(error) = std::fs::remove_dir_all(&save)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

#[test]
fn display_progress_ignores_inflated_fetched_bytes_after_first_piece() {
    let mut tracker = BtDisplayProgress::default();
    let total = 74_626_587_128_i64;
    let piece_len = 33_554_432_i64;
    let checked = 70_632_079_360_i64;
    let fetched = 74_720_264_192_i64;
    let progress = tracker.update(checked, fetched, total, piece_len, false);
    assert_eq!(progress, checked);
}

#[test]
fn stage_dir_has_real_data_basic_cases() {
    // Missing directory → no data (the only "safe to act" negative).
    assert!(!super::super::stage_dir_has_real_data(&unique_test_dir(
        "missing"
    )));

    // Empty directory → no data.
    let empty = unique_test_dir("empty");
    std::fs::create_dir_all(&empty)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    assert!(!super::super::stage_dir_has_real_data(&empty));

    // Only zero-byte files → no data.
    let zero = unique_test_dir("zero");
    std::fs::create_dir_all(&zero)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::write(zero.join("stub.bin"), b"")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    assert!(!super::super::stage_dir_has_real_data(&zero));
    let parked = zero.join(format!(
        "{}{}",
        crate::bt_downloader::flat_paths::FLAT_PRIVATE_PUBLICATION_PREFIX,
        uuid::Uuid::new_v4()
    ));
    std::fs::write(&parked, b"").unwrap();
    assert!(super::super::stage_dir_has_real_data(&zero));

    // Top-level non-empty file → data.
    let flat = unique_test_dir("flat");
    std::fs::create_dir_all(&flat)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::write(flat.join("file.iso"), b"x")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    assert!(super::super::stage_dir_has_real_data(&flat));

    for d in [empty, zero, flat] {
        if let Err(error) = std::fs::remove_dir_all(&d)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }
}

/// Multi-file torrents stage their payload under `<torrent name>/…`; a
/// top-level-only scan sees just a directory entry (len 0 on Windows) and
/// would wrongly classify partially-downloaded data as deletable.
#[test]
fn stage_dir_has_real_data_finds_nested_files() {
    let dir = unique_test_dir("nested");
    let nested = dir.join("Torrent Name").join("sub");
    std::fs::create_dir_all(&nested)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::write(nested.join("part.mkv"), b"data")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    assert!(super::super::stage_dir_has_real_data(&dir));
    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

#[tokio::test]
async fn bt_completion_records_the_actual_output_kind_before_rescan() {
    let root = unique_test_dir("completion_kind");
    std::fs::create_dir_all(root.join("album")).unwrap();
    std::fs::write(root.join("track"), b"audio").unwrap();
    let db = crate::db::Db::connect("sqlite::memory:").await.unwrap();
    for (name, directory) in [("album", true), ("track", false)] {
        db.insert_task(
            name,
            "magnet:?xt=test",
            name,
            &root.to_string_lossy(),
            1,
            5,
            "",
            "",
            "",
            1,
        )
        .await
        .unwrap();
        db.update_task_directory(name, !directory).await.unwrap();
        crate::bt_downloader::completion::record_completion_kind(&db, name, &root.join(name))
            .await
            .unwrap();
        db.update_task_status(name, 3, "").await.unwrap();
        assert_eq!(
            db.load_task_by_id(name)
                .await
                .unwrap()
                .unwrap()
                .is_directory,
            directory
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn bt_flat_overwrite_chooses_another_name_for_reused_output() {
    let root = unique_test_dir("linked_flat_overwrite");
    let stage = root.join(".stage");
    std::fs::create_dir_all(&stage).unwrap();
    std::fs::write(stage.join("a.bin"), b"torrent").unwrap();
    std::fs::write(root.join("a.bin"), b"referenced").unwrap();
    std::fs::write(root.join("a (1).bin"), b"collision").unwrap();

    let db = crate::db::Db::connect("sqlite::memory:").await.unwrap();
    let dir = root.to_string_lossy();
    db.insert_task(
        "reference",
        "https://example.test/a",
        "a.bin",
        &dir,
        1,
        10,
        "",
        "",
        "",
        1,
    )
    .await
    .unwrap();
    db.set_exists_decision(
        "reference",
        crate::file_exists::ExistsDecision::Reuse.as_db(),
    )
    .await
    .unwrap();
    db.update_task_status("reference", 3, "").await.unwrap();

    let plan = crate::bt_downloader::completion::plan_completion_outputs(
        &db,
        crate::bt_downloader::completion::CompletionLayoutInput {
            save_dir: &root,
            stage_dir: &stage,
            selected_files: &[crate::bt_downloader::completion::CompletionFileSpec {
                relative_path: "a.bin".into(),
                len: 7,
            }],
            all_selected: true,
            is_multi_file_torrent: false,
            custom_name: "",
            torrent_root_name: "a.bin",
            reuse_top: None,
            reuse_flat: None,
            allow_overwrite: true,
            claimed: &HashSet::new(),
        },
    )
    .await
    .unwrap()
    .unwrap();
    assert!(plan.overwrite_dsts.is_empty());
    assert_eq!(plan.layout.top_level_name, "a (2).bin");
    let item = &plan.layout.moves[0];
    crate::bt_downloader::completion::move_completion_item(
        &item.src,
        &item.dst,
        item.expected_len,
        false,
        false,
        false,
    )
    .unwrap();
    assert_eq!(std::fs::read(&item.dst).unwrap(), b"torrent");
    assert_eq!(std::fs::read(root.join("a.bin")).unwrap(), b"referenced");
    assert_eq!(std::fs::read(root.join("a (1).bin")).unwrap(), b"collision");
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn completion_verify_path_falls_back_to_existing_dst_on_retry() {
    let dir = unique_test_dir("verify_retry_dst");
    let stage = dir.join(".stage");
    let save = dir.join("Torrent");
    std::fs::create_dir_all(&stage)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::create_dir_all(&save)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let src = stage.join("a.bin");
    let dst = save.join("a.bin");
    std::fs::write(&src, b"staging residue")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::write(&dst, b"already moved")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

    let completion_move = crate::bt_downloader::completion::CompletionMove {
        src: src.clone(),
        dst: dst.clone(),
        expected_len: 13,
    };
    let resolved = crate::bt_downloader::completion::resolve_completion_verify_path(
        src.clone(),
        std::slice::from_ref(&completion_move),
        &HashSet::new(),
    );
    assert_eq!(resolved, src);

    std::fs::remove_file(&src)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let resolved = crate::bt_downloader::completion::resolve_completion_verify_path(
        src.clone(),
        std::slice::from_ref(&completion_move),
        &HashSet::from([dst.clone()]),
    );
    assert_eq!(resolved, dst);

    let no_retry = crate::bt_downloader::completion::resolve_completion_verify_path(
        src.clone(),
        &[completion_move],
        &HashSet::new(),
    );
    assert_eq!(no_retry, stage.join("a.bin"));

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

#[test]
fn completion_move_retry_overwrites_unverified_dst_from_staged_src() {
    let dir = unique_test_dir("retry_stale_dst_from_src");
    let stage = dir.join(".stage");
    let save = dir.join("Torrent");
    std::fs::create_dir_all(&stage)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::create_dir_all(&save)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let src = stage.join("a.bin");
    let dst = save.join("a.bin");
    std::fs::write(&src, b"fresh complete payload")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::write(&dst, b"stale")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

    let outcome = crate::bt_downloader::completion::move_completion_item(
        &src,
        &dst,
        b"fresh complete payload".len() as u64,
        true,
        true,
        false,
    );
    match outcome {
        Ok(crate::bt_downloader::completion::CompletionMoveOutcome::Moved) => {}
        other => panic!("unexpected completion move outcome: {other:?}"),
    }
    assert_eq!(
        std::fs::read(&dst).unwrap_or_default(),
        b"fresh complete payload"
    );
    assert!(!src.exists(), "staged src should be moved out");

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

#[test]
fn completion_move_retry_accepts_verified_dst_when_src_residue_remains() {
    let dir = unique_test_dir("retry_src_dst_residue");
    let stage = dir.join(".stage");
    let save = dir.join("Torrent");
    std::fs::create_dir_all(&stage)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::create_dir_all(&save)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let src = stage.join("a.bin");
    let dst = save.join("a.bin");
    std::fs::write(&src, b"payload")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::write(&dst, b"payload")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

    let outcome = crate::bt_downloader::completion::move_completion_item(
        &src,
        &dst,
        b"payload".len() as u64,
        true,
        true,
        true,
    );
    match outcome {
        Ok(crate::bt_downloader::completion::CompletionMoveOutcome::PriorSuccess) => {}
        other => panic!("unexpected completion move outcome: {other:?}"),
    }
    assert_eq!(std::fs::read(&dst).unwrap_or_default(), b"payload");
    assert!(
        !src.exists(),
        "verified prior success should clean staging residue when possible"
    );

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

#[test]
fn completion_move_retry_rejects_verified_dst_with_wrong_length() {
    let dir = unique_test_dir("retry_dst_wrong_len");
    let stage = dir.join(".stage");
    let save = dir.join("Torrent");
    std::fs::create_dir_all(&stage)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::create_dir_all(&save)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let src = stage.join("a.bin");
    let dst = save.join("a.bin");
    std::fs::write(&dst, b"payload plus trailing bytes")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

    let outcome = crate::bt_downloader::completion::move_completion_item(
        &src,
        &dst,
        b"payload".len() as u64,
        true,
        true,
        true,
    );
    match outcome {
        Ok(crate::bt_downloader::completion::CompletionMoveOutcome::MissingSource) => {}
        other => panic!("oversized dst must not be accepted: {other:?}"),
    }

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

#[test]
fn completion_move_retry_accepts_verified_zero_length_dst() {
    let dir = unique_test_dir("retry_dst_zero_len");
    let stage = dir.join(".stage");
    let save = dir.join("Torrent");
    std::fs::create_dir_all(&stage)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::create_dir_all(&save)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let src = stage.join("empty.bin");
    let dst = save.join("empty.bin");
    std::fs::write(&dst, b"")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

    let outcome =
        crate::bt_downloader::completion::move_completion_item(&src, &dst, 0, true, true, true);
    match outcome {
        Ok(crate::bt_downloader::completion::CompletionMoveOutcome::PriorSuccess) => {}
        other => panic!("zero-length dst with exact length should be accepted: {other:?}"),
    }

    if let Err(error) = std::fs::remove_dir_all(&dir)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

/// I-5 回归:status==3 + staging 残留与 save_dir 已有完整产物同名
/// (move 循环全部成功后,"copy 成功 remove 被阻塞"留下的副本)时,
/// rescue 必须留下残留(后台清理核对后再删),绝不 dedup 成 `Torrent (1)` 再覆写 DB 指针
/// (那会让真实产物变成无引用孤儿)。fast path 与 fallback 均须防御。
#[test]
fn rescue_ignores_residue_when_product_already_in_save_dir() {
    let save = unique_test_dir("rescue_residue");
    let task_id = "residue-task-01";
    // save_dir 内已有完整产物(3 文件)。
    let product = save.join("Torrent");
    std::fs::create_dir_all(product.join("sub"))
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::write(product.join("a.bin"), b"complete-a")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::write(product.join("b.bin"), b"complete-b")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::write(product.join("sub").join("c.bin"), b"complete-c")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    // staging 内同名残留(仅含 1 个文件的副本)。
    let stage = super::super::bt_stage_dir(&save.to_string_lossy(), task_id);
    let residue = stage.join("Torrent");
    std::fs::create_dir_all(&residue)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::write(residue.join("a.bin"), b"complete-a")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

    let input = vec![(
        task_id.to_string(),
        save.to_string_lossy().into_owned(),
        "Torrent".to_string(),
    )];
    let updates =
        crate::bt_downloader::completion::rescue_stranded_staging_files(&input, &HashMap::new());

    assert!(
        updates.is_empty(),
        "residue must not produce DB updates (would repoint file_name)"
    );
    assert!(
        !save.join("Torrent (1)").exists(),
        "residue must never be dedup-moved to 'Torrent (1)'"
    );
    // 完整产物原封不动。
    assert_eq!(
        std::fs::read(product.join("a.bin")).unwrap_or_default(),
        b"complete-a"
    );
    assert_eq!(
        std::fs::read(product.join("sub").join("c.bin")).unwrap_or_default(),
        b"complete-c"
    );
    if let Err(error) = std::fs::remove_dir_all(&save)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

/// 只选了 `A.mkv`，清理前进程被杀：暂存目录里未选的 `B.mkv` 只有边界字节，不能顶替成品；
/// 也可能是旧版本没搬完的文件，所以留在原处。
#[test]
fn rescue_leaves_unselected_boundary_bytes_alone() -> std::io::Result<()> {
    let save = unique_test_dir("rescue_unselected");
    let stage = super::super::bt_stage_dir(&save.to_string_lossy(), "partial");
    std::fs::create_dir_all(&stage)?;
    std::fs::write(save.join("A.mkv"), b"selected")?;
    std::fs::write(stage.join("B.mkv"), b"\0\0edge")?;
    let input = [(
        "partial".to_owned(),
        save.to_string_lossy().into_owned(),
        "A.mkv".to_owned(),
    )];
    let updates =
        crate::bt_downloader::completion::rescue_stranded_staging_files(&input, &HashMap::new());
    assert_eq!(updates, []);
    assert!(!save.join("B.mkv").exists());
    assert_eq!(std::fs::read(stage.join("B.mkv"))?, b"\0\0edge");
    assert_eq!(std::fs::read(save.join("A.mkv"))?, b"selected");
    std::fs::remove_dir_all(&save)
}

/// 旧版本先记完成再搬文件，暂存里可能是唯一一份：没有逐字节核对过已落位就不能删。
#[test]
fn rescue_never_drops_the_only_copy() -> std::io::Result<()> {
    // (成品名, 已落位, 没搬走, 保存目录里同名的外来文件)
    for (name, landed, stranded, foreign) in [
        // 内层目录搬到一半。
        ("Top", Some("Top/a.bin"), "Top/b.bin", None),
        // 等长分卷：同名文件属于别的任务。
        ("x.r00", Some("x.r00"), "x.r01", Some("x.r01")),
        // 成品本身也没搬走。
        ("a.bin", None, "b.bin", None),
    ] {
        let save = unique_test_dir("rescue_only_copy");
        let stage = super::super::bt_stage_dir(&save.to_string_lossy(), "partial");
        let put = |root: &std::path::Path, file: &str, bytes: &[u8]| {
            let path = root.join(file);
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(path, bytes)
        };
        put(&stage, landed.unwrap_or(name), b"landed")?;
        put(&stage, stranded, b"only copy")?;
        if let Some(file) = landed {
            put(&save, file, b"landed")?;
        }
        if let Some(file) = foreign {
            put(&save, file, b"different")?;
        }
        let input = [(
            "partial".to_owned(),
            save.to_string_lossy().into_owned(),
            name.to_owned(),
        )];
        crate::bt_downloader::completion::rescue_stranded_staging_files(&input, &HashMap::new());
        assert_eq!(std::fs::read(stage.join(stranded))?, b"only copy", "{name}");
        assert_eq!(
            std::fs::read(save.join(landed.unwrap_or(name)))?,
            b"landed",
            "{name}"
        );
        std::fs::remove_dir_all(&save)?;
    }
    Ok(())
}

#[test]
fn rescue_ignores_fallback_residue_when_container_child_already_landed() {
    let save = unique_test_dir("rescue_container_child_residue");
    let task_id = "container-residue-01";
    let product = save.join("Movie Pack");
    std::fs::create_dir_all(&product)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::write(product.join("movie.mkv"), b"complete-movie")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

    let stage = super::super::bt_stage_dir(&save.to_string_lossy(), task_id);
    std::fs::create_dir_all(&stage)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::write(stage.join("movie.mkv"), b"complete-movie")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

    let input = vec![(
        task_id.to_string(),
        save.to_string_lossy().into_owned(),
        "Movie Pack".to_string(),
    )];
    let updates =
        crate::bt_downloader::completion::rescue_stranded_staging_files(&input, &HashMap::new());

    assert!(
        updates.is_empty(),
        "container child residue must not repoint DB file_name"
    );
    assert!(
        !save.join("movie.mkv").exists(),
        "container child residue must not be moved into save_dir root"
    );
    assert_eq!(
        std::fs::read(product.join("movie.mkv")).unwrap_or_default(),
        b"complete-movie"
    );
    if let Err(error) = std::fs::remove_dir_all(&save)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

/// 哨兵复用:reuse_top 指向 save_dir 内已存在的**目录**(上次部分移动
/// 的自身产物)时,container 分支复用同名(merge 继续)而不 dedup 成
/// `Torrent (1)`;被外部占用为**文件**时放弃哨兵退回 fresh dedup
/// (防御 Windows rename(dir,file) 静默吞文件)。
#[test]
fn completion_layout_reuses_sentinel_top() {
    let save = unique_test_dir("sentinel");
    let stage = save.join(".stage");
    std::fs::create_dir_all(&stage)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let selected = completion_files(&["Torrent/a.bin", "Torrent/sub/b.bin"]);
    let claims = HashSet::new();

    // Case 1: dst 是目录(自身上次产物)→ 复用。
    std::fs::create_dir_all(save.join("Torrent"))
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let layout = crate::bt_downloader::completion::compute_completion_layout(
        crate::bt_downloader::completion::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &selected,
            all_selected: true,
            is_multi_file_torrent: true,
            custom_name: "",
            torrent_root_name: "Torrent",
            reuse_top: Some("Torrent"),
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        },
    )
    .expect("read completion destination");
    let top = match layout {
        Some(v) => v.top_level_name,
        None => panic!("layout should be Some"),
    };
    assert_eq!(top, "Torrent", "existing dir must be reused, not deduped");

    // Case 2: dst 被外部占用为文件 → 放弃哨兵,fresh dedup。
    std::fs::remove_dir_all(save.join("Torrent"))
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::write(save.join("Torrent"), b"unrelated user file")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let layout = crate::bt_downloader::completion::compute_completion_layout(
        crate::bt_downloader::completion::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &selected,
            all_selected: true,
            is_multi_file_torrent: true,
            custom_name: "",
            torrent_root_name: "Torrent",
            reuse_top: Some("Torrent"),
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        },
    )
    .expect("read completion destination");
    let top = match layout {
        Some(v) => v.top_level_name,
        None => panic!("layout should be Some"),
    };
    assert_ne!(
        top, "Torrent",
        "sentinel name occupied by a FILE must not be reused (would swallow it)"
    );

    // Case 3: 无哨兵 → 既有 dedup 行为(名字避开已存在文件)。
    let layout = crate::bt_downloader::completion::compute_completion_layout(
        crate::bt_downloader::completion::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &selected,
            all_selected: true,
            is_multi_file_torrent: true,
            custom_name: "",
            torrent_root_name: "Torrent",
            reuse_top: None,
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        },
    )
    .expect("read completion destination");
    let top = match layout {
        Some(v) => v.top_level_name,
        None => panic!("layout should be Some"),
    };
    assert_eq!(top, "Torrent (1)");

    if let Err(error) = std::fs::remove_dir_all(&save)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

/// rescue 必须把"与 current_file_name 精确同名的空壳目录"(fast-path
/// 命中场景,逐文件降级 move 后的残留骨架)删除而非当数据移动——
/// 否则 dedup 会把空壳移成 `<name> (1)/` 并污染 DB file_name。
#[test]
fn rescue_skips_empty_shell_dirs() {
    let save = unique_test_dir("rescue_shell");
    let task_id = "shelltask-0001";
    let stage = super::super::bt_stage_dir(&save.to_string_lossy(), task_id);
    // 空壳:与 current_file_name 同名、只含空目录树。
    std::fs::create_dir_all(stage.join("Torrent").join("sub"))
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

    let input = vec![(
        task_id.to_string(),
        save.to_string_lossy().into_owned(),
        "Torrent".to_string(),
    )];
    let updates =
        crate::bt_downloader::completion::rescue_stranded_staging_files(&input, &HashMap::new());

    assert!(
        updates.is_empty(),
        "empty shell must not produce DB updates"
    );
    assert!(
        !save.join("Torrent").exists() && !save.join("Torrent (1)").exists(),
        "empty shell must not be moved into save_dir"
    );
    assert!(!stage.join("Torrent").exists(), "empty shell is dropped");
    if let Err(error) = std::fs::remove_dir_all(&save)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

#[test]
fn completion_layout_propagates_destination_scan_error() {
    let root = unique_test_dir("completion_scan_error");
    std::fs::create_dir_all(&root).expect("create fixture");
    let save = root.join("not-a-directory");
    std::fs::write(&save, b"existing user data").expect("write destination blocker");
    let selected = completion_files(&["movie.mkv"]);
    let claims = HashSet::from(["movie.mkv".to_string()]);
    let result = crate::bt_downloader::completion::compute_completion_layout(
        crate::bt_downloader::completion::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &root.join(".stage"),
            selected_files: &selected,
            all_selected: true,
            is_multi_file_torrent: false,
            custom_name: "",
            torrent_root_name: "movie.mkv",
            reuse_top: None,
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        },
    );
    let error = match result {
        Err(error) => error,
        Ok(_) => panic!("destination scan failure must not produce a completion name"),
    };
    assert_eq!(error.kind(), std::io::ErrorKind::NotADirectory);
    assert_eq!(
        std::fs::read(&save).expect("read destination blocker"),
        b"existing user data"
    );
    std::fs::remove_dir_all(&root).expect("remove fixture");
}

// -------------------------------------------------------------------------
// compute_completion_layout — single-file branch sentinel-reuse guard
// (BUG-BT-SENTINEL-HIJACK): an occupied dst must never be REPLACE-moved
// into just because it matches a stale/cross-task sentinel name.
// -------------------------------------------------------------------------

#[test]
fn completion_layout_single_file_sentinel_rejects_occupied_dst() {
    let save = unique_test_dir("single_sentinel_occupied");
    let stage = save.join(".stage");
    std::fs::create_dir_all(&save)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    // 模拟另一同名任务已在 save_dir 落地同名产物。
    std::fs::write(save.join("movie.mkv"), b"someone else's file")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let selected = completion_files(&["movie.mkv"]);
    let claims = HashSet::new();

    let layout = crate::bt_downloader::completion::compute_completion_layout(
        crate::bt_downloader::completion::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &selected,
            all_selected: false,
            is_multi_file_torrent: false,
            custom_name: "",
            torrent_root_name: "Torrent",
            reuse_top: Some("movie.mkv"),
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        },
    )
    .expect("read completion destination");
    let top = match layout {
        Some(v) => v.top_level_name,
        None => panic!("layout should be Some"),
    };
    assert_ne!(
        top, "movie.mkv",
        "occupied sentinel name must not be reused (would REPLACE the other task's file)"
    );
    assert_eq!(top, "movie (1).mkv");
    if let Err(error) = std::fs::remove_dir_all(&save)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

/// 文件已落位、完成状态没记上：重试认回它，不能整份重下再多出一个「(1)」。
#[test]
fn completion_layout_single_file_retry_recognises_its_published_file() -> std::io::Result<()> {
    let save = unique_test_dir("single_sentinel_published");
    let stage = save.join(".stage");
    std::fs::create_dir_all(&stage)?;
    let selected = completion_files(&["movie.mkv"]);
    let published = std::fs::File::create(save.join("movie.mkv"))?;
    published.set_len(selected[0].len)?;
    drop(published);
    let claims = HashSet::new();
    let top = |staged: bool| -> std::io::Result<Option<String>> {
        if staged {
            std::fs::write(stage.join("movie.mkv"), b"staged")?;
        }
        let layout = crate::bt_downloader::completion::compute_completion_layout(
            crate::bt_downloader::completion::CompletionLayoutInput {
                save_dir: &save,
                stage_dir: &stage,
                selected_files: &selected,
                all_selected: true,
                is_multi_file_torrent: false,
                custom_name: "",
                torrent_root_name: "Torrent",
                reuse_top: Some("movie.mkv"),
                reuse_flat: None,
                allow_overwrite: false,
                claimed: &claims,
            },
        )?;
        Ok(layout.map(|layout| layout.top_level_name))
    };
    assert_eq!(top(false)?.as_deref(), Some("movie.mkv"));
    assert_eq!(top(true)?.as_deref(), Some("movie (1).mkv"));
    std::fs::remove_dir_all(&save)
}

#[test]
fn completion_layout_single_file_sentinel_reused_when_absent() {
    let save = unique_test_dir("single_sentinel_absent");
    let stage = save.join(".stage");
    std::fs::create_dir_all(&save)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let selected = completion_files(&["movie.mkv"]);
    let claims = HashSet::new();

    let layout = crate::bt_downloader::completion::compute_completion_layout(
        crate::bt_downloader::completion::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &selected,
            all_selected: false,
            is_multi_file_torrent: false,
            custom_name: "",
            torrent_root_name: "Torrent",
            reuse_top: Some("movie.mkv"),
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        },
    )
    .expect("read completion destination");
    let top = match layout {
        Some(v) => v.top_level_name,
        None => panic!("layout should be Some"),
    };
    assert_eq!(
        top, "movie.mkv",
        "legitimate retry with no on-disk conflict must reuse the sentinel name"
    );
    if let Err(error) = std::fs::remove_dir_all(&save)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

#[test]
fn completion_layout_single_file_claimed_set_avoids_name() {
    let save = unique_test_dir("single_claimed");
    let stage = save.join(".stage");
    std::fs::create_dir_all(&save)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let selected = completion_files(&["movie.mkv"]);
    let mut claimed = HashSet::new();
    claimed.insert("movie.mkv".to_string());

    let layout = crate::bt_downloader::completion::compute_completion_layout(
        crate::bt_downloader::completion::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &selected,
            all_selected: false,
            is_multi_file_torrent: false,
            custom_name: "",
            torrent_root_name: "Torrent",
            reuse_top: None,
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claimed,
        },
    )
    .expect("read completion destination");
    let top = match layout {
        Some(v) => v.top_level_name,
        None => panic!("layout should be Some"),
    };
    assert_eq!(
        top, "movie (1).mkv",
        "fresh dedup must avoid a name claimed by another concurrent task"
    );
    if let Err(error) = std::fs::remove_dir_all(&save)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}

// -------------------------------------------------------------------------
// rescue_stranded_staging_files — claims_by_dir avoidance: the recovery
// path is also subject to the cross-task sentinel-claim guard.
// -------------------------------------------------------------------------

#[test]
fn rescue_stranded_staging_files_avoids_claimed_name() {
    let save = unique_test_dir("rescue_claimed");
    std::fs::create_dir_all(&save)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    let task_id = "claimed-task-01";
    let stage = super::super::bt_stage_dir(&save.to_string_lossy(), task_id);
    std::fs::create_dir_all(&stage)
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
    std::fs::write(stage.join("data.bin"), b"payload")
        .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

    let save_dir_string = save.to_string_lossy().into_owned();
    let input = vec![(
        task_id.to_string(),
        save_dir_string.clone(),
        "data.bin".to_string(),
    )];
    let mut claimed = HashSet::new();
    claimed.insert("data.bin".to_string());
    let mut claims_by_dir = HashMap::new();
    claims_by_dir.insert(save_dir_string, claimed);

    let updates =
        crate::bt_downloader::completion::rescue_stranded_staging_files(&input, &claims_by_dir);

    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].0, task_id);
    assert_ne!(
        updates[0].1, "data.bin",
        "claimed name must not be reused by rescue (cross-task hijack)"
    );
    assert_eq!(updates[0].1, "data (1).bin");
    assert!(save.join("data (1).bin").exists());
    assert!(!stage.join("data.bin").exists());
    if let Err(error) = std::fs::remove_dir_all(&save)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
    }
}
