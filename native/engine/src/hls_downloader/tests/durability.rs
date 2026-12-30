//! 发布前落盘：每条轨、每个新产物各同步一次，失败时不发布。

use std::path::{Path, PathBuf};
use std::time::Duration;

use super::super::{CancellationToken, Control, FinalizeInput, run_hls_download_inner};
use super::{DownloadError, scratch_dir, static_server, vod_params};
use crate::db::Db;
use crate::hls_downloader::live::finalize_recording;
use crate::hls_downloader::root::RootRequest;
use crate::hls_downloader::segment::audio_resume_key;
use crate::hls_downloader::transfer::{finish_checkpoint, save_checkpoint};
use crate::intercept::noop;
use crate::job::DownloadParams;
use crate::output::sync_probe;

type TestResult = Result<(), Box<dyn std::error::Error>>;

/// 录制已结束、尚未收尾的任务；视频 `video`（5 字节），音轨 `audio!`（6 字节）。
struct Recorded {
    dir: PathBuf,
    params: DownloadParams,
    video: PathBuf,
    audio: PathBuf,
    /// 封装产物的临时路径。
    #[cfg(unix)]
    product: PathBuf,
}

impl Recorded {
    async fn new(task_id: &str) -> Result<Self, Box<dyn std::error::Error>> {
        let dir = scratch_dir(task_id);
        let db = Db::connect("sqlite::memory:").await?;
        let url = "http://127.0.0.1/v.m3u8";
        db.insert_task(
            task_id,
            url,
            "v.ts",
            &dir.to_string_lossy(),
            0,
            0,
            "",
            "",
            "",
            0,
        )
        .await?;
        db.set_config(&format!("hls_resume_{task_id}"), "1:5:0")
            .await?;
        db.set_config(&audio_resume_key(task_id), "1:6:0").await?;
        let recorded = Self {
            params: vod_params(task_id, url, &dir, &db, noop())?,
            video: dir.join("v.ts.fdownloading"),
            audio: dir.join("v.audio.m4a.fdownloading"),
            #[cfg(unix)]
            product: dir.join(format!(".{task_id}.mp4.mux.fdownloading")),
            dir,
        };
        std::fs::write(&recorded.video, b"video")?;
        std::fs::write(&recorded.audio, b"audio!")?;
        Ok(recorded)
    }

    async fn finalize(&self, ffmpeg: Option<&Path>, with_audio: bool) -> Result<(), DownloadError> {
        finalize_recording(
            &self.params,
            FinalizeInput {
                temp_path: self.video.clone(),
                dest_path: self.dir.join("v.ts"),
                save_dir: self.dir.clone(),
                audio_temp_path: with_audio.then(|| self.audio.clone()),
                ffmpeg: ffmpeg.map(Path::to_path_buf),
                actual_name: "v.ts".into(),
                resume_key: Some(self.resume_key()),
                is_fmp4: false,
                downloaded_bytes: 5,
                audio_bytes: if with_audio { 6 } else { 0 },
            },
            &CancellationToken::new(),
        )
        .await
        .map(drop)
    }

    fn resume_key(&self) -> String {
        format!("hls_resume_{}", self.params.task_id)
    }

    /// 两份 temp 与视频检查点都在，且没有任何成品。
    async fn assert_unpublished(&self) -> TestResult {
        assert_eq!(std::fs::read(&self.video)?, b"video");
        assert_eq!(std::fs::read(&self.audio)?, b"audio!");
        for name in ["v.ts", "v.mp4", "v.audio.m4a"] {
            assert!(!self.dir.join(name).exists(), "{name} was published");
        }
        assert!(
            self.params
                .db
                .get_config(&self.resume_key())
                .await?
                .is_some()
        );
        Ok(())
    }

    /// `body` 在末位参数（产物路径）存入 `$output` 后执行。
    #[cfg(unix)]
    fn fake_ffmpeg(&self, body: &str) -> Result<PathBuf, std::io::Error> {
        use std::os::unix::fs::PermissionsExt;
        let path = self.dir.join("ffmpeg");
        std::fs::write(&path, format!("#!/bin/sh\nfor output do :; done\n{body}\n"))?;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755))?;
        Ok(path)
    }
}

#[tokio::test]
async fn single_track_is_published_only_after_a_successful_sync() -> TestResult {
    let task = Recorded::new("sync-single").await?;
    sync_probe::fail(&task.video);
    let failed = task.finalize(None, false).await;
    assert!(matches!(failed, Err(DownloadError::Io(_))), "{failed:?}");
    task.assert_unpublished().await?;

    sync_probe::heal(&task.video);
    task.finalize(None, false).await?;
    assert_eq!(sync_probe::lengths(&task.video), [Some(5)]);
    assert_eq!(std::fs::read(task.dir.join("v.ts"))?, b"video");
    std::fs::remove_dir_all(&task.dir)?;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn merged_product_sync_failure_does_not_fall_back_to_separate_tracks() -> TestResult {
    let task = Recorded::new("sync-merged").await?;
    let ffmpeg = task.fake_ffmpeg("printf merged > \"$output\"")?;
    sync_probe::fail(&task.product);
    let failed = task.finalize(Some(&ffmpeg), true).await;
    assert!(matches!(failed, Err(DownloadError::Io(_))), "{failed:?}");
    task.assert_unpublished().await?;
    assert!(!task.product.exists());

    sync_probe::heal(&task.product);
    task.finalize(Some(&ffmpeg), true).await?;
    assert_eq!(sync_probe::lengths(&task.product), [Some(6)]);
    // 合并后即删除的两份 temp 不值得刷盘。
    assert_eq!(sync_probe::lengths(&task.video), []);
    assert_eq!(sync_probe::lengths(&task.audio), []);
    assert_eq!(std::fs::read(task.dir.join("v.mp4"))?, b"merged");
    std::fs::remove_dir_all(&task.dir)?;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn separate_tracks_are_both_synced_before_either_is_published() -> TestResult {
    let task = Recorded::new("sync-separate").await?;
    let ffmpeg = task.fake_ffmpeg("exit 1")?;
    sync_probe::fail(&task.audio);
    let failed = task.finalize(Some(&ffmpeg), true).await;
    assert!(matches!(failed, Err(DownloadError::Io(_))), "{failed:?}");
    task.assert_unpublished().await?;

    sync_probe::heal(&task.audio);
    task.finalize(Some(&ffmpeg), true).await?;
    assert_eq!(sync_probe::lengths(&task.audio), [Some(6)]);
    assert_eq!(sync_probe::lengths(&task.video).last(), Some(&Some(5)));
    assert_eq!(std::fs::read(task.dir.join("v.ts"))?, b"video");
    assert_eq!(std::fs::read(task.dir.join("v.audio.m4a"))?, b"audio!");
    std::fs::remove_dir_all(&task.dir)?;
    Ok(())
}

#[cfg(unix)]
#[tokio::test]
async fn converted_product_is_synced_before_it_replaces_the_source() -> TestResult {
    for fail in [true, false] {
        let task = Recorded::new(if fail {
            "sync-convert-err"
        } else {
            "sync-convert"
        })
        .await?;
        let ffmpeg = task.fake_ffmpeg("printf merged > \"$output\"")?;
        if fail {
            sync_probe::fail(&task.product);
        }
        task.finalize(Some(&ffmpeg), false).await?;
        assert_eq!(sync_probe::lengths(&task.video), [Some(5)]);
        assert!(!task.product.exists());
        if fail {
            // 原文件已发布且检查点已删：保留它完成任务，而不是让重试从头下载。
            assert!(!task.dir.join("v.mp4").exists());
            assert_eq!(std::fs::read(task.dir.join("v.ts"))?, b"video");
        } else {
            assert_eq!(sync_probe::lengths(&task.product), [Some(6)]);
            assert_eq!(std::fs::read(task.dir.join("v.mp4"))?, b"merged");
            assert!(!task.dir.join("v.ts").exists());
        }
        std::fs::remove_dir_all(&task.dir)?;
    }
    Ok(())
}

/// 从播放列表开始跑完整下载，返回目录与视频 temp 路径。
async fn download(
    task_id: &str,
    playlist: String,
    stop_at: Option<u64>,
) -> Result<(PathBuf, PathBuf), Box<dyn std::error::Error>> {
    let (address, _) = static_server(vec![
        ("/v.m3u8", playlist.into_bytes()),
        ("/s.ts", b"DATA".to_vec()),
    ])
    .await?;
    let dir = scratch_dir(task_id);
    let db = Db::connect("sqlite::memory:").await?;
    let url = format!("http://{address}/v.m3u8");
    let dir_text = dir.to_string_lossy();
    db.insert_task(task_id, &url, "v.ts", &dir_text, 0, 0, "", "", "", 0)
        .await?;
    let mut params = vod_params(task_id, &url, &dir, &db, noop())?;
    params.ffmpeg_path = Some(dir.join("missing-ffmpeg"));
    let temp = dir.join("v.ts.fdownloading");
    let cancel = params.cancel_token.clone();
    let control = Control::new(task_id);
    let stop = async {
        let Some(bytes) = stop_at else { return };
        while std::fs::metadata(&temp).map_or(0, |meta| meta.len()) < bytes {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        control.save();
        cancel.cancel();
    };
    let (finished, ()) = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(
            run_hls_download_inner(&mut params, &control, RootRequest::Fetch(None)),
            stop
        )
    })
    .await?;
    finished?;
    Ok((dir, temp))
}

#[tokio::test]
async fn vod_sync_count_does_not_grow_with_segments() -> TestResult {
    const SEGMENTS: usize = 40;
    let playlist = format!(
        "#EXTM3U\n#EXT-X-TARGETDURATION:1\n{}#EXT-X-ENDLIST\n",
        "#EXTINF:1,\ns.ts\n".repeat(SEGMENTS)
    );
    let (dir, temp) = download("sync-vod", playlist, None).await?;
    // 末次检查点与发布前各一次。
    assert_eq!(
        sync_probe::lengths(&temp),
        [Some(4 * SEGMENTS as u64), Some(4 * SEGMENTS as u64)]
    );
    assert_eq!(std::fs::read(dir.join("v.ts"))?, b"DATA".repeat(SEGMENTS));
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

/// 数据没能落盘时不得推进检查点：续传会跳过检查点声明的字节。
#[tokio::test]
async fn a_checkpoint_is_saved_only_after_its_data_is_synced() -> TestResult {
    let dir = scratch_dir("sync-checkpoint");
    let path = dir.join("v.ts.fdownloading");
    let db = Db::connect("sqlite::memory:").await?;
    let mut file = tokio::fs::File::create(&path).await?;
    tokio::io::AsyncWriteExt::write_all(&mut file, b"DATA").await?;
    sync_probe::fail(&path);
    let saved = save_checkpoint(&mut file, &path, &db, "k", "1:4:0").await;
    assert!(matches!(saved, Err(DownloadError::Io(_))), "{saved:?}");
    let mut fatal = Some(DownloadError::Cancelled);
    assert!(!finish_checkpoint(&mut file, &path, &db, "k", Some("1:4:0"), &mut fatal).await);
    assert!(!matches!(fatal, Some(DownloadError::Cancelled)));
    assert_eq!(db.get_config("k").await?, None);

    sync_probe::heal(&path);
    save_checkpoint(&mut file, &path, &db, "k", "1:4:0").await?;
    assert_eq!(sync_probe::lengths(&path), [Some(4)]);
    assert_eq!(db.get_config("k").await?.as_deref(), Some("1:4:0"));
    std::fs::remove_dir_all(dir)?;
    Ok(())
}

#[tokio::test]
async fn stopped_live_recording_is_synced_before_it_is_saved() -> TestResult {
    let playlist = "#EXTM3U\n#EXT-X-TARGETDURATION:1\n#EXT-X-MEDIA-SEQUENCE:7\n\
                    #EXTINF:1,\ns.ts\n#EXTINF:1,\ns.ts\n";
    let (dir, temp) = download("sync-live", playlist.into(), Some(8)).await?;
    assert_eq!(sync_probe::lengths(&temp), [Some(8)]);
    assert_eq!(std::fs::read(dir.join("v.ts"))?, b"DATADATA");
    std::fs::remove_dir_all(dir)?;
    Ok(())
}
