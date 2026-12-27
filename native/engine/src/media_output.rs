//! HLS / DASH 收尾的输出容器：方案（全局设置 `media_output_container` + 插件 `remux`
//! 阶段的声明式覆盖）→ 有序尝试步骤 → 执行（ffmpeg 封装 / 纯 Rust TS→MP4 / 原样定稿）。
//!
//! 默认只重新封装、不转码；只有 MP4 目标下独立音轨编码装不进 MP4 时音频转 AAC（沿用既有
//! 行为），或插件以 `ffmpegArgs` 全权指定编解码参数。单轨最终总能退回「原样定稿」，扩展名
//! 跟随嗅探到的真实容器，绝不把 WebM / TS 内容标成 `.mp4`。

use crate::media_plan::MUXERS;
use crate::media_plan::OutputPlan;
use crate::media_plan::RemuxWorkspace;
use crate::media_plan::SourceFormat;
use crate::media_plan::muxer_for;
use crate::media_plan::resolve_product;
use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio_util::sync::CancellationToken;

use crate::db::Db;
use crate::error::DownloadError;
use crate::file_hash::PersistentFileVersion;
use crate::job::DownloadParams;
use crate::logger::{log_info, log_warn};
use crate::path_guard::TEMP_EXT;

/// 流式重封装后两条轨结束时刻允许的偏差；超过即记警告（音画不同步的早期信号）。
const REMUX_TRACK_SKEW_WARN_MS: u64 = 100;

/// 需要引擎合并 / 转封装的媒体在全局设置 `container` 下的产物扩展名。`auto` / `original`
/// 取决于码流，下载前无法确定，返回 `None`；插件 `remux` 阶段仍可在收尾时改写。
#[cfg(feature = "plugins")]
pub(crate) fn predicted_ext(container: &str) -> Option<&'static str> {
    match OutputPlan::global(container).container.as_str() {
        "mp4" => Some("mp4"),
        "mkv" => Some("mkv"),
        _ => None,
    }
}

/// 只装音频的容器：默认流复制只取音轨。
fn audio_only(ext: &str) -> bool {
    matches!(
        ext,
        "m4a" | "mka" | "mp3" | "aac" | "ogg" | "opus" | "flac" | "wav"
    )
}

/// ffmpeg 封装规格。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MuxSpec {
    /// 产物扩展名（不含点）。
    pub ext: String,
    /// ffmpeg 复用器（`-f`）。
    pub format: String,
    pub args: MuxArgs,
    isolated: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum MuxArgs {
    /// 引擎默认：按容器选流 + `-c copy`；`aac_fallback` 时独立音轨编码不兼容则音频转 AAC 再试。
    Copy { aac_fallback: bool },
    /// 插件自定义输出参数（已校验），替换默认的选流与编解码参数。
    Custom(Vec<String>),
}

impl MuxSpec {
    fn copy(ext: &str, aac_fallback: bool) -> Option<Self> {
        Some(Self {
            ext: ext.to_string(),
            format: muxer_for(ext)?.to_string(),
            args: MuxArgs::Copy { aac_fallback },
            isolated: false,
        })
    }

    /// MP4 流复制（独立音轨编码不兼容时音频转 AAC）。
    pub(crate) fn mp4() -> Self {
        Self {
            ext: "mp4".to_string(),
            format: "mp4".to_string(),
            args: MuxArgs::Copy { aac_fallback: true },
            isolated: false,
        }
    }
}

/// 一次产出尝试。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Step {
    /// 不转封装：视频文件原样定稿，`ext = None` 保留现有扩展名。仅单轨。
    Keep { ext: Option<&'static str> },
    /// ffmpeg 封装。
    Ffmpeg(MuxSpec),
    /// TS → MP4 纯 Rust 流式重封装（ffmpeg 不可用 / 失败兜底）。仅单轨 TS。
    StreamingMp4,
}

impl Step {
    /// 产物扩展名；`current` 为视频文件现有扩展名。
    fn ext<'a>(&'a self, current: &'a str) -> &'a str {
        match self {
            Self::Keep { ext } => ext.unwrap_or(current),
            Self::Ffmpeg(spec) => &spec.ext,
            Self::StreamingMp4 => "mp4",
        }
    }
}

/// 方案 → 有序尝试步骤：先按 `plan`，再接全局方案（插件方案失败时退回），去重。单轨
/// 最后一步总是原样定稿；双轨全部失败时由调用方保留独立音轨。
pub(crate) fn plan_steps(
    plan: &OutputPlan,
    global: &OutputPlan,
    source: SourceFormat,
    has_audio: bool,
    ffmpeg: bool,
) -> Vec<Step> {
    let mut steps = steps_for(plan, source, has_audio, ffmpeg);
    if plan != global {
        for step in steps_for(global, source, has_audio, ffmpeg) {
            if !steps.contains(&step) {
                steps.push(step);
            }
        }
    }
    if !has_audio && !steps.iter().any(|s| matches!(s, Step::Keep { .. })) {
        steps.push(Step::Keep { ext: source.ext() });
    }
    steps
}

fn steps_for(plan: &OutputPlan, source: SourceFormat, has_audio: bool, ffmpeg: bool) -> Vec<Step> {
    let ff = |spec: Option<MuxSpec>| spec.filter(|_| ffmpeg).map(Step::Ffmpeg);
    if plan.needs_workspace() {
        let ext = match plan.container.as_str() {
            "auto" | "mp4" => "mp4",
            "mkv" => "mkv",
            "original" => source.ext().unwrap_or("mkv"),
            ext => ext,
        };
        let spec = plan
            .format
            .as_deref()
            .or_else(|| muxer_for(ext))
            .map(|format| MuxSpec {
                ext: ext.to_string(),
                format: format.to_string(),
                args: plan.ffmpeg_args.clone().map_or(
                    MuxArgs::Copy {
                        aac_fallback: false,
                    },
                    MuxArgs::Custom,
                ),
                isolated: true,
            });
        return ff(spec).into_iter().collect();
    }
    let keep = Step::Keep { ext: source.ext() };
    let mut steps = Vec::new();
    match plan.container.as_str() {
        "mp4" => return mp4_steps(source, has_audio, ffmpeg),
        "auto" | "original" if has_audio => {
            steps.extend(ff(MuxSpec::copy("mp4", false)));
            steps.extend(ff(MuxSpec::copy("mkv", false)));
        }
        "auto" if source == SourceFormat::Ts => {
            steps.extend(ff(MuxSpec::copy("mp4", false)));
            steps.extend(ff(MuxSpec::copy("mkv", false)));
            steps.push(Step::StreamingMp4);
            steps.push(keep);
        }
        "auto" | "original" => steps.push(keep),
        "mkv" => {
            steps.extend(ff(MuxSpec::copy("mkv", false)));
            steps.extend(mp4_steps(source, has_audio, ffmpeg));
        }
        ext => steps.extend(ff(MuxSpec::copy(ext, false))),
    }
    steps
}

/// MP4 目标：双轨流复制（音频不兼容转 AAC）；单轨已是 MP4 原样定稿，TS 依次尝试 ffmpeg /
/// 流式重封装，其余容器尝试 ffmpeg，失败都原样定稿。
fn mp4_steps(source: SourceFormat, has_audio: bool, ffmpeg: bool) -> Vec<Step> {
    let mut steps = Vec::new();
    if has_audio {
        if ffmpeg {
            steps.push(Step::Ffmpeg(MuxSpec::mp4()));
        }
        return steps;
    }
    if source == SourceFormat::Mp4 {
        steps.push(Step::Keep { ext: Some("mp4") });
        return steps;
    }
    if ffmpeg && let Some(spec) = MuxSpec::copy("mp4", false) {
        steps.push(Step::Ffmpeg(spec));
    }
    if source == SourceFormat::Ts {
        steps.push(Step::StreamingMp4);
    }
    steps.push(Step::Keep { ext: source.ext() });
    steps
}

/// [`produce`] 的输入。
pub(crate) struct MuxInputs<'a> {
    pub task_id: &'a str,
    pub video: &'a Path,
    pub audio: Option<&'a Path>,
    /// 保存目录：仅引擎内置封装步骤在此处工作。
    pub work_dir: &'a Path,
    pub ffmpeg: Option<&'a Path>,
    /// 产物预估大小（ENOSPC 预检）。
    pub expected_bytes: u64,
    pub cancel: &'a CancellationToken,
    pub workspace: Option<&'a Arc<RemuxWorkspace>>,
}

/// 产出结果。
#[derive(Debug)]
pub(crate) enum Produced {
    /// 视频文件原样定稿；`ext = None` 保留现有扩展名。
    Keep { ext: Option<&'static str> },
    /// 新产物位于临时路径 `path`，定稿扩展名 `ext`。
    File { path: PathBuf, ext: String },
}

/// 依次执行 `steps`，返回首个成功的产出与（首选格式失败、换用其它格式时）给用户看的
/// 警告文案，由调用方经 [`record_warning`] 记录。全部失败返回首个失败原因；取消返回
/// `Cancelled`（产物临时文件已清理）。
pub(crate) async fn produce(
    inputs: &MuxInputs<'_>,
    steps: &[Step],
) -> Result<(Produced, Option<String>), DownloadError> {
    let current = inputs
        .video
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("");
    let mut failures: Vec<String> = Vec::new();
    for step in steps {
        if inputs.cancel.is_cancelled() {
            return Err(DownloadError::Cancelled);
        }
        let produced = match step {
            Step::Keep { ext } => Ok(Produced::Keep { ext: *ext }),
            Step::Ffmpeg(spec) => {
                let Some(ffmpeg) = inputs.ffmpeg else {
                    continue;
                };
                if spec.isolated {
                    produce_isolated(inputs, ffmpeg, spec).await
                } else {
                    let tmp = temp_output(inputs, &spec.ext);
                    ffmpeg_mux(
                        ffmpeg,
                        inputs.video,
                        inputs.audio,
                        &tmp,
                        spec,
                        inputs.expected_bytes,
                        inputs.work_dir,
                        inputs.cancel,
                    )
                    .await
                    .map(|()| Produced::File {
                        path: tmp,
                        ext: spec.ext.clone(),
                    })
                }
            }
            Step::StreamingMp4 => streaming_mp4(inputs).await.map(|path| Produced::File {
                path,
                ext: "mp4".to_string(),
            }),
        };
        match produced {
            Ok(produced) => {
                let mut fallback = None;
                if let (Some(first), Some(reason)) = (steps.first(), failures.first()) {
                    let wanted = first.ext(current);
                    let used = step.ext(current);
                    if !wanted.eq_ignore_ascii_case(used) {
                        let reason: String = reason.chars().take(300).collect();
                        fallback = Some(format!(
                            "输出格式 {wanted} 封装失败（{reason}），已改用 {used}"
                        ));
                    }
                }
                return Ok((produced, fallback));
            }
            Err(DownloadError::Cancelled) => return Err(DownloadError::Cancelled),
            Err(error) => {
                log_info!(
                    "[media-output] task {} output step {:?} failed: {}",
                    inputs.task_id,
                    step,
                    error
                );
                failures.push(error.to_string());
            }
        }
    }
    Err(DownloadError::Other(
        failures
            .into_iter()
            .next()
            .unwrap_or_else(|| "没有可用的输出方式（需要 ffmpeg）".to_string()),
    ))
}

async fn produce_isolated(
    inputs: &MuxInputs<'_>,
    ffmpeg: &Path,
    spec: &MuxSpec,
) -> Result<Produced, DownloadError> {
    // A manifest is not a self-contained result even if its references point
    // at files already present in the workspace rather than newly written ones.
    if matches!(
        spec.format.as_str(),
        "dash" | "hds" | "hls" | "smoothstreaming" | "webm_dash_manifest"
    ) {
        return Err(DownloadError::Other(
            "muxer produces a manifest; a single self-contained output file is required".into(),
        ));
    }
    let workspace = inputs
        .workspace
        .ok_or_else(|| DownloadError::Other("plugin mux requires a remux workspace".into()))?;
    tokio::select! {
        () = inputs.cancel.cancelled() => return Err(DownloadError::Cancelled),
        result = workspace.prepare_from(inputs.video) => result?,
    }
    let attempt = format!("{}/{}", RemuxWorkspace::OUTPUT_DIR, uuid::Uuid::new_v4());
    let attempt_dir = workspace.root().join(&attempt);
    tokio::fs::create_dir(&attempt_dir).await?;
    let relative = format!("{attempt}/mux.{}", spec.ext);
    let output = workspace.root().join(&relative);
    // Custom arguments resolve against the whole workspace. Check for side
    // outputs there, without mistaking existing plugin inputs for new outputs.
    let before = {
        let workspace = Arc::clone(workspace);
        tokio::task::spawn_blocking(move || {
            let mut entries = HashMap::new();
            walk_mux_workspace(workspace.root(), |path, file_type| {
                entries.insert(path.to_owned(), mux_entry_stamp(path, file_type)?);
                Ok(())
            })?;
            Ok::<_, DownloadError>(entries)
        })
        .await
        .map_err(io::Error::other)??
    };
    ffmpeg_mux(
        ffmpeg,
        Path::new(workspace.video()),
        inputs.audio.and(workspace.audio().map(Path::new)),
        &output,
        spec,
        inputs.expected_bytes,
        workspace.root(),
        inputs.cancel,
    )
    .await?;
    let workspace_for_check = Arc::clone(workspace);
    tokio::task::spawn_blocking(move || {
        walk_mux_workspace(workspace_for_check.root(), |path, file_type| {
            if path == output.as_path() {
                return Ok(());
            }
            if let Some(expected) = before.get(path)
                && *expected == mux_entry_stamp(path, file_type)?
            {
                return Ok(());
            }
            Err(DownloadError::Other(
                "muxer wrote additional files; a single output file is required".into(),
            ))
        })
    })
    .await
    .map_err(io::Error::other)??;
    let path = resolve_product(workspace, &relative)
        .await
        .map_err(DownloadError::Other)?;
    Ok(Produced::File {
        path,
        ext: spec.ext.clone(),
    })
}

fn walk_mux_workspace(
    root: &Path,
    mut visit: impl FnMut(&Path, std::fs::FileType) -> Result<(), DownloadError>,
) -> Result<(), DownloadError> {
    let mut directories = vec![std::fs::read_dir(root)?];
    while let Some(directory) = directories.last_mut() {
        let Some(entry) = directory.next() else {
            directories.pop();
            continue;
        };
        let entry = entry?;
        let file_type = entry.file_type()?;
        let path = entry.path();
        visit(&path, file_type)?;
        if file_type.is_dir() {
            directories.push(std::fs::read_dir(path)?);
        }
    }
    Ok(())
}

fn mux_entry_stamp(
    path: &Path,
    file_type: std::fs::FileType,
) -> io::Result<(std::fs::FileType, Option<PersistentFileVersion>)> {
    let version = file_type
        .is_file()
        .then(|| PersistentFileVersion::of(&std::fs::File::open(path)?))
        .transpose()?;
    Ok((file_type, version))
}

/// 停机时放弃 `work`：取消 `cancel`（只属于它的子令牌）并等它收拾完。长录制的封装会超过
/// 停机时限，被中止后连完成都记不上；放弃后由调用方按已录内容完成。
pub(crate) async fn abandon_on_shutdown<T>(
    db: &crate::db::Db,
    cancel: &tokio_util::sync::CancellationToken,
    work: impl Future<Output = T>,
) -> T {
    let mut work = std::pin::pin!(work);
    tokio::select! {
        // 先推进 `work`：只改名这类一步就完成的工作，停机时也照做。
        biased;
        done = &mut work => done,
        () = db.closing.cancelled() => {
            cancel.cancel();
            work.await
        }
    }
}

/// 记录输出格式回退的 warning 活动。
pub(crate) async fn record_warning(p: &DownloadParams, message: String) {
    log_warn!("[media-output] task {} {}", p.task_id, message);
    if let Err(error) =
        crate::task_activity::record(&p.db, p.sink.as_ref(), &p.task_id, "warning", message, None)
            .await
    {
        crate::logger::report_warning("task-activity", "persist output fallback warning", &error);
    }
}

/// 按任务命名：同目录同名源（`movie.ts` / `movie.mkv`）同时转封装不会互写，重试覆盖自己的残留。
fn temp_output(inputs: &MuxInputs<'_>, ext: &str) -> PathBuf {
    inputs.work_dir.join(temp_name(inputs.task_id, ext))
}

fn temp_name(task_id: &str, ext: &str) -> String {
    format!(".{task_id}.{ext}.mux{TEMP_EXT}")
}

/// 删除任务时清掉转封装途中被强杀留下的半成品；重试会覆盖它，删除后就没人认领了。
pub(crate) async fn clean_temps(dir: &Path, task_id: &str) {
    for (ext, _) in MUXERS {
        let path = dir.join(temp_name(task_id, ext));
        if let Err(error) = tokio::fs::remove_file(&path).await
            && error.kind() != io::ErrorKind::NotFound
        {
            tracing::warn!(task_id, path = %path.display(), %error, "remove mux temp file");
        }
    }
}

/// 流式重封装需要目标卷至少还有 `file_len`（产物 ≈ 源体积）+ 安全余量；无法探测按放行。
fn remux_space_ok(avail: Option<u64>, file_len: u64) -> bool {
    match avail {
        Some(a) => a >= file_len.saturating_add(crate::disk_space::PRECHECK_MARGIN),
        None => true,
    }
}

async fn remove_temp(path: &Path) {
    if let Err(error) = tokio::fs::remove_file(path).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::logger::report_warning("media-output", "remove_temporary_file", &error);
    }
}

/// 占名改名前把 [`produce`] 的新产物落盘；失败时删除产物，输入保持不变。
pub(crate) async fn sync_product(path: &Path) -> io::Result<()> {
    let synced = crate::output::sync_output(path).await;
    if synced.is_err() {
        remove_temp(path).await;
    }
    synced
}

/// 插件成品落盘。插件可能交回只读文件：不能以写方式打开，但不影响改名发布。
async fn sync_plugin_product(path: &Path) -> io::Result<()> {
    match crate::output::sync_output(path).await {
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {
            tracing::debug!(path = %path.display(), %error, "read-only product was not flushed");
            Ok(())
        }
        synced => synced,
    }
}

/// 纯 Rust TS → MP4：两遍顺序读，内存与文件体积无关。
async fn streaming_mp4(inputs: &MuxInputs<'_>) -> Result<PathBuf, DownloadError> {
    let file_len = tokio::fs::metadata(inputs.video).await?.len();
    let avail = crate::disk_space::available_space_checked(inputs.work_dir.to_path_buf()).await;
    if !remux_space_ok(avail, file_len) {
        return Err(DownloadError::Other(format!(
            "insufficient disk space for remux: need ~{file_len}B + margin, have {avail:?}B"
        )));
    }
    let tmp = temp_output(inputs, "mp4");
    let src = inputs.video.to_path_buf();
    let dst = tmp.clone();
    let cancel = inputs.cancel.clone();
    let joined =
        tokio::task::spawn_blocking(move || crate::ts_remux::remux_file(&src, &dst, &cancel)).await;
    match joined {
        Ok(Ok(summary)) => {
            log_streaming_remux(inputs.task_id, &summary);
            Ok(tmp)
        }
        Ok(Err(error)) => {
            remove_temp(&tmp).await;
            if inputs.cancel.is_cancelled() {
                Err(DownloadError::Cancelled)
            } else {
                Err(DownloadError::Io(error))
            }
        }
        Err(error) => {
            remove_temp(&tmp).await;
            Err(DownloadError::Other(format!(
                "remux worker failed: {error}"
            )))
        }
    }
}

/// mux 使用的 ffmpeg 路径：manager 解析注入的组件路径，缺省回退 PATH 名。
pub(crate) fn effective_ffmpeg(p: &DownloadParams) -> &Path {
    p.ffmpeg_path.as_deref().unwrap_or(Path::new("ffmpeg"))
}

/// `ffmpeg -version` 能在 5 秒内正常退出即视为可用。
///
/// 用于在下载开始前决定是否值得下载独立音轨 / 走 ffmpeg 流复制——可用性在
/// 收尾阶段才暴露会白白浪费整条音轨的流量。
pub(crate) async fn ffmpeg_usable(ffmpeg: &Path) -> bool {
    let mut cmd = tokio::process::Command::new(ffmpeg);
    crate::proc::no_console_window(&mut cmd);
    let run = cmd
        .arg("-version")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true)
        .status();
    matches!(
        tokio::time::timeout(std::time::Duration::from_secs(5), run).await,
        Ok(Ok(status)) if status.success()
    )
}

#[cfg(test)]
mod temp_name_tests {
    use super::{MuxInputs, temp_output};
    use std::path::Path;

    #[test]
    fn same_stem_sources_of_different_tasks_never_share_a_mux_temp() {
        let cancel = tokio_util::sync::CancellationToken::new();
        let temp = |task_id, video| {
            temp_output(
                &MuxInputs {
                    task_id,
                    video: Path::new(video),
                    audio: None,
                    work_dir: Path::new("/save"),
                    ffmpeg: None,
                    expected_bytes: 0,
                    cancel: &cancel,
                    workspace: None,
                },
                "mp4",
            )
        };
        let first = temp("a", "/save/movie.ts");
        assert_ne!(first, temp("b", "/save/movie.mkv"));
        assert_eq!(first, temp("a", "/save/movie.ts"));
        assert!(first.ends_with(".a.mp4.mux.fdownloading"));
    }
}

fn log_streaming_remux(task_id: &str, summary: &crate::ts_remux::Mp4Summary) {
    let Some(audio) = summary.audio else {
        log_info!(
            "[media-output] task {} remuxed TS -> MP4 (streaming): video {} ms, no audio",
            task_id,
            summary.video_ms
        );
        return;
    };
    log_info!(
        "[media-output] task {} remuxed TS -> MP4 (streaming): video {} ms, audio {} ms AAC {} Hz {} ch",
        task_id,
        summary.video_ms,
        audio.end_ms,
        audio.sample_rate,
        audio.channels
    );
    if summary.video_ms.abs_diff(audio.end_ms) > REMUX_TRACK_SKEW_WARN_MS {
        log_warn!(
            "[media-output] task {} streaming remux track durations differ: video {} ms vs audio {} ms",
            task_id,
            summary.video_ms,
            audio.end_ms
        );
    }
}

/// 默认流复制的选流参数。
fn copy_map_args(ext: &str, has_audio: bool) -> &'static [&'static str] {
    match (has_audio, audio_only(ext)) {
        (true, true) => &["-map", "1:a:0"],
        (true, false) => &["-map", "0:v:0", "-map", "1:a:0"],
        (false, true) => &["-map", "0:a"],
        // Matroska 能装字幕轨：一并保留。
        (false, false) if matches!(ext, "mkv" | "webm") => {
            &["-map", "0:v?", "-map", "0:a?", "-map", "0:s?"]
        }
        // 丢弃 TS 里 MP4 等复用器不支持的 data / 字幕流。
        (false, false) => &["-map", "0:v?", "-map", "0:a?"],
    }
}

/// ffmpeg 封装到 `output`（任意临时扩展名，复用器由 `spec.format` 显式指定）。失败或取消时
/// 清理 `output`。`expected_bytes` 为产物预估大小：封装期间输入与产物并存，空间不足时提前
/// 返回错误，由调用方走降级路径。
#[allow(clippy::too_many_arguments)]
async fn ffmpeg_mux(
    ffmpeg: &Path,
    video: &Path,
    audio: Option<&Path>,
    output: &Path,
    spec: &MuxSpec,
    expected_bytes: u64,
    work_dir: &Path,
    cancel: &CancellationToken,
) -> Result<(), DownloadError> {
    if cancel.is_cancelled() {
        return Err(DownloadError::Cancelled);
    }
    if let Some(parent) = output.parent() {
        let avail = crate::disk_space::available_space_checked(parent.to_path_buf()).await;
        if let Some(a) = avail
            && a < expected_bytes.saturating_add(crate::disk_space::PRECHECK_MARGIN)
        {
            return Err(DownloadError::Other(format!(
                "insufficient disk space for mux: need ~{expected_bytes}B + margin, have {a}B"
            )));
        }
    }

    let format = ["-f", spec.format.as_str()];
    let (first_args, aac_fallback): (Vec<&str>, bool) = match &spec.args {
        MuxArgs::Copy { aac_fallback } => {
            let mut args = copy_map_args(&spec.ext, audio.is_some()).to_vec();
            args.extend(["-c", "copy"]);
            args.extend(format);
            (args, *aac_fallback && audio.is_some())
        }
        MuxArgs::Custom(custom) => {
            let mut args: Vec<&str> = custom.iter().map(String::as_str).collect();
            args.extend(format);
            (args, false)
        }
    };
    // 不加 `+faststart`：它会在封装完成后把整份 mp4 再重写一遍（搬移 moov），本地播放
    // 不需要，只徒增一倍写盘。
    let first = run_ffmpeg(ffmpeg, video, audio, output, &first_args, work_dir, cancel).await?;
    if first.status.success() {
        return Ok(());
    }
    let first_stderr = String::from_utf8_lossy(&first.stderr);
    remove_temp(output).await;

    // 独立音轨编码 / 标签不被容器支持：视频直拷 + 音频转 AAC 再试一次，消除 QuickTime /
    // AVFoundation / Windows Media Player 无声及封装失败。
    let codec_incompatible = first_stderr.contains("Could not find tag for codec")
        || first_stderr.contains("codec not currently supported in container");
    if aac_fallback && codec_incompatible && !cancel.is_cancelled() {
        tracing::debug!("Media copy mux codec incompatible; retrying with AAC");
        let mut args = copy_map_args(&spec.ext, true).to_vec();
        args.extend(["-c:v", "copy", "-c:a", "aac", "-b:a", "192k"]);
        args.extend(format);
        let retry = run_ffmpeg(ffmpeg, video, audio, output, &args, work_dir, cancel).await?;
        if retry.status.success() {
            tracing::debug!("Media AAC mux fallback succeeded");
            return Ok(());
        }
        remove_temp(output).await;
        let retry_stderr = String::from_utf8_lossy(&retry.stderr);
        return Err(DownloadError::Other(format!(
            "ffmpeg copy failed with {}: {}; aac fallback failed with {}: {}",
            first.status,
            stderr_tail(&first_stderr, 300),
            retry.status,
            stderr_tail(&retry_stderr, 300),
        )));
    }
    Err(DownloadError::Other(format!(
        "ffmpeg exited with {}: {}",
        first.status,
        stderr_tail(&first_stderr, 500)
    )))
}

/// 测试用：MP4 流复制（独立音轨不兼容时转 AAC），工作目录取产物所在目录。
#[cfg(test)]
pub(crate) async fn copy_to_mp4(
    video: &Path,
    audio: Option<&Path>,
    output: &Path,
    expected_bytes: u64,
    cancel: &CancellationToken,
    ffmpeg: &Path,
) -> Result<(), DownloadError> {
    let work_dir = output.parent().unwrap_or(Path::new("."));
    ffmpeg_mux(
        ffmpeg,
        video,
        audio,
        output,
        &MuxSpec::mp4(),
        expected_bytes,
        work_dir,
        cancel,
    )
    .await
}

/// stderr 末尾的若干字符（错误原因在最后几行）。
fn stderr_tail(stderr: &str, max_chars: usize) -> String {
    let total = stderr.chars().count();
    stderr
        .chars()
        .skip(total.saturating_sub(max_chars))
        .collect()
}

/// 运行一次 `ffmpeg -y -i <video> [-i <audio>] <args> <output>`；取消或无法启动时清理 `output`。
async fn run_ffmpeg(
    ffmpeg: &Path,
    video: &Path,
    audio: Option<&Path>,
    output: &Path,
    args: &[&str],
    work_dir: &Path,
    cancel: &CancellationToken,
) -> Result<std::process::Output, DownloadError> {
    let mut cmd = tokio::process::Command::new(ffmpeg);
    crate::proc::no_console_window(&mut cmd);
    cmd.current_dir(work_dir)
        .env_remove("FFREPORT")
        .arg("-nostdin")
        .arg("-y")
        .arg("-i")
        .arg(video);
    if let Some(audio) = audio {
        cmd.arg("-i").arg(audio);
    }
    cmd.args(args)
        .arg(output)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    let started = std::time::Instant::now();
    let result = async {
        use tokio::io::AsyncReadExt;

        let process_error = |error| DownloadError::Other(format!("failed to run ffmpeg: {error}"));
        let mut child = cmd.spawn().map_err(process_error)?;
        let mut pipe = child.stderr.take();
        let mut stderr = Vec::new();
        let status = tokio::select! {
            () = cancel.cancelled() => {
                // Don't release the workspace until the process has stopped writing.
                child.kill().await.map_err(process_error)?;
                return Err(DownloadError::Cancelled);
            }
            result = async {
                tokio::try_join!(child.wait(), async {
                    if let Some(pipe) = &mut pipe {
                        pipe.read_to_end(&mut stderr).await?;
                    }
                    Ok(())
                })
            } => match result {
                Ok((status, ())) => status,
                Err(error) => {
                    if let Err(kill_error) = child.kill().await {
                        tracing::debug!(%kill_error, "Failed to stop ffmpeg after process I/O error");
                    }
                    return Err(process_error(error));
                }
            }
        };
        Ok(std::process::Output {
            status,
            stdout: Vec::new(),
            stderr,
        })
    }
    .await;
    if result.is_err() {
        remove_temp(output).await;
    }
    tracing::info!(
        separate_audio = audio.is_some(),
        outcome = match &result {
            Ok(output) if output.status.success() => "completed",
            Ok(_) => "nonzero_exit",
            Err(DownloadError::Cancelled) => "cancelled",
            Err(_) => "process_error",
        },
        elapsed_ms = started.elapsed().as_millis() as u64,
        "Media mux process finished"
    );
    result
}

/// 同目录其它未完成任务已登记的文件名（小写），占名换名时避开它们。
pub(crate) async fn sibling_avoid(p: &DownloadParams) -> std::collections::HashSet<String> {
    p.db.list_active_sibling_file_names(&p.save_dir, &p.task_id)
        .await
        .map(|names| names.into_iter().map(|n| n.to_lowercase()).collect())
        .unwrap_or_default()
}

// ---------------------------------------------------------------------------
// 插件 `remux` 阶段
// ---------------------------------------------------------------------------

/// [`plugin_stage`] 的输入（绝对路径）。
pub(crate) struct StageInput<'a> {
    pub protocol: crate::url_kind::ProtocolKind,
    pub save_dir: &'a Path,
    pub video: &'a Path,
    pub audio: Option<&'a Path>,
    pub source: SourceFormat,
    pub file_name: &'a str,
    pub total_bytes: i64,
    pub ffmpeg_available: bool,
}

/// 插件 `remux` 阶段的结果。
pub(crate) enum StageOutcome {
    /// 引擎按方案封装。
    Plan {
        plan: OutputPlan,
        workspace: Option<Arc<RemuxWorkspace>>,
    },
    /// 插件自产成品（已校验，位于独立工作区内）；调用方经 [`adopt_product`] 定稿。
    Product(Product),
}

/// 插件自产成品。
pub(crate) struct Product {
    pub path: PathBuf,
    pub file_name: String,
    _workspace: Arc<RemuxWorkspace>,
}

/// 调用声明了 `remux` 的插件（无则直接返回全局方案）。`cancel` 取消（暂停 / 删除）返回
/// `Cancelled`，输入原样保留供续传；插件中止返回其错误。
pub(crate) async fn plugin_stage(
    p: &DownloadParams,
    input: StageInput<'_>,
    global: &OutputPlan,
    cancel: &CancellationToken,
) -> Result<StageOutcome, DownloadError> {
    use crate::intercept::{ActivityNotes, ctx, drive, wants};
    use crate::intercept_port::InterceptStage;

    if !wants(p.interceptor.as_ref(), InterceptStage::Remux) {
        return Ok(StageOutcome::Plan {
            plan: global.clone(),
            workspace: None,
        });
    }
    let workspace = RemuxWorkspace::new(
        &p.db,
        &p.task_id,
        input.save_dir,
        input.video,
        input.audio,
        cancel,
    )
    .await?;
    let notes = ActivityNotes::of(p);
    let task = ctx::task_ctx(p, input.protocol);
    let decision = drive::run_remux(
        p.interceptor.as_ref(),
        &notes,
        cancel,
        drive::RemuxInput {
            task: &task,
            source: input.source,
            file_name: input.file_name,
            total_bytes: input.total_bytes,
            ffmpeg_available: input.ffmpeg_available,
            workspace: &workspace,
            plan: global.clone(),
        },
    )
    .await;
    match decision {
        Ok(drive::RemuxDecision::Product { path, file_name }) => {
            Ok(StageOutcome::Product(Product {
                path,
                file_name,
                _workspace: workspace,
            }))
        }
        Ok(drive::RemuxDecision::Plan(plan)) => Ok(StageOutcome::Plan {
            workspace: plan.needs_workspace().then_some(workspace),
            plan,
        }),
        Ok(drive::RemuxDecision::Cancelled) => Err(DownloadError::Cancelled),
        Err(abort) => Err(abort.into()),
    }
}

/// Call under the publication lock. Invalidate before replacing the raw path:
/// even a crash after rename must not let a same-length product resume as raw.
pub(crate) async fn replace_dash_raw_track(
    db: &Db,
    checkpoint: &str,
    src: &Path,
    raw: &Path,
) -> Result<(), DownloadError> {
    let previous = db.get_config(checkpoint).await?;
    db.set_config(checkpoint, Db::DASH_FINALIZED_CHECKPOINT)
        .await?;
    if let Err(error) = tokio::fs::rename(src, raw).await {
        if let Some(previous) = previous {
            db.set_config(checkpoint, &previous).await?;
        } else {
            db.delete_config(checkpoint).await?;
        }
        return Err(error.into());
    }
    Ok(())
}

/// 把插件成品定稿为最终文件。目标等于原始 DASH 视频轨时直接替换它；否则按不覆盖语义占名。
/// 写回 DB 文件名与大小、删除临时目录，返回受保护的最终路径和大小；输入由调用方随后删除。
pub(crate) async fn adopt_product(
    p: &DownloadParams,
    save_dir: &Path,
    product: Product,
    raw_track: Option<&Path>,
    avoid: &std::collections::HashSet<String>,
) -> Result<(std::sync::Arc<Path>, i64), DownloadError> {
    let target = save_dir.join(&product.file_name);
    // 整文件刷写可能较慢，不占用发布锁。
    sync_plugin_product(&product.path).await?;
    let publication = crate::publication::ReusePublication::lock(&p.db).await;
    if publication.is_protected(&product.path).await {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "remux product is used by another download",
        )
        .into());
    }
    if let Some(raw) = raw_track {
        publication.ensure_not_moving(raw).await?;
    }
    let size = i64::try_from(tokio::fs::metadata(&product.path).await?.len()).unwrap_or(i64::MAX);
    let checkpoint = raw_track.map(|_| format!("hls_resume_{}", p.task_id));
    let name = if let Some(raw) = raw_track.filter(|raw| *raw == target.as_path()) {
        if crate::publication::is_linked_path(&p.db, raw, &[]).await {
            return Err(
                io::Error::new(io::ErrorKind::AlreadyExists, "raw DASH track is shared").into(),
            );
        }
        if let Some(key) = checkpoint.as_deref() {
            replace_dash_raw_track(&p.db, key, &product.path, raw).await?;
        }
        product.file_name
    } else {
        crate::output::claim_output_name_locked(
            &publication,
            &product.path,
            save_dir,
            &product.file_name,
            &p.overwrite,
            avoid,
            false,
        )
        .await?
    };
    let path = save_dir.join(&name);
    let recorded = match checkpoint.as_deref() {
        Some(checkpoint) => {
            p.db.record_dash_final_output(&p.task_id, &name, size, checkpoint)
                .await
        }
        None => p.db.update_task_file_info(&p.task_id, &name, size).await,
    };
    if let Err(error) = recorded {
        // An alternate name still has no owner if publication was rejected.
        if raw_track != Some(path.as_path()) {
            remove_temp(&path).await;
        }
        return Err(error.into());
    }
    Ok((publication.protect_intermediate(path), size))
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::media_plan::KEYWORDS;
    use crate::media_plan::product_file_name;
    use crate::media_plan::safe_relative_path;
    use crate::remux_scratch::SCRATCH_OWNER;
    use crate::remux_scratch::ScratchReceipt;
    use crate::remux_scratch::create_scratch;
    use crate::remux_scratch::scratch_path;
    use crate::remux_scratch::scratch_receipt_key;
    use sha2::Digest as _;
    use sha2::Sha256;

    /// 停机时放弃长封装，但一步就完成的改名照做。
    #[tokio::test]
    async fn shutdown_abandons_only_unfinished_work() {
        let db = crate::db::Db::connect("sqlite::memory:").await.unwrap();
        db.closing.cancel();
        let cancel = tokio_util::sync::CancellationToken::new();
        assert!(abandon_on_shutdown(&db, &cancel, async { true }).await);
        assert!(!cancel.is_cancelled());
        abandon_on_shutdown(&db, &cancel, cancel.cancelled()).await;
        assert!(cancel.is_cancelled());
    }

    fn plan(container: &str) -> OutputPlan {
        OutputPlan::global(container)
    }

    fn copy(ext: &str, aac: bool) -> Step {
        Step::Ffmpeg(MuxSpec::copy(ext, aac).unwrap())
    }

    #[test]
    fn invalid_setting_falls_back_to_mp4() {
        assert_eq!(plan("bogus").container, "mp4");
        assert_eq!(plan("mkv").container, "mkv");
    }

    #[test]
    fn mp4_single_track_never_mislabels_container() {
        let mp4 = plan("mp4");
        assert_eq!(
            plan_steps(&mp4, &mp4, SourceFormat::Ts, false, true),
            vec![
                copy("mp4", false),
                Step::StreamingMp4,
                Step::Keep { ext: Some("ts") }
            ]
        );
        // WebM 内容：能转 MP4 就转，否则按真实容器改名为 .webm。
        assert_eq!(
            plan_steps(&mp4, &mp4, SourceFormat::Webm, false, true),
            vec![copy("mp4", false), Step::Keep { ext: Some("webm") }]
        );
        assert_eq!(
            plan_steps(&mp4, &mp4, SourceFormat::Webm, false, false),
            vec![Step::Keep { ext: Some("webm") }]
        );
        assert_eq!(
            plan_steps(&mp4, &mp4, SourceFormat::Mp4, false, true),
            vec![Step::Keep { ext: Some("mp4") }]
        );
    }

    #[test]
    fn pair_without_ffmpeg_has_no_steps() {
        for container in KEYWORDS {
            let p = plan(container);
            assert!(plan_steps(&p, &p, SourceFormat::Mp4, true, false).is_empty());
        }
        let mp4 = plan("mp4");
        assert_eq!(
            plan_steps(&mp4, &mp4, SourceFormat::Webm, true, true),
            vec![Step::Ffmpeg(MuxSpec::mp4())]
        );
    }

    #[test]
    fn auto_keeps_native_containers_and_prefers_mp4_then_mkv() {
        let auto = plan("auto");
        assert_eq!(
            plan_steps(&auto, &auto, SourceFormat::Webm, false, true),
            vec![Step::Keep { ext: Some("webm") }]
        );
        assert_eq!(
            plan_steps(&auto, &auto, SourceFormat::Ts, false, true),
            vec![
                copy("mp4", false),
                copy("mkv", false),
                Step::StreamingMp4,
                Step::Keep { ext: Some("ts") }
            ]
        );
        assert_eq!(
            plan_steps(&auto, &auto, SourceFormat::Webm, true, true),
            vec![copy("mp4", false), copy("mkv", false)]
        );
    }

    #[test]
    fn original_keeps_source_and_merges_pairs_like_auto() {
        let original = plan("original");
        assert_eq!(
            plan_steps(&original, &original, SourceFormat::Ts, false, true),
            vec![Step::Keep { ext: Some("ts") }]
        );
        assert_eq!(
            plan_steps(&original, &original, SourceFormat::Unknown, false, true),
            vec![Step::Keep { ext: None }]
        );
        assert_eq!(
            plan_steps(&original, &original, SourceFormat::Mp4, true, true),
            vec![copy("mp4", false), copy("mkv", false)]
        );
    }

    #[test]
    fn mkv_falls_back_to_mp4() {
        let mkv = plan("mkv");
        assert_eq!(
            plan_steps(&mkv, &mkv, SourceFormat::Ts, false, true),
            vec![
                copy("mkv", false),
                copy("mp4", false),
                Step::StreamingMp4,
                Step::Keep { ext: Some("ts") }
            ]
        );
        assert_eq!(
            plan_steps(&mkv, &mkv, SourceFormat::Ts, false, false),
            vec![Step::StreamingMp4, Step::Keep { ext: Some("ts") }]
        );
    }

    #[test]
    fn plugin_plan_falls_back_to_global() {
        let global = plan("mp4");
        let custom = global
            .with_override(
                Some("webm"),
                None,
                Some(&["-c:v".to_string(), "libvpx-vp9".to_string()]),
                true,
            )
            .unwrap()
            .unwrap();
        let steps = plan_steps(&custom, &global, SourceFormat::Ts, false, true);
        assert_eq!(
            steps.first(),
            Some(&Step::Ffmpeg(MuxSpec {
                ext: "webm".to_string(),
                format: "webm".to_string(),
                args: MuxArgs::Custom(vec!["-c:v".to_string(), "libvpx-vp9".to_string()]),
                isolated: true,
            }))
        );
        assert_eq!(steps.get(1), Some(&copy("mp4", false)));
        assert_eq!(steps.last(), Some(&Step::Keep { ext: Some("ts") }));
    }

    #[test]
    fn override_validation() {
        let global = plan("mp4");
        assert_eq!(global.with_override(None, None, None, false), Ok(None));
        assert_eq!(
            global.with_override(Some("mp4"), None, None, false),
            Ok(None)
        );
        assert!(
            global
                .with_override(Some("../x"), None, None, false)
                .is_err()
        );
        assert!(
            global
                .with_override(Some("abcdefghi"), None, None, false)
                .is_err()
        );
        // 不认识的扩展名必须给出复用器。
        assert!(
            global
                .with_override(Some("mxf"), None, None, false)
                .is_err()
        );
        let mxf = global
            .with_override(Some("MXF"), Some("mxf"), None, false)
            .unwrap()
            .unwrap();
        assert_eq!(mxf.container, "mxf");
        assert!(
            global
                .with_override(None, Some("bad-fmt"), None, false)
                .is_err()
        );
        let args = vec!["-c".to_string(), "copy".to_string()];
        assert!(
            global
                .with_override(None, None, Some(&args), false)
                .is_err()
        );
        assert!(global.with_override(None, None, Some(&[]), true).is_err());
        let escape = vec!["-i".to_string(), "/etc/passwd".to_string()];
        assert!(
            global
                .with_override(None, None, Some(&escape), true)
                .is_err()
        );
        // 新 container 重置旧 format。
        let webm = mxf
            .with_override(Some("webm"), None, None, false)
            .unwrap()
            .unwrap();
        assert_eq!(webm.format, None);
    }

    #[test]
    fn copy_maps_follow_container() {
        assert_eq!(copy_map_args("m4a", true), &["-map", "1:a:0"]);
        assert_eq!(
            copy_map_args("mp4", true),
            &["-map", "0:v:0", "-map", "1:a:0"]
        );
        assert_eq!(copy_map_args("mp3", false), &["-map", "0:a"]);
        assert!(copy_map_args("mkv", false).contains(&"0:s?"));
        assert!(!copy_map_args("mp4", false).contains(&"0:s?"));
    }

    #[test]
    fn sniffed_source_formats() {
        let mut ts = vec![0u8; 400];
        for at in [0, 188, 376] {
            ts[at] = 0x47;
        }
        assert_eq!(SourceFormat::from_head(&ts), SourceFormat::Ts);
        let mut mp4 = vec![0, 0, 0, 0x18];
        mp4.extend_from_slice(b"ftypiso5");
        assert_eq!(SourceFormat::from_head(&mp4), SourceFormat::Mp4);
        let mut webm = vec![0x1A, 0x45, 0xDF, 0xA3, 0x9F, 0x42, 0x82, 0x84];
        webm.extend_from_slice(b"webm");
        assert_eq!(SourceFormat::from_head(&webm), SourceFormat::Webm);
        assert_eq!(SourceFormat::from_head(b"garbage"), SourceFormat::Unknown);
    }

    #[tokio::test]
    async fn a_read_only_plugin_product_can_be_published() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let product = dir.path().join("out.mp4");
        std::fs::write(&product, b"product")?;
        let mut permissions = std::fs::metadata(&product)?.permissions();
        permissions.set_readonly(true);
        std::fs::set_permissions(&product, permissions)?;
        super::sync_plugin_product(&product).await?;
        assert!(
            super::sync_plugin_product(&dir.path().join("missing.mp4"))
                .await
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn remux_space_ok_thresholds() {
        const MARGIN: u64 = crate::disk_space::PRECHECK_MARGIN;
        let file_len = 100 * 1024 * 1024u64;
        // 无法探测(网络盘/超时)→ 乐观放行。
        assert!(remux_space_ok(None, file_len));
        // 恰好够(file_len + margin)→ 放行。
        assert!(remux_space_ok(Some(file_len + MARGIN), file_len));
        // 差 1 字节 → 拒绝。
        assert!(!remux_space_ok(Some(file_len + MARGIN - 1), file_len));
        // 溢出安全:file_len 接近 u64::MAX 时 saturating_add 不回绕。
        assert!(!remux_space_ok(Some(u64::MAX - 1), u64::MAX));
    }

    #[test]
    fn relative_path_safety() {
        assert!(safe_relative_path("out.mkv"));
        assert!(safe_relative_path(".fdremux-t/out.mkv"));
        for bad in ["", "/abs", "\\abs", "C:x", "a/../b", "./a", "a//b", "a\0b"] {
            assert!(!safe_relative_path(bad), "{bad:?}");
        }
    }

    #[test]
    fn product_names_take_output_extension() {
        assert_eq!(
            product_file_name("movie.ts", Path::new("x/out.mkv")),
            "movie.mkv"
        );
        assert_eq!(product_file_name("movie.mp4", Path::new("out")), "movie");
    }

    #[tokio::test]
    async fn remux_product_excludes_staged_and_external_files() {
        let save = std::env::temp_dir().join(format!("fd-media-output-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&save).unwrap();
        let video = save.join("input.ts");
        std::fs::write(&video, b"v").unwrap();
        let cancel = CancellationToken::new();
        let db = Db::connect("sqlite::memory:").await.unwrap();
        let workspace = RemuxWorkspace::new(&db, "product", &save, &video, None, &cancel)
            .await
            .unwrap();
        workspace.prepare_from(&video).await.unwrap();
        let output = workspace.root().join(RemuxWorkspace::OUTPUT_DIR);
        std::fs::write(workspace.root().join("legacy.mkv"), b"legacy").unwrap();
        std::fs::write(output.join("out.mkv"), b"o").unwrap();
        std::fs::write(save.join("outside.mkv"), b"x").unwrap();

        assert!(resolve_product(&workspace, "legacy.mkv").await.is_ok());
        assert!(resolve_product(&workspace, "output/out.mkv").await.is_ok());
        assert!(
            resolve_product(&workspace, workspace.video())
                .await
                .is_err()
        );
        assert!(resolve_product(&workspace, "../outside.mkv").await.is_err());
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(save.join("outside.mkv"), workspace.root().join("link.mkv")).unwrap();
            symlink(workspace.root().join("inputs"), output.join("alias")).unwrap();
            assert!(resolve_product(&workspace, "link.mkv").await.is_err());
            assert!(
                resolve_product(&workspace, "output/alias/video/input.ts")
                    .await
                    .is_err()
            );
        }
        drop(workspace);
        std::fs::remove_dir_all(save).unwrap();
    }

    #[tokio::test]
    async fn remux_product_rejects_extensionless_flat_segment_lists() {
        let save = std::env::temp_dir().join(format!("fd-remux-flat-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&save).unwrap();
        let input = save.join("input.ts");
        std::fs::write(&input, b"source").unwrap();
        let db = Db::connect("sqlite::memory:").await.unwrap();
        let cancel = CancellationToken::new();
        let workspace = RemuxWorkspace::new(&db, "flat", &save, &input, None, &cancel)
            .await
            .unwrap();

        for rel in ["movie.wav", "output/movie.wav"] {
            let output = workspace.root().join(rel);
            for list in [
                "segment000\nsegment001",
                "clips/cut9-final\r\nclips/cut10-final\r\n",
            ] {
                std::fs::write(&output, list).unwrap();
                let error = resolve_product(&workspace, rel).await.unwrap_err();
                assert!(error.contains("self-contained"), "{error}");
            }
            // A binary media header can itself contain line breaks.
            let wav = b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x40\x1f\0\0\x01\0\x08\0data\x02\0\0\0\x0a\x0a";
            std::fs::write(&output, wav).unwrap();
            let product = resolve_product(&workspace, rel).await.unwrap();
            assert_eq!(std::fs::read(product).unwrap(), wav);
        }
        drop(workspace);
        std::fs::remove_dir_all(save).unwrap();
    }

    #[tokio::test]
    async fn remux_retry_reclaims_only_its_abandoned_workspace() {
        let save = std::env::temp_dir().join(format!("fd-remux-retry-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&save).unwrap();
        let video = save.join("input.ts");
        std::fs::write(&video, b"current").unwrap();
        let cancel = CancellationToken::new();
        let db = Db::connect("sqlite::memory:").await.unwrap();
        let nonce = uuid::Uuid::new_v4();
        let save = std::fs::canonicalize(save).unwrap();
        let abandoned = scratch_path(&save, nonce);
        let marker = create_scratch(&abandoned).unwrap();
        std::fs::write(abandoned.join("partial"), b"partial copy").unwrap();
        db.set_config(
            &scratch_receipt_key("retry"),
            &serde_json::to_string(&ScratchReceipt {
                save_dir: save.clone(),
                nonce: nonce.to_string(),
                owner: PersistentFileVersion::of(&marker).unwrap(),
            })
            .unwrap(),
        )
        .await
        .unwrap();
        drop(marker);
        let unrelated = save.join(format!(".fdremux-{}", hex::encode(Sha256::digest("retry"))));
        std::fs::create_dir(&unrelated).unwrap();
        std::fs::write(unrelated.join("sentinel"), b"unrelated directory").unwrap();
        let replaced_nonce = uuid::Uuid::new_v4();
        let replaced = scratch_path(&save, replaced_nonce);
        let original = create_scratch(&replaced).unwrap();
        db.set_config(
            &scratch_receipt_key("other task"),
            &serde_json::to_string(&ScratchReceipt {
                save_dir: save.clone(),
                nonce: replaced_nonce.to_string(),
                owner: PersistentFileVersion::of(&original).unwrap(),
            })
            .unwrap(),
        )
        .await
        .unwrap();
        drop(original);
        std::fs::rename(&replaced, save.join("moved-scratch")).unwrap();
        std::fs::create_dir(&replaced).unwrap();
        std::fs::write(replaced.join(SCRATCH_OWNER), []).unwrap();
        std::fs::write(replaced.join("sentinel"), b"replacement").unwrap();
        let other = RemuxWorkspace::new(&db, "other task", &save, &video, None, &cancel)
            .await
            .unwrap();
        other.prepare_from(&video).await.unwrap();

        let retry = RemuxWorkspace::new(&db, "retry", &save, &video, None, &cancel)
            .await
            .unwrap();
        retry.prepare_from(&video).await.unwrap();
        assert!(!abandoned.exists());
        assert_eq!(
            std::fs::read(unrelated.join("sentinel")).unwrap(),
            b"unrelated directory"
        );
        assert_eq!(
            std::fs::read(replaced.join("sentinel")).unwrap(),
            b"replacement"
        );
        assert_eq!(
            std::fs::read(retry.root().join(retry.video())).unwrap(),
            b"current"
        );
        assert_eq!(
            std::fs::read(other.root().join(other.video())).unwrap(),
            b"current"
        );
        let retry_scratch = retry.scratch.clone();
        drop(retry);
        assert!(!retry_scratch.exists());
        drop(other);
        std::fs::remove_dir_all(save).unwrap();
    }

    #[tokio::test]
    async fn remux_task_deletion_reclaims_stamped_scratch_and_retries_busy_cleanup() {
        let save = std::env::temp_dir().join(format!("fd-remux-delete-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&save).unwrap();
        let save = std::fs::canonicalize(save).unwrap();
        let save_dir = save.to_str().unwrap();
        let db = Db::connect("sqlite::memory:").await.unwrap();
        let mut scratch = Vec::new();
        for id in ["single", "batch", "busy"] {
            db.insert_task(
                id,
                "https://example.com/clip.mpd",
                "clip.mp4",
                save_dir,
                1,
                0,
                "",
                "",
                "",
                1,
            )
            .await
            .unwrap();
            let nonce = uuid::Uuid::new_v4();
            let dir = scratch_path(&save, nonce);
            let marker = create_scratch(&dir).unwrap();
            std::fs::write(dir.join("video-copy"), b"abandoned track").unwrap();
            let key = scratch_receipt_key(id);
            let receipt = serde_json::to_string(&ScratchReceipt {
                save_dir: save.clone(),
                nonce: nonce.to_string(),
                owner: PersistentFileVersion::of(&marker).unwrap(),
            })
            .unwrap();
            db.set_config(&key, &receipt).await.unwrap();
            let locked_marker = (id == "busy").then_some(marker);
            scratch.push((key, dir, locked_marker));
        }
        let unrelated = scratch_path(&save, uuid::Uuid::new_v4());
        drop(create_scratch(&unrelated).unwrap());
        std::fs::write(unrelated.join("sentinel"), b"unowned").unwrap();

        db.delete_task("single").await.unwrap();
        assert!(!scratch[0].1.exists());
        assert!(db.get_config(&scratch[0].0).await.unwrap().is_none());
        db.delete_tasks_batch(&["batch".into(), "busy".into()])
            .await
            .unwrap();
        assert!(!scratch[1].1.exists());
        assert!(db.get_config(&scratch[1].0).await.unwrap().is_none());
        assert!(scratch[2].1.join("video-copy").exists());
        assert!(db.get_config(&scratch[2].0).await.unwrap().is_some());

        drop(scratch[2].2.take());
        db.recover_deleted_remux_scratch().await.unwrap();
        assert!(!scratch[2].1.exists());
        assert!(db.get_config(&scratch[2].0).await.unwrap().is_none());
        assert_eq!(
            std::fs::read(unrelated.join("sentinel")).unwrap(),
            b"unowned"
        );
        std::fs::remove_dir_all(save).unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn declarative_remux_rejects_sidecars_and_manifests() {
        use std::os::unix::fs::PermissionsExt;

        let save = std::env::temp_dir().join(format!("fd-remux-plan-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&save).unwrap();
        let ffmpeg = save.join("ffmpeg");
        std::fs::write(
            &ffmpeg,
            "#!/bin/sh\n\
             for output do :; done\n\
             cat \"$4\" > \"$output\" || exit 1\n\
             if [ \"$5\" = -vstats_file ]; then\n\
                 sidecar=\"$6\"\n\
                 if [ \"$sidecar\" = in-attempt ]; then sidecar=\"${output%/*}/stats.log\"; fi\n\
                 printf stats > \"$sidecar\"\n\
             fi\n",
        )
        .unwrap();
        std::fs::set_permissions(&ffmpeg, std::fs::Permissions::from_mode(0o755)).unwrap();
        let temp = save.join("movie.ts.part");
        let published = save.join("movie.ts");
        let shared = save.join("shared.bin");
        std::fs::write(&temp, b"video").unwrap();
        std::fs::write(&shared, b"shared download").unwrap();
        let cancel = CancellationToken::new();
        let db = Db::connect("sqlite::memory:").await.unwrap();
        let workspace = RemuxWorkspace::new(&db, "custom", &save, &temp, None, &cancel)
            .await
            .unwrap();
        std::fs::write(workspace.root().join("shared.bin"), b"scratch").unwrap();
        // HLS moves the source before a single-track conversion.
        std::fs::rename(temp, &published).unwrap();
        let global = plan("mp4");
        let custom = global
            .with_override(None, None, Some(&["-c".into(), "copy".into()]), true)
            .unwrap()
            .unwrap();
        let inputs = MuxInputs {
            task_id: "custom",
            video: &published,
            audio: None,
            work_dir: &save,
            ffmpeg: Some(&ffmpeg),
            expected_bytes: 5,
            cancel: &cancel,
            workspace: Some(&workspace),
        };
        let (result, _) = produce(
            &inputs,
            &plan_steps(&custom, &global, SourceFormat::Mp4, false, true),
        )
        .await
        .unwrap();
        let Produced::File { path, .. } = result else {
            panic!("custom mux did not produce a file");
        };
        assert_eq!(std::fs::read(path).unwrap(), b"video");
        assert_eq!(
            std::fs::read(workspace.root().join("shared.bin")).unwrap(),
            b"scratch"
        );
        assert_eq!(std::fs::read(shared).unwrap(), b"shared download");

        // FFmpeg resolves a relative sidecar path against the workspace root,
        // so it may write it inside the attempt, beside it, or over a prior file.
        for sidecar in ["in-attempt", "output/stats.log", "shared.bin"] {
            let custom = global
                .with_override(
                    Some("mkv"),
                    None,
                    Some(&["-vstats_file".into(), sidecar.into()]),
                    true,
                )
                .unwrap()
                .unwrap();
            let (result, warning) = produce(
                &inputs,
                &plan_steps(&custom, &global, SourceFormat::Mp4, false, true),
            )
            .await
            .unwrap();
            assert!(matches!(result, Produced::Keep { ext: Some("mp4") }));
            assert!(warning.unwrap().contains("additional files"), "{sidecar}");
        }

        // A muxer can reference already-staged files without writing a new
        // sidecar. The source is still usable when the workspace goes away.
        let staged = workspace.root().join(workspace.video());
        let segment = global
            .with_override(Some("txt"), Some("segment"), None, false)
            .unwrap()
            .unwrap();
        for list in [
            "segment000.ts\n",
            "\"segment,000.ts\",0.000000,1.500000\n",
            "segment000\nsegment001\n",
        ] {
            std::fs::write(&staged, list).unwrap();
            let (result, warning) = produce(
                &inputs,
                &plan_steps(&segment, &global, SourceFormat::Mp4, false, true),
            )
            .await
            .unwrap();
            assert!(matches!(result, Produced::Keep { ext: Some("mp4") }));
            assert!(warning.unwrap().contains("self-contained"));
        }

        // A format override can select a dependent muxer even without custom args.
        let playlist = global
            .with_override(Some("m3u8"), Some("hls"), None, false)
            .unwrap()
            .unwrap();
        let (result, warning) = produce(
            &inputs,
            &plan_steps(&playlist, &global, SourceFormat::Mp4, false, true),
        )
        .await
        .unwrap();
        assert!(matches!(result, Produced::Keep { ext: Some("mp4") }));
        assert!(warning.unwrap().contains("self-contained"));
        assert_eq!(
            std::fs::read(save.join("shared.bin")).unwrap(),
            b"shared download"
        );
        assert!(!save.join("stats.log").exists());
        drop(workspace);
        assert!(!staged.exists());
        assert_eq!(std::fs::read(&published).unwrap(), b"video");
        std::fs::remove_dir_all(save).unwrap();
    }
}
