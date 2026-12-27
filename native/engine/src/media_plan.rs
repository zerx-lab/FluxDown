//! 媒体产物的格式识别、输出计划与混流工作区。

use crate::db::Db;
use crate::error::DownloadError;
use crate::file_hash::PersistentFileVersion;
use crate::remux_scratch::ScratchReceipt;
use crate::remux_scratch::create_scratch;
use crate::remux_scratch::remove_owned_scratch;
use crate::remux_scratch::scratch_path;
use crate::remux_scratch::scratch_receipt_key;
use crate::remux_scratch::workspace_lock;
use serde::Serialize;
use sha1::Digest;
use sha2::Sha256;
use std::io;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::Mutex;
use tokio_util::sync::CancellationToken;

/// daemon 配置键（值域见 `fluxdown_protocol::MEDIA_OUTPUT_CONTAINERS`）。
pub(crate) const CONFIG_KEY: &str = "media_output_container";

/// 全局设置的合法取值；其余插件可声明的值都是显式扩展名。
pub(crate) const KEYWORDS: [&str; 4] = ["auto", "mp4", "mkv", "original"];

/// 缺省 / 非法设置回落的方案。
pub(crate) const DEFAULT_CONTAINER: &str = "mp4";

/// 嗅探读取的文件头长度（与 `naming::sniff_extension` 的窗口一致）。
pub(crate) const SNIFF_BYTES: u64 = 4096;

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
    pub(crate) fn ext(self) -> Option<&'static str> {
        match self {
            Self::Unknown => None,
            known => Some(known.as_str()),
        }
    }

    pub(crate) fn from_head(head: &[u8]) -> Self {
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

    pub(crate) fn needs_workspace(&self) -> bool {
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

/// 扩展名：`[a-z0-9]{1,8}`（调用方已小写化）。
pub(crate) fn valid_ext(ext: &str) -> bool {
    (1..=8).contains(&ext.len())
        && ext
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
}

/// ffmpeg 复用器名：`[a-z0-9_]{1,32}`。
pub(crate) fn valid_format(format: &str) -> bool {
    (1..=32).contains(&format.len())
        && format
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// 引擎认识的扩展名与对应的 ffmpeg 复用器。
pub(crate) const MUXERS: [(&str, &str); 17] = [
    ("mp4", "mp4"),
    ("m4v", "mp4"),
    ("mov", "mov"),
    ("m4a", "ipod"),
    ("3gp", "3gp"),
    ("mkv", "matroska"),
    ("mka", "matroska"),
    ("webm", "webm"),
    ("ts", "mpegts"),
    ("flv", "flv"),
    ("avi", "avi"),
    ("mp3", "mp3"),
    ("aac", "adts"),
    ("ogg", "ogg"),
    ("opus", "opus"),
    ("flac", "flac"),
    ("wav", "wav"),
];

/// 引擎认识的扩展名 → ffmpeg 复用器。
pub(crate) fn muxer_for(ext: &str) -> Option<&'static str> {
    MUXERS
        .iter()
        .find_map(|(known, muxer)| (*known == ext).then_some(*muxer))
}

/// Private tool working directory. Tracks are copied lazily and never linked
/// into it. A same-task retry waits for any detached tool or copy to finish.
#[derive(Debug)]
pub struct RemuxWorkspace {
    root: PathBuf,
    pub(crate) scratch: PathBuf,
    owner: std::fs::File,
    video: RemuxTrack,
    audio: Option<RemuxTrack>,
    prepared: Mutex<bool>,
    _lease: tokio::sync::OwnedMutexGuard<()>,
}

#[derive(Debug)]
pub(crate) struct RemuxTrack {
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
                relative: format!("inputs/{role}/{}", crate::path_guard::file_name(path)?),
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

    pub(crate) async fn prepare_from(self: &Arc<Self>, video: &Path) -> std::io::Result<()> {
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

pub(crate) async fn is_streaming_manifest(path: &Path, len: u64) -> io::Result<bool> {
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

pub(crate) fn is_manifest_header(head: &[u8]) -> bool {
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
pub(crate) fn is_segment_list(head: &[u8]) -> bool {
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

pub(crate) fn numbered_segment_paths(first: &[u8], second: &[u8]) -> bool {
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
pub(crate) fn safe_relative_path(rel: &str) -> bool {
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
