//! BitTorrent / Magnet-link download engine.
//!
//! Uses **librqbit** as the BT backend.  All BT tasks share a single
//! `Session` (DHT, trackers, listening port) managed by [`SharedBtSession`],
//! which lives inside `DownloadManager`.  This avoids per-task resource waste
//! (redundant DHT nodes, tracker connections, OS threads, listening ports).
//!
//! Because librqbit requires a multi-threaded tokio runtime while our main
//! actor runs on `current_thread`, the shared session is created inside a
//! dedicated `Runtime(multi_thread)`.  Individual download tasks submit work
//! to that runtime via `Runtime::spawn`.
//!
//! Key design:
//! - Single shared `Session` with DHT + public trackers + UPnP.
//! - Speed limit is applied at the `Session` level via `ratelimits` and
//!   updated in real-time when the user changes the global speed setting.
//! - `add_torrent` blocks while resolving magnet metadata from DHT/peers, so
//!   we report "preparing" status to the host while we wait.

mod completion;
mod download;
mod flat_paths;
mod magnet;
mod piece_layers;
pub(crate) mod rule_discovery;
pub(crate) mod rule_metadata;
mod selection;
mod session;
#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests;
mod verify;

use crate::bt_types::BtHandle;
use crate::bt_types::torrent_relative_path_is_safe;
pub(crate) use completion::accepted_custom_name;
pub use completion::rescue_stranded_staging_files;
pub(crate) use completion::{
    discard_partial_copy, move_path_with_file_replace, restore_unfinished_completion,
};
pub(crate) use download::run_with_discovery;
use flat_paths::FLAT_PRIVATE_PUBLICATION_PREFIX;
pub(crate) use flat_paths::FlatCompletionPaths;
pub(crate) use flat_paths::FlatDeletionDisposition;
pub(crate) use flat_paths::FlatFileStamp;
pub(crate) use flat_paths::FlatMoveDir;
pub(crate) use flat_paths::FlatMoveDirs;
pub(crate) use flat_paths::flat_move_digest;
#[cfg(windows)]
use flat_paths::flat_publication_waiting;
#[cfg(windows)]
pub(crate) use flat_paths::reassert_windows_flat_binding;
pub(crate) use flat_paths::recover_flat_completion;
#[cfg(windows)]
pub(crate) use flat_paths::recover_flat_output_cleanups;
pub(crate) use magnet::magnet_display_name;
pub(crate) use magnet::normalize_magnet;
pub use selection::BtSelectionStrategy;
pub use selection::decide_bt_selection_strategy;
use selection::persist_relocated_selection;
pub use session::BtTaskOptions;
pub use session::InflightGuard;
pub use session::ReseedGuard;
pub use session::SharedBtSession;
#[cfg(feature = "bt-window")]
pub(crate) use session::dht_bootstrap_addrs;
use session::drop_session_for_relocate;
pub use session::extra_trackers_for;
#[cfg(feature = "bt-window")]
pub(crate) use session::magnet_trackers;
pub use session::magnet_with_trackers;
use std::collections::HashSet;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime};
pub(crate) use verify::PieceCheck;
use verify::build_piece_scatter_segments;
pub use verify::task_piece_picking;
pub(crate) use verify::verify_pieces_core;

#[cfg(target_os = "windows")]
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW};

use librqbit::{AddTorrentOptions, PeerConnectionOptions, Session, UploadSlots};

use tokio_util::sync::CancellationToken;

use crate::bt_task_files::TorrentFileFact;
use crate::job::ProgressSender;

use crate::bt_config::{BtConfig, BtMseMode};
use crate::db::Db;
use crate::downloader::outcome::Completion;
use crate::error::DownloadError;
use crate::events::{EngineEvent, EventSink};
use crate::job::SegmentProgressInfo;
use crate::logger::{log_error, log_info, log_warn};
use crate::model::{BtFileEntry, TorrentMetaResult};
use crate::selection::HostSelection;

// ---------------------------------------------------------------------------
// Public helpers
// ---------------------------------------------------------------------------

/// Truncate an identifier to at most 8 characters for log output.
/// Returns the full string if shorter than 8 characters, avoiding panic
/// from direct byte-index slicing on short or multi-byte strings.
#[inline]
pub(crate) fn short_id(id: &str) -> &str {
    id.get(..8).unwrap_or(id)
}

/// Torrent input source — either a magnet URI or raw .torrent file bytes.
/// Replaces the old hardcoded `magnet_url: String` field so that
/// `BtDownloadParams` can represent both kinds of BT downloads uniformly.
#[derive(Clone)]
pub enum TorrentSource {
    /// A magnet link URI string (e.g. `magnet:?xt=urn:btih:...`).
    Magnet(String),
    /// Raw bytes of a `.torrent` file read from disk.
    TorrentFileBytes(Vec<u8>),
}

impl TorrentSource {
    /// Returns `true` if this source is a magnet link.
    pub fn is_magnet(&self) -> bool {
        matches!(self, TorrentSource::Magnet(_))
    }

    /// Best-effort display name for logging / early UI display.
    /// For magnet links, extracts the `dn=` parameter.
    /// For torrent file bytes, returns None (the name comes from metadata).
    pub fn display_name(&self) -> Option<String> {
        match self {
            TorrentSource::Magnet(url) => magnet_display_name(url),
            TorrentSource::TorrentFileBytes(_) => None,
        }
    }

    /// Lowercase hex info-hash of this source, if derivable.
    ///
    /// Magnet links carry it in `xt=urn:btih:` (parsed after `normalize_magnet`);
    /// .torrent bytes are parsed (bencode) to compute
    /// it.  Used to address the `{hash}.bitv` fastresume file before the
    /// torrent is added to the session.
    pub fn info_hash_hex(&self) -> Option<String> {
        match self {
            // 纯 v2 磁力（只有 `btmh`）的会话标识与纯 v2 种子相同：截断的 SHA-256。
            TorrentSource::Magnet(url) => {
                let magnet = librqbit::Magnet::parse(&normalize_magnet(url)).ok()?;
                magnet
                    .as_id20()
                    .or_else(|| magnet.as_id32().map(|id| id.truncate_for_dht()))
                    .map(|id| id.as_string())
            }
            TorrentSource::TorrentFileBytes(bytes) => librqbit::torrent_from_bytes(bytes)
                .ok()
                .map(|t| t.info_hash.as_string()),
        }
    }
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Upper bound for the BT runtime's blocking pool (tokio default: 512).
///
/// librqbit resolves every tracker hostname with `tokio::net::lookup_host`
/// (one `spawn_blocking` getaddrinfo per tracker per torrent), so starting
/// ~20 torrents × ~80 trackers fans out ~1700 concurrent lookups and grows the
/// pool to the cap; the per-chunk `block_in_place` hand-offs then keep waking
/// those idle threads round-robin so they never hit the keep-alive and stay
/// alive for the whole session (observed: 520 `bt-runtime` threads).
/// getaddrinfo is serialized by the system resolver anyway: the same burst
/// finishes *faster* with 64 threads (0.37 s vs 0.49 s), and a loopback swarm
/// keeps identical throughput down to a cap of 16. 64 leaves headroom for the
/// long-running `spawn_blocking` work (completion moves, full re-verification).
const BT_MAX_BLOCKING_THREADS: usize = 64;

/// 关停会话后等待监听端口真正释放的上限（见 `SharedBtSession::shutdown`）。
const LISTENER_RELEASE_TIMEOUT: Duration = Duration::from_secs(2);

/// 单个种子的 peer 并发上限（librqbit `SessionOptions::peer_limit`，上游默认 128）。
///
/// librqbit 用同一个信号量同时计「连接中」与「已连接」：出站连接从拨号起就
/// 占许可，直到连接超时 / 握手失败才释放；许可耗尽时入站连接被直接丢弃。
/// 公网 swarm 里大部分 peer 不可达，实测（#825，6.9 GB 公开种子）128 的上限
/// 被约 120 个连接中的尝试占满，只剩 5–10 个可用 peer，队列里上千个 peer
/// 永远轮不到。连接中的数量另由 `connect_rate`（30/s）× 超时约束在 ~200–300，
/// 512 让信号量不再成为瓶颈：稳态 1.1 → 12.6 MB/s（交错重复多轮的均值），
/// RSS 增加约 15 MB。
const BT_PEER_LIMIT: usize = crate::bt_config::DEFAULT_BT_PEER_LIMIT as usize;

/// 每个种子同时上传给多少个对端（`bt_upload_slots` → librqbit `SessionOptions::upload_slots`，choker）。
///
/// 其余感兴趣的对端被 choke 排队：常规槽每 10 秒按「给我们下载最快 → 我们上传最快」重排，
/// 另有 1/5（至少 1 个）乐观解锁槽每 30 秒轮给等得最久的对端。`0`（默认）= 按上传速率
/// （qBittorrent「上传槽位行为」的同名一档）：槽数从 4 起步，只在已占槽的对端都以可观
/// 速率在取数据时才逐轮加一（libtorrent rate based choker 的阈值，1 MiB/s 约 22 槽、
/// 5 MiB/s 约 50 槽），上行被限速或吃满时自动收敛；固定 4 槽在对端普遍较慢的 swarm 里
/// 跑不满上行。非零 = 用户指定的固定槽数。
fn upload_slots(configured: u32) -> UploadSlots {
    NonZeroU32::new(configured).map_or(UploadSlots::RateBased, UploadSlots::Fixed)
}

/// 对端连接参数（桌面会话与离线节点的窗口会话共用）。
pub(crate) fn peer_connection_options() -> PeerConnectionOptions {
    PeerConnectionOptions {
        // Slightly shorter connect timeout — drop unresponsive
        // peers faster so we can try others sooner.
        connect_timeout: Some(Duration::from_secs(10)),
        // Generous read/write timeout to avoid dropping slow
        // but otherwise healthy peers.
        read_write_timeout: Some(Duration::from_secs(20)),
        // 独立握手超时（BT 握手 + MSE 交换）：静默/无响应 peer 10s
        // 内出局，不占用连接槽位，swarm 启动爬升更快。
        handshake_timeout: Some(Duration::from_secs(10)),
        // 出站连接平滑：每秒最多 30 个尝试，避免对劣质 peer 池
        // 发起连接风暴（78% 无效连接淹没有效连接）。
        connect_rate: Some(30),
        ..Default::default()
    }
}

/// 失败 peer 激进淘汰：5s 起步、factor 4、封顶 600s、累计 30 分钟出池（上游默认
/// 10s/6x/3600s/24h）。更快淘汰僵尸 peer 并让短暂失败的好 peer 更快重试。
pub(crate) fn peer_backoff() -> librqbit::PeerBackoffConfig {
    librqbit::PeerBackoffConfig {
        min_delay: Duration::from_secs(5),
        factor: 4.0,
        max_delay: Duration::from_secs(600),
        total_delay: Some(Duration::from_secs(1800)),
    }
}

/// `bt_i2p_*` → librqbit 的 I2P 选项；未启用为 `None`。SAM 地址可以是主机名（如 Docker 里的
/// I2P 路由容器名），建会话时解析一次；解析不出时记日志并关闭 I2P（`.i2p` tracker 会报
/// 「未启用 I2P」），不影响明网种子。
fn i2p_options(config: &BtConfig) -> Option<librqbit::I2pOptions> {
    use std::net::ToSocketAddrs;
    if !config.i2p_enabled {
        return None;
    }
    let host = config.i2p_sam_host.trim();
    let resolved = (host, config.i2p_sam_port)
        .to_socket_addrs()
        .map(|mut addrs| addrs.next());
    let sam_addr = match resolved {
        Ok(Some(addr)) => addr,
        Ok(None) => {
            log_warn!("[BT] I2P disabled: SAM host {host} resolves to no address");
            return None;
        }
        Err(error) => {
            log_warn!("[BT] I2P disabled: cannot resolve SAM host {host}: {error}");
            return None;
        }
    };
    Some(librqbit::I2pOptions {
        sam_addr,
        mixed_mode: config.i2p_mixed,
        ..Default::default()
    })
}

/// B/s → librqbit 限速值：`0` = 不限；超过 `u32::MAX` 的值按 `u32::MAX`（约 4 GiB/s）。
fn bps_limit(bps: u64) -> Option<NonZeroU32> {
    NonZeroU32::new(u32::try_from(bps).unwrap_or(u32::MAX))
}

/// [`SharedBtSession::live_task_files`] 的结果；三个列表都按种子内的文件下标对齐。
pub struct LiveTaskFiles {
    pub files: Vec<TorrentFileFact>,
    /// 每个文件的优先级（`0` = 不下载；padding 文件恒为 0）。
    pub levels: Vec<u8>,
    /// 每个文件已下载并校验的字节。
    pub progress: Vec<u64>,
    /// 已进入完成收尾：不再接受改优先级 / 重命名。
    pub finishing: bool,
}

/// 句柄元数据里的文件事实；路径是当前路径（含重命名，`/` 分隔）。元数据未就绪返回 `None`。
fn handle_file_facts(handle: &BtHandle) -> Option<Vec<TorrentFileFact>> {
    handle
        .with_metadata(|meta| {
            meta.file_infos
                .iter()
                .enumerate()
                .map(|(index, info)| TorrentFileFact {
                    path: current_relative_path(handle, meta, index)
                        .components()
                        .map(|part| part.as_os_str().to_string_lossy())
                        .collect::<Vec<_>>()
                        .join("/"),
                    size: info.len,
                    offset: info.offset_in_torrent,
                    padding: info.attrs.padding,
                })
                .collect()
        })
        .ok()
}

/// 文件 `index` 在任务目录（staging）里的当前相对路径：重命名过的取新路径，否则是种子里的
/// 路径。
fn current_relative_path(
    handle: &BtHandle,
    meta: &librqbit::TorrentMetadata,
    index: usize,
) -> PathBuf {
    handle
        .shared()
        .file_relative_path(meta, index)
        .or_else(|| {
            meta.file_infos
                .get(index)
                .map(|info| info.relative_filename.clone())
        })
        .unwrap_or_default()
}

/// Well-known public trackers used to accelerate peer discovery for magnet
/// links that ship without `tr=` parameters.
///
/// **Curated from global community sources** (2026-02-10):
///   - ngosang/trackerslist (52.9k stars, auto-updated daily, ranked by latency)
///   - XIU2/TrackersListCollection (popular in CN community)
///   - Cross-referenced and **availability-tested** before inclusion.
///
/// Strategy: CN/Asia trackers first (better peer locality for domestic users),
/// then international trackers.  UDP-heavy (lowest overhead), with HTTPS
/// fallbacks for restrictive network environments where UDP may be blocked.
///
/// Kept to ~25 high-availability trackers to minimise DNS/connect overhead
/// while still providing excellent global peer coverage.  All tracker
/// connections are async and parallel, so startup impact is minimal.
const PUBLIC_TRACKERS: &[&str] = &[
    // ─── CN / Asia — better peer discovery for domestic users ───
    "udp://tracker.dler.com:6969/announce",
    "udp://admin.52ywp.com:6969/announce",
    "udp://tracker.dler.org:6969/announce",
    "https://tracker.moeblog.cn:443/announce",
    "http://nyaa.tracker.wf:7777/announce",
    "https://tr.zukizuki.org:443/announce",
    // ─── International — top-tier, highest uptime ───
    "udp://tracker.opentrackr.org:1337/announce",
    "udp://open.dstud.io:6969/announce",
    "udp://tracker-udp.gbitt.info:80/announce",
    "udp://open.stealth.si:80/announce",
    "udp://tracker.torrent.eu.org:451/announce",
    "udp://exodus.desync.com:6969/announce",
    "udp://explodie.org:6969/announce",
    "udp://tracker.srv00.com:6969/announce",
    "udp://tracker.qu.ax:6969/announce",
    "udp://opentracker.io:6969/announce",
    "udp://tracker.bittor.pw:1337/announce",
    "udp://tracker.theoks.net:6969/announce",
    "udp://tracker.opentorrent.top:6969/announce",
    "udp://open.demonoid.ch:6969/announce",
    "udp://tracker.t-1.org:6969/announce",
    // ─── HTTPS fallbacks — for networks that block UDP ───
    "https://tracker.ghostchu-services.top:443/announce",
    "https://tracker.bt4g.com:443/announce",
    "https://1337.abcvg.info:443/announce",
    "http://tracker.bt4g.com:2095/announce",
];

/// 种子文件是否带私有标记（BEP 27）；解析不了按非私有处理（随后的 add 会报出解析错误）。
fn torrent_is_private(torrent_bytes: &[u8]) -> bool {
    librqbit::torrent_from_bytes(torrent_bytes).is_ok_and(|torrent| torrent.info.data.private)
}

/// 单个 `xt` 值（未解码）→ 规范化后的 `xt=…` 参数；非 BT 的 `xt` 返回 `None`。
/// 哈希含非字母数字字符时保留原参数，交由 librqbit 给出原本的报错。
fn normalize_bt_xt(raw: &str) -> Option<String> {
    const BTIH: &str = "urn:btih:";
    const BTMH_SHA256: &str = "urn:btmh:1220";
    let decoded = url::form_urlencoded::parse(raw.as_bytes())
        .next()
        .map(|(value, _)| value.into_owned())
        .unwrap_or_default();
    let value = decoded.trim();
    let has_prefix = |prefix: &str| {
        value
            .get(..prefix.len())
            .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
    };
    let (scheme, hash) = if has_prefix(BTIH) {
        ("btih", value.get(BTIH.len()..)?)
    } else if has_prefix(BTMH_SHA256) {
        // 保留 multihash 头 `1220`，只规范 `urn:btmh:` 前缀。
        ("btmh", value.get("urn:btmh:".len()..)?)
    } else {
        return None;
    };
    if hash.is_empty() || !hash.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
        return Some(format!("xt={raw}"));
    }
    let hash = if scheme == "btih" && hash.len() == 32 {
        hash.to_ascii_uppercase()
    } else {
        hash.to_owned()
    };
    Some(format!("xt=urn:{scheme}:{hash}"))
}

impl From<BtMseMode> for librqbit::MseMode {
    fn from(value: BtMseMode) -> Self {
        match value {
            BtMseMode::Disabled => Self::Disabled,
            BtMseMode::Enabled => Self::Enabled,
            BtMseMode::Forced => Self::Forced,
        }
    }
}

/// 关停 BT runtime 时等待在途任务收尾（bitv 落盘等）的上限。
const BT_RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

// ---------------------------------------------------------------------------
// BT download params
// ---------------------------------------------------------------------------

pub struct BtDownloadParams {
    pub task_id: String,
    /// Torrent input source — magnet URI or raw .torrent file bytes.
    pub torrent_source: TorrentSource,
    pub save_dir: String,
    pub db: Db,
    pub progress_tx: ProgressSender,
    pub sink: Arc<dyn EventSink>,
    pub cancel_token: CancellationToken,
    /// Handle to the shared BT session.
    pub session: Arc<Session>,
    /// Handle to the shared BT runtime.
    pub bt_runtime: tokio::runtime::Handle,
    /// Shared session wrapper — used to cache the handle after add_torrent.
    pub shared_bt: Arc<SharedBtSession>,
    /// If resuming a paused torrent, this is the existing handle.
    /// When `Some`, we skip `add_torrent` and go straight to the progress loop.
    pub existing_handle: Option<BtHandle>,
    /// Pre-selected file indices (from the new-download dialog).
    /// Empty = show the file selection dialog after metadata resolves.
    pub pre_selected_indices: Vec<i32>,
    /// Skip Phase 3.5 file selection dialog entirely.
    /// Set to true when resuming a task whose confirmed selection is persisted
    /// in the DB as "all files" — no update_only_files needed either.
    pub skip_file_selection: bool,
    /// User-specified rename target for the final file/directory on disk.
    /// Empty string means "use the torrent's internal name" (default).
    /// Stored in a separate DB column (`bt_custom_name`) so that Phase 1/3
    /// engine callbacks never overwrite it.
    pub custom_name: String,
    /// 需要宿主介入决策的文件选择接口(HostSelection)。
    pub selector: Arc<dyn HostSelection>,
    /// 任务级做种上传限速（B/s，0 = 无限制）。add 时烘焙进
    /// `AddTorrentOptions.ratelimits`，live 句柄不热改。
    pub upload_limit_bps: u64,
}

// ---------------------------------------------------------------------------
// Inner download logic (runs on the shared BT runtime)
// ---------------------------------------------------------------------------

/// Parameters for the inner BT download loop (avoids too-many-arguments warning).
struct BtInnerParams {
    selection_ready: Option<Arc<AtomicBool>>,
    discovery: rule_discovery::Discovery,
    task_id: String,
    torrent_source: TorrentSource,
    save_dir: String,
    db: Db,
    progress_tx: ProgressSender,
    sink: Arc<dyn EventSink>,
    cancelled: Arc<AtomicBool>,
    /// 任务的取消信号（暂停 / 删除）。`cancelled` 只能轮询；需要与长时间等待竞争的
    /// 阶段（文件选择询问，宿主可以不设上限地等）用它及时退出。
    cancel_token: CancellationToken,
    session: Arc<Session>,
    shared_bt: Arc<SharedBtSession>,
    existing_handle: Option<BtHandle>,
    /// Pre-selected file indices forwarded from the CreateTask signal.
    /// Non-empty = skip the BtFilesInfo dialog and use these directly.
    pre_selected_indices: Vec<i32>,
    /// When true, skip Phase 3.5 entirely (user already confirmed all files
    /// on a previous run — resume without re-showing the dialog).
    skip_file_selection: bool,
    /// User-specified rename target, forwarded from BtDownloadParams.
    custom_name: String,
    /// 需要宿主介入决策的文件选择接口(HostSelection)。
    selector: Arc<dyn HostSelection>,
    /// 任务级做种上传限速（B/s，0 = 无限制），forwarded from BtDownloadParams。
    upload_limit_bps: u64,
}

// ---------------------------------------------------------------------------
// Task status codes — must match the `native/protocol` task status codes (.omp/knowledge/engine.md).
// ---------------------------------------------------------------------------
const STATUS_DOWNLOADING: i32 = 1;
#[allow(dead_code)]
const STATUS_PAUSED: i32 = 2;
const STATUS_COMPLETED: i32 = 3;
const STATUS_ERROR: i32 = 4;

// ---------------------------------------------------------------------------
// BT staging directory helpers
// ---------------------------------------------------------------------------

/// Prefix used for per-task staging directories inside `save_dir`.
/// Each BT task downloads into `save_dir/.bt_stage_<task_id>/` so that
/// concurrent tasks with identical torrent names never collide on disk.
/// The directory is removed after the file/folder is moved to its final
/// location (or on task deletion).
pub const BT_STAGE_PREFIX: &str = ".bt_stage_";

/// Build the staging directory path for a BT task.
///
/// `save_dir/.bt_stage_<task_id>/`
pub fn bt_stage_dir(save_dir: &str, task_id: &str) -> PathBuf {
    PathBuf::from(save_dir).join(format!("{}{}", BT_STAGE_PREFIX, task_id))
}

/// Returns `true` if `dir` contains at least one regular file with `len > 0`,
/// searching **recursively** (multi-file torrents nest their payload inside a
/// `<torrent name>/` subdirectory, which a top-level-only scan reports as a
/// zero-length entry on Windows).
///
/// Fail-safe semantics: any I/O error other than "directory does not exist"
/// is treated as "has data".  Every caller uses a `false` result to justify
/// destroying state (deleting the staging dir, discarding a cached torrent
/// handle, removing a `.bitv`), so an unreadable directory must never be
/// mistaken for an empty one.
pub fn stage_dir_has_real_data(dir: &Path) -> bool {
    fn scan(dir: &Path, depth: u32) -> std::io::Result<bool> {
        // Bail out of absurd nesting conservatively ("has data").
        if depth > 16 {
            return Ok(true);
        }
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            // DirEntry::metadata does not traverse symlinks.
            let md = entry.metadata()?;
            if md.is_dir() {
                if scan(&entry.path(), depth + 1)? {
                    return Ok(true);
                }
            } else if md.len() > 0
                || entry
                    .file_name()
                    .to_str()
                    .and_then(|name| name.strip_prefix(FLAT_PRIVATE_PUBLICATION_PREFIX))
                    .is_some_and(|token| uuid::Uuid::parse_str(token).is_ok())
            {
                // Even a zero-byte parked file must survive until its
                // private publication intent can restore the original name.
                return Ok(true);
            }
        }
        Ok(false)
    }
    match std::fs::metadata(dir) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
        Err(_) => true,
        Ok(_) => scan(dir, 0).unwrap_or(true),
    }
}

/// Mark a path as hidden on Windows using `SetFileAttributesW`.
///
/// On non-Windows platforms this is a no-op — the leading `.` in the directory
/// name is already the POSIX convention for hidden files.
///
/// Failures are logged: a non-hidden staging directory is merely a
/// cosmetic nuisance; it does not affect correctness.
fn set_hidden(path: &Path) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::ffi::OsStrExt;
        use std::os::windows::fs::MetadataExt;
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        if wide[..wide.len() - 1].contains(&0) {
            log_warn!("[BT] cannot hide staging directory: path contains NUL");
            return;
        }
        let attrs = match std::fs::symlink_metadata(path) {
            Ok(metadata) => metadata.file_attributes(),
            Err(error) => {
                log_warn!(
                    "[BT] cannot read staging directory attributes {}: {}",
                    path.display(),
                    error
                );
                return;
            }
        };
        // SAFETY: wide 是无内嵌 NUL 的 NUL 结尾路径，调用期间存活，API 不保留指针。
        let ok = unsafe { SetFileAttributesW(wide.as_ptr(), attrs | FILE_ATTRIBUTE_HIDDEN) };
        if ok == 0 {
            log_warn!(
                "[BT] cannot hide staging directory {}: {}",
                path.display(),
                std::io::Error::last_os_error()
            );
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = path; // no-op
    }
}

/// Deduplicate a file or directory name inside `dir`.
///
/// If the name is free, returns `name` unchanged.  Otherwise appends
/// ` (1)`, ` (2)`, … until a free slot is found.  Mirrors the logic in
/// `downloader::dedup_filename` but runs synchronously (called from the BT
/// runtime thread after downloading is complete).
///
/// 冲突判定同时覆盖三类占用:
/// - **磁盘同名条目**:不再整目录 `read_dir`,逐候选 `symlink_metadata`
///   探测(见 `crate::output::dedup_name_by_probe`),由文件系统自己裁决大小写:
///   APFS/NTFS 等大小写不敏感文件系统上 `MOVIE (1)` 与已存在的 `Movie (1)` 是
///   同一条目,探测天然命中,move 落盘不会 REPLACE 真实文件;大小写敏感文件系统
///   上二者本就是不同文件。重度冲突(同名成百上千)时退化为一次折叠扫描。
/// - **同名 HTTP/HLS 临时文件 `<name>.fdownloading`**:下载中的 HTTP 任务
///   已预订最终名(manager 启动期 dedup 认 temp),BT 完成若占用该名,
///   HTTP finalize rename 会覆盖 BT 产物(跨协议撞名)。
/// - **`avoid` 集合(小写折叠)**:其他 BT 任务经完成哨兵声明、但可能尚未
///   在磁盘留下足迹的顶层名(见 `bt_completion_top_*` claim-aware dedup)。
///
/// `allow_overwrite`（config `file_exists_behavior` == "overwrite"）:为
/// true 时,磁盘上**仅普通最终文件**同名不算冲突——保留原名,移动阶段
/// 删除旧文件后落盘;`.fdownloading` 临时文件与 `avoid`(claimed)命中
/// 仍是硬冲突,照旧编号改名。同名**目录**也照旧改名(不覆盖目录)。
fn dedup_name_in_dir(
    dir: &Path,
    name: &str,
    avoid: &HashSet<String>,
    allow_overwrite: bool,
) -> std::io::Result<String> {
    // Windows 上普通文件的「子路径」也可能报 NotFound。先确认目标本身是目录（或不存在），
    // 再把探测不到的候选名当作可用。
    let directory_or_missing = match std::fs::metadata(dir) {
        Ok(metadata) => metadata.is_dir(),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => true,
        Err(error) => return Err(error),
    };
    if !directory_or_missing {
        return Err(std::io::Error::from(std::io::ErrorKind::NotADirectory));
    }
    // A flat torrent can supply a raw basename, bypassing custom-name sanitization.
    let trimmed = name.trim_end_matches([' ', '.']);
    let name = if crate::naming::is_reserved_dotfile(trimmed) {
        trimmed.trim_start_matches('.')
    } else {
        name
    };
    crate::output::dedup_name_by_probe(
        dir,
        name,
        &crate::output::DedupRules {
            reserved: None,
            avoid: Some(avoid),
            allow_overwrite,
            companion_mp4: false,
            companion_audio: false,
        },
    )
}

fn torrent_wire_path(path: &Path) -> String {
    let mut name = String::new();
    for component in path.iter() {
        if !name.is_empty() {
            name.push('/');
        }
        name.push_str(&component.to_string_lossy());
    }
    name
}

/// Compute the layout for moving downloaded files from staging to save_dir.
///
/// Returns a [`CompletionLayout`]:
/// - `moves`: ordered list of `(src_in_stage, dst_in_save)` pairs to apply
/// - `top_level_name`: the entry that ends up directly under `save_dir`
///   (used as the DB `file_name` for "open file location" UX)
/// - `task_owned_container`: whether all `dst`s live under a final top-level
///   directory owned by this task's completion sentinel.  Retry may safely
///   merge/replace children only in this mode.
///
/// Layout decisions:
/// - **All-selected multi-file torrent, or a partial multi-file selection
///   that still contains a sub-directory** → preserve rqbit's default
///   `save_dir/<torrent name>/...` layout even though FluxDown downloads into
///   a task-scoped staging dir.  The torrent root is always the outer final
///   container; selected relative paths (including any sub-directories, even
///   when only some sibling files were selected) remain the content paths
///   inside it.  (#543: a flat per-basename move previously dropped every
///   sub-directory whenever the selection was partial.)
/// - **Single file selected from a single-file torrent (or a multi-file
///   torrent without `custom_name` whose one selected file sits at the top
///   level)** → single-file flat move (basename only, no container; a
///   single-file torrent's `custom_name` renames the file, borrowing the
///   original extension when the new name has none).
/// - **Partial selection of multiple files that are all top-level (no
///   sub-directory among them)** → per-file flat move; basenames are deduped
///   against save_dir AND against in-batch siblings.
/// - **Multi-file torrent with a `custom_name`** → always the container branch:
///   the name the user typed is the torrent's folder name, whatever was selected.
///
/// The reason completion is driven by selected metadata paths (and never by reading
/// staging dir contents) is that BT pieces span file boundaries, so librqbit
/// inevitably writes piece-overlap byproducts for non-selected files (see
/// `librqbit/file_ops.rs::write_chunk` — only BEP-47 padding files are
/// skipped).  Those byproducts are cleaned up wholesale by `remove_dir_all`
/// after all selected files have been moved out.
///
/// `reuse_top`:上一次(部分失败的)completion 通过哨兵(config
/// `bt_completion_top_<task_id>`)记录的最终顶层名。重试时复用同名可让
/// 降级链把剩余文件 merge 进同一 dst(文件级 rename 的 REPLACE_EXISTING
/// 语义保证幂等),而不是 fresh dedup 撞名分裂出 `Name (1)/`。复用校验:
/// - **container 分支**:哨兵名不存在或为**目录**时复用(目录可能是自身
///   上次降级链的部分产物,merge 继续);被外部占用为文件时放弃复用退回
///   fresh dedup——防御 Windows `rename(dir, existing_file)` 静默吞文件。
/// - **单文件分支**:哨兵名**不存在才复用**。合法重试中 dst 通常不存在
///   (move_file 的 copy 半成品失败即清理、成功则任务完成哨兵已删);
///   dst 已存在时无法区分「他人产物(另一同名任务/外部文件)」与「自身
///   半成品清理失败的残留」,复用会经 REPLACE 语义静默覆盖——前者是
///   数据丢失(跨任务哨兵劫持),故一律 fresh dedup 换名:最坏遗留一个
///   垃圾半成品孤儿,绝不覆盖可能属于他人的文件。
///
/// partial-selection flat 多文件分支的逐名 dedup 撞名为 v0 既有行为。
///
/// `claimed`:其他任务经完成哨兵声明(但可能尚未落盘)的顶层名集合
/// (小写折叠,同 save_dir)。所有 fresh dedup 都会避开这些名字,使
/// 并发同名任务无法抢走一个已声明、正在重试中的名字。
/// 单条 staged 文件的轻量指纹（用于 0/N 完成移动失败后的同进程重试短路）。
#[derive(Debug, Clone, PartialEq, Eq)]
struct StagedFileStamp {
    path: PathBuf,
    len: u64,
    modified: SystemTime,
}

/// 仅删除预检新建的空目录（由深到浅），绝不碰已有数据。
fn cleanup_preflight_dirs(dirs: &[PathBuf]) {
    for dir in dirs {
        if let Err(err) = std::fs::remove_dir(dir)
            && err.kind() != std::io::ErrorKind::NotFound
        {
            tracing::debug!(
                path = %dir.display(),
                error = %err,
                "skip removing non-empty preflight directory"
            );
        }
    }
}

/// 单次 [`move_path`] 调用内所有瞬时锁(err 32/33)重试的总睡眠次数上限
/// (250ms x 8 = 2s 封顶),防大种子 x AV 批量扫描时重试时间线性叠加。
const RETRY_SLEEP_BUDGET: u32 = 8;
/// 瞬时锁重试的单次退避间隔(对齐 staging 清理重试先例)。
const RETRY_DELAY: Duration = Duration::from_millis(250);

fn path_has_expected_file_len(path: &Path, expected_len: u64) -> bool {
    std::fs::metadata(path)
        .map(|m| m.is_file() && m.len() == expected_len)
        .unwrap_or(false)
}

// One witness per save directory, shared by tasks. The second is scoped to
// the task's staging directory and is cleaned up with it.

#[cfg(windows)]
fn unlink_owned_output_tombstone(path: &Path, entry: &FlatFileStamp) -> std::io::Result<()> {
    use crate::bt_durability::{delete_open_file, open_rename_file};

    let file = match open_rename_file(path) {
        Ok(file) => file,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    };
    if !entry.same_owner(&FlatFileStamp::from_file(&file)?) {
        return Err(flat_publication_waiting());
    }
    // Unlink this binding, not the contents of the object: other hard
    // links can still carry payload that does not belong to this task.
    delete_open_file(file)
}

const STATUS_PREPARING: i32 = 5;

/// Number of virtual segments for single-file BT progress visualization.
const BT_VIRTUAL_SEGMENTS: i32 = 16;

/// 重复种子占位任务的 DB 错误标记前缀，后接占用任务的完整 task_id。只在占位行没能删除时
/// 落库，启动时据此补删；旧版本遗留的占位行同样由它识别。
pub const DUPLICATE_TORRENT_MSG_PREFIX: &str = "duplicate torrent: already managed by task ";

/// Minimum interval between verbose `[BT]` progress log lines per task.
/// Progress is still reported to the UI every poll cycle; only the log
/// file output is throttled to keep logs compact and useful.
const PROGRESS_LOG_INTERVAL: Duration = Duration::from_secs(30);

/// For **multi-file** torrents each file becomes a segment — this naturally
/// reflects the concurrent piece-based download because different files
/// accumulate downloaded bytes independently.
///
/// For **single-file** (or when `file_progress` is unavailable) we split
/// the total size into `BT_VIRTUAL_SEGMENTS` virtual segments and
/// distribute the completed pieces proportionally using a deterministic
/// scatter pattern.  This avoids the old "linear fill" look and produces
/// an IDM-style concurrent visualization that truthfully represents the
/// random order in which BT pieces arrive.
fn build_bt_segments(
    total_bytes: i64,
    downloaded_bytes: i64,
    file_progress: &[u64],
    file_offsets: &[(u64, u64)], // (offset_in_torrent, file_len)
    total_pieces: u32,
    downloaded_pieces: u64,
) -> Vec<SegmentProgressInfo> {
    if total_bytes <= 0 {
        return Vec::new();
    }

    // Multi-file torrent: each file is a natural segment
    if file_progress.len() > 1 && file_offsets.len() == file_progress.len() {
        return build_multi_file_segments(total_bytes, file_progress, file_offsets);
    }

    // Single-file (or fallback): scatter pieces across virtual segments
    build_piece_scatter_segments(
        total_bytes,
        downloaded_bytes,
        total_pieces,
        downloaded_pieces,
    )
}

/// BT peers come from librqbit live statistics; virtual geometry is not concurrency.
fn bt_runtime(
    task_id: &str,
    total_bytes: i64,
    connected_peers: Option<u32>,
) -> crate::model::TaskRuntime {
    crate::model::TaskRuntime {
        task_id: task_id.to_owned(),
        sampled_at_ms: chrono::Utc::now().timestamp_millis(),
        sample_sequence: crate::transfer_activity::next_sample_sequence(),
        active_transfers: None,
        connected_peers,
        display_only_progress: true,
        parallelism_limit: None,
        total_bytes,
        segments: Vec::new(),
        source_bytes: None,
        recording: None,
        hls_fragments: None,
        ..Default::default()
    }
}
/// Multi-file torrent: map each file to a segment.
fn build_multi_file_segments(
    total_bytes: i64,
    file_progress: &[u64],
    file_offsets: &[(u64, u64)],
) -> Vec<SegmentProgressInfo> {
    let mut segs = Vec::with_capacity(file_progress.len());
    for (i, (&dl_bytes, &(offset, file_len))) in
        file_progress.iter().zip(file_offsets.iter()).enumerate()
    {
        if file_len == 0 {
            continue;
        }
        let start = offset as i64;
        // Partial-selection guard: with a subset `total_bytes` but the full
        // torrent's `file_offsets`, an unselected file's `offset` can exceed
        // `total_bytes`.  Such a file would yield `start > end` and a negative
        // `downloaded_bytes`, producing an illegal SegmentProgressInfo for
        // the host.  Skip any file whose start lies beyond the (subset) total.
        if start >= total_bytes {
            continue;
        }
        let end = (offset + file_len).saturating_sub(1) as i64;
        let end = end.min(total_bytes - 1);
        // Defensive: `end < start` should be impossible after the guard above,
        // but skip rather than emit a reversed range if it ever occurs.
        if end < start {
            continue;
        }
        let span = end - start + 1;
        segs.push(SegmentProgressInfo {
            index: i as i32,
            start_byte: start,
            end_byte: end,
            // Clamp into `[0, span]` so a subset/total mismatch can never yield
            // a negative downloaded count.
            downloaded_bytes: (dl_bytes as i64).clamp(0, span),
            active: None,
        });
    }
    segs
}

/// Tracks user-facing BT progress bytes across polls in a download session.
///
/// `librqbit`'s `fetched_bytes` is a monotonic cumulative counter of all wire
/// bytes received (used for speed estimation), including retried/discarded
/// blocks from peer disconnects, chokes, piece stealing, failed hash checks,
/// and unselected boundary pieces. Taking `max(checked, fetched)` inflates
/// progress by that cumulative overhead and can pin display progress at
/// `total_bytes - 1` while gigabytes of pieces remain unverified.
///
/// Policy:
/// - Before any piece verifies (`checked_progress == 0`), surface provisional
///   network progress (`fetched_progress`) capped below one default piece
///   (`piece_length - 1`) so early BT activity is visible.
/// - Hold `provisional_peak` as a monotonic floor until `checked_progress`
///   catches up to it. This avoids a backward jump when a shorter tail piece
///   or a small partially-selected file verifies before a full-sized piece.
/// - Once `checked_progress > 0`, ignore `fetched_progress` completely; once
///   `checked_progress >= provisional_peak`, clear the provisional floor and
///   track `checked_progress` directly (matching DB persistence and
///   `file_progress`).
/// - If `total_bytes` changes mid-session (e.g. live file-selection update),
///   reset `provisional_peak` so the new selection is reflected immediately.
/// - While `!finished`, clamp strictly below `total_bytes` (`total_bytes - 1`)
///   to uphold the integer invariant `progress < total_bytes` until librqbit
///   marks the torrent finished. Clients projecting `downloaded / total` into
///   `f32` or rounding percentages for display must still handle near-1.0
///   rounding on their side.
#[derive(Debug, Default)]
struct BtDisplayProgress {
    provisional_peak: i64,
    last_total_bytes: i64,
}

impl BtDisplayProgress {
    fn update(
        &mut self,
        checked_progress: i64,
        fetched_progress: i64,
        total_bytes: i64,
        piece_length: i64,
        finished: bool,
    ) -> i64 {
        let checked = checked_progress.max(0);
        let fetched = fetched_progress.max(0);

        if total_bytes != self.last_total_bytes {
            if self.last_total_bytes > 0 {
                self.provisional_peak = 0;
            }
            self.last_total_bytes = total_bytes;
        }

        if total_bytes <= 0 {
            if checked > 0 {
                if checked >= self.provisional_peak {
                    self.provisional_peak = 0;
                    return checked;
                }
                return self.provisional_peak;
            }
            self.provisional_peak = self.provisional_peak.max(fetched);
            return self.provisional_peak;
        }

        if finished {
            self.provisional_peak = 0;
            return total_bytes;
        }

        let max_unfinished = total_bytes.saturating_sub(1);
        if checked > 0 {
            if checked >= self.provisional_peak {
                self.provisional_peak = 0;
                return checked.min(max_unfinished);
            }
            return self.provisional_peak.min(max_unfinished);
        }

        let early_cap = if piece_length > 0 {
            piece_length.saturating_sub(1).min(max_unfinished)
        } else {
            max_unfinished
        };
        let provisional = fetched.min(early_cap);
        self.provisional_peak = self.provisional_peak.max(provisional).min(early_cap);
        self.provisional_peak
    }
}

// ---------------------------------------------------------------------------
// Completion-time piece verification (BUG-BT-PHANTOM-PIECES)
//
// librqbit's `finished` flag only means "every selected piece is marked have
// in the chunk tracker".  Have-bits restored from a `{hash}.bitv` fastresume
// file are accepted by a *sampling* validation that, on top of checking only
// ~2% of claimed pieces, treats a SHA1 mismatch as success (it rejects on
// `check_piece(..).is_err()` — I/O errors — while a mismatch is `Ok(false)`;
// librqbit 8.1.1 initializing.rs:148, unchanged upstream).  On Windows,
// short reads are additionally silently ignored (`seek_read` result unused
// in `pread_exact`).  So if staging data is lost while a task is paused, the
// re-added torrent can reach `finished` with pieces that are zeros on disk.
//
// These helpers re-hash every required piece of the staging directory
// against the torrent's piece hashes (v1 SHA1, v2 merkle, both for hybrid
// torrents) before the file is moved to its final destination — the last
// line of defence regardless of why the bitfield and the data disagree.
// ---------------------------------------------------------------------------

/// Where the piece verifier reads one torrent file's bytes from.
pub(crate) enum VerifySource {
    /// BEP-47 padding file: virtual zeros, never stored.
    Zeros,
    /// Regular on-disk file.
    File(PathBuf),
    /// Boundary bytes of an unselected file, kept in the parts sidecar blob
    /// (read with the file's own index as `file_id`).
    Sidecar(Arc<crate::bt_partfile::BoundaryReader>),
    /// Bytes not available locally. A required piece touching them cannot
    /// be judged and is counted as skipped, never as bad.
    Unavailable,
}

/// One torrent file as seen by the piece verifier.
pub(crate) struct VerifyFileSpec {
    pub(crate) source: VerifySource,
    /// Offset of the file's first byte in the torrent's piece space. Files of
    /// v1 / hybrid torrents follow each other; a v2-only torrent starts every
    /// file on a piece boundary.
    pub(crate) offset: u64,
    /// Length in bytes inside the torrent's piece space.
    pub(crate) len: u64,
    /// Whether the file is part of the user's selection.  A piece is
    /// *required* (and therefore verified) iff it overlaps at least one
    /// selected file — the same rule librqbit's chunk tracker uses to compute
    /// `finished`, so verification can never demand pieces the engine does
    /// not promise (which would loop forever in the repair path).
    pub(crate) selected: bool,
}

/// Outcome of a full piece re-hash.
pub(crate) struct VerifyOutcome {
    /// Indices of required pieces that are provably wrong: hash mismatch or
    /// unreadable/short data.
    pub(crate) bad: Vec<u32>,
    /// Number of required pieces hashed and found correct.
    pub(crate) checked: u64,
    /// Pieces not verified: no selected file overlaps them, part of their
    /// bytes is [`VerifySource::Unavailable`], or the torrent's hash for them
    /// is not known yet (v2 file whose piece layer was not fetched).
    pub(crate) skipped: u64,
    /// Selected files (layout indices, ascending) overlapped by a bad piece.
    pub(crate) damaged_files: Vec<usize>,
    /// `is_cancelled` fired before every piece was visited.
    pub(crate) cancelled: bool,
}

/// Feed `len` bytes of an unselected file's sidecar boundary range into `check`.
fn hash_sidecar_span(
    reader: &crate::bt_partfile::BoundaryReader,
    file_id: usize,
    offset: u64,
    len: u64,
    buf: &mut [u8],
    check: &mut impl PieceCheck,
) -> bool {
    let mut done = 0u64;
    while done < len {
        let chunk = (len - done).min(buf.len() as u64) as usize;
        if let Err(error) = reader.read(file_id, offset + done, &mut buf[..chunk]) {
            log_warn!("[BT] sidecar boundary read failed (file_id={file_id}): {error:#}");
            return false;
        }
        check.update(&buf[..chunk]);
        done += chunk as u64;
    }
    true
}

/// Feed `len` bytes of `path` starting at `offset` into `check`.
/// The file handle is opened lazily and cached across spans; a failed open is
/// remembered so later spans fail fast instead of retrying the syscall.
fn hash_file_span(
    handle: &mut Option<std::fs::File>,
    open_failed: &mut bool,
    path: &Path,
    offset: u64,
    len: u64,
    buf: &mut [u8],
    check: &mut impl PieceCheck,
) -> std::io::Result<()> {
    use std::io::{Read, Seek, SeekFrom};

    if *open_failed {
        return Err(std::io::ErrorKind::NotFound.into());
    }
    if handle.is_none() {
        match std::fs::File::open(path) {
            Ok(f) => *handle = Some(f),
            Err(e) => {
                *open_failed = true;
                return Err(e);
            }
        }
    }
    let Some(f) = handle.as_mut() else {
        return Err(std::io::ErrorKind::NotFound.into());
    };
    f.seek(SeekFrom::Start(offset))?;
    let mut remaining = len;
    while remaining > 0 {
        let chunk = remaining.min(buf.len() as u64) as usize;
        // read_exact (unlike librqbit's Windows pread_exact) genuinely fails
        // on EOF/short reads, so a truncated staging file is detected.
        f.read_exact(&mut buf[..chunk])?;
        check.update(&buf[..chunk]);
        remaining -= chunk as u64;
    }
    Ok(())
}

/// Build the librqbit add options for a fresh torrent. Baking the known subset
/// into `only_files` here (not via a post-add `update_only_files`) is the fix
/// for the Initializing race (#90); the production add site must go through this.
pub fn build_add_torrent_options(
    strategy: &BtSelectionStrategy,
    output_folder: String,
    upload_limit_bps: u64,
) -> AddTorrentOptions {
    let mut opts = AddTorrentOptions {
        overwrite: true,
        output_folder: Some(output_folder),
        only_files: strategy.only_files_for_add(),
        ratelimits: task_ratelimits(upload_limit_bps),
        ..Default::default()
    };
    // NTFS 上 staging 文件走 sparse 存储：set_len 不再一次性预留全部簇，
    // 随机偏移 piece 写入没有 VDL 零填充（见 `bt_sparse` 模块文档）。
    // 其他平台 set_len 天然稀疏，保持 librqbit 默认存储。
    #[cfg(target_os = "windows")]
    {
        if opts.output_folder.is_some() {
            opts.storage_factory = Some(crate::bt_sparse::sparse_fs_factory());
        }
    }
    // 种子元数据里的文件路径由对端提供，librqbit 只拒绝 `..` 与分隔符；
    // 存储初始化会对全部文件（含未选中）无条件 create，必须在任何 I/O 之前
    // 校验路径，而不是等完成期 `compute_completion_layout` 才拦。
    let inner = opts.storage_factory.take().unwrap_or_else(|| {
        librqbit::storage::StorageFactoryExt::boxed(
            librqbit::storage::filesystem::FilesystemStorageFactory::default(),
        )
    });
    opts.storage_factory = Some(Box::new(PathGuardFactory { inner }));
    opts
}

/// 在委托的存储工厂之前校验全部文件路径的包装工厂。
struct PathGuardFactory {
    inner: librqbit::storage::BoxStorageFactory,
}

impl librqbit::storage::StorageFactory for PathGuardFactory {
    type Storage = Box<dyn librqbit::storage::TorrentStorage>;

    fn create(
        &self,
        shared: &librqbit::ManagedTorrentShared,
        metadata: &librqbit::TorrentMetadata,
    ) -> anyhow::Result<Self::Storage> {
        for fi in metadata.file_infos.iter() {
            if !torrent_relative_path_is_safe(&fi.relative_filename, cfg!(windows)) {
                anyhow::bail!(
                    "unsafe file path in torrent metadata: {}",
                    fi.relative_filename.display()
                );
            }
        }
        self.inner.create(shared, metadata)
    }

    fn is_type_id(&self, type_id: std::any::TypeId) -> bool {
        // 伪装为 `FilesystemStorageFactory` 以通过 JSON session 持久化的 TypeId
        // 白名单（约定同 `bt_sparse` / `bt_partfile` 的伪装工厂）。
        type_id == std::any::TypeId::of::<librqbit::storage::filesystem::FilesystemStorageFactory>()
            || type_id == std::any::TypeId::of::<Self>()
    }

    fn clone_box(&self) -> librqbit::storage::BoxStorageFactory {
        Box::new(Self {
            inner: self.inner.clone_box(),
        })
    }
}

/// 只有上传限速的 torrent 级 [`librqbit::limits::LimitsConfig`]：任务没有经 manager 登记
/// [`BtTaskOptions`] 时（直接驱动 `run_with_discovery` 的宿主 / 测试）add 用的回退值。登记过的
/// 任务由 [`SharedBtSession::apply_task_options`] 覆盖为两个方向的限速。与会话级限速两层叠加。
pub fn task_ratelimits(upload_limit_bps: u64) -> librqbit::limits::LimitsConfig {
    librqbit::limits::LimitsConfig {
        upload_bps: bps_limit(upload_limit_bps),
        download_bps: None,
    }
}

/// `bt_download_inner` 的正常退出。错误仍走 `Err`。
enum BtInnerExit {
    /// 文件已发布、做种已登记；状态 3 由 manager 落库。
    Finished(Completion),
    /// 选择窗改了保存目录：旧会话条目与 staging 已清，选择与新位置已落库。
    /// `indices` 空 = 全部文件（重跑走 Path S）；非空 = 部分选择（Path A）。
    Relocate {
        save_dir: String,
        indices: Vec<i32>,
        /// 搬回 `run_with_discovery`，避免每趟下载都克隆种子字节。
        torrent_source: TorrentSource,
    },
}

impl std::fmt::Debug for BtInnerExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BtInnerExit::Finished(_) => f.write_str("Finished"),
            BtInnerExit::Relocate {
                save_dir, indices, ..
            } => f
                .debug_struct("Relocate")
                .field("save_dir", save_dir)
                .field("indices", indices)
                .finish_non_exhaustive(),
        }
    }
}

/// 去掉首尾空白与尾部分隔符，供「是不是同一个目录」比较和落库。
pub(crate) fn normalize_save_dir(dir: &str) -> String {
    let trimmed = dir.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let normalized: PathBuf = Path::new(trimmed).components().collect();
    let text = normalized.to_string_lossy();
    if text.is_empty() {
        trimmed.to_owned()
    } else {
        text.into_owned()
    }
}

pub(crate) async fn prepare_selection_dir(
    task_id: &str,
    current_dir: &str,
    new_dir: &str,
) -> Result<(), DownloadError> {
    let stage = bt_stage_dir(current_dir, task_id);
    if save_dir_inside_stage(Path::new(new_dir), &stage) {
        return Err(DownloadError::Other(format!(
            "cannot use '{new_dir}' as the save directory: it is inside the temporary staging folder '{}'",
            stage.display()
        )));
    }
    ensure_save_dir(Path::new(new_dir)).await?;
    Ok(())
}

fn same_stage_path(left: &Path, right: &Path) -> bool {
    left.components().eq(right.components())
}

/// 新目录等于或落在本任务 staging 内：随后的 staging 清理会把成品一起删掉。
fn save_dir_inside_stage(requested: &Path, stage: &Path) -> bool {
    same_stage_path(requested, stage) || requested.starts_with(stage)
}

/// 迁目录重跑的参数。空选择 = 全选（Path S）；非空 = 部分选择（Path A）。
/// `save_dir` 也是这一趟失败清理要用的目录。
#[derive(Debug, Clone, PartialEq, Eq)]
struct RelocateRestart {
    save_dir: String,
    pre_selected_indices: Vec<i32>,
    skip_file_selection: bool,
}

fn relocate_restart(save_dir: String, indices: Vec<i32>) -> RelocateRestart {
    let skip_file_selection = indices.is_empty();
    RelocateRestart {
        save_dir,
        pre_selected_indices: if skip_file_selection {
            Vec::new()
        } else {
            indices
        },
        skip_file_selection,
    }
}

/// 尾部分隔符归一后仍不同，且两边都存在时再按规范化路径排除符号链接 / 大小写差异。
pub(crate) async fn save_dirs_differ(current: &str, requested: &str) -> bool {
    let current = normalize_save_dir(current);
    let requested = normalize_save_dir(requested);
    if requested.is_empty() || current == requested {
        return false;
    }
    !crate::category_route::same_dir(&current, &requested).await
}

async fn create_dir_off_runtime(dir: &Path) -> Result<(), DownloadError> {
    let dir = dir.to_path_buf();
    let display = dir.display().to_string();
    match tokio::task::spawn_blocking(move || std::fs::create_dir_all(&dir)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(error)) => Err(DownloadError::Other(format!(
            "failed to create save directory '{display}': {error}"
        ))),
        Err(error) => Err(DownloadError::Other(format!(
            "failed to create save directory '{display}': {error}"
        ))),
    }
}
pub(crate) async fn ensure_save_dir(dir: &Path) -> Result<(), DownloadError> {
    create_dir_off_runtime(dir).await?;
    let dir = dir.to_path_buf();
    let display = dir.display().to_string();
    let is_dir = match tokio::task::spawn_blocking(move || dir.is_dir()).await {
        Ok(is_dir) => is_dir,
        Err(error) => {
            return Err(DownloadError::Other(format!(
                "failed to create save directory '{display}': {error}"
            )));
        }
    };
    if !is_dir {
        return Err(DownloadError::Other(format!(
            "save directory '{display}' is not a directory"
        )));
    }
    Ok(())
}

async fn remove_stage_dir(stage: PathBuf, task_id: &str) {
    let tid = task_id.to_owned();
    if let Err(join_error) = tokio::task::spawn_blocking(move || {
        if let Err(error) = std::fs::remove_dir_all(&stage)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            log_warn!(
                "[BT] task={} old staging cleanup failed: {error}",
                short_id(&tid)
            );
        }
    })
    .await
    {
        if join_error.is_cancelled() {
            tracing::debug!("BT staging cleanup cancelled during runtime shutdown");
        } else {
            log_error!("[BT] staging cleanup task panicked: {join_error}");
        }
    }
}

async fn cleanup_empty_stage(save_dir: &str, task_id: &str) {
    let stage = bt_stage_dir(save_dir, task_id);
    let tid = task_id.to_owned();
    if let Err(join_error) = tokio::task::spawn_blocking(move || {
        if !stage_dir_has_real_data(&stage)
            && let Err(error) = std::fs::remove_dir_all(&stage)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            log_warn!(
                "[BT] task={} empty staging cleanup failed: {error}",
                short_id(&tid)
            );
        }
    })
    .await
    {
        if join_error.is_cancelled() {
            tracing::debug!("BT staging cleanup cancelled during runtime shutdown");
        } else {
            log_error!("[BT] staging cleanup task panicked: {join_error}");
        }
    }
}

pub(crate) async fn publish_bt_location(db: &Db, sink: &dyn EventSink, task_id: &str) {
    let _order = db.lock_event_order().await;
    match db.load_task_by_id(task_id).await {
        Ok(Some(task)) => sink.emit(EngineEvent::TaskChanged(Box::new(task))),
        Ok(None) => {}
        Err(error) => crate::logger::report_warning("BT", "load relocated task", &error),
    }
}

/// Path B 选择窗改了保存目录：停掉对话框暂停之后由调用方置 KEEP，这里删会话与旧
/// staging、落库，并返回 [`BtInnerExit::Relocate`] 让外层在新目录重跑且不再弹窗。
#[allow(
    clippy::too_many_arguments,
    reason = "relocation needs the live session, selection and cancellation together"
)]
async fn relocate_bt_save_dir(
    task_id: &str,
    current_dir: &str,
    requested_dir: &str,
    indices: &[i32],
    file_count: usize,
    db: &Db,
    sink: &dyn EventSink,
    shared_bt: &SharedBtSession,
    session: &Session,
    torrent_source: TorrentSource,
    cancelled: &AtomicBool,
) -> Result<BtInnerExit, DownloadError> {
    let new_dir = normalize_save_dir(requested_dir);
    log_info!("[BT] task={} relocating to {}", short_id(task_id), new_dir);
    if cancelled.load(Ordering::SeqCst) {
        return Err(DownloadError::Cancelled);
    }
    let file_name = match db.load_task_by_id(task_id).await? {
        Some(task) => task.file_name,
        None => {
            return Err(DownloadError::Other(
                "task disappeared before save directory change".into(),
            ));
        }
    };
    prepare_selection_dir(task_id, current_dir, &new_dir).await?;
    if cancelled.load(Ordering::SeqCst) {
        return Err(DownloadError::Cancelled);
    }
    drop_session_for_relocate(
        shared_bt,
        session,
        task_id,
        torrent_source.info_hash_hex().as_deref(),
    )
    .await?;
    if cancelled.load(Ordering::SeqCst) {
        return Err(DownloadError::Cancelled);
    }
    let restart_indices = persist_relocated_selection(
        db,
        task_id,
        current_dir,
        &new_dir,
        &file_name,
        indices,
        file_count,
    )
    .await?;
    publish_bt_location(db, sink, task_id).await;
    remove_stage_dir(bt_stage_dir(current_dir, task_id), task_id).await;
    if cancelled.load(Ordering::SeqCst) {
        // 位置与选择已落库。恢复走 Path A/S，不在取消态下开跑。
        return Err(DownloadError::Cancelled);
    }
    Ok(BtInnerExit::Relocate {
        save_dir: new_dir,
        indices: restart_indices,
        torrent_source,
    })
}

/// Checks that a torrent artifact has valid metainfo and at least one selectable file.
#[must_use]
pub fn valid_torrent_metainfo(bytes: &[u8]) -> bool {
    librqbit::torrent_from_bytes(bytes).is_ok_and(|torrent| {
        torrent
            .info
            .data
            .validate()
            .is_ok_and(|info| info.iter_file_details().any(|file| !file.attrs().padding))
    })
}

/// Parse a raw `.torrent` file's file list without creating a download task.
///
/// This is used by the new-download dialog to preview torrent contents
/// before the user confirms the download.  It is purely local (no network).
pub fn probe_torrent_meta(probe_id: String, torrent_bytes: Vec<u8>) -> TorrentMetaResult {
    // librqbit re-exports librqbit_core::torrent_metainfo::* at the crate root,
    // so torrent_from_bytes and the validation API are accessible via librqbit::.
    let result: Result<TorrentMetaResult, String> = (|| {
        let parsed = librqbit::torrent_from_bytes(&torrent_bytes)
            .map_err(|e| format!("torrent parse error: {e}"))?;
        // 9.0 returns an unvalidated torrent; validate to get file iteration
        // and name access (raw TorrentMetaV1Info file access is crate-private).
        let info = parsed
            .info
            .data
            .validate()
            .map_err(|e| format!("torrent validation error: {e}"))?;

        // Build file list. For single-file torrents this yields one entry.
        let mut files: Vec<BtFileEntry> = Vec::new();
        let mut total_bytes: i64 = 0;
        for (idx, fd) in info.iter_file_details().enumerate() {
            // Skip padding files (BEP-47).
            let attrs: librqbit::FileDetailsAttrs = fd.attrs();
            if attrs.padding {
                continue;
            }
            let path = fd.filename.to_string();
            let size = fd.len as i64;
            total_bytes += size;
            files.push(BtFileEntry {
                index: idx as i32,
                path,
                size,
            });
        }

        let name = info
            .name()
            .map(|n| n.into_owned())
            .unwrap_or_else(|| "Unknown".to_owned());

        Ok(TorrentMetaResult {
            probe_id: probe_id.clone(),
            name,
            total_bytes,
            files,
            error: String::new(),
        })
    })();

    match result {
        Ok(r) => r,
        Err(e) => {
            log_info!("[BT] probe_torrent_meta error: {}", e);
            TorrentMetaResult {
                probe_id,
                name: String::new(),
                total_bytes: 0,
                files: Vec::new(),
                error: e,
            }
        }
    }
}
