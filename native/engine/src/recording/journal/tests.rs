use std::fs;

use super::*;
use crate::path_guard::TEMP_EXT;
use crate::recording::{Control, store::Track};

mod source_drift;

const ID: &str = "stream";
const VIDEO_KEY: &str = "hls_resume_stream";
const AUDIO_KEY: &str = "hls_audio_resume_stream";

#[tokio::test]
async fn create_nested_recording_directory_syncs_only_new_entries() -> Result<(), DownloadError> {
    let root = Directory::new()?;
    let path = root.0.join("new/nested/file.ts");
    ensure_parent(&path).await?;
    assert!(root.0.join("new/nested").is_dir());
    ensure_parent(&path).await?;
    Ok(())
}

#[tokio::test]
async fn existing_search_only_ancestor_does_not_block_recording_barrier()
-> Result<(), DownloadError> {
    use std::os::unix::fs::PermissionsExt as _;
    let root = Directory::new()?;
    let parent = root.0.join("writable");
    fs::create_dir(&parent)?;
    let original = fs::metadata(&root.0)?.permissions();
    fs::set_permissions(&root.0, fs::Permissions::from_mode(0o111))?;
    let result = async {
        let file = parent.join("new/nested/stream.ts");
        ensure_parent(&file).await?;
        fs::write(&file, b"media")?;
        sync_parents(&file).await?;
        Ok::<_, DownloadError>(())
    }
    .await;
    fs::set_permissions(&root.0, original)?;
    result
}

#[tokio::test]
async fn remount_receipt_verifies_content_and_identity_but_old_receipts_do_not()
-> Result<(), DownloadError> {
    let f = Fixture::new().await?;
    f.publish().await?;
    f.db.update_task_status(ID, 3, "").await?;
    let mut record = Journal::decode(ID, &f.pending().await?)?;
    let Phase::Landed(receipt) = &mut record.phase else {
        unreachable!()
    };
    let actual = synced_file(&f.target).await?;
    let PersistentFileVersion::Unix { device, .. } = &mut receipt.primary.version else {
        unreachable!()
    };
    *device ^= 1;
    let remounted = record.encode()?;
    f.db.set_config("recording_seal_stream", &remounted).await?;
    let mut record = Journal::decode(ID, &remounted)?;
    let Phase::Landed(receipt) = &mut record.phase else {
        unreachable!()
    };
    receipt.primary.digest = None;
    receipt.primary.created = None;
    f.db.set_config("recording_seal_stream", &record.encode()?)
        .await?;
    assert!(reconcile(&f.db, ID).await.is_err());
    let mut record = Journal::decode(ID, &remounted)?;
    let Phase::Landed(receipt) = &mut record.phase else {
        unreachable!()
    };
    receipt.primary.digest = Some([0; 32]);
    f.db.set_config("recording_seal_stream", &record.encode()?)
        .await?;
    assert!(reconcile(&f.db, ID).await.is_err());
    let Phase::Landed(receipt) = &mut record.phase else {
        unreachable!()
    };
    receipt.primary.digest = actual.digest;
    receipt.primary.path = f.target.with_file_name("other.ts");
    f.db.set_config("recording_seal_stream", &record.encode()?)
        .await?;
    assert!(reconcile(&f.db, ID).await.is_err());
    f.db.set_config("recording_seal_stream", &remounted).await?;
    reconcile(&f.db, ID).await?;
    assert!(f.db.recording_journal(ID).await?.is_none());
    assert_eq!(fs::read(&f.target)?, b"media");
    f.db.close().await;
    Ok(())
}

/// FAT, exFAT and FUSE volumes may renumber every file on the next mount.
#[tokio::test]
async fn renumbered_output_is_confirmed_only_by_its_content() -> Result<(), DownloadError> {
    let f = Fixture::new().await?;
    let hidden = crate::file_hash::hidden_birthtime::hide(&f.video)?;
    let raw = f.db.get_config(VIDEO_KEY).await?.expect("checkpoint");
    let raw = crate::recording::store::without_birthtime(&raw);
    f.db.set_config(VIDEO_KEY, &raw).await?;
    f.publish().await?;
    f.db.update_task_status(ID, 3, "").await?;
    let mut record = Journal::decode(ID, &f.pending().await?)?;
    let Phase::Landed(receipt) = &mut record.phase else {
        unreachable!()
    };
    let PersistentFileVersion::Unix { device, inode, .. } = &mut receipt.primary.version else {
        unreachable!()
    };
    *device ^= 1;
    *inode ^= 1;
    let digest = receipt.primary.digest;
    assert!(digest.is_some());
    let renumbered = record.encode()?;
    for wrong in [None, Some([0; 32])] {
        let Phase::Landed(receipt) = &mut record.phase else {
            unreachable!()
        };
        receipt.primary.digest = wrong;
        f.db.set_config("recording_seal_stream", &record.encode()?)
            .await?;
        assert!(reconcile(&f.db, ID).await.is_err());
    }
    f.db.set_config("recording_seal_stream", &renumbered)
        .await?;
    drop(hidden);
    assert!(
        reconcile(&f.db, ID).await.is_err(),
        "stable numbers must still match"
    );
    let _hidden = crate::file_hash::hidden_birthtime::hide(&f.target)?;
    reconcile(&f.db, ID).await?;
    assert!(f.db.recording_journal(ID).await?.is_none());
    assert_eq!(fs::read(&f.target)?, b"media");
    f.db.close().await;
    Ok(())
}

use crate::recording::fixtures::Directory;

struct Fixture {
    db: Db,
    root: Directory,
    video: PathBuf,
    target: PathBuf,
}

impl Fixture {
    async fn new() -> Result<Self, DownloadError> {
        let root = Directory::new()?;
        let db = Db::open(&root.0).await?;
        Self::prepare(db, root, ID).await
    }

    async fn prepare(db: Db, root: Directory, id: &str) -> Result<Self, DownloadError> {
        db.insert_task(
            id,
            "https://example.test/live?token=secret",
            "stream.ts",
            root.0
                .to_str()
                .ok_or_else(|| isolated("non-UTF-8 fixture"))?,
            1,
            0,
            "",
            "",
            "",
            1,
        )
        .await?;
        let video = root.0.join(format!("stream.ts{TEMP_EXT}"));
        let target = root.0.join("stream.ts");
        let control = Control::new(id);
        let key = format!("hls_resume_{id}");
        let mut track = Track::open(&db, &control, &video, &key, false, "video").await?;
        track.append(1, b"", b"media").await?;
        drop(track);
        Ok(Self {
            db,
            root,
            video,
            target,
        })
    }

    async fn restart(&mut self) -> Result<(), DownloadError> {
        self.db.close().await;
        self.db = Db::open(&self.root.0).await?;
        Ok(())
    }

    async fn assert_isolated_twice(&mut self, expected: &str) -> Result<(), DownloadError> {
        let checkpoint = self
            .db
            .get_config(VIDEO_KEY)
            .await?
            .ok_or_else(|| isolated("missing video checkpoint"))?;
        let completion = self.db.completed_recording_location(ID).await?;
        let output = synced_file(&self.target).await?;
        for _ in 0..2 {
            self.restart().await?;
            assert!(reconcile(&self.db, ID).await.is_err(), "must isolate");
            assert_eq!(self.pending().await?, expected);
            assert_eq!(
                self.db.get_config(VIDEO_KEY).await?.as_ref(),
                Some(&checkpoint)
            );
            assert_eq!(self.db.completed_recording_location(ID).await?, completion);
            assert!(synced_file(&self.target).await? == output);
            assert!(!self.video.try_exists()?);
        }
        Ok(())
    }

    async fn start(&self) -> Result<Delivery, DownloadError> {
        begin(
            &self.db,
            ID,
            Control::new(ID).seal(true)?,
            &self.video,
            None,
            &self.target,
        )
        .await
    }

    async fn publish(&self) -> Result<(), DownloadError> {
        let delivery = self.start().await?;
        fs::rename(&self.video, &self.target)?;
        landed(&self.db, ID, delivery, &self.target).await
    }

    async fn pending(&self) -> Result<String, DownloadError> {
        self.db
            .recording_journal(ID)
            .await?
            .ok_or_else(|| isolated("missing pending delivery"))
    }
}

#[tokio::test]
async fn intent_survives_duplicate_writer_and_published_file_without_receipt()
-> Result<(), DownloadError> {
    let mut f = Fixture::new().await?;
    reconcile(&f.db, ID).await?;
    assert!(f.db.get_config(VIDEO_KEY).await?.is_some());
    let wrong = Control::new("other").seal(true)?;
    begin(&f.db, ID, wrong, &f.video, None, &f.target)
        .await
        .expect_err("foreign ticket");
    assert!(f.db.recording_journal(ID).await?.is_none());
    f.start().await?;
    let intent = f.pending().await?;
    assert!(!intent.contains("secret"));
    f.start().await.expect_err("must not overwrite intent");
    fs::rename(&f.video, &f.target)?;
    f.assert_isolated_twice(&intent).await?;
    assert_eq!(fs::read(&f.target)?, b"media");
    f.db.close().await;
    Ok(())
}

#[tokio::test]
async fn failed_begin_and_landing_preserve_the_last_durable_state() -> Result<(), DownloadError> {
    let mut f = Fixture::new().await?;
    let checkpoint = f.db.get_config(VIDEO_KEY).await?.expect("checkpoint");
    sqlx::query(
        "CREATE TRIGGER reject_begin BEFORE INSERT ON config
         WHEN NEW.key = 'recording_seal_stream'
         BEGIN SELECT RAISE(ABORT, 'intent failure'); END",
    )
    .execute(f.db.pool())
    .await
    .expect("install intent fault");
    assert!(matches!(f.start().await, Err(DownloadError::Db(_))));
    f.restart().await?;
    assert!(f.db.recording_journal(ID).await?.is_none());
    assert_eq!(f.db.get_config(VIDEO_KEY).await?, Some(checkpoint));
    assert_eq!(fs::read(&f.video)?, b"media");
    assert!(!f.target.try_exists()?);
    sqlx::query("DROP TRIGGER reject_begin")
        .execute(f.db.pool())
        .await
        .expect("remove intent fault");

    let delivery = f.start().await?;
    let intent = f.pending().await?;
    fs::rename(&f.video, &f.target)?;
    sqlx::query(
        "CREATE TRIGGER reject_landed BEFORE UPDATE ON config
         WHEN OLD.key = 'recording_seal_stream'
         BEGIN SELECT RAISE(ABORT, 'receipt failure'); END",
    )
    .execute(f.db.pool())
    .await
    .expect("install landing fault");
    assert!(matches!(
        landed(&f.db, ID, delivery, &f.target).await,
        Err(DownloadError::Db(_))
    ));
    // Neither a completed task nor an existing file can manufacture a receipt.
    f.db.update_task_status(ID, 3, "").await?;
    f.assert_isolated_twice(&intent).await?;
    f.db.close().await;
    Ok(())
}

#[tokio::test]
async fn missing_sidecar_blocks_landing_and_retirement() -> Result<(), DownloadError> {
    for before_receipt in [true, false] {
        let mut f = Fixture::new().await?;
        let audio = f.root.0.join("stream.audio.m4a");
        f.db.add_task_artifact(ID, "stream.audio.m4a").await?;
        let delivery = f.start().await?;
        let intent = f.pending().await?;
        fs::rename(&f.video, &f.target)?;
        if before_receipt {
            landed(&f.db, ID, delivery, &f.target)
                .await
                .expect_err("missing artifact at publication");
            assert_eq!(f.pending().await?, intent);
        } else {
            fs::write(&audio, b"sound")?;
            landed(&f.db, ID, delivery, &f.target).await?;
            f.db.update_task_status(ID, 3, "").await?;
            fs::remove_file(&audio)?;
        }
        let pending = f.pending().await?;
        f.assert_isolated_twice(&pending).await?;
        assert!(!audio.try_exists()?);
        f.db.close().await;
    }
    Ok(())
}

#[tokio::test]
async fn retirement_failure_rolls_back_both_tracks_after_unlink() -> Result<(), DownloadError> {
    let mut f = Fixture::new().await?;
    let name = format!("stream.audio.m4a{TEMP_EXT}");
    let audio = f.root.0.join(&name);
    f.db.record_audio_partial(ID, &name).await?;
    let control = Control::new(ID);
    let mut track = Track::open(&f.db, &control, &audio, AUDIO_KEY, false, "audio").await?;
    track.append(1, b"", b"sound").await?;
    drop(track);
    let delivery = begin(
        &f.db,
        ID,
        control.seal(true)?,
        &f.video,
        Some(&audio),
        &f.target,
    )
    .await?;
    fs::write(&f.target, b"muxed")?;
    landed(&f.db, ID, delivery, &f.target).await?;
    f.db.update_task_status(ID, 3, "").await?;
    let receipt = f.pending().await?;
    let video_mark = f.db.get_config(VIDEO_KEY).await?.expect("video");
    let audio_mark = f.db.get_config(AUDIO_KEY).await?.expect("audio");
    let output = synced_file(&f.target).await?;
    // Keep both inodes allocated across unlink and reuse of the pathnames.
    let _video_inode = fs::File::open(&f.video)?;
    let _audio_inode = fs::File::open(&audio)?;
    // Fail the last statement, after deleting the journal and clearing task names.
    sqlx::query(
        "CREATE TRIGGER reject_retire BEFORE DELETE ON config
         WHEN OLD.key = 'hls_audio_resume_stream'
         BEGIN SELECT RAISE(ABORT, 'retirement failure'); END",
    )
    .execute(f.db.pool())
    .await
    .expect("install retirement fault");
    assert!(matches!(
        reconcile(&f.db, ID).await,
        Err(DownloadError::Db(_))
    ));
    assert!(!f.video.try_exists()? && !audio.try_exists()?);
    f.restart().await?;
    assert_eq!(f.pending().await?, receipt);
    assert_eq!(f.db.get_config(VIDEO_KEY).await?, Some(video_mark));
    assert_eq!(f.db.get_config(AUDIO_KEY).await?, Some(audio_mark));
    let task = f.db.load_cleanup_task(ID).await?.expect("completed task");
    assert_eq!(task.audio_partial_name, name);
    assert_eq!(task.http_partial_name, format!("stream.ts{TEMP_EXT}"));
    sqlx::query("DROP TRIGGER reject_retire")
        .execute(f.db.pool())
        .await
        .expect("remove retirement fault");

    // Reused paths must not be unlinked during a retry, even for equal lengths.
    fs::write(&audio, b"other")?;
    fs::write(&f.video, b"their")?;
    for _ in 0..2 {
        f.restart().await?;
        reconcile(&f.db, ID).await?;
        assert!(f.db.recording_journal(ID).await?.is_none());
        assert!(f.db.get_config(VIDEO_KEY).await?.is_none());
        assert!(f.db.get_config(AUDIO_KEY).await?.is_none());
        let task = f.db.load_cleanup_task(ID).await?.expect("completed task");
        assert!(task.http_partial_name.is_empty() && task.audio_partial_name.is_empty());
        assert!(synced_file(&f.target).await? == output);
        assert_eq!(fs::read(&audio)?, b"other");
        assert_eq!(fs::read(&f.video)?, b"their");
    }
    f.db.close().await;
    Ok(())
}

#[tokio::test]
#[ignore = "requires a disposable PostgreSQL database (set PG_TEST_URL)"]
async fn pg_recording_receipt_survives_reconnect_and_retires_once() -> Result<(), DownloadError> {
    crate::recording::fixtures::with_pg(check_pg_receipt).await
}

async fn check_pg_receipt(url: String) -> Result<(), DownloadError> {
    let id = uuid::Uuid::new_v4().to_string();
    let key = format!("hls_resume_{id}");
    let mut f = Fixture::prepare(Db::connect(&url).await?, Directory::new()?, &id).await?;
    let delivery = begin(
        &f.db,
        &id,
        Control::new(&id).seal(true)?,
        &f.video,
        None,
        &f.target,
    )
    .await?;
    fs::rename(&f.video, &f.target)?;
    landed(&f.db, &id, delivery, &f.target).await?;
    let receipt =
        f.db.recording_journal(&id)
            .await?
            .ok_or_else(|| isolated("missing receipt"))?;
    let checkpoint =
        f.db.get_config(&key)
            .await?
            .ok_or_else(|| isolated("missing checkpoint"))?;
    let output = synced_file(&f.target).await?;
    for completed in [false, true] {
        if completed {
            f.db.update_task_status(&id, 3, "").await?;
        }
        for _ in 0..2 {
            f.db.close().await;
            f.db = Db::connect(&url).await?;
            if completed {
                reconcile(&f.db, &id).await?;
                assert!(f.db.recording_journal(&id).await?.is_none());
                assert!(f.db.get_config(&key).await?.is_none());
            } else {
                assert!(reconcile(&f.db, &id).await.is_err(), "not completed");
                assert_eq!(f.db.recording_journal(&id).await?.as_ref(), Some(&receipt));
                assert_eq!(f.db.get_config(&key).await?.as_ref(), Some(&checkpoint));
                assert!(f.db.completed_recording_location(&id).await?.is_none());
            }
            assert!(synced_file(&f.target).await? == output);
            assert!(!f.video.try_exists()?);
        }
    }
    f.db.delete_task(&id).await?;
    f.db.close().await;
    Ok(())
}

#[tokio::test]
async fn late_receipt_cannot_land_a_new_intent_for_the_same_task() -> Result<(), DownloadError> {
    let f = Fixture::new().await?;
    let stale = f.start().await?;
    // Simulate clearing the earlier attempt while its publisher is delayed.
    f.db.delete_config("recording_seal_stream").await?;
    let current = f.start().await?;
    let intent = f.pending().await?;
    fs::rename(&f.video, &f.target)?;
    landed(&f.db, ID, stale, &f.target)
        .await
        .expect_err("old publisher must not acknowledge the new attempt");
    assert_eq!(f.pending().await?, intent);
    landed(&f.db, ID, current, &f.target).await?;
    f.db.close().await;
    Ok(())
}

#[tokio::test]
async fn pending_intent_blocks_track_reopen_after_restart() -> Result<(), DownloadError> {
    let mut f = Fixture::new().await?;
    f.start().await?;
    let intent = f.pending().await?;
    let watermark = f.db.get_config(VIDEO_KEY).await?;
    f.restart().await?;
    for resume in [true, false] {
        let control = Control::new(ID);
        let reopened = Track::open(&f.db, &control, &f.video, VIDEO_KEY, resume, "video").await;
        assert!(
            reopened.is_err(),
            "pending delivery reopened, resume={resume}"
        );
        assert_eq!(f.pending().await?, intent);
        assert_eq!(f.db.get_config(VIDEO_KEY).await?, watermark);
        assert_eq!(fs::read(&f.video)?, b"media");
    }
    f.db.close().await;
    Ok(())
}

#[tokio::test]
async fn retirement_releases_replaced_audio_before_later_task_removal() -> Result<(), DownloadError>
{
    let f = Fixture::new().await?;
    let name = format!("stream.audio.m4a{TEMP_EXT}");
    f.db.record_audio_partial(ID, &name).await?;
    let audio = f.root.0.join(name);
    let control = Control::new(ID);
    let mut track = Track::open(&f.db, &control, &audio, AUDIO_KEY, false, "audio").await?;
    track.append(1, b"", b"sound").await?;
    drop(track);
    let delivery = begin(
        &f.db,
        ID,
        control.seal(true)?,
        &f.video,
        Some(&audio),
        &f.target,
    )
    .await?;
    fs::write(&f.target, b"muxed")?;
    assert!(f.db.recording_owns_audio_input(ID, &audio).await?);
    assert!(!f.db.recording_owns_audio_input(ID, &f.video).await?);
    landed(&f.db, ID, delivery, &f.target).await?;
    assert!(!f.db.recording_owns_audio_input(ID, &audio).await?);
    f.db.update_task_status(ID, 3, "").await?;
    fs::rename(&audio, f.root.0.join("original"))?;
    fs::write(&audio, b"other")?;
    reconcile(&f.db, ID).await?;
    let task = f.db.load_cleanup_task(ID).await?.expect("completed task");
    assert!(task.audio_partial_name.is_empty() && task.http_partial_name.is_empty());
    assert_eq!(fs::read(audio)?, b"other");
    assert!(!f.video.exists());
    f.db.close().await;
    Ok(())
}

#[tokio::test]
async fn empty_audio_cleanup_only_unlinks_the_committed_file() -> Result<(), DownloadError> {
    for replacement in [None, Some(&b""[..]), Some(&b"foreign"[..])] {
        let f = Fixture::new().await?;
        let name = format!("stream.audio.m4a{TEMP_EXT}");
        let audio = f.root.0.join(&name);
        f.db.record_audio_partial(ID, &name).await?;
        let control = Control::new(ID);
        drop(Track::open(&f.db, &control, &audio, AUDIO_KEY, false, "audio").await?);
        let delivery = f.start().await?;
        if let Some(bytes) = replacement {
            fs::rename(&audio, f.root.0.join("original"))?;
            fs::write(&audio, bytes)?;
        }
        delivery.remove_empty_audio(&f.db, &audio).await?;
        if let Some(bytes) = replacement {
            assert_eq!(fs::read(&audio)?, bytes);
        } else {
            assert!(!audio.try_exists()?);
        }
        assert!(f.db.audio_partial_name(ID).await?.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn same_size_foreign_audio_is_not_a_committed_source() -> Result<(), DownloadError> {
    let f = Fixture::new().await?;
    let name = format!("stream.audio.m4a{TEMP_EXT}");
    f.db.record_audio_partial(ID, &name).await?;
    let audio = f.root.0.join(name);
    let control = Control::new(ID);
    let mut track = Track::open(&f.db, &control, &audio, AUDIO_KEY, false, "audio").await?;
    track.append(1, b"", b"sound").await?;
    drop(track);
    let checkpoint = f.db.get_config(AUDIO_KEY).await?;
    f.start().await.expect_err("must not omit committed audio");
    assert!(f.db.recording_journal(ID).await?.is_none());
    assert_eq!(f.db.get_config(AUDIO_KEY).await?, checkpoint);
    assert_eq!(fs::read(&audio)?, b"sound");
    fs::rename(&audio, f.root.0.join("original"))?;
    fs::write(&audio, b"other")?;
    begin(
        &f.db,
        ID,
        Control::new(ID).seal(true)?,
        &f.video,
        Some(&audio),
        &f.target,
    )
    .await
    .expect_err("audio replaced");
    assert!(f.db.recording_journal(ID).await?.is_none());
    assert_eq!(fs::read(audio)?, b"other");
    f.db.close().await;
    Ok(())
}

#[tokio::test]
async fn directory_barrier_failure_keeps_intent_across_restart() -> Result<(), DownloadError> {
    let mut f = Fixture::new().await?;
    f.target = f.root.0.join("unavailable/output.ts");
    let error = f.start().await.expect_err("target directory absent");
    assert!(matches!(&error, DownloadError::Io(e) if e.kind() == std::io::ErrorKind::NotFound));
    let intent = f.pending().await?;
    f.restart().await?;
    reconcile(&f.db, ID)
        .await
        .expect_err("unconfirmed directory sync");
    assert_eq!(f.pending().await?, intent);
    assert_eq!(fs::read(&f.video)?, b"media");
    f.db.close().await;
    Ok(())
}

#[tokio::test]
async fn completed_missing_output_stays_isolated_across_two_restarts() -> Result<(), DownloadError>
{
    let mut f = Fixture::new().await?;
    f.publish().await?;
    let receipt = f.pending().await?;
    f.db.update_task_status(ID, 3, "").await?;
    fs::rename(&f.target, f.root.0.join("original"))?;
    for _ in 0..2 {
        f.restart().await?;
        reconcile(&f.db, ID)
            .await
            .expect_err("missing completed output");
        assert_eq!(f.pending().await?, receipt);
        assert!(f.db.get_config(VIDEO_KEY).await?.is_some());
    }
    fs::write(&f.target, b"media")?;
    reconcile(&f.db, ID)
        .await
        .expect_err("different inode, identical size and content");
    assert_eq!(f.pending().await?, receipt);
    f.db.close().await;
    Ok(())
}

#[tokio::test]
async fn postprocessing_move_retires_only_after_matching_completion() -> Result<(), DownloadError> {
    let mut f = Fixture::new().await?;
    let original = f.root.0.join("original");
    fs::create_dir(&original)?;
    f.target = original.join("stream.ts");
    let delivery = f.start().await?;
    let dir = f.root.0.join("new/category");
    fs::create_dir_all(&dir)?;
    let output = dir.join("converted.mp4");
    fs::write(&output, b"converted content")?;
    landed(&f.db, ID, delivery, &output).await?;
    let receipt = f.pending().await?;
    f.restart().await?;
    reconcile(&f.db, ID)
        .await
        .expect_err("receipt without completion");
    f.db.update_task_status(ID, 3, "").await?;
    reconcile(&f.db, ID)
        .await
        .expect_err("wrong completion path");
    assert_eq!(f.pending().await?, receipt);
    f.db.set_task_location(ID, dir.to_str().expect("UTF-8 fixture"), "converted.mp4")
        .await?;
    fs::remove_dir(&original)?;
    reconcile(&f.db, ID)
        .await
        .expect_err("source directory barrier unavailable");
    assert_eq!(f.pending().await?, receipt);
    fs::create_dir(&original)?;
    f.restart().await?;
    reconcile(&f.db, ID).await?;
    assert!(f.db.recording_journal(ID).await?.is_none());
    assert!(f.db.get_config(VIDEO_KEY).await?.is_none());
    assert_eq!(fs::read(output)?, b"converted content");
    assert!(!f.video.exists(), "mux inputs must not leak after recovery");
    f.db.close().await;
    Ok(())
}

#[tokio::test]
async fn replaced_mux_input_is_never_removed_on_recovery() -> Result<(), DownloadError> {
    let mut f = Fixture::new().await?;
    let delivery = f.start().await?;
    fs::write(&f.target, b"converted")?;
    landed(&f.db, ID, delivery, &f.target).await?;
    f.db.update_task_status(ID, 3, "").await?;
    fs::rename(&f.video, f.root.0.join("displaced"))?;
    fs::write(&f.video, b"other")?;
    f.restart().await?;
    reconcile(&f.db, ID).await?;
    assert_eq!(fs::read(&f.video)?, b"other");
    assert_eq!(fs::read(&f.target)?, b"converted");
    f.db.close().await;
    Ok(())
}

#[tokio::test]
async fn changed_sidecar_blocks_retirement_of_matching_primary() -> Result<(), DownloadError> {
    let f = Fixture::new().await?;
    let audio = f.root.0.join("stream.audio.m4a");
    fs::write(&audio, b"sound")?;
    f.db.add_task_artifact(ID, "stream.audio.m4a").await?;
    f.publish().await?;
    let receipt = f.pending().await?;
    f.db.update_task_status(ID, 3, "").await?;
    fs::write(&audio, b"truncated audio")?;
    reconcile(&f.db, ID)
        .await
        .expect_err("sidecar no longer matches");
    assert_eq!(f.pending().await?, receipt);
    f.db.close().await;
    Ok(())
}

#[tokio::test]
async fn same_identity_reconciliation_does_not_reread_media() -> Result<(), DownloadError> {
    let f = Fixture::new().await?;
    f.publish().await?;
    f.db.update_task_status(ID, 3, "").await?;
    let mut record = Journal::decode(ID, &f.pending().await?)?;
    let Phase::Landed(ref mut receipt) = record.phase else {
        unreachable!()
    };
    let actual = synced_file(&f.target).await?;
    // Raw publication reuses the writer's incremental hash.
    assert_eq!(receipt.primary.digest, actual.digest);
    // On the same device the full identity is sufficient: the optional
    // remount digest is consulted only when the device number changes.
    receipt.primary.digest = Some([0; 32]);
    f.db.set_config("recording_seal_stream", &record.encode()?)
        .await?;
    reconcile(&f.db, ID).await?;
    assert!(f.db.recording_journal(ID).await?.is_none());
    assert_eq!(fs::read(&f.target)?, b"media");
    f.db.close().await;
    Ok(())
}

#[tokio::test]
async fn transformed_output_has_durable_exact_identity_without_hashing_again()
-> Result<(), DownloadError> {
    let f = Fixture::new().await?;
    let delivery = f.start().await?;
    // A muxed file is a different object, not a rename of the recorded track.
    fs::write(&f.target, b"new muxed output")?;
    landed(&f.db, ID, delivery, &f.target).await?;
    f.db.update_task_status(ID, 3, "").await?;
    let mut record = Journal::decode(ID, &f.pending().await?)?;
    let Phase::Landed(ref mut receipt) = record.phase else {
        unreachable!()
    };
    assert!(receipt.primary.digest.is_none());
    let original = record.encode()?;
    let Phase::Landed(ref mut receipt) = record.phase else {
        unreachable!()
    };
    let PersistentFileVersion::Unix { device, .. } = &mut receipt.primary.version else {
        unreachable!()
    };
    *device ^= 1;
    f.db.set_config("recording_seal_stream", &record.encode()?)
        .await?;
    assert!(
        reconcile(&f.db, ID).await.is_err(),
        "no remount digest means no adoption"
    );
    f.db.set_config("recording_seal_stream", &original).await?;
    reconcile(&f.db, ID).await?;
    assert_eq!(fs::read(&f.target)?, b"new muxed output");
    assert!(!f.video.try_exists()?);
    assert!(f.db.recording_journal(ID).await?.is_none());
    f.db.close().await;
    Ok(())
}
