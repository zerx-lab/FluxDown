//! HLS / DASH 收尾的输出容器：方案（全局设置 `media_output_container` + 插件 `remux`
//! 阶段的声明式覆盖）→ 有序尝试步骤 → 执行（ffmpeg 封装 / 纯 Rust TS→MP4 / 原样定稿）。
//!
//! 默认只重新封装、不转码；只有 MP4 目标下独立音轨编码装不进 MP4 时音频转 AAC（沿用既有
//! 行为），或插件以 `ffmpegArgs` 全权指定编解码参数。单轨最终总能退回「原样定稿」，扩展名
//! 跟随嗅探到的真实容器，绝不把 WebM / TS 内容标成 `.mp4`。

use std::path::{Path, PathBuf};

use serde::Serialize;
use tokio_util::sync::CancellationToken;

use crate::db::Db;
use crate::downloader::{DownloadError, DownloadParams, TEMP_EXT};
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
        })
    }

    /// MP4 流复制（独立音轨编码不兼容时音频转 AAC）。
    pub(crate) fn mp4() -> Self {
        Self {
            ext: "mp4".to_string(),
            format: "mp4".to_string(),
            args: MuxArgs::Copy { aac_fallback: true },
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
    if let Some(args) = &plan.ffmpeg_args {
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
                args: MuxArgs::Custom(args.clone()),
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
        ext => {
            let format = plan.format.as_deref().or_else(|| muxer_for(ext));
            steps.extend(ff(format.map(|format| MuxSpec {
                ext: ext.to_string(),
                format: format.to_string(),
                args: MuxArgs::Copy {
                    aac_fallback: false,
                },
            })));
        }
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
    /// 产物临时文件与自定义参数的工作目录（= 保存目录 / 牢笼根）。
    pub work_dir: &'a Path,
    /// 产物临时文件名的主干。
    pub stem: &'a str,
    pub ffmpeg: Option<&'a Path>,
    /// 产物预估大小（ENOSPC 预检）。
    pub expected_bytes: u64,
    pub cancel: &'a CancellationToken,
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
pub(crate) async fn ffmpeg_mux(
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
    let result = tokio::select! {
        _ = cancel.cancelled() => {
            remove_temp(output).await;
            Err(DownloadError::Cancelled)
        }
        res = cmd.output() => match res {
            Ok(o) => Ok(o),
            Err(e) => {
                remove_temp(output).await;
                Err(DownloadError::Other(format!("failed to run ffmpeg: {e}")))
            }
        }
    };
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
    Plan(OutputPlan),
    /// 插件自产成品（已校验，位于保存目录内）；调用方经 [`adopt_product`] 定稿。
    Product(Product),
}

/// 插件自产成品。
pub(crate) struct Product {
    pub path: PathBuf,
    pub file_name: String,
    scratch: PathBuf,
}

/// 调用声明了 `remux` 的插件（无则直接返回全局方案）。`cancel` 取消（暂停 / 删除）返回
/// `Cancelled`，输入原样保留供续传；插件中止返回其错误。临时目录在返回 `Plan` / 错误前
/// 删除，`Product` 时由 [`adopt_product`] 删除。
pub(crate) async fn plugin_stage(
    p: &DownloadParams,
    input: StageInput<'_>,
    global: &OutputPlan,
    cancel: &CancellationToken,
) -> Result<StageOutcome, DownloadError> {
    use crate::intercept::{ActivityNotes, InterceptStage, ctx, drive, wants};

    if !wants(p.interceptor.as_ref(), InterceptStage::Remux) {
        return Ok(StageOutcome::Plan(global.clone()));
    }
    let scratch_name = scratch_dir_name(&p.task_id);
    let scratch = input.save_dir.join(&scratch_name);
    if let Err(error) = tokio::fs::create_dir_all(&scratch).await {
        return Err(DownloadError::Other(format!(
            "failed to create remux scratch directory {}: {error}",
            scratch.display()
        )));
    }
    let notes = ActivityNotes::of(p);
    let task = ctx::task_ctx(p, input.protocol);
    let decision = drive::run_remux(
        p.interceptor.as_ref(),
        &notes,
        cancel,
        drive::RemuxInput {
            task: &task,
            save_dir: input.save_dir,
            video: input.video,
            audio: input.audio,
            source: input.source,
            file_name: input.file_name,
            total_bytes: input.total_bytes,
            ffmpeg_available: input.ffmpeg_available,
            scratch_dir: &scratch_name,
            plan: global.clone(),
        },
    )
    .await;
    match decision {
        Ok(drive::RemuxDecision::Product { path, file_name }) => {
            Ok(StageOutcome::Product(Product {
                path,
                file_name,
                scratch,
            }))
        }
        Ok(drive::RemuxDecision::Plan(plan)) => {
            remove_scratch(&scratch).await;
            Ok(StageOutcome::Plan(plan))
        }
        Ok(drive::RemuxDecision::Cancelled) => {
            remove_scratch(&scratch).await;
            Err(DownloadError::Cancelled)
        }
        Err(abort) => {
            remove_scratch(&scratch).await;
            Err(abort.into())
        }
    }
}

/// 本任务 `remux` 阶段的临时目录名（保存目录下的隐藏目录）。
fn scratch_dir_name(task_id: &str) -> String {
    let id: String = task_id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
        .take(64)
        .collect();
    format!(".fdremux-{id}")
}

async fn remove_scratch(scratch: &Path) {
    if let Err(error) = tokio::fs::remove_dir_all(scratch).await
        && error.kind() != std::io::ErrorKind::NotFound
    {
        crate::logger::report_warning("media-output", "remove_remux_scratch", &error);
    }
}

/// 校验插件返回的成品路径：相对保存目录的安全路径，解析后（含符号链接）仍在保存目录内，
/// 是普通文件且不是任何输入本身。返回规范化后的绝对路径。
pub(crate) async fn resolve_product(
    save_dir: &Path,
    rel: &str,
    inputs: &[&Path],
) -> Result<PathBuf, String> {
    if !safe_relative_path(rel) {
        return Err(format!("output '{rel}' 不是安全的相对路径"));
    }
    let joined = save_dir.join(rel);
    let meta = tokio::fs::symlink_metadata(&joined)
        .await
        .map_err(|_| format!("output '{rel}' 不存在"))?;
    if !meta.is_file() {
        return Err(format!("output '{rel}' 不是普通文件"));
    }
    let root = tokio::fs::canonicalize(save_dir)
        .await
        .map_err(|e| format!("保存目录无法解析: {e}"))?;
    let resolved = tokio::fs::canonicalize(&joined)
        .await
        .map_err(|e| format!("output '{rel}' 无法解析: {e}"))?;
    if !resolved.starts_with(&root) || resolved == root {
        return Err(format!("output '{rel}' 位于保存目录之外"));
    }
    for input in inputs {
        if tokio::fs::canonicalize(input).await.ok().as_deref() == Some(resolved.as_path()) {
            return Err(format!("output '{rel}' 不能是输入文件本身"));
        }
    }
    Ok(resolved)
}

/// 相对路径安全：非空、无控制字符、非绝对 / 盘符、无空段 / `.` / `..`。
fn safe_relative_path(rel: &str) -> bool {
    if rel.is_empty() || rel.chars().any(char::is_control) {
        return false;
    }
    if rel.starts_with(['/', '\\']) {
        return false;
    }
    let bytes = rel.as_bytes();
    if bytes.len() >= 2 && bytes[1] == b':' && bytes[0].is_ascii_alphabetic() {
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

/// 把插件成品定稿为最终文件：`replaceable`（DASH 已定稿的视频轨）与目标同名时直接替换它，
/// 否则按不覆盖语义占名（冲突编号改名）。写回 DB 文件名与大小、删除临时目录，返回
/// `(最终路径, 大小)`；输入文件由调用方随后删除。
pub(crate) async fn adopt_product(
    p: &DownloadParams,
    save_dir: &Path,
    product: Product,
    replaceable: Option<&Path>,
    avoid: &std::collections::HashSet<String>,
) -> Result<(PathBuf, i64), DownloadError> {
    let target = save_dir.join(&product.file_name);
    let claimed = if replaceable == Some(target.as_path()) {
        tokio::fs::rename(&product.path, &target)
            .await
            .map(|()| product.file_name.clone())
            .map_err(DownloadError::Io)
    } else {
        crate::downloader::claim_final_name(
            &p.db,
            &product.path,
            save_dir,
            &product.file_name,
            &p.overwrite,
            avoid,
        )
        .await
    };
    let result = match claimed {
        Ok(name) => {
            let path = save_dir.join(&name);
            let size = match tokio::fs::metadata(&path).await {
                Ok(meta) => i64::try_from(meta.len()).unwrap_or(i64::MAX),
                Err(error) => {
                    remove_scratch(&product.scratch).await;
                    return Err(error.into());
                }
            };
            match p.db.update_task_file_info(&p.task_id, &name, size).await {
                Ok(()) => Ok((path, size)),
                Err(error) => {
                    // 任务记录仍指向旧名，删除任务时不会清理这份成品：立即移除。
                    if replaceable != Some(path.as_path()) {
                        remove_temp(&path).await;
                    }
                    Err(error.into())
                }
            }
        }
        Err(error) => Err(error),
    };
    remove_scratch(&product.scratch).await;
    result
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
        assert_eq!(scratch_dir_name("ab-12/..\\x"), ".fdremux-ab-12x");
    }

    #[tokio::test]
    async fn product_must_stay_inside_save_dir() {
        let root = std::env::temp_dir().join(format!("fd-media-output-{}", std::process::id()));
        let save = root.join("save");
        std::fs::create_dir_all(&save).unwrap();
        std::fs::write(save.join("video.ts"), b"v").unwrap();
        std::fs::write(save.join("out.mkv"), b"o").unwrap();
        std::fs::write(root.join("outside.mkv"), b"x").unwrap();
        let video = save.join("video.ts");

        assert!(resolve_product(&save, "out.mkv", &[&video]).await.is_ok());
        assert!(resolve_product(&save, "video.ts", &[&video]).await.is_err());
        assert!(resolve_product(&save, "../outside.mkv", &[]).await.is_err());
        assert!(resolve_product(&save, "missing.mkv", &[]).await.is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("outside.mkv"), save.join("link.mkv")).unwrap();
            assert!(resolve_product(&save, "link.mkv", &[]).await.is_err());
        }
        std::fs::remove_dir_all(&root).unwrap();
    }
}
