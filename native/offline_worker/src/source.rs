//! 取源进度快照：从引擎的持久化状态（任务行 / 分段表 / BT 会话目录）推断「哪些字节已经落盘」。
//!
//! 引擎的写入者租约独占数据目录，这里只读它自己对外公开的事实，不碰引擎内部状态：
//!
//! - **HTTP**：分段表 `task_segments` 的 `downloaded_bytes` 只在对应字节 fdatasync 之后才入库
//!   （引擎的 BUG-COORD-FSYNC 不变式），所以 `[start, start + downloaded)` 一定已持久化；分段重新切分、
//!   并发乱序都体现在分段表里，区间集合 [`Coverage`] 自然合并。
//! - **BT**：librqbit 的 have 位图 `{info_hash}.bitv`（按累计字节周期性落盘），经种子布局折算成每个文件内的
//!   已校验区间；乱序到达的 piece 只要覆盖整片就可上传。
//! - 任务完成（`status = 3`）后整个文件都算已落盘。

use std::path::{Path, PathBuf};

use fluxdown_engine::bt_partfile::persistence_dir;
use fluxdown_engine::bt_task_files::{TorrentLayout, layout_from_torrent_bytes};
use fluxdown_engine::db::{Db, DbError, SegmentInfo};
use fluxdown_engine::downloader::TEMP_EXT;
use fluxdown_engine::model::TaskInfo;

use crate::parts::{Coverage, TorrentSpan, file_coverage_from_pieces};

const STATUS_COMPLETED: i32 = 3;
const STATUS_ERROR: i32 = 4;

#[derive(Debug, thiserror::Error)]
pub enum SourceError {
    #[error("读取引擎状态失败: {0}")]
    Db(#[from] DbError),
    #[error("来源包含不安全的文件路径: {0}")]
    UnsafePath(String),
}

/// 一个待登记的文件。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileLayout {
    pub idx: u32,
    /// 展示路径（`/` 分隔，多文件种子带种子名根目录）。
    pub path: String,
    pub size: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunState {
    Running,
    Completed,
    Failed(String),
    /// 引擎里已经没有这个任务。
    Missing,
}

#[derive(Clone, Debug)]
pub struct Snapshot {
    pub state: RunState,
    pub bytes_done: u64,
    pub bytes_total: Option<u64>,
    /// 文件清单已确定（可经 `progress.files` 登记）时给出。
    pub files: Option<Vec<FileLayout>>,
    /// 与 `files` 同下标：字节已落盘的区间。
    pub coverage: Vec<Coverage>,
    /// 种子 info 字典的 `private` 标志（BEP 27）：BT 来源拿到元数据后才知道，其余来源恒为 `None`。
    pub private: Option<bool>,
}

impl Snapshot {
    fn missing() -> Self {
        Self {
            state: RunState::Missing,
            bytes_done: 0,
            bytes_total: None,
            files: None,
            coverage: Vec::new(),
            private: None,
        }
    }
}

/// 文件名 / 种子内路径必须是安全的相对路径（不含 `..`、绝对路径、空分量、反斜杠）。
///
/// # Errors
/// 路径不安全。
pub fn check_relative_path(path: &str) -> Result<(), SourceError> {
    let unsafe_path = path.is_empty()
        || path.starts_with('/')
        || path.contains('\\')
        || path.contains('\0')
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..");
    if unsafe_path {
        return Err(SourceError::UnsafePath(path.to_owned()));
    }
    Ok(())
}

fn state_of(task: &TaskInfo) -> RunState {
    match task.status {
        STATUS_COMPLETED => RunState::Completed,
        STATUS_ERROR => RunState::Failed(task.error_message.clone()),
        _ => RunState::Running,
    }
}

fn non_negative(value: i64) -> u64 {
    u64::try_from(value).unwrap_or(0)
}

/// 取源来源。
pub enum Source {
    Http(HttpSource),
    Bt(Box<BtSource>),
}

impl Source {
    /// 当前快照。
    ///
    /// # Errors
    /// 读引擎状态失败，或来源给出不安全的路径。
    pub async fn snapshot(&mut self) -> Result<Snapshot, SourceError> {
        match self {
            Self::Http(source) => source.snapshot().await,
            Self::Bt(source) => source.snapshot().await,
        }
    }

    /// 文件 `idx` 当前在磁盘上的位置（引擎会在临时名 / 暂存目录 / 终点之间搬动，调用方遇读取失败要重新定位）。
    pub async fn locate(&self, idx: u32) -> Option<PathBuf> {
        match self {
            Self::Http(source) => source.locate().await,
            Self::Bt(source) => source.locate(idx).await,
        }
    }
}

// ---------------------------------------------------------------------------
// HTTP
// ---------------------------------------------------------------------------

pub struct HttpSource {
    db: Db,
    task_id: String,
    save_dir: PathBuf,
    /// 最近一次快照里的文件名（`locate` 用）。
    file_name: std::sync::Mutex<String>,
}

impl HttpSource {
    #[must_use]
    pub fn new(db: Db, task_id: String, save_dir: PathBuf) -> Self {
        Self {
            db,
            task_id,
            save_dir,
            file_name: std::sync::Mutex::new(String::new()),
        }
    }

    fn name(&self) -> String {
        self.file_name
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    async fn snapshot(&mut self) -> Result<Snapshot, SourceError> {
        let Some(task) = self.db.load_task_by_id(&self.task_id).await? else {
            return Ok(Snapshot::missing());
        };
        let state = state_of(&task);
        let name = task.file_name.clone();
        *self
            .file_name
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = name.clone();
        let bytes_done = non_negative(task.downloaded_bytes);
        let total = u64::try_from(task.total_bytes)
            .ok()
            .filter(|total| *total > 0);
        let mut snapshot = Snapshot {
            state: state.clone(),
            bytes_done,
            bytes_total: total,
            files: None,
            coverage: Vec::new(),
            private: None,
        };
        if name.is_empty() {
            return Ok(snapshot);
        }
        check_relative_path(&name)?;

        if state == RunState::Completed {
            // 终态文件大小以磁盘为准（HLS / DASH 等合并产物的大小只有写完才知道）。
            if let Ok(metadata) = tokio::fs::metadata(self.save_dir.join(&name)).await {
                let size = metadata.len();
                let mut coverage = Coverage::new();
                coverage.add(0, size);
                snapshot.bytes_total = Some(size);
                snapshot.files = Some(vec![FileLayout {
                    idx: 0,
                    path: name,
                    size,
                }]);
                snapshot.coverage = vec![coverage];
            }
            return Ok(snapshot);
        }
        if state != RunState::Running {
            return Ok(snapshot);
        }
        let Some(total) = total else {
            return Ok(snapshot);
        };
        let segments = self.db.load_segments(&self.task_id).await?;
        if let Some(coverage) = http_coverage(&segments, total) {
            snapshot.files = Some(vec![FileLayout {
                idx: 0,
                path: name,
                size: total,
            }]);
            snapshot.coverage = vec![coverage];
        }
        Ok(snapshot)
    }

    async fn locate(&self) -> Option<PathBuf> {
        let name = self.name();
        if name.is_empty() || check_relative_path(&name).is_err() {
            return None;
        }
        let temp = self.save_dir.join(format!("{name}{TEMP_EXT}"));
        let fin = self.save_dir.join(&name);
        for candidate in [temp, fin] {
            if is_file(&candidate).await {
                return Some(candidate);
            }
        }
        None
    }
}

/// 分段表覆盖了 `[0, total)` 的完整几何时，返回已落盘区间；几何不完整（尚未切段 / 单连接下载）返回 `None`。
///
/// 段 `end_byte` 为闭区间端点；分段表不完整时宁可不流式上传，也不能把一个不确定的文件大小登记给服务端。
#[must_use]
pub fn http_coverage(segments: &[SegmentInfo], total: u64) -> Option<Coverage> {
    if segments.is_empty() {
        return None;
    }
    let mut ordered: Vec<&SegmentInfo> = segments.iter().collect();
    ordered.sort_by_key(|segment| segment.start_byte);
    let mut next = 0u64;
    let mut coverage = Coverage::new();
    for segment in ordered {
        let start = u64::try_from(segment.start_byte).ok()?;
        let end = u64::try_from(segment.end_byte).ok()?.checked_add(1)?;
        if start != next || end <= start {
            return None;
        }
        let done = non_negative(segment.downloaded_bytes).min(end - start);
        coverage.add(start, start + done);
        next = end;
    }
    (next == total).then_some(coverage)
}

// ---------------------------------------------------------------------------
// BT
// ---------------------------------------------------------------------------

struct BtFile {
    idx: u32,
    /// 种子内相对路径（`/` 分隔，已校验安全）。
    rel: String,
    display: String,
    size: u64,
    offset: u64,
}

struct BtLayout {
    info_hash: String,
    piece_length: u64,
    /// info 字典带私有标记（BEP 27）。
    private: bool,
    /// 种子名（多文件种子的容器目录名）。
    name: String,
    files: Vec<BtFile>,
}

pub struct BtSource {
    db: Db,
    task_id: String,
    save_dir: PathBuf,
    session_dir: PathBuf,
    /// 种子字节（`torrent` 来源）；磁力来源为 `None`。
    torrent_bytes: Option<Vec<u8>>,
    magnet_hash: Option<String>,
    layout: Option<BtLayout>,
}

impl BtSource {
    #[must_use]
    pub fn new(
        db: Db,
        task_id: String,
        save_dir: PathBuf,
        app_data_dir: &Path,
        torrent_bytes: Option<Vec<u8>>,
        magnet: Option<&str>,
    ) -> Self {
        Self {
            db,
            task_id,
            save_dir,
            session_dir: persistence_dir(&app_data_dir.to_string_lossy()),
            torrent_bytes,
            magnet_hash: magnet.and_then(magnet_info_hash),
            layout: None,
        }
    }

    async fn load_layout(&self, task_name: &str) -> Result<Option<BtLayout>, SourceError> {
        let bytes = if let Some(bytes) = &self.torrent_bytes {
            Some(bytes.clone())
        } else if let Some(hash) = &self.magnet_hash {
            tokio::fs::read(self.session_dir.join(format!("{hash}.torrent")))
                .await
                .ok()
        } else {
            None
        };
        let bytes = match bytes {
            Some(bytes) if !bytes.is_empty() => bytes,
            _ => match self.db.load_torrent_file_bytes(&self.task_id).await? {
                Some(bytes) if !bytes.is_empty() => bytes,
                _ => return Ok(None),
            },
        };
        let Some(parsed) = layout_from_torrent_bytes(&bytes) else {
            return Ok(None);
        };
        build_bt_layout(parsed, task_name)
    }

    async fn snapshot(&mut self) -> Result<Snapshot, SourceError> {
        let Some(task) = self.db.load_task_by_id(&self.task_id).await? else {
            return Ok(Snapshot::missing());
        };
        let state = state_of(&task);
        let mut snapshot = Snapshot {
            state: state.clone(),
            bytes_done: non_negative(task.downloaded_bytes),
            bytes_total: u64::try_from(task.total_bytes)
                .ok()
                .filter(|total| *total > 0),
            files: None,
            coverage: Vec::new(),
            private: None,
        };
        if matches!(state, RunState::Failed(_)) {
            return Ok(snapshot);
        }
        if self.layout.is_none() {
            self.layout = self.load_layout(&task.file_name).await?;
        }
        let Some(layout) = &self.layout else {
            return Ok(snapshot);
        };
        snapshot.private = Some(layout.private);
        snapshot.files = Some(
            layout
                .files
                .iter()
                .map(|file| FileLayout {
                    idx: file.idx,
                    path: file.display.clone(),
                    size: file.size,
                })
                .collect(),
        );
        snapshot.coverage = if state == RunState::Completed {
            layout
                .files
                .iter()
                .map(|file| {
                    let mut coverage = Coverage::new();
                    coverage.add(0, file.size);
                    coverage
                })
                .collect()
        } else {
            let have =
                match tokio::fs::read(self.session_dir.join(format!("{}.bitv", layout.info_hash)))
                    .await
                {
                    Ok(bytes) => bytes,
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Vec::new(),
                    Err(error) => {
                        tracing::warn!(%error, "read bt have bitfield failed");
                        Vec::new()
                    }
                };
            let spans: Vec<TorrentSpan> = layout
                .files
                .iter()
                .map(|file| TorrentSpan {
                    offset: file.offset,
                    size: file.size,
                })
                .collect();
            file_coverage_from_pieces(layout.piece_length, &spans, &have)
        };
        Ok(snapshot)
    }

    async fn locate(&self, idx: u32) -> Option<PathBuf> {
        let layout = self.layout.as_ref()?;
        let file = layout.files.iter().find(|file| file.idx == idx)?;
        let save = self.save_dir.to_string_lossy();
        let stage = fluxdown_engine::bt_downloader::bt_stage_dir(&save, &self.task_id);
        let mut candidates = vec![stage.join(&file.rel), self.save_dir.join(&file.rel)];
        if !layout.name.is_empty() && check_relative_path(&layout.name).is_ok() {
            candidates.push(stage.join(&layout.name).join(&file.rel));
            candidates.push(self.save_dir.join(&layout.name).join(&file.rel));
        }
        for candidate in candidates {
            if is_file(&candidate).await {
                return Some(candidate);
            }
        }
        None
    }
}

/// 种子布局 -> 待登记文件（跳过 padding，校验路径）；多文件种子在展示路径前加种子名。
fn build_bt_layout(
    parsed: TorrentLayout,
    task_name: &str,
) -> Result<Option<BtLayout>, SourceError> {
    let real: Vec<(usize, _)> = parsed
        .files
        .iter()
        .enumerate()
        .filter(|(_, file)| !file.padding)
        .collect();
    if real.is_empty() {
        return Ok(None);
    }
    let multi = real.len() > 1;
    if multi && task_name.is_empty() {
        // 多文件种子的展示路径带种子名；种子名一旦登记就不能再变，等引擎把任务名定下来。
        return Ok(None);
    }
    if multi {
        check_relative_path(task_name)?;
    }
    let mut files = Vec::with_capacity(real.len());
    for (index, file) in real {
        check_relative_path(&file.path)?;
        let idx = u32::try_from(index).map_err(|_| SourceError::UnsafePath(file.path.clone()))?;
        files.push(BtFile {
            idx,
            rel: file.path.clone(),
            display: if multi {
                format!("{task_name}/{}", file.path)
            } else {
                file.path.clone()
            },
            size: file.size,
            offset: file.offset,
        });
    }
    Ok(Some(BtLayout {
        info_hash: parsed.info_hash,
        piece_length: parsed.piece_length,
        private: parsed.private,
        name: if multi {
            task_name.to_owned()
        } else {
            String::new()
        },
        files,
    }))
}

async fn is_file(path: &Path) -> bool {
    tokio::fs::metadata(path)
        .await
        .is_ok_and(|metadata| metadata.is_file())
}

/// 磁力链接里的 BTv1 info hash（40 位十六进制或 32 位 base32），统一成小写十六进制。
#[must_use]
pub fn magnet_info_hash(magnet: &str) -> Option<String> {
    let query = magnet.split_once('?')?.1;
    let value = query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .filter(|(key, _)| key.eq_ignore_ascii_case("xt"))
        .find_map(|(_, value)| {
            let lower = value.to_ascii_lowercase();
            lower.strip_prefix("urn:btih:").map(str::to_owned)
        })?;
    match value.len() {
        40 if value.bytes().all(|byte| byte.is_ascii_hexdigit()) => Some(value),
        32 => base32_decode(&value).map(hex::encode),
        _ => None,
    }
}

fn base32_decode(text: &str) -> Option<Vec<u8>> {
    let mut bits = 0u32;
    let mut width = 0u32;
    let mut out = Vec::with_capacity(20);
    for byte in text.bytes() {
        let value = match byte {
            b'a'..=b'z' => byte - b'a',
            b'2'..=b'7' => byte - b'2' + 26,
            _ => return None,
        };
        bits = (bits << 5) | u32::from(value);
        width += 5;
        if width >= 8 {
            width -= 8;
            out.push(u8::try_from((bits >> width) & 0xff).ok()?);
        }
    }
    (out.len() == 20).then_some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seg(index: i32, start: i64, end: i64, downloaded: i64) -> SegmentInfo {
        SegmentInfo {
            index,
            start_byte: start,
            end_byte: end,
            downloaded_bytes: downloaded,
        }
    }

    #[test]
    fn out_of_order_segments_merge_into_coverage() {
        // 三段（每段 10 字节）：第 1 段写完、第 3 段写了一半、第 2 段还没开始。
        let segments = [seg(2, 20, 29, 5), seg(0, 0, 9, 10), seg(1, 10, 19, 0)];
        let coverage = http_coverage(&segments, 30).unwrap();
        assert!(coverage.covers(0, 10));
        assert!(!coverage.covers(0, 11));
        assert!(coverage.covers(20, 25));
        assert_eq!(coverage.prefix(), 10);
        assert_eq!(coverage.total(), 15);
    }

    #[test]
    fn incomplete_segment_geometry_is_not_trusted() {
        // 缺中间一段 / 末段没到 total / 没有分段：都不能当作可流式上传的文件。
        assert!(http_coverage(&[seg(0, 0, 9, 10), seg(2, 20, 29, 0)], 30).is_none());
        assert!(http_coverage(&[seg(0, 0, 9, 10)], 30).is_none());
        assert!(http_coverage(&[], 30).is_none());
        assert!(http_coverage(&[seg(0, 0, 39, 0)], 30).is_none());
    }

    #[test]
    fn segment_downloaded_is_clamped_to_its_range() {
        let coverage = http_coverage(&[seg(0, 0, 9, 99)], 10).unwrap();
        assert_eq!(coverage.total(), 10);
    }

    #[test]
    fn relative_paths_reject_traversal() {
        assert!(check_relative_path("movie.mkv").is_ok());
        assert!(check_relative_path("dir/sub/file.bin").is_ok());
        for bad in [
            "",
            "/etc/passwd",
            "../x",
            "a/../b",
            "a//b",
            "./a",
            "a\\b",
            "a/",
        ] {
            assert!(
                check_relative_path(bad).is_err(),
                "{bad:?} must be rejected"
            );
        }
    }

    #[test]
    fn magnet_hash_accepts_hex_and_base32() {
        let hex40 = "0123456789abcdef0123456789abcdef01234567";
        let magnet = format!(
            "magnet:?dn=x&xt=urn:btih:{}&tr=udp://t",
            hex40.to_uppercase()
        );
        assert_eq!(magnet_info_hash(&magnet).as_deref(), Some(hex40));
        // 20 个 0xff 的 base32 是 32 个 `7`。
        let base32 = format!("magnet:?xt=urn:btih:{}", "7".repeat(32));
        assert_eq!(magnet_info_hash(&base32), Some("ff".repeat(20)));
        assert_eq!(magnet_info_hash("magnet:?xt=urn:btmh:1220abcd"), None);
        assert_eq!(
            magnet_info_hash("https://example.com/?xt=urn:btih:zz"),
            None
        );
    }

    #[test]
    fn bt_layout_skips_padding_and_prefixes_container_name() {
        use fluxdown_engine::bt_task_files::TorrentFileFact;
        let parsed = TorrentLayout {
            info_hash: "ab".repeat(20),
            piece_length: 16,
            private: false,
            files: vec![
                TorrentFileFact {
                    path: "a.bin".into(),
                    size: 20,
                    offset: 0,
                    padding: false,
                },
                TorrentFileFact {
                    path: ".pad/12".into(),
                    size: 12,
                    offset: 20,
                    padding: true,
                },
                TorrentFileFact {
                    path: "sub/b.bin".into(),
                    size: 5,
                    offset: 32,
                    padding: false,
                },
            ],
        };
        let layout = build_bt_layout(parsed.clone(), "Album").unwrap().unwrap();
        let idxs: Vec<u32> = layout.files.iter().map(|file| file.idx).collect();
        assert_eq!(idxs, [0, 2]);
        assert_eq!(layout.files[1].display, "Album/sub/b.bin");
        // 种子名还没定下来：先不给布局，免得登记后路径又变。
        assert!(build_bt_layout(parsed, "").unwrap().is_none());
    }

    #[test]
    fn bt_layout_carries_private_flag_into_snapshot_source() {
        use fluxdown_engine::bt_task_files::TorrentFileFact;
        let parsed = TorrentLayout {
            info_hash: "ab".repeat(20),
            piece_length: 16,
            private: true,
            files: vec![TorrentFileFact {
                path: "a.bin".into(),
                size: 20,
                offset: 0,
                padding: false,
            }],
        };
        let layout = build_bt_layout(parsed, "").unwrap().unwrap();
        assert!(layout.private);
    }

    #[test]
    fn bt_layout_rejects_traversal_paths() {
        use fluxdown_engine::bt_task_files::TorrentFileFact;
        let parsed = TorrentLayout {
            info_hash: "ab".repeat(20),
            piece_length: 16,
            private: false,
            files: vec![TorrentFileFact {
                path: "../../etc/passwd".into(),
                size: 1,
                offset: 0,
                padding: false,
            }],
        };
        assert!(build_bt_layout(parsed, "x").is_err());
    }
}
