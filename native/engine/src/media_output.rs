//! HLS / DASH 收尾的输出容器：方案（全局设置 `media_output_container` + 插件 `remux`
//! 阶段的声明式覆盖）→ 有序尝试步骤 → 执行（ffmpeg 封装 / 纯 Rust TS→MP4 / 原样定稿）。
//!
//! 默认只重新封装、不转码；只有 MP4 目标下独立音轨编码装不进 MP4 时音频转 AAC（沿用既有
//! 行为），或插件以 `ffmpegArgs` 全权指定编解码参数。单轨最终总能退回「原样定稿」，扩展名
//! 跟随嗅探到的真实容器，绝不把 WebM / TS 内容标成 `.mp4`。

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex, Weak};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use crate::db::Db;
use crate::downloader::{DownloadError, DownloadParams, TEMP_EXT};
use crate::file_hash::PersistentFileVersion;
use crate::logger::{log_info, log_warn};

/// daemon 配置键（值域见 `fluxdown_protocol::MEDIA_OUTPUT_CONTAINERS`）。
const CONFIG_KEY: &str = "media_output_container";
/// 全局设置的合法取值；其余插件可声明的值都是显式扩展名。
const KEYWORDS: [&str; 4] = ["auto", "mp4", "mkv", "original"];
/// 缺省 / 非法设置回落的方案。
const DEFAULT_CONTAINER: &str = "mp4";
/// 嗅探读取的文件头长度（与 `naming::sniff_extension` 的窗口一致）。
const SNIFF_BYTES: u64 = 4096;
/// 流式重封装后两条轨结束时刻允许的偏差；超过即记警告（音画不同步的早期信号）。
const REMUX_TRACK_SKEW_WARN_MS: u64 = 100;

/// 视频（或唯一）轨文件按文件头嗅探的真实容器。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceFormat {
    Ts,
    Mp4,
    Webm,
    Mkv,
    Unknown,
}

impl SourceFormat {
    /// `remux` 上下文里的线协议名。
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Ts => "ts",
            Self::Mp4 => "mp4",
            Self::Webm => "webm",
            Self::Mkv => "mkv",
            Self::Unknown => "unknown",
        }
    }

    /// 原样定稿时的扩展名；认不出的容器保留现有扩展名。
    fn ext(self) -> Option<&'static str> {
        match self {
            Self::Unknown => None,
            known => Some(known.as_str()),
        }
    }

    fn from_head(head: &[u8]) -> Self {
        match crate::naming::sniff_extension(head) {
            Some("ts") => Self::Ts,
            Some("mp4" | "m4a" | "mov" | "3gp") => Self::Mp4,
            Some("webm") => Self::Webm,
            Some("mkv") => Self::Mkv,
            _ => Self::Unknown,
        }
    }

    /// 读文件头嗅探；读不到按 `Unknown`。
    pub(crate) async fn sniff(path: &Path) -> Self {
        use tokio::io::AsyncReadExt;
        let mut head = Vec::new();
        let read = match tokio::fs::File::open(path).await {
            Ok(file) => file.take(SNIFF_BYTES).read_to_end(&mut head).await,
            Err(error) => Err(error),
        };
        match read {
            Ok(_) => Self::from_head(&head),
            Err(error) => {
                crate::logger::report_warning("media-output", "sniff_source_format", &error);
                Self::Unknown
            }
        }
    }
}

/// 输出方案：全局设置，再叠加 `remux` 阶段插件的声明式覆盖（线协议见插件 SDK）。
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OutputPlan {
    /// `auto` / `mp4` / `mkv` / `original`，或显式扩展名（如 `webm`、`mov`、`m4a`）。
    pub container: String,
    /// 显式扩展名对应的 ffmpeg 复用器（`-f`）；`None` = 按扩展名推断。
    pub format: Option<String>,
    /// 自定义 ffmpeg 输出参数；`None` = 引擎默认流复制。
    pub ffmpeg_args: Option<Vec<String>>,
}

impl OutputPlan {
    /// 全局设置值对应的方案；非法值回落默认（MP4）。
    pub(crate) fn global(container: &str) -> Self {
        let container = if KEYWORDS.contains(&container) {
            container
        } else {
            DEFAULT_CONTAINER
        };
        Self {
            container: container.to_string(),
            format: None,
            ffmpeg_args: None,
        }
    }

    /// 读取全局设置（收尾时读一次，无需 live-apply）。
    pub(crate) async fn load(db: &Db) -> Self {
        match db.get_config(CONFIG_KEY).await {
            Ok(value) => Self::global(value.as_deref().unwrap_or(DEFAULT_CONTAINER)),
            Err(error) => {
                crate::logger::report_warning("media-output", "load_container_setting", &error);
                Self::global(DEFAULT_CONTAINER)
            }
        }
    }

    fn needs_workspace(&self) -> bool {
        self.format.is_some() || self.ffmpeg_args.is_some()
    }

    /// 叠加插件的声明式覆盖：新 `container` 重置 `format`（除非同时给出）。返回 `None` 表示
    /// 无变化；非法覆盖返回原因，方案保持不变。
    pub(crate) fn with_override(
        &self,
        container: Option<&str>,
        format: Option<&str>,
        ffmpeg_args: Option<&[String]>,
        ffmpeg_permitted: bool,
    ) -> Result<Option<Self>, String> {
        let mut next = self.clone();
        if let Some(container) = container {
            let container = container.to_ascii_lowercase();
            if !KEYWORDS.contains(&container.as_str()) && !valid_ext(&container) {
                return Err(format!("container '{container}' 非法"));
            }
            next.container = container;
            next.format = None;
        }
        if let Some(format) = format {
            if !valid_format(format) {
                return Err(format!("format '{format}' 非法"));
            }
            next.format = Some(format.to_string());
        }
        if let Some(args) = ffmpeg_args {
            if !ffmpeg_permitted {
                return Err("ffmpegArgs 需要 ffmpeg 权限".to_string());
            }
            if args.is_empty() {
                return Err("ffmpegArgs 不可为空".to_string());
            }
            if args.len() > crate::ffmpeg_args::MAX_ARGS {
                return Err(format!(
                    "ffmpegArgs 参数过多(>{})",
                    crate::ffmpeg_args::MAX_ARGS
                ));
            }
            crate::ffmpeg_args::validate(args)?;
            next.ffmpeg_args = Some(args.to_vec());
        }
        if !KEYWORDS.contains(&next.container.as_str())
            && next.format.is_none()
            && muxer_for(&next.container).is_none()
        {
            return Err(format!(
                "container '{}' 需要同时给出 format",
                next.container
            ));
        }
        Ok((next != *self).then_some(next))
    }

    /// 活动记录里的方案描述（不含参数内容）。
    pub(crate) fn describe(&self) -> String {
        match (&self.format, &self.ffmpeg_args) {
            (_, Some(_)) => format!("{}（自定义 ffmpeg 参数）", self.container),
            (Some(format), None) => format!("{}（{format}）", self.container),
            (None, None) => self.container.clone(),
        }
    }
}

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

/// 扩展名：`[a-z0-9]{1,8}`（调用方已小写化）。
fn valid_ext(ext: &str) -> bool {
    (1..=8).contains(&ext.len())
        && ext
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// ffmpeg 复用器名：`[a-z0-9_]{1,32}`。
fn valid_format(format: &str) -> bool {
    (1..=32).contains(&format.len())
        && format
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// 引擎认识的扩展名 → ffmpeg 复用器。
fn muxer_for(ext: &str) -> Option<&'static str> {
    Some(match ext {
        "mp4" | "m4v" => "mp4",
        "mov" => "mov",
        "m4a" => "ipod",
        "3gp" => "3gp",
        "mkv" | "mka" => "matroska",
        "webm" => "webm",
        "ts" => "mpegts",
        "flv" => "flv",
        "avi" => "avi",
        "mp3" => "mp3",
        "aac" => "adts",
        "ogg" => "ogg",
        "opus" => "opus",
        "flac" => "flac",
        "wav" => "wav",
        _ => return None,
    })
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
    /// 产物临时文件名的主干。
    pub stem: &'a str,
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

fn temp_output(inputs: &MuxInputs<'_>, ext: &str) -> PathBuf {
    inputs
        .work_dir
        .join(format!("{}.{ext}.mux{TEMP_EXT}", inputs.stem))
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

type WorkspaceLock = tokio::sync::Mutex<()>;
static WORKSPACE_LOCKS: LazyLock<Mutex<HashMap<PathBuf, Weak<WorkspaceLock>>>> =
    LazyLock::new(Mutex::default);

fn workspace_lock(scratch: &Path) -> Arc<WorkspaceLock> {
    let mut locks = WORKSPACE_LOCKS
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    if let Some(lock) = locks.get(scratch).and_then(Weak::upgrade) {
        return lock;
    }
    locks.retain(|_, lock| lock.strong_count() != 0);
    let lock = Arc::new(WorkspaceLock::default());
    locks.insert(scratch.to_owned(), Arc::downgrade(&lock));
    lock
}

const SCRATCH_OWNER: &str = ".owner";
pub(crate) const SCRATCH_RECEIPT_PREFIX: &str = "remux_workspace_";

pub(crate) fn scratch_receipt_key(task_id: &str) -> String {
    format!("{SCRATCH_RECEIPT_PREFIX}{task_id}")
}

fn scratch_path(save_dir: &Path, nonce: uuid::Uuid) -> PathBuf {
    save_dir.join(format!(".fdremux-{nonce}"))
}

#[derive(Deserialize, Serialize)]
struct ScratchReceipt {
    save_dir: PathBuf,
    nonce: String,
    owner: PersistentFileVersion,
}

pub(crate) async fn reclaim_scratch_receipt(receipt: &str) -> io::Result<()> {
    let receipt: ScratchReceipt = serde_json::from_str(receipt).map_err(io::Error::other)?;
    tokio::task::spawn_blocking(move || receipt.reclaim()).await?
}

impl ScratchReceipt {
    fn reclaim(&self) -> io::Result<()> {
        let nonce = uuid::Uuid::parse_str(&self.nonce).map_err(io::Error::other)?;
        reclaim_scratch(&scratch_path(&self.save_dir, nonce), &self.owner)
    }
}

fn create_scratch(path: &Path) -> io::Result<std::fs::File> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new().mode(0o700).create(path)?;
    }
    #[cfg(not(unix))]
    std::fs::create_dir(path)?;
    let marker = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(path.join(SCRATCH_OWNER))?;
    fs2::FileExt::try_lock_exclusive(&marker)?;
    Ok(marker)
}

fn open_scratch_marker(path: &Path) -> io::Result<std::fs::File> {
    if !std::fs::symlink_metadata(path)?.is_dir() {
        return Err(io::ErrorKind::NotFound.into());
    }
    let marker = path.join(SCRATCH_OWNER);
    if !std::fs::symlink_metadata(&marker)?.is_file() {
        return Err(io::ErrorKind::NotFound.into());
    }
    std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(marker)
}

fn remove_owned_scratch(path: &Path, owner: &std::fs::File) -> io::Result<()> {
    let marker = open_scratch_marker(path)?;
    if crate::file_hash::same_file(&marker, owner)? {
        // Leave the ownership stamp in place if removing a staged copy fails.
        for entry in std::fs::read_dir(path)? {
            let entry = entry?;
            if entry.file_name() != SCRATCH_OWNER {
                if entry.file_type()?.is_dir() {
                    std::fs::remove_dir_all(entry.path())?;
                } else {
                    std::fs::remove_file(entry.path())?;
                }
            }
        }
        std::fs::remove_file(path.join(SCRATCH_OWNER))?;
        std::fs::remove_dir(path)?;
    }
    Ok(())
}

fn reclaim_scratch(path: &Path, expected: &PersistentFileVersion) -> io::Result<()> {
    let marker = match open_scratch_marker(path) {
        Ok(marker) => marker,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if &PersistentFileVersion::of(&marker)? != expected {
        return Ok(());
    }
    // A second process may still be using the same workspace.
    fs2::FileExt::try_lock_exclusive(&marker)?;
    remove_owned_scratch(path, &marker)
}

/// Private tool working directory. Tracks are copied lazily and never linked
/// into it. A same-task retry waits for any detached tool or copy to finish.
#[derive(Debug)]
pub struct RemuxWorkspace {
    root: PathBuf,
    scratch: PathBuf,
    owner: std::fs::File,
    video: RemuxTrack,
    audio: Option<RemuxTrack>,
    prepared: Mutex<bool>,
    _lease: tokio::sync::OwnedMutexGuard<()>,
}

#[derive(Debug)]
struct RemuxTrack {
    source: PathBuf,
    relative: String,
}

impl RemuxWorkspace {
    pub(crate) const OUTPUT_DIR: &'static str = "output";

    pub(crate) async fn new(
        db: &Db,
        task_id: &str,
        save_dir: &Path,
        video: &Path,
        audio: Option<&Path>,
        cancel: &CancellationToken,
    ) -> Result<Arc<Self>, DownloadError> {
        let track = |role, path: &Path| {
            Ok::<_, io::Error>(RemuxTrack {
                relative: format!("inputs/{role}/{}", crate::output::file_name(path)?),
                source: path.to_owned(),
            })
        };
        let video = track("video", video)?;
        let audio = audio.map(|path| track("audio", path)).transpose()?;
        let save_dir = tokio::fs::canonicalize(save_dir).await?;
        let lock_key = save_dir.join(format!(".fdremux-{}", hex::encode(Sha256::digest(task_id))));
        let lease = tokio::select! {
            () = cancel.cancelled() => return Err(DownloadError::Cancelled),
            lease = workspace_lock(&lock_key).lock_owned() => lease,
        };
        // Only a receipt in our task database can identify abandoned scratch.
        let receipt = scratch_receipt_key(task_id);
        let previous = db
            .get_config(&receipt)
            .await?
            .map(|value| serde_json::from_str::<ScratchReceipt>(&value))
            .transpose()
            .map_err(io::Error::other)?;
        let nonce = uuid::Uuid::new_v4();
        let scratch = scratch_path(&save_dir, nonce);
        let (workspace, new_receipt) = tokio::task::spawn_blocking(move || {
            if let Some(previous) = previous {
                previous.reclaim()?;
            }
            let owner = create_scratch(&scratch)?;
            let workspace = Arc::new(Self {
                root: scratch.join("work"),
                scratch,
                owner,
                video,
                audio,
                prepared: Mutex::new(false),
                _lease: lease,
            });
            std::fs::create_dir(&workspace.root)?;
            std::fs::create_dir(workspace.root.join(Self::OUTPUT_DIR))?;
            let new_receipt = serde_json::to_string(&ScratchReceipt {
                save_dir,
                nonce: nonce.to_string(),
                owner: PersistentFileVersion::of(&workspace.owner)?,
            })
            .map_err(io::Error::other)?;
            Ok::<_, io::Error>((workspace, new_receipt))
        })
        .await
        .map_err(io::Error::other)??;
        db.set_config(&receipt, &new_receipt).await?;
        Ok(workspace)
    }

    pub(crate) fn root(&self) -> &Path {
        &self.root
    }

    pub(crate) fn video(&self) -> &str {
        &self.video.relative
    }

    pub(crate) fn audio(&self) -> Option<&str> {
        self.audio.as_ref().map(|track| track.relative.as_str())
    }

    #[cfg(feature = "plugins")]
    pub(crate) async fn prepare(self: &Arc<Self>) -> std::io::Result<()> {
        self.prepare_from(&self.video.source).await
    }

    async fn prepare_from(self: &Arc<Self>, video: &Path) -> std::io::Result<()> {
        if self.prepared.try_lock().is_ok_and(|prepared| *prepared) {
            return Ok(());
        }
        let workspace = Arc::clone(self);
        // HLS may have published the raw video under its final name before
        // making a single-track attempt.
        let video = (video != self.video.source).then(|| video.to_owned());
        tokio::task::spawn_blocking(move || {
            let mut prepared = workspace
                .prepared
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            if !*prepared {
                let stage = |track: &RemuxTrack, source: &Path| -> std::io::Result<()> {
                    let destination = workspace.root.join(&track.relative);
                    if let Some(parent) = destination.parent() {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::copy(source, destination)?;
                    Ok(())
                };
                stage(
                    &workspace.video,
                    video.as_deref().unwrap_or(&workspace.video.source),
                )?;
                if let Some(audio) = &workspace.audio {
                    stage(audio, &audio.source)?;
                }
                *prepared = true;
            }
            Ok(())
        })
        .await?
    }
}

impl Drop for RemuxWorkspace {
    fn drop(&mut self) {
        if let Err(error) = remove_owned_scratch(&self.scratch, &self.owner)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::logger::report_warning("media-output", "remove_remux_scratch", &error);
        }
    }
}

/// [`plugin_stage`] 的输入（绝对路径）。
pub(crate) struct StageInput<'a> {
    pub protocol: crate::intercept::ProtocolKind,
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
    use crate::intercept::{ActivityNotes, InterceptStage, ctx, drive, wants};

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

/// Accept a self-contained regular file in `scratchDir` or at the workspace root.
/// Staged inputs, external files, and streaming manifests are never products.
pub(crate) async fn resolve_product(
    workspace: &RemuxWorkspace,
    rel: &str,
) -> Result<PathBuf, String> {
    if !safe_relative_path(rel) {
        return Err(format!("output '{rel}' 不是安全的相对路径"));
    }
    let normalized;
    let rel_path = if rel.contains('\\') {
        normalized = rel.replace('\\', "/");
        Path::new(&normalized)
    } else {
        Path::new(rel)
    };
    let root_level = rel_path.components().count() == 1;
    let output_local = rel_path.starts_with(RemuxWorkspace::OUTPUT_DIR);
    if !root_level && !output_local {
        return Err(format!("output '{rel}' 位于输出目录之外"));
    }
    let joined = workspace.root().join(rel_path);
    let meta = tokio::fs::symlink_metadata(&joined)
        .await
        .map_err(|_| format!("output '{rel}' 不存在"))?;
    if !meta.is_file() {
        return Err(format!("output '{rel}' 不是普通文件"));
    }
    let root = tokio::fs::canonicalize(workspace.root())
        .await
        .map_err(|e| format!("工作区无法解析: {e}"))?;
    let resolved = tokio::fs::canonicalize(&joined)
        .await
        .map_err(|e| format!("output '{rel}' 无法解析: {e}"))?;
    let within_output = output_local && resolved.starts_with(root.join(RemuxWorkspace::OUTPUT_DIR));
    let at_root = root_level && resolved.parent() == Some(root.as_path());
    if !within_output && !at_root {
        return Err(format!("output '{rel}' 位于输出目录之外"));
    }
    if is_streaming_manifest(&resolved, meta.len())
        .await
        .map_err(|e| format!("output '{rel}' 无法读取: {e}"))?
    {
        return Err(format!(
            "output '{rel}' is a streaming manifest; a single self-contained output file is required"
        ));
    }
    Ok(resolved)
}

async fn is_streaming_manifest(path: &Path, len: u64) -> io::Result<bool> {
    use tokio::io::AsyncReadExt;

    if path
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| {
            [
                "m3u", "m3u8", "mpd", "f4m", "ism", "isml", "ffconcat", "ffcat",
            ]
            .iter()
            .any(|known| ext.eq_ignore_ascii_case(known))
        })
    {
        return Ok(true);
    }
    // Explicit muxer selection can write a manifest under an arbitrary name.
    let mut head = [0; SNIFF_BYTES as usize];
    let head = &mut head[..len.min(SNIFF_BYTES) as usize];
    tokio::fs::File::open(path).await?.read_exact(head).await?;
    Ok(is_manifest_header(head))
}

fn is_manifest_header(head: &[u8]) -> bool {
    use quick_xml::events::Event;
    use quick_xml::name::ResolveResult;
    use quick_xml::reader::NsReader;

    let head = head.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(head);
    let head = head.trim_ascii_start();
    if let Some(rest) = head.strip_prefix(b"#EXTM3U") {
        return rest.first().is_none_or(u8::is_ascii_whitespace);
    }
    if let Some(rest) = head.strip_prefix(b"ffconcat version 1.0") {
        return rest.first().is_none_or(u8::is_ascii_whitespace);
    }
    if !head.starts_with(b"<") {
        return is_segment_list(head);
    }
    let mut xml = NsReader::from_reader(head);
    loop {
        match xml.read_resolved_event() {
            Ok((namespace, Event::Start(tag) | Event::Empty(tag))) => {
                return match tag.local_name().as_ref() {
                    b"MPD" | b"SmoothStreamingMedia" => true,
                    b"manifest" => matches!(
                        namespace,
                        ResolveResult::Bound(ns)
                            if matches!(ns.as_ref(), b"http://ns.adobe.com/f4m/1.0" | b"http://ns.adobe.com/f4m/2.0")
                    ),
                    _ => false,
                };
            }
            Ok((_, Event::Decl(_) | Event::PI(_) | Event::Comment(_) | Event::DocType(_))) => {}
            Ok((_, Event::Text(text))) if text.trim_ascii().is_empty() => {}
            _ => return false,
        }
    }
}

// FFmpeg's flat and CSV segment lists have no magic or fixed extension.
// Inspect the entry itself, not the proposed final name or the existence of
// sidecars: the referenced segments may already have been cleaned up.
fn is_segment_list(head: &[u8]) -> bool {
    let mut lines = head.split(|b| matches!(b, b'\r' | b'\n'));
    let Some(line) = lines.next() else {
        return false;
    };
    let Ok(line) = std::str::from_utf8(line.trim_ascii()) else {
        return false;
    };
    if line.is_empty() || line.chars().any(char::is_control) {
        return false;
    }
    // Split from the right: the quoted filename may itself contain commas.
    if let Some((prefix, end)) = line.rsplit_once(',')
        && let Some((name, start)) = prefix.rsplit_once(',')
        && !name.trim().is_empty()
        && [start, end]
            .iter()
            .all(|s| s.trim().parse::<f64>().is_ok_and(f64::is_finite))
    {
        return true;
    }
    let name = line.split(['?', '#']).next().unwrap_or_default();
    if Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| !ext.is_empty() && ext.bytes().all(|b| b.is_ascii_alphanumeric()))
    {
        return true;
    }
    // A flat list can refer to extensionless paths. Look for two entries
    // generated by the same numeric filename template.
    lines
        .map(<[u8]>::trim_ascii)
        .find(|next| !next.is_empty())
        .is_some_and(|next| numbered_segment_paths(line.as_bytes(), next))
}

fn numbered_segment_paths(first: &[u8], second: &[u8]) -> bool {
    let common = first.iter().zip(second).take_while(|(a, b)| a == b).count();
    if common == first.len() && common == second.len() {
        return false;
    }
    let start = first[..common]
        .iter()
        .rposition(|b| !b.is_ascii_digit())
        .map_or(0, |index| index + 1);
    let first = &first[start..];
    let second = &second[start..];
    let first_end = first.iter().take_while(|b| b.is_ascii_digit()).count();
    let second_end = second.iter().take_while(|b| b.is_ascii_digit()).count();
    first_end != 0 && second_end != 0 && first[first_end..] == second[second_end..]
}

/// 相对路径安全：非空、无控制字符、非绝对 / 盘符、无空段 / `.` / `..`。
fn safe_relative_path(rel: &str) -> bool {
    if rel.is_empty() || rel.chars().any(char::is_control) {
        return false;
    }
    if rel.starts_with(['/', '\\']) {
        return false;
    }
    if rel.contains(':') {
        return false;
    }
    rel.split(['/', '\\'])
        .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

/// 插件成品的默认文件名：`file_name` 的主干 + 成品扩展名。
pub(crate) fn product_file_name(file_name: &str, output: &Path) -> String {
    let stem = Path::new(file_name)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(file_name);
    match output.extension().and_then(|e| e.to_str()) {
        Some(ext) => format!("{stem}.{ext}"),
        None => stem.to_string(),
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
    let publication = crate::download_manager::content_reuse::ReusePublication::lock(&p.db).await;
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
        if crate::download_manager::content_reuse::is_linked_path(&p.db, raw, &[]).await {
            return Err(
                io::Error::new(io::ErrorKind::AlreadyExists, "raw DASH track is shared").into(),
            );
        }
        if let Some(key) = checkpoint.as_deref() {
            replace_dash_raw_track(&p.db, key, &product.path, raw).await?;
        }
        product.file_name
    } else {
        crate::downloader::claim_output_name_locked(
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
            stem: "movie",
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
