//! 封装：单轨转换与音视频混流。

use crate::error::DownloadError;
use crate::job::DownloadParams;
use crate::logger::log_info;
use crate::naming::sanitize_filename;
use crate::output::claim_output_name_locked;
use crate::publication::ReusePublication;
use std::path::Path;
use std::sync::Arc;

pub(crate) fn force_ts_extension(name: &str) -> String {
    let clean;
    let name = if crate::naming::is_safe_filename_component(name) {
        name
    } else {
        clean = sanitize_filename(name);
        &clean
    };
    let stem = Path::new(name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(name);
    let ts = format!("{stem}.ts");
    if ts.len() > crate::naming::MAX_FILENAME_BYTES {
        sanitize_filename(&ts)
    } else {
        ts
    }
}

// ---------------------------------------------------------------------------
// 单轨转封装(best-effort)
// ---------------------------------------------------------------------------

/// [`convert_single`] 的产物。
pub(super) struct Converted {
    /// 最终文件，落库或回滚前不得复用。
    pub(super) path: Arc<Path>,
    /// 产物就是原文件改名(原样定稿换扩展名,如 fMP4 的 `.ts` → `.mp4`)。
    pub(super) moved_source: bool,
}

/// 把已定稿的单轨 `src` 按 `steps` 转封装 / 改扩展名,按占名协议落到 `<stem>.<ext>`。
/// 无需改动、取消、转封装或产物落盘失败时返回 `None`(保留 `src` 按原名完成):此时 `src`
/// 已发布、检查点已删,报错只会让重试从头下载,直播内容则无法找回。
/// 转封装产物不删除 `src`,由调用方在落库后清理。`src` 必须已同步。
pub(super) async fn convert_single(
    p: &DownloadParams,
    src: &Path,
    steps: &[crate::media_output::Step],
    (workspace, ffmpeg): (
        Option<&Arc<crate::media_plan::RemuxWorkspace>>,
        Option<&Path>,
    ),
    cancel: &tokio_util::sync::CancellationToken,
    companion_audio: bool,
    avoid: &std::collections::HashSet<String>,
) -> Option<Converted> {
    let (Some(parent), Some(stem), Ok(source)) = (
        src.parent(),
        src.file_stem().and_then(|s| s.to_str()),
        tokio::fs::metadata(src).await,
    ) else {
        return None;
    };
    let current_ext = src.extension().and_then(|e| e.to_str()).unwrap_or("");
    let expected_bytes = source.len();
    if !companion_audio {
        crate::landed_output::note(p, src).await;
    }
    // 停止录制时仍要转封装，只有停机放弃。
    let cancel = &cancel.child_token();
    let inputs = crate::media_output::MuxInputs {
        task_id: &p.task_id,
        video: src,
        audio: None,
        work_dir: parent,
        ffmpeg,
        expected_bytes,
        cancel,
        workspace,
    };
    let produced = crate::media_output::abandon_on_shutdown(
        &p.db,
        cancel,
        crate::media_output::produce(&inputs, steps),
    )
    .await;
    let (from, ext) = match produced {
        Ok((produced, fallback)) => {
            if let Some(message) = fallback {
                crate::media_output::record_warning(p, message).await;
            }
            match produced {
                crate::media_output::Produced::Keep { ext: Some(ext) }
                    if !ext.eq_ignore_ascii_case(current_ext) =>
                {
                    (src.to_path_buf(), ext.to_string())
                }
                crate::media_output::Produced::Keep { .. } => return None,
                crate::media_output::Produced::File { path, ext } => (path, ext),
            }
        }
        Err(DownloadError::Cancelled) => {
            tracing::debug!(task_id = %p.task_id, "HLS remux cancelled; keeping original output");
            return None;
        }
        Err(error) => {
            log_info!(
                "[hls] task {} output conversion failed: {}, keeping original output",
                p.task_id,
                error
            );
            return None;
        }
    };
    let moved_source = from == src;
    if !moved_source && let Err(error) = crate::media_output::sync_product(&from).await {
        let message = format!("converted output could not be saved, keeping the original: {error}");
        crate::media_output::record_warning(p, message).await;
        return None;
    }
    let desired = format!("{stem}.{ext}");
    let publication = ReusePublication::lock(&p.db).await;
    match claim_output_name_locked(
        &publication,
        &from,
        parent,
        &desired,
        &p.overwrite,
        avoid,
        companion_audio,
    )
    .await
    {
        Ok(chosen) => {
            log_info!("[hls] task {} output finalized as '{}'", p.task_id, chosen);
            Some(Converted {
                path: publication.protect_intermediate(parent.join(chosen)),
                moved_source,
            })
        }
        Err(error) => {
            log_info!(
                "[hls] task {} failed to claim '{}': {}, keeping original output",
                p.task_id,
                desired,
                error
            );
            if !moved_source
                && let Err(error) = tokio::fs::remove_file(&from).await
                && error.kind() != std::io::ErrorKind::NotFound
            {
                crate::logger::report_warning("hls-download", "remove_temporary_file", &error);
            }
            None
        }
    }
}

/// [`mux_video_audio`] 的输入。
pub(super) struct MuxPair<'a> {
    pub(super) video_temp: &'a Path,
    pub(super) audio_temp: &'a Path,
    pub(super) actual_name: &'a str,
    pub(super) expected_bytes: i64,
    pub(super) ffmpeg: &'a Path,
    pub(super) steps: &'a [crate::media_output::Step],
    pub(super) workspace: Option<&'a Arc<crate::media_plan::RemuxWorkspace>>,
    pub(super) video_resume_key: Option<&'a str>,
    pub(super) avoid: &'a std::collections::HashSet<String>,
}

/// [`mux_video_audio`] 没有产出合并文件的原因。
pub(super) enum MuxFailure {
    /// 取消或产物落盘失败:两份 temp 原样保留,任务按此错误结束。
    Fatal(DownloadError),
    /// 无法合并:调用方改为分开保存两条轨。
    Unmerged(DownloadError),
}

impl From<DownloadError> for MuxFailure {
    fn from(error: DownloadError) -> Self {
        match error {
            DownloadError::Cancelled => Self::Fatal(error),
            other => Self::Unmerged(other),
        }
    }
}
