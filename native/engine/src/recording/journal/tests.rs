use std::fs;

use super::*;
use crate::downloader::TEMP_EXT;
use crate::recording::{Control, store::Track};

const ID: &str = "stream";
const VIDEO_KEY: &str = "hls_resume_stream";
const AUDIO_KEY: &str = "hls_audio_resume_stream";

#[test]
fn android_sync_includes_package_or_volume_but_not_protected_ancestors() {
    for root in [
        "/storage/emulated/10/Android/data/com.fluxdown.app",
        "/storage/ABCD-1234/Android/data/com.fluxdown.app",
        "/storage/emulated/0",
        "/storage/ABCD-1234",
        "/data/user/0/com.fluxdown.app",
        "/data/user_de/10/com.fluxdown.app",
        "/data/data/com.fluxdown.app",
    ] {
        let nested = Path::new(root).join("files/Download/Android/data/nested");
        assert_eq!(
            nested.ancestors().find(|p| android_storage_root(p)),
            Some(Path::new(root))
        );
    }
    assert!(!android_storage_root(Path::new("/storage/emulated")));
}

struct Directory(PathBuf);

impl Drop for Directory {
    fn drop(&mut self) {
        if let Err(error) = fs::remove_dir_all(&self.0) {
            assert!(
                std::thread::panicking(),
                "recording test cleanup failed: {error}"
            );
            eprintln!("recording test cleanup failed: {error}");
        }
    }
}

struct Fixture {
    db: Db,
    root: Directory,
    video: PathBuf,
    target: PathBuf,
}

impl Fixture {
    async fn new() -> Result<Self, DownloadError> {
        let path = std::env::temp_dir().join(format!("recording-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path)?;
        let root = Directory(path);
        let db = Db::open(&root.0).await?;
        db.insert_task(
            ID,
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
        let control = Control::new(ID);
        let mut track = Track::open(&db, &control, &video, VIDEO_KEY, false, "video").await?;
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
    f.restart().await?;
    reconcile(&f.db, ID)
        .await
        .expect_err("a file is not a receipt");
    assert_eq!(f.pending().await?, intent);
    assert_eq!(fs::read(&f.target)?, b"media");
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
    assert!(owns_audio_input(&f.db, ID, &audio).await?);
    assert!(!owns_audio_input(&f.db, ID, &f.video).await?);
    landed(&f.db, ID, delivery, &f.target).await?;
    assert!(!owns_audio_input(&f.db, ID, &audio).await?);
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
