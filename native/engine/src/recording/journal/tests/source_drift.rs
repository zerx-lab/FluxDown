use std::io::Write as _;
use std::os::unix::fs::MetadataExt as _;

use super::*;
use crate::file_hash::hidden_birthtime::{Hidden, hide};
use crate::recording::fixtures::{birthtime, change_ctime};
use crate::recording::store::{committed_version, without_birthtime};

async fn drift(f: &Fixture, path: &Path, key: &str) -> Result<(String, FileProof), DownloadError> {
    let raw =
        f.db.get_config(key)
            .await?
            .ok_or_else(|| isolated("missing checkpoint"))?;
    let saved = committed_version(ID, key, &raw).ok_or_else(|| isolated("invalid binding"))?;
    change_ctime(path)?;
    let current = synced_file(path).await?;
    assert_ne!(saved, current.version);
    assert!(saved.same_after_rename(&current.version));
    Ok((raw, current))
}

/// `birthless`: the recorded track behaves as on a kernel without statx.
async fn fixture(birthless: bool) -> Result<(Fixture, Option<Hidden>), DownloadError> {
    let f = Fixture::new().await?;
    if !birthless {
        return Ok((f, None));
    }
    let hidden = hide(&f.video)?;
    let raw =
        f.db.get_config(VIDEO_KEY)
            .await?
            .ok_or_else(|| isolated("missing checkpoint"))?;
    f.db.set_config(VIDEO_KEY, &without_birthtime(&raw)).await?;
    Ok((f, Some(hidden)))
}

async fn delivery_after_drift(remux: bool, birthless: bool) -> Result<(), DownloadError> {
    let (mut f, _hidden) = fixture(birthless).await?;
    let control = Control::new(ID);
    let name = format!("stream.audio.m4a{TEMP_EXT}");
    let audio = f.root.0.join(&name);
    let (video_raw, video_proof) = drift(&f, &f.video, VIDEO_KEY).await?;
    let audio_state = if remux {
        f.db.record_audio_partial(ID, &name).await?;
        let mut track = Track::open(&f.db, &control, &audio, AUDIO_KEY, false, "audio").await?;
        track.append(1, b"", b"sound").await?;
        drop(track);
        Some(drift(&f, &audio, AUDIO_KEY).await?)
    } else {
        None
    };
    let delivery = begin(
        &f.db,
        ID,
        control.seal(true)?,
        &f.video,
        remux.then_some(audio.as_path()),
        &f.target,
    )
    .await?;
    let intent = Journal::decode(ID, &f.pending().await?)?;
    assert!(matches!(intent.phase, Phase::Intent));
    assert!(intent.video == video_proof);
    assert!(intent.audio.as_ref() == audio_state.as_ref().map(|(_, proof)| proof));
    let video_mark =
        f.db.get_config(VIDEO_KEY)
            .await?
            .ok_or_else(|| isolated("missing video"))?;
    assert_ne!(video_mark, video_raw);
    assert_eq!(
        committed_version(ID, VIDEO_KEY, &video_mark),
        Some(video_proof.version)
    );
    let audio_mark = f.db.get_config(AUDIO_KEY).await?;
    let output = if let Some((raw, proof)) = audio_state {
        assert_ne!(audio_mark.as_ref(), Some(&raw));
        assert_eq!(
            audio_mark
                .as_deref()
                .and_then(|raw| committed_version(ID, AUDIO_KEY, raw)),
            Some(proof.version)
        );
        fs::write(&f.target, b"muxed")?;
        b"muxed"
    } else {
        assert!(audio_mark.is_none());
        fs::rename(&f.video, &f.target)?;
        b"media"
    };
    landed(&f.db, ID, delivery, &f.target).await?;
    check_retirement(
        &mut f,
        &audio,
        &intent.operation,
        &video_mark,
        audio_mark,
        output,
    )
    .await
}

async fn check_retirement(
    f: &mut Fixture,
    audio: &Path,
    operation: &str,
    video_mark: &str,
    audio_mark: Option<String>,
    output: &[u8],
) -> Result<(), DownloadError> {
    let receipt = f.pending().await?;
    let record = Journal::decode(ID, &receipt)?;
    assert!(matches!(record.phase, Phase::Landed(_)));
    assert_eq!(record.operation, operation);
    f.db.update_task_status(ID, 3, "").await?;
    // An indexer may touch the published file or a leftover input before retirement.
    for path in [f.target.as_path(), f.video.as_path(), audio] {
        if path.try_exists()? {
            change_ctime(path)?;
        }
    }
    for pass in 0..2 {
        f.restart().await?;
        if pass == 0 {
            assert_eq!(f.pending().await?, receipt);
            assert_eq!(
                f.db.get_config(VIDEO_KEY).await?.as_deref(),
                Some(video_mark)
            );
            assert_eq!(f.db.get_config(AUDIO_KEY).await?, audio_mark);
            if audio_mark.is_some() {
                assert_eq!(fs::read(&f.video)?, b"media");
                assert_eq!(fs::read(audio)?, b"sound");
            }
        }
        reconcile(&f.db, ID).await?;
        assert!(f.db.recording_journal(ID).await?.is_none());
        assert!(f.db.get_config(VIDEO_KEY).await?.is_none());
        assert!(f.db.get_config(AUDIO_KEY).await?.is_none());
        assert!(!f.video.try_exists()? && !audio.try_exists()?);
        assert_eq!(fs::read(&f.target)?, output);
        let task =
            f.db.load_cleanup_task(ID)
                .await?
                .ok_or_else(|| isolated("missing task"))?;
        assert!(task.http_partial_name.is_empty() && task.audio_partial_name.is_empty());
    }
    f.db.close().await;
    Ok(())
}

#[tokio::test]
async fn rename_after_ctime_drift_retires_once() -> Result<(), DownloadError> {
    delivery_after_drift(false, false).await?;
    delivery_after_drift(false, true).await
}

#[tokio::test]
async fn remux_after_ctime_drift_retires_both_inputs_once() -> Result<(), DownloadError> {
    delivery_after_drift(true, false).await?;
    delivery_after_drift(true, true).await
}

async fn reject(f: &Fixture, raw: String, bytes: &[u8]) -> Result<(), DownloadError> {
    let before = synced_file(&f.video).await?;
    assert!(matches!(f.start().await, Err(DownloadError::Other(_))));
    assert!(f.db.recording_journal(ID).await?.is_none());
    assert_eq!(f.db.get_config(VIDEO_KEY).await?, Some(raw));
    assert!(synced_file(&f.video).await? == before);
    assert_eq!(fs::read(&f.video)?, bytes);
    assert!(!f.target.try_exists()?);
    f.db.close().await;
    Ok(())
}

#[tokio::test]
async fn same_inode_edit_with_restored_mtime_cannot_begin() -> Result<(), DownloadError> {
    for birthless in [false, true] {
        same_inode_edit_with_restored_mtime_is_rejected(birthless).await?;
    }
    Ok(())
}

async fn same_inode_edit_with_restored_mtime_is_rejected(
    birthless: bool,
) -> Result<(), DownloadError> {
    let (f, _hidden) = fixture(birthless).await?;
    let (raw, _) = drift(&f, &f.video, VIDEO_KEY).await?;
    let saved = committed_version(ID, VIDEO_KEY, &raw).ok_or_else(|| isolated("missing video"))?;
    let before = fs::metadata(&f.video)?;
    let mut file = fs::OpenOptions::new().write(true).open(&f.video)?;
    file.write_all(b"mediX")?;
    file.set_modified(before.modified()?)?;
    drop(file);
    let after = fs::metadata(&f.video)?;
    assert_eq!(after.ino(), before.ino());
    assert_eq!(after.len(), before.len());
    assert_eq!(after.modified()?, before.modified()?);
    assert_eq!(birthtime(&after)?, birthtime(&before)?);
    let edited = synced_file(&f.video).await?;
    assert_ne!(saved, edited.version);
    assert!(saved.same_after_rename(&edited.version));
    reject(&f, raw, b"mediX").await
}

#[tokio::test]
async fn identical_replacement_cannot_begin() -> Result<(), DownloadError> {
    for birthless in [false, true] {
        identical_replacement_is_rejected(birthless).await?;
    }
    Ok(())
}

async fn identical_replacement_is_rejected(birthless: bool) -> Result<(), DownloadError> {
    let (f, _hidden) = fixture(birthless).await?;
    let raw =
        f.db.get_config(VIDEO_KEY)
            .await?
            .ok_or_else(|| isolated("missing video"))?;
    let original = f.root.0.join("original");
    fs::rename(&f.video, &original)?;
    let before = fs::metadata(&original)?;
    fs::write(&f.video, b"media")?;
    fs::File::open(&f.video)?.set_modified(before.modified()?)?;
    let after = fs::metadata(&f.video)?;
    assert_ne!(after.ino(), before.ino());
    assert_eq!(after.modified()?, before.modified()?);
    reject(&f, raw, b"media").await?;
    assert_eq!(fs::read(original)?, b"media");
    Ok(())
}

#[tokio::test]
async fn uncommitted_tail_cannot_begin_or_be_truncated() -> Result<(), DownloadError> {
    let f = Fixture::new().await?;
    let raw =
        f.db.get_config(VIDEO_KEY)
            .await?
            .ok_or_else(|| isolated("missing video"))?;
    let mut file = fs::OpenOptions::new().append(true).open(&f.video)?;
    let modified = file.metadata()?.modified()?;
    file.write_all(b"tail")?;
    file.set_modified(modified)?;
    drop(file);
    assert_eq!(fs::metadata(&f.video)?.modified()?, modified);
    reject(&f, raw, b"mediatail").await
}

#[tokio::test]
async fn hard_linked_source_cannot_begin() -> Result<(), DownloadError> {
    let f = Fixture::new().await?;
    let (raw, _) = drift(&f, &f.video, VIDEO_KEY).await?;
    let alias = f.root.0.join("alias");
    fs::hard_link(&f.video, &alias)?;
    assert_eq!(fs::metadata(&f.video)?.nlink(), 2);
    reject(&f, raw, b"media").await?;
    assert_eq!(fs::metadata(&alias)?.nlink(), 2);
    assert_eq!(fs::read(alias)?, b"media");
    Ok(())
}

#[tokio::test]
async fn edited_output_with_restored_mtime_stays_isolated() -> Result<(), DownloadError> {
    for birthless in [false, true] {
        edited_output_with_restored_mtime_is_isolated(birthless).await?;
    }
    Ok(())
}

async fn edited_output_with_restored_mtime_is_isolated(
    birthless: bool,
) -> Result<(), DownloadError> {
    let (f, _hidden) = fixture(birthless).await?;
    f.publish().await?;
    f.db.update_task_status(ID, 3, "").await?;
    let pending = f.pending().await?;
    let before = fs::metadata(&f.target)?;
    change_ctime(&f.target)?;
    let mut file = fs::OpenOptions::new().write(true).open(&f.target)?;
    file.write_all(b"mediX")?;
    file.set_modified(before.modified()?)?;
    drop(file);
    assert_eq!(fs::metadata(&f.target)?.ino(), before.ino());
    assert!(reconcile(&f.db, ID).await.is_err());
    assert_eq!(f.pending().await?, pending);
    assert_eq!(fs::read(&f.target)?, b"mediX");
    f.db.close().await;
    Ok(())
}
