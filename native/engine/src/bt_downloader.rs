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

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime};

#[cfg(target_os = "windows")]
use windows_sys::Win32::Storage::FileSystem::{FILE_ATTRIBUTE_HIDDEN, SetFileAttributesW};

use bytes::Bytes;
use librqbit::{
    AddTorrent, AddTorrentOptions, AddTorrentResponse, ConnectionOptions, ListenerMode,
    ListenerOptions, ManagedTorrent, PeerConnectionOptions, PeerPolicy, PiecePicking, Session,
    SessionOptions, SessionPersistenceConfig, UploadSlots,
};

/// Alias for librqbit's `BtHandle` (`Arc<ManagedTorrent>`).
/// The upstream type is not re-exported, so we define it locally.
pub type BtHandle = Arc<ManagedTorrent>;
use tokio::sync::{Mutex, mpsc};
use tokio_util::sync::CancellationToken;

use crate::bt_task_files::{BtTaskOpError, TorrentFileFact};

use crate::bt_config::{BtConfig, BtMseMode};
use crate::bt_durability::sync_dir as sync_flat_move_dir;
use crate::bt_seeding::{SeedingManager, SeedingRegistration, UnregisteredSeed};
use crate::db::Db;
use crate::downloader::{DownloadError, ProgressUpdate, SegmentProgressInfo};
use crate::events::{EngineEvent, EventSink};
use crate::logger::{log_error, log_info, log_warn};
use crate::model::{BtFileEntry, TorrentMetaResult};
use crate::output;
use crate::selection::{HostSelection, SelectionOutcome};

// ---------------------------------------------------------------------------
// Public helpers
// ---------------------------------------------------------------------------

/// Truncate an identifier to at most 8 characters for log output.
/// Returns the full string if shorter than 8 characters, avoiding panic
/// from direct byte-index slicing on short or multi-byte strings.
#[inline]
fn short_id(id: &str) -> &str {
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

/// Extract the `dn=` (display name) parameter from a magnet URI, if present.
///
/// The decoded value is sanitized via `crate::naming::sanitize_filename`
/// to strip path separators and other illegal characters (`/`, `\`, `:`, …),
/// matching `meta_prober::extract_dn_from_magnet`.  Without this, an illegal
/// `dn=` would flow into the DB display name and the metadata-failure fallback
/// file name inconsistently with the queued-task path.  Returns `None` when the
/// decoded value is empty (before sanitization), so callers fall back to a
/// generated name instead of the literal `"download"` placeholder.
pub(crate) fn magnet_display_name(url: &str) -> Option<String> {
    url.split('&')
        .find_map(|part| {
            let part = part.strip_prefix("magnet:?").unwrap_or(part);
            part.strip_prefix("dn=")
        })
        .and_then(|raw| {
            let decoded = urlencoding_decode(raw);
            if decoded.is_empty() {
                None
            } else {
                Some(crate::naming::sanitize_filename(&decoded))
            }
        })
}

/// Minimal percent-decoding for `dn=` values (UTF-8 safe).
///
/// Collects **both** percent-encoded bytes (`%XX`) **and** literal bytes into a
/// shared byte buffer, then decodes the buffer as UTF-8 (with GBK fallback).
/// This correctly handles multi-byte characters (e.g. CJK, emoji) regardless of
/// whether they arrive percent-encoded or as raw literal UTF-8 — many BT
/// clients write the original UTF-8 directly into `dn=` (e.g. `dn=中文电影`).
/// Decoding per-byte via `b as char` would treat each UTF-8 byte as a Latin-1
/// code point and produce mojibake.
///
/// `+` decodes to a space (flushing the accumulated buffer first, since it is a
/// genuine delimiter).  Incomplete or invalid `%` sequences are kept as literal
/// bytes rather than silently padded with zeros.
fn urlencoding_decode(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut bytes_buf: Vec<u8> = Vec::new();
    let bytes = input.as_bytes();
    let len = bytes.len();
    let mut i = 0;

    // Flush accumulated percent-encoded bytes into `out`.
    // 优先 UTF-8，否则旧式字节打分解码（应对老旧中文资源库 magnet 中的 GBK 编码
    // dn=），恒成功。
    let flush = |buf: &mut Vec<u8>, out: &mut String| {
        if !buf.is_empty() {
            out.push_str(&crate::naming::decode_legacy_bytes(
                buf,
                crate::naming::NameHints::default(),
            ));
            buf.clear();
        }
    };

    while i < len {
        match bytes[i] {
            b'+' => {
                flush(&mut bytes_buf, &mut out);
                out.push(' ');
                i += 1;
            }
            b'%' if i + 2 < len => {
                // Full %XX sequence — decode as a byte only if both are
                // valid hex digits; otherwise treat `%` as a literal.
                let hi = bytes[i + 1];
                let lo = bytes[i + 2];
                if let (Some(h), Some(l)) = (hex_val(hi), hex_val(lo)) {
                    bytes_buf.push(h << 4 | l);
                    i += 3;
                } else {
                    // Not a valid `%XX` escape — keep the `%` as a literal byte
                    // (0x25, valid ASCII) in `bytes_buf` so it decodes together
                    // with any surrounding literal multi-byte sequence.
                    bytes_buf.push(b'%');
                    i += 1;
                }
            }
            b'%' => {
                // Incomplete `%` at end of string — treat the `%` and any
                // trailing bytes as literal content.  We push them as raw
                // bytes into `bytes_buf` (rather than `b as char`, which would
                // mangle multi-byte UTF-8 by re-interpreting each byte as a
                // Latin-1 code point) so the trailing sequence is decoded
                // together with surrounding literal bytes by
                // `decode_legacy_bytes`.  0x25 ('%') is valid ASCII and
                // safely passes through UTF-8 decoding unchanged.
                while i < len {
                    bytes_buf.push(bytes[i]);
                    i += 1;
                }
            }
            _ => {
                // Literal byte — accumulate into `bytes_buf` so that literal
                // multi-byte UTF-8 sequences (common in magnet `dn=` values,
                // e.g. `dn=中文电影`) are decoded as a whole instead of
                // per-byte via `b as char` (which produced mojibake).
                bytes_buf.push(bytes[i]);
                i += 1;
            }
        }
    }
    flush(&mut bytes_buf, &mut out);
    out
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

/// DHT 路由表（`dht.json`）的落盘间隔。
///
/// librqbit 默认每 60s 重写一次 `dht.json`（临时文件 + rename）。路由表只是
/// 加速下次引导的缓存，丢几十分钟的增量无关紧要；但 60s 周期写盘会让 NAS
/// 上休眠的 HDD 在会话存活期间永远无法休眠。拉长到 30 分钟，与做种时长的兜底
/// 落库周期同量级。
const DHT_PERSIST_DUMP_INTERVAL: Duration = Duration::from_secs(30 * 60);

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

/// DHT 引导节点：上游默认仅 transmissionbt + libtorrent.org（后者在部分网络反复失败），补主流
/// 路由器保证纯 DHT 磁力（URL 无 tracker）能可靠引导并发现 seed。
/// 注：router.bitcomet.net 已废弃（bitcomet.net 域名整体指向 127.0.0.1，官方迁移至
/// bitcomet.com，且无对应 DHT 子域），已移除。
pub(crate) fn dht_bootstrap_addrs() -> Vec<String> {
    vec![
        "router.bittorrent.com:6881".to_string(),
        "router.utorrent.com:6881".to_string(),
        "dht.transmissionbt.com:6881".to_string(),
        "dht.libtorrent.org:25401".to_string(),
    ]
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

/// 宿主为一个任务登记的 BT 选项：选片方式与任务级限速。
///
/// 启动 BT 任务前由 manager 按 DB 登记（[`SharedBtSession::register_task_options`]），add 时
/// 烘焙进 `AddTorrentOptions`（[`SharedBtSession::apply_task_options`]），句柄每次入册都按它
/// 重设；用户改选项时登记新值并热改已入册的句柄。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BtTaskOptions {
    /// 选片方式（缺省 = 最稀有优先）。
    pub piece_picking: PiecePicking,
    /// 任务级下载限速（B/s，`0` = 不限）。
    pub download_limit_bps: u64,
    /// 生效的任务级上传限速（B/s，`0` = 不限）：任务级 > 队列级，由 manager 折算。
    pub upload_limit_bps: u64,
    /// 超级做种（BEP 16）：任务完整后对外不自称做种者，逐片揭示。
    pub super_seeding: bool,
}

impl BtTaskOptions {
    /// 两个方向的 torrent 级限速（与会话级限速两层叠加）。
    fn ratelimits(&self) -> librqbit::limits::LimitsConfig {
        librqbit::limits::LimitsConfig {
            upload_bps: bps_limit(self.upload_limit_bps),
            download_bps: bps_limit(self.download_limit_bps),
        }
    }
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

/// 任务处于完成收尾期间的标记；释放即撤销（收尾成功、失败或被取消都会走到）。
struct FinishingGuard {
    finishing: Arc<std::sync::Mutex<HashSet<String>>>,
    task_id: String,
}

impl Drop for FinishingGuard {
    fn drop(&mut self) {
        self.finishing
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.task_id);
    }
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

/// 句柄此刻选中的文件下标（优先级 > 0）；元数据未就绪（没有优先级表）返回 `None`。
fn current_selection(handle: &BtHandle) -> Option<Vec<i32>> {
    let levels = handle.file_priorities();
    if levels.is_empty() {
        return None;
    }
    Some(
        levels
            .iter()
            .enumerate()
            .filter(|(_, level)| **level > 0)
            .filter_map(|(index, _)| i32::try_from(index).ok())
            .collect(),
    )
}

/// 完成收尾用的文件计划：`selection` 里的非 padding 文件（相对路径 + 长度）、种子的
/// 非 padding 文件总数、是否多文件种子。元数据不可用时为空计划。
fn completion_plan(handle: &BtHandle, selection: &[i32]) -> (Vec<CompletionFileSpec>, usize, bool) {
    handle
        .with_metadata(|meta| {
            let total_non_padding = meta
                .file_infos
                .iter()
                .filter(|fi| !fi.attrs.padding)
                .count();
            let files: Vec<CompletionFileSpec> = selection
                .iter()
                .filter_map(|&i| {
                    let index = usize::try_from(i).ok()?;
                    let fi = meta.file_infos.get(index)?;
                    (!fi.attrs.padding).then(|| CompletionFileSpec {
                        relative_path: current_relative_path(handle, meta, index),
                        len: fi.len,
                    })
                })
                .collect();
            let is_multi_file = match meta.info.version() {
                // Pure v2 describes its layout in a file tree, not `info.files`.
                librqbit::TorrentVersion::V2 => match meta.file_infos.as_slice() {
                    [file] => file.relative_filename.components().nth(1).is_some(),
                    files => files.len() > 1,
                },
                _ => meta.info.info().files.is_some(),
            };
            (files, total_non_padding, is_multi_file)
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

/// 新增种子时追加的 tracker：设置里的自定义列表（为空时用内置
/// [`PUBLIC_TRACKERS`]）+ 订阅列表，按规范化形式去重，只保留能解析的 URL。
pub fn extra_trackers_for(bt_config: &BtConfig) -> Vec<String> {
    let base: Vec<&str> = if bt_config.custom_trackers.trim().is_empty() {
        PUBLIC_TRACKERS.to_vec()
    } else {
        bt_config.custom_trackers.lines().collect()
    };
    crate::tracker_subscription::merge_dedup(
        base.into_iter()
            .chain(bt_config.subscription_trackers.lines()),
    )
    .into_iter()
    .filter(|tracker| url::Url::parse(tracker).is_ok())
    .collect()
}

/// 种子文件是否带私有标记（BEP 27）；解析不了按非私有处理（随后的 add 会报出解析错误）。
fn torrent_is_private(torrent_bytes: &[u8]) -> bool {
    librqbit::torrent_from_bytes(torrent_bytes).is_ok_and(|torrent| torrent.info.data.private)
}

/// 磁力链接自带的 tracker（`tr=` 参数，已解码），保持链接内顺序。
pub(crate) fn magnet_trackers(magnet: &str) -> Vec<String> {
    url::Url::parse(magnet)
        .map(|url| {
            url.query_pairs()
                .filter(|(key, _)| key == "tr")
                .map(|(_, value)| value.into_owned())
                .collect()
        })
        .unwrap_or_default()
}

/// 把追加 tracker 以 `tr=` 参数并入磁力链接，已在链接里的 tracker 不重复追加。
/// （种子文件的追加 tracker 走 `AddTorrentOptions::trackers`，见 [`SharedBtSession::add_input`]。）
pub fn magnet_with_trackers(magnet: &str, trackers: &[String]) -> String {
    let existing: HashSet<String> = magnet_trackers(magnet).into_iter().collect();
    let mut out = magnet.to_owned();
    for tracker in trackers {
        if existing.contains(tracker) {
            continue;
        }
        out.push_str(if out.contains('?') { "&tr=" } else { "?tr=" });
        out.extend(url::form_urlencoded::byte_serialize(tracker.as_bytes()));
    }
    out
}

const MAGNET_PREFIX: &str = "magnet:?";

/// 把磁力链接规范成 librqbit 能解析的形态。librqbit 的 `Magnet::parse` 对**每个** `xt`
/// 都要求精确前缀 `urn:btih:` / `urn:btmh:1220`（区分大小写），遇到任何其他 `xt`
/// 就整条拒绝（`expected xt to start with btih or btmh`），`add_torrent` 还要求小写
/// `magnet:` 开头。本函数：
///
/// - `MAGNET:?` 前缀统一为小写；
/// - `xt` 键大小写不敏感；`urn:btih:` / `urn:btmh:` 前缀统一为小写，32 位 base32
///   哈希转大写（librqbit 只认大写 base32；40 位 hex 两种大小写都认，保持原样）；
/// - 存在 BT `xt` 时丢弃其余 `xt`（`urn:ed2k:` / `urn:sha1:` / `urn:aich:` /
///   `urn:tree:tiger:` 等多协议磁力），以及 librqbit 不支持的非 `1220` multihash。
///
/// 没有任何 BT `xt`、或已是规范形态时原样返回（与规范化前行为完全一致）。只作用于
/// 交给 librqbit 的输入；DB 中的原始链接不改，复制链接 / URL 去重照旧。
pub(crate) fn normalize_magnet(url: &str) -> Cow<'_, str> {
    let Some(query) = url
        .get(..MAGNET_PREFIX.len())
        .filter(|prefix| prefix.eq_ignore_ascii_case(MAGNET_PREFIX))
        .and_then(|_| url.get(MAGNET_PREFIX.len()..))
    else {
        return Cow::Borrowed(url);
    };
    let mut changed = !url.starts_with(MAGNET_PREFIX);
    let mut has_bt = false;
    let mut parts: Vec<Cow<'_, str>> = Vec::new();
    for part in query.split('&') {
        let Some(value) = part
            .split_once('=')
            .filter(|(key, _)| key.eq_ignore_ascii_case("xt"))
            .map(|(_, value)| value)
        else {
            parts.push(Cow::Borrowed(part));
            continue;
        };
        match normalize_bt_xt(value) {
            Some(normalized) => {
                has_bt = true;
                if normalized == part {
                    parts.push(Cow::Borrowed(part));
                } else {
                    changed = true;
                    parts.push(Cow::Owned(normalized));
                }
            }
            None => changed = true,
        }
    }
    if !has_bt || !changed {
        return Cow::Borrowed(url);
    }
    Cow::Owned(format!("{MAGNET_PREFIX}{}", parts.join("&")))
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

fn is_retryable_listener_error(error: &anyhow::Error) -> bool {
    error.chain().any(|cause| {
        cause.downcast_ref::<std::io::Error>().is_some_and(|error| {
            matches!(
                error.kind(),
                std::io::ErrorKind::AddrInUse
                    | std::io::ErrorKind::AddrNotAvailable
                    | std::io::ErrorKind::PermissionDenied
                    | std::io::ErrorKind::Unsupported
            )
        })
    })
}
fn probe_listener_port(port: u16) -> std::io::Result<()> {
    // librqbit enables SO_REUSEADDR for TCP on Windows, which can make its
    // bind appear successful even when another process owns the port. Probe
    // with the standard library first; session construction still handles a
    // later bind failure if another process wins the remaining race.
    match std::net::TcpListener::bind(SocketAddr::from(([0, 0, 0, 0], port))) {
        Ok(listener) => {
            drop(listener);
            Ok(())
        }
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::AddrNotAvailable | std::io::ErrorKind::Unsupported
            ) =>
        {
            // An IPv6-only host can still use the dual-stack candidate.
            Ok(())
        }
        Err(error) => Err(error),
    }
}

// ---------------------------------------------------------------------------
// Shared BT Session — singleton owned by DownloadManager
// ---------------------------------------------------------------------------

/// Remove librqbit's `session.json` (and a possible `session.json.tmp`
/// leftover) from the persistence folder **while preserving the
/// `{hash}.bitv` fast-resume bitfields and `{hash}.torrent` metadata
/// caches**.  Must be called BEFORE `Session::new_with_opts`.
///
/// Why (BUG-BT-RESUME-FROM-ZERO — "BT 任务暂停后继续会从零开始"):
///
/// FluxDown manages task state in SQLite and re-adds torrents itself on
/// resume; librqbit's own session restore is not only redundant but
/// actively harmful:
///
/// 1. `Session::new_with_opts` restores every torrent found in
///    session.json **asynchronously** (opens output files, mmaps the
///    `.bitv` bitfield, spawns a checking task).
/// 2. The old "startup cleanup" then called `session.delete(id, false)`
///    on each restored torrent.  Two fatal consequences: first,
///    `JsonSessionPersistenceStore::delete` removes **both** the
///    `{hash}.torrent` AND the `{hash}.bitv` file — the old code's
///    assumption that `.bitv` survives a `delete(false)` is wrong.
///    Second, `delete` races the still-running restore initialization:
///    it takes the torrent's `FileStorage` out from under the checker,
///    whose sampled piece reads then fail ("file is None"), so librqbit
///    declares the fastresume data corrupted, clears it and **rewrites
///    an all-zero `.bitv`**.
///
/// Either way, when the task is re-added moments later the piece
/// bitfield is gone (or all-zero), and the download restarts from
/// byte 0 even though the staging file still holds valid data.
///
/// Deleting session.json up front means the session starts empty: no
/// restore, no race, no destructive delete.  When the task is re-added,
/// librqbit looks up `{hash}.bitv` (keyed by info-hash, not session id),
/// validates it by sampling piece hashes against the staging file, and
/// resumes from the already-downloaded pieces.
fn clear_stale_session_state(persistence_folder: &Path) {
    for name in ["session.json", "session.json.tmp"] {
        let path = persistence_folder.join(name);
        match std::fs::remove_file(&path) {
            Ok(()) => log_info!("[BT] removed stale {name} (fastresume .bitv files preserved)"),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log_info!(
                "[BT] failed to remove stale {name}: {e} — old torrents may be restored and rejected as AlreadyManaged"
            ),
        }
    }
}

/// A shared BT session that holds a dedicated multi-thread runtime and a
/// single `librqbit::Session`.  All BT tasks share this instance, which
/// means they share DHT routing tables, tracker connections, and the
/// listening port — dramatically reducing resource usage.
///
/// Torrent handles are cached in `handles` so that pause/resume cycles
/// use the native `Session::pause` / `Session::unpause` API instead of
/// deleting and re-adding the torrent.  This preserves fast-resume data
/// (piece bitfield) and avoids expensive re-verification of already
/// downloaded pieces.
pub struct SharedBtSession {
    /// 专用 runtime。`Option` 只为 [`Drop`] 能取走它：最后一个 `Arc` 可能在
    /// 本 runtime 的 worker 上释放（如在途的重新挂载任务），直接 drop 会因
    /// 「在异步上下文里阻塞关停」panic，见 `impl Drop`。
    runtime: Option<tokio::runtime::Runtime>,
    /// `runtime` 的 handle，与 runtime 同生命周期，供 spawn / block_on。
    runtime_handle: tokio::runtime::Handle,
    /// 新增种子时追加的 tracker（设置里的自定义列表 / 内置列表 + 订阅列表，
    /// 已去重）。对齐 qBittorrent「自动添加到新下载」：列表改动热生效于此后
    /// 加入会话的种子，不重建会话、不打断已有任务，见 [`Self::set_extra_trackers`]。
    extra_trackers: std::sync::Mutex<Vec<String>>,
    /// 会话进入关停（配置重建 / 禁用 / 退出）。在途的重新挂载据此放弃向本会话
    /// 登记，由调用方在新会话上统一重新挂载。
    closing: CancellationToken,
    /// 正在从磁盘重新挂载做种（本地数据校验中）的任务。登记早于挂载、退出
    /// 晚于做种登记，会话重建据此与做种表合并，不漏掉校验中的任务。
    reseeding: Arc<std::sync::Mutex<HashSet<String>>>,
    session: Arc<Session>,
    web_seeds_enabled: bool,
    /// Maps our `task_id` → librqbit `BtHandle`.
    /// Protected by an async Mutex because it's accessed from both the
    /// main actor (pause/delete) and spawned download tasks (add/finish).
    handles: Mutex<HashMap<String, BtHandle>>,
    /// Pending delete requests for tasks whose `add_torrent` call is still
    /// in progress (handle not yet in `handles`).  Keyed by task_id, value
    /// is the `delete_files` flag.  The detached add_torrent closure checks
    /// this map on completion and calls `session.delete` accordingly,
    /// preventing orphaned files when a magnet task is deleted during DHT
    /// metadata resolution.
    pending_deletes: Mutex<HashMap<String, bool>>,
    /// Count of detached `add_torrent` tasks currently running in the
    /// background.  Incremented just before spawning the detached task;
    /// decremented when the task completes (success, error, or pending-delete).
    ///
    /// `maybe_release_bt_session` must not tear down the session while this
    /// is non-zero: the detached task still holds an `Arc<Session>` that
    /// keeps the listening port bound.  Creating a new session while the old
    /// port is still in use causes the next BT task to fail immediately.
    inflight_adds: AtomicUsize,
    /// Maps librqbit torrent ID → our task_id.
    /// Used to detect when the same torrent is added by multiple tasks.
    torrent_ids: Mutex<HashMap<usize, String>>,
    /// Serializes the completion-stage "dedup destination name + move from
    /// staging" sequence across concurrent BT tasks.
    ///
    /// All BT downloads run on the shared multi-thread bt-runtime, so two
    /// same-named torrents can finish and run `compute_completion_layout`
    /// (which checks `save_dir/name` does not exist) and `move_path` (rename)
    /// at the same instant.  Without serialization both pick the identical
    /// deduped name and the second `std::fs::rename` silently overwrites the
    /// first task's file (single file) or leaves a half-moved directory.
    ///
    /// Holding this lock across the brief dedup+move closes the TOCTOU window.
    /// It is the BT analogue of the HTTP path's `reserved_temp_paths`.  The
    /// lock is only contended in the rare simultaneous-completion case.
    completion_move_lock: Mutex<()>,
    /// Tracks completed torrents that are kept alive for seeding.
    seeding: Arc<SeedingManager>,
    /// task_id → pause 世代号。pause / resume / delete 各自增一次；句柄入册前
    /// 登记的暂停意图（`pending_pauses`）补执行前校验世代未变，防止用户已
    /// resume 后仍把 torrent 暂停回去。
    pause_epochs: Mutex<HashMap<String, u64>>,
    /// 句柄入册前（磁力元数据解析 / add 进行中）收到的暂停意图：task_id →
    /// 登记时的 pause 世代号。add 闭包在句柄入册后校验世代并补执行暂停；
    /// resume / delete / 新一次 add 会作废它。
    pending_pauses: Mutex<HashMap<String, u64>>,
    /// 本次 add 时存在既有 `{hash}.bitv`、或经缓存句柄跨暂停恢复过的任务。
    /// 这类任务的 have-bits 可能来自采样式 fastresume 校验（对哈希不匹配
    /// 宽容）或暂停期间磁盘被外部改动后的内存位图，完成期必须全量重哈希
    /// （BUG-BT-PHANTOM-PIECES 防线）；不在集合内的任务，其 have-bits 全部
    /// 来自「全量初检读盘」或「Live 下载的写盘后读回校验」，完成期重哈希
    /// 是纯冗余，可以跳过。
    fastresume_tainted: Mutex<HashSet<String>>,
    /// task_id → 最近一次「全量校验通过但完成移动 0/N 失败」时的 staging 文件指纹。
    /// 同进程内用户修复外部原因（如释放文件占用/清理磁盘）后立刻点重试时，若所有
    /// staged 文件的长度与修改时间均未变化且没有任何 `dst` 产物，可跳过重复的全量
    /// SHA1 校验；任何变更、部分移出或进程重启均保守回退全量重哈希（#1349）。
    verified_staging: Mutex<HashMap<String, Vec<StagedFileStamp>>>,
    /// task_id → 任务级选项（选片方式、限速；未登记 = 缺省）。宿主在启动 BT 任务与用户改选项
    /// 时登记；每次 [`Self::store_handle`] 都按它重设句柄（librqbit 自持久化里的旧值不作数）。
    /// 句柄的设定只在持有本锁时进行，入册与改选项交错也落最后一次的值。
    /// [`Self::delete_task`] 不清登记：改保存目录等内部重挂载也走它，随后同一轮下载不经
    /// manager 重新登记就再次入册；登记随会话释放，已删任务的残留条目只占几个字节。
    task_options: Mutex<HashMap<String, BtTaskOptions>>,
    /// 每个任务的连接数上限（`bt_max_connections_per_torrent`）。会话缺省值在建会话时定死，
    /// 所以热改后新加入的种子由 [`Self::apply_task_options`] 逐个带上当前值。
    peer_limit: AtomicUsize,
    /// task_id -> 高于「普通」的逐文件优先级（`tasks.bt_file_priorities` 的稀疏表）。宿主在
    /// 启动 BT 任务时登记，每次入册在句柄上重放——选择本身走 `only_files`，这里只补级别。
    file_levels: Mutex<HashMap<String, BTreeMap<u32, u8>>>,
    /// task_id -> 文件重命名表（种子内下标 -> 任务目录内的新相对路径，`tasks.bt_file_renames`）。
    /// 宿主在启动 / 续种前登记，每次向会话加入该任务都经 [`Self::apply_task_options`] 带上，
    /// librqbit 按新路径读写；会话里的任务改名走 [`Self::rename_file`]，同时更新这里。
    file_renames: Mutex<HashMap<String, BTreeMap<usize, PathBuf>>>,
    /// User-added BEP 19 sources loaded from the task DB, not from the session cache.
    /// Serializes additions with handle publication; internal detaches keep the registration.
    /// Only permanent task deletion clears it.
    web_seeds: Mutex<HashMap<String, Vec<String>>>,
    /// 下一次加入会话跳过初检的任务（本机做种时用户声明数据可信，或种子刚由这份数据
    /// 生成）：librqbit 只核对文件长度。由 [`Self::apply_task_options`] 取走，只生效一次。
    skip_check_once: Mutex<HashSet<String>>,
    /// 改文件优先级 / 重命名与「进入完成收尾」之间的互斥：收尾按进入那一刻的选择搬移
    /// 文件，之后再改选择会让搬移计划与实际下载的内容对不上。
    file_ops_lock: Mutex<()>,
    /// 已进入完成收尾（数据下完，校验 / 搬移中）的任务；只在持有 `file_ops_lock` 时加入，
    /// 由 [`FinishingGuard`] 在收尾结束（无论成败）时移除。
    finishing: Arc<std::sync::Mutex<HashSet<String>>>,
    /// Folder holding librqbit persistence files (session.json, `{hash}.bitv`,
    /// `{hash}.torrent`).  Kept so that `clear_stale_fastresume` can remove a
    /// `.bitv` whose staging data no longer exists (BUG-BT-PHANTOM-PIECES).
    persistence_folder: PathBuf,
}

impl SharedBtSession {
    /// Create the shared session with the given initial speed limit and config.
    ///
    /// `default_save_dir` is used as the Session's default output folder
    /// (individual torrents override this via `AddTorrentOptions::output_folder`).
    ///
    /// `app_data_dir` is the application data directory where BT persistence
    /// files (session.json, .bitv, .torrent) are stored. This should be the
    /// exe directory or an app-specific folder — NOT the user's download dir.
    ///
    /// `speed_limit_bps` is the global download speed limit in bytes/sec
    /// (0 = unlimited).
    ///
    /// `bt_config` contains user-configurable BT settings (DHT, UPnP, ports,
    /// custom trackers).
    ///
    /// `proxy_url` is the proxy BT traffic goes through (`socks5h://` / `socks4://` /
    /// `socks4a://` / `http://`, credentials included), or `None` for direct connections.
    /// With a proxy, trackers, HTTP sources and — when `bt_config.proxy_peers` — peer
    /// connections and the DHT use it; nothing falls back to a direct connection when the
    /// proxy is unreachable. A URL librqbit rejects fails session creation.
    ///
    /// `peer_policy` is installed on the librqbit session (admission before
    /// every connection, per-event upload verdicts); `None` keeps every peer
    /// welcome. It cannot change after construction — behaviour changes go
    /// through the policy object itself (see `bt_guard`).
    pub fn new(
        default_save_dir: &str,
        app_data_dir: &str,
        speed_limit_bps: u64,
        upload_limit_bps: u64,
        bt_config: &BtConfig,
        proxy_url: Option<&str>,
        peer_policy: Option<Arc<dyn PeerPolicy>>,
    ) -> Result<Self, DownloadError> {
        // BT 每个文件、每个 peer 常驻 FD；macOS GUI 启动的软限制仅 256，
        // 多文件种子或多任务会撞 EMFILE 并连带拖垮同进程的 SQLite/HTTP。
        crate::proc::raise_nofile_limit_once();
        // Scale worker threads with CPU cores.  BT workload is mostly I/O-bound
        // so diminishing returns beyond 8 threads; capping here saves ~2 MB of
        // stack memory per thread avoided.
        let cpu_cores = std::thread::available_parallelism()
            .map(|n| n.get())
            .unwrap_or(4);
        let worker_threads = cpu_cores.clamp(2, 8);

        let rt = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .worker_threads(worker_threads)
            .max_blocking_threads(BT_MAX_BLOCKING_THREADS)
            .thread_name("bt-runtime")
            .build()
            .map_err(|e| DownloadError::Other(format!("failed to build BT runtime: {e}")))?;

        // 追加 tracker 不进会话级 `SessionOptions::trackers`（构造后不可改）：
        // 改为每次 add 注入（见 `add_input`），列表变化无需重建会话。
        let extra_trackers = extra_trackers_for(bt_config);
        let total_tracker_count = extra_trackers.len();

        let download_bps = NonZeroU32::new(speed_limit_bps.min(u32::MAX as u64) as u32);
        let upload_bps = NonZeroU32::new(upload_limit_bps.min(u32::MAX as u64) as u32);

        // Persistence folder: store session.json + {hash}.bitv + {hash}.torrent
        // in the app data directory (next to flux_down.db), NOT in the user's
        // download folder. This matches how professional tools (qBittorrent,
        // Thunder, etc.) keep internal data out of user-visible directories.
        let persistence_folder = PathBuf::from(app_data_dir).join("bt_session");

        // CRITICAL: remove the stale session.json BEFORE creating the Session,
        // so that librqbit does NOT restore torrents from a previous session.
        // The {hash}.bitv fast-resume bitfields are preserved — see the
        // function doc of `clear_stale_session_state` for the full rationale
        // (BUG-BT-RESUME-FROM-ZERO).
        clear_stale_session_state(&persistence_folder);

        // Validate and clamp port range.
        let port_start = bt_config.port_start.max(1024);
        let port_end = bt_config.port_end.max(port_start);

        let enable_dht = bt_config.enable_dht;
        let enable_upnp = bt_config.enable_upnp;
        let enable_utp = bt_config.enable_utp;
        let enable_lsd = bt_config.enable_lsd;
        let utp_ledbat = bt_config.utp_ledbat;
        let peer_limit = usize::try_from(bt_config.max_connections_per_torrent)
            .ok()
            .filter(|limit| *limit > 0)
            .unwrap_or(BT_PEER_LIMIT);
        let global_peer_limit = usize::try_from(bt_config.max_connections)
            .ok()
            .filter(|limit| *limit > 0);
        let i2p = i2p_options(bt_config);

        let save_dir = default_save_dir.to_owned();
        let save_dir_for_cleanup = save_dir.clone();
        let dht_config_path = persistence_folder.join("dht.json");
        let build_opts = |dht: bool, port: u16, ipv4_only: bool| SessionOptions {
            // 9.0: `dht: None` disables DHT entirely; `Some(config)` enables it
            // with optional persistence. When DHT is on we pin the routing
            // table file inside our app-private data directory. librqbit's
            // default resolves a system config/cache dir (via `directories`),
            // which FAILS on Android (no XDG dirs) and surfaces as "BT session
            // init failed: error initializing persistent DHT". Providing an
            // explicit path makes it work on every platform and keeps DHT
            // state next to session.json.
            dht: dht.then(|| librqbit::DhtSessionConfig {
                bootstrap_addrs: Some(dht_bootstrap_addrs()),
                persistence: Some(librqbit::dht::DhtPersistenceConfig {
                    config_filename: Some(dht_config_path.clone()),
                    dump_interval: Some(DHT_PERSIST_DUMP_INTERVAL),
                }),
                ..Default::default()
            }),
            // librqbit 9 accepts one listen address. Session construction
            // below walks the configured range and tries dual-stack first,
            // then IPv4-only, preserving the existing port-range contract on
            // occupied ports and hosts without usable IPv6.
            listen: Some(ListenerOptions {
                mode: if enable_utp {
                    ListenerMode::TcpAndUtp
                } else {
                    ListenerMode::TcpOnly
                },
                listen_addr: if ipv4_only {
                    SocketAddr::from(([0, 0, 0, 0], port))
                } else {
                    SocketAddr::from(([0, 0, 0, 0, 0, 0, 0, 0], port))
                },
                // 一个开关管两类协议：UPnP IGD 与 NAT-PMP / PCP 同时尝试，谁成功用谁
                // （TCP 监听口、uTP 的同号 UDP 口与 DHT 口都映射）。
                enable_upnp_port_forwarding: enable_upnp,
                enable_natpmp_port_forwarding: enable_upnp,
                ipv4_only,
                utp_opts: Some(librqbit::utp::SocketOpts {
                    congestion: librqbit::utp::CongestionConfig {
                        kind: if utp_ledbat {
                            librqbit::utp::CongestionControllerKind::Ledbat
                        } else {
                            librqbit::utp::CongestionControllerKind::Cubic
                        },
                        ..Default::default()
                    },
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ipv4_only,
            connect: Some(ConnectionOptions {
                enable_tcp: true,
                proxy_url: proxy_url.map(str::to_owned),
                proxy_peer_connections: bt_config.proxy_peers,
                // Optimised peer connection parameters.
                peer_opts: Some(peer_connection_options()),
            }),
            ratelimits: librqbit::limits::LimitsConfig {
                download_bps,
                upload_bps,
            },
            // Enable persistence so that session.json and per-torrent
            // .bitv (piece bitfield) files are written to disk.
            persistence: Some(SessionPersistenceConfig::Json {
                folder: Some(persistence_folder.clone()),
            }),
            // Fast-resume: persist piece completion state so that
            // paused/restarted torrents can skip re-verification.
            // Requires `persistence` to be set to take effect.
            fastresume: true,
            // Limit concurrent torrent initialisation to 3 to prevent
            // DHT/tracker storms when many BT tasks start at once.
            concurrent_init_limit: Some(3),
            mse_mode: bt_config.mse_mode.into(),
            peer_backoff: Some(peer_backoff()),
            // 连接中与已连接共用此上限，见 `BT_PEER_LIMIT`。
            peer_limit: Some(peer_limit),
            global_peer_limit,
            disable_local_service_discovery: !enable_lsd,
            // HTTP 源（BEP 19）：关闭时种子 / 磁力自带的 HTTP 地址只列出、不请求。
            disable_web_seeds: !bt_config.enable_webseed,
            // BEP 12 汇报策略：两项都开 = 向所有 tracker 汇报（一直以来的行为，也是
            // qBittorrent 的默认）；都关 = 逐层失败转移。
            tracker_announce: librqbit::TrackerAnnounceOptions {
                announce_to_all_tiers: bt_config.announce_all_tiers,
                announce_to_all_trackers: bt_config.announce_all_trackers,
            },
            upload_slots: upload_slots(bt_config.upload_slots),
            peer_policy: peer_policy.clone(),
            // I2P（`bt_i2p_*`）：经本机 I2P 路由的 SAM 桥；只有带 `.i2p` tracker 的种子用它。
            i2p: i2p.clone(),
            ..Default::default()
        };
        let start_session = |dht: bool| -> anyhow::Result<Arc<Session>> {
            let mut last_listener_error = None;
            for port in port_start..=port_end {
                if let Err(error) = probe_listener_port(port) {
                    tracing::debug!("[BT] listener port {port} unavailable: {error}");
                    last_listener_error = Some(error.into());
                    continue;
                }
                for ipv4_only in [false, true] {
                    match rt.block_on(Session::new_with_opts(
                        save_dir.clone().into(),
                        build_opts(dht, port, ipv4_only),
                    )) {
                        Ok(session) => return Ok(session),
                        Err(error) if !ipv4_only || is_retryable_listener_error(&error) => {
                            let family = if ipv4_only { "IPv4" } else { "dual-stack" };
                            tracing::debug!(
                                "[BT] session candidate {family} port {port} unavailable: {error:#}"
                            );
                            last_listener_error = Some(error);
                        }
                        Err(error) => return Err(error),
                    }
                }
            }
            match last_listener_error {
                Some(error) => Err(error),
                None => Err(anyhow::anyhow!("BT listener port range is empty")),
            }
        };

        // 降级阶梯：DHT 状态是**纯缓存**，绝不该让它把整个 BT 子系统锁死。
        //
        // 现场事故：一份 7 月写下的 `dht.json`（里面钉着 `addr: 0.0.0.0:58686`）
        // 让 `Session::new_with_opts` 每次都返回 "error initializing persistent
        // DHT"，于是**所有** BT 任务——包括 RSS 订阅自动建出来的——全部 status=4，
        // 用户只看到「点了下载但任务没启动」，且自己永远修不好（没人会想到去删
        // 一个 AppData 深处的 json）。
        //
        // 三级兜底，每级都留日志：
        //   1. 带持久化 DHT 正常启动；
        //   2. 失败 → 删掉 `dht.json` 重试一次（路由表会在几秒内重新引导）；
        //   3. 仍失败 → 彻底关掉 DHT 启动（tracker + PEX 依然可用）。
        // 只有第 3 级也失败才真的报错——那时问题必然不在 DHT。
        //
        // 错误一律用 `{e:#}` 而非 `{e}`：anyhow 的 `Display` 只打最外层 context，
        // 真正的根因（bind 失败/权限/解析）会被静默吞掉，正是这次排查最大的阻碍。
        let session = match start_session(enable_dht) {
            Ok(s) => s,
            Err(first) if enable_dht => {
                tracing::debug!(
                    "[BT] session init failed with persisted DHT; resetting cache: {first:#}"
                );
                if let Err(error) = std::fs::remove_file(&dht_config_path)
                    && error.kind() != std::io::ErrorKind::NotFound
                {
                    log_warn!(
                        "[BT] could not reset DHT cache {}: {}",
                        dht_config_path.display(),
                        error
                    );
                }
                match start_session(true) {
                    Ok(s) => {
                        log_info!("[BT] session init recovered after resetting DHT state");
                        s
                    }
                    Err(second) => {
                        let session = start_session(false).map_err(|e| {
                            DownloadError::Other(format!("BT session init failed: {e:#}"))
                        })?;
                        log_warn!(
                            "[BT] session started without DHT after initialization failed: {second:#}"
                        );
                        session
                    }
                }
            }
            Err(e) => {
                return Err(DownloadError::Other(format!(
                    "BT session init failed: {e:#}"
                )));
            }
        };

        // Scan save_dir for leftover staging dirs from earlier in this app
        // session (e.g. a cancelled add whose `cleanup_stage` was skipped).
        // The download_manager's startup cleanup in load_and_send_all_tasks()
        // only runs once at app launch, while this code runs on every lazy
        // (re-)creation of the BT session.
        //
        // Remove any staging dir whose contents are all 0-byte (no real
        // downloaded data worth preserving).  Dirs with real data are kept
        // for resume via do_resume_task → add_torrent.
        {
            let save_path = std::path::Path::new(&save_dir_for_cleanup);
            match std::fs::read_dir(save_path) {
                Ok(entries) => {
                    for entry in entries {
                        let entry = match entry {
                            Ok(entry) => entry,
                            Err(error) => {
                                log_warn!("[BT] startup staging enumeration failed: {}", error);
                                continue;
                            }
                        };
                        let name = entry.file_name();
                        let name_str = name.to_string_lossy();
                        if !name_str.starts_with(BT_STAGE_PREFIX) {
                            continue;
                        }
                        let path = entry.path();
                        if !stage_dir_has_real_data(&path) {
                            log_info!(
                                "[BT] startup: removing empty/stub staging dir {}",
                                path.display()
                            );
                            if let Err(error) = std::fs::remove_dir_all(&path)
                                && error.kind() != std::io::ErrorKind::NotFound
                            {
                                log_warn!(
                                    "[BT] empty staging cleanup failed for {}: {}",
                                    path.display(),
                                    error
                                );
                            }
                        }
                    }
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    tracing::debug!("BT startup save directory not created yet");
                }
                Err(error) => log_warn!(
                    "[BT] startup staging scan failed for {}: {}",
                    save_path.display(),
                    error
                ),
            }
        }

        log_info!(
            "[BT] shared session created (DHT={}, UPnP={}, uTP={}, ports={}-{}, listen_addr={:?}, mse_mode={:?}, {} trackers, speed_limit={} B/s, upload_limit={} B/s, worker_threads={}, persistence=on)",
            enable_dht,
            enable_upnp,
            enable_utp,
            port_start,
            port_end,
            session.listen_addr(),
            bt_config.mse_mode,
            total_tracker_count,
            speed_limit_bps,
            upload_limit_bps,
            worker_threads
        );

        let runtime_handle = rt.handle().clone();
        Ok(Self {
            runtime: Some(rt),
            runtime_handle,
            extra_trackers: std::sync::Mutex::new(extra_trackers),
            closing: CancellationToken::new(),
            reseeding: Arc::new(std::sync::Mutex::new(HashSet::new())),
            session,
            web_seeds_enabled: bt_config.enable_webseed,
            handles: Mutex::new(HashMap::new()),
            pending_deletes: Mutex::new(HashMap::new()),
            inflight_adds: AtomicUsize::new(0),
            torrent_ids: Mutex::new(HashMap::new()),
            completion_move_lock: Mutex::new(()),
            seeding: Arc::new(SeedingManager::new()),
            pause_epochs: Mutex::new(HashMap::new()),
            pending_pauses: Mutex::new(HashMap::new()),
            fastresume_tainted: Mutex::new(HashSet::new()),
            verified_staging: Mutex::new(HashMap::new()),
            task_options: Mutex::new(HashMap::new()),
            peer_limit: AtomicUsize::new(peer_limit),
            file_levels: Mutex::new(HashMap::new()),
            file_renames: Mutex::new(HashMap::new()),
            web_seeds: Mutex::new(HashMap::new()),
            skip_check_once: Mutex::new(HashSet::new()),
            file_ops_lock: Mutex::new(()),
            finishing: Arc::new(std::sync::Mutex::new(HashSet::new())),
            persistence_folder,
        })
    }

    /// Remove the `{info_hash}.bitv` fast-resume bitfield for a torrent.
    ///
    /// Called when the staging directory holds no real data while a `.bitv`
    /// may still claim completed pieces (BUG-BT-PHANTOM-PIECES).  librqbit's
    /// own fastresume validation cannot be relied on to catch the mismatch:
    /// it samples only a few pieces AND treats a SHA1 mismatch as success —
    /// `validate_fastresume` rejects on `check_piece(..).is_err()` (I/O error)
    /// only, while a hash mismatch returns `Ok(false)` (librqbit 8.1.1
    /// initializing.rs:148 / file_ops.rs:238, still present upstream).  On
    /// Windows `pread_exact` additionally ignores short reads (`seek_read`
    /// result unused), so even an empty staging file passes validation.
    /// Pieces falsely restored that way are never re-downloaded and the
    /// "finished" file ends up with zero-filled holes.
    ///
    /// The `{hash}.torrent` metadata cache is intentionally kept — it is
    /// content-addressed and always valid.
    pub fn clear_stale_fastresume(&self, info_hash_hex: &str) {
        let path = self.bitv_path(info_hash_hex);
        match std::fs::remove_file(&path) {
            Ok(()) => log_info!(
                "[BT] removed stale fastresume bitfield {} (staging has no data)",
                path.display()
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => log_info!(
                "[BT] failed to remove stale fastresume {}: {} — completion verification will catch any phantom pieces",
                path.display(),
                e
            ),
        }
    }

    /// `{info_hash}.bitv` fast-resume 位图在持久化目录中的路径。
    pub fn bitv_path(&self, info_hash_hex: &str) -> PathBuf {
        self.persistence_folder
            .join(format!("{info_hash_hex}.bitv"))
    }

    /// 记录该任务的 have-bits 可能未经全量读盘验证（add 时存在既有
    /// `.bitv`，或经缓存句柄跨暂停恢复——暂停期间磁盘可能被外部改动而
    /// 内存位图不知情）。完成期据此保留全量重哈希。
    pub async fn mark_fastresume_tainted(&self, task_id: &str) {
        self.fastresume_tainted
            .lock()
            .await
            .insert(task_id.to_string());
    }

    /// 完成期是否必须全量重哈希（见 [`Self::mark_fastresume_tainted`]）。
    pub async fn is_fastresume_tainted(&self, task_id: &str) -> bool {
        self.fastresume_tainted.lock().await.contains(task_id)
    }

    /// 记录某任务刚通过全量校验的 staging 文件指纹（供 0/N 移动失败后同进程快速重试）。
    async fn store_verified_staging(&self, task_id: &str, snapshot: Vec<StagedFileStamp>) {
        self.verified_staging
            .lock()
            .await
            .insert(task_id.to_string(), snapshot);
    }

    /// 清除某任务的 staging 校验指纹。
    async fn clear_verified_staging(&self, task_id: &str) {
        self.verified_staging.lock().await.remove(task_id);
    }

    /// 检查当前 staging 文件与缓存指纹是否完全一致（路径、长度、修改时间逐项相等）。
    async fn matches_verified_staging(&self, task_id: &str, moves: &[CompletionMove]) -> bool {
        let expected = { self.verified_staging.lock().await.get(task_id).cloned() };
        let Some(expected) = expected else {
            return false;
        };
        let moves_owned = moves.to_vec();
        let current = tokio::task::spawn_blocking(move || capture_staging_snapshot(&moves_owned))
            .await
            .ok()
            .flatten();
        current.as_ref() == Some(&expected)
    }

    /// Update the global download speed limit at runtime.
    /// `bps == 0` means unlimited.  Takes effect immediately on all active
    /// BT downloads.
    pub fn set_speed_limit(&self, bps: u64) {
        let limit = NonZeroU32::new(bps.min(u32::MAX as u64) as u32);
        self.session.ratelimits.set_download_bps(limit);
        log_info!("[BT] shared session speed limit updated to {} B/s", bps);
    }

    /// Update the global upload speed limit at runtime.
    /// `bps == 0` means unlimited.  Takes effect immediately on all active
    /// BT uploads / seeding.
    pub fn set_upload_speed_limit(&self, bps: u64) {
        let limit = NonZeroU32::new(bps.min(u32::MAX as u64) as u32);
        self.session.ratelimits.set_upload_bps(limit);
        log_info!(
            "[BT] shared session upload speed limit updated to {} B/s",
            bps
        );
    }

    /// The setting captured when constructing this session.
    pub(crate) fn web_seeds_enabled(&self) -> bool {
        self.web_seeds_enabled
    }

    /// Get an `Arc<Session>` handle for adding torrents.
    pub fn session(&self) -> Arc<Session> {
        self.session.clone()
    }

    /// Get a handle to the BT runtime for spawning tasks.
    pub fn runtime_handle(&self) -> tokio::runtime::Handle {
        self.runtime_handle.clone()
    }

    /// 替换新增种子时追加的 tracker 列表（[`extra_trackers_for`]）。只影响此后
    /// 加入会话的种子；已在会话里的种子保持原列表（与 qBittorrent 一致）。
    pub fn set_extra_trackers(&self, bt_config: &BtConfig) {
        let trackers = extra_trackers_for(bt_config);
        let count = trackers.len();
        let mut slot = self
            .extra_trackers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *slot != trackers {
            *slot = trackers;
            log_info!(
                "[BT] extra trackers for new torrents updated: {} trackers",
                count
            );
        }
    }

    /// 构造 add 输入并注入追加 tracker：种子文件走 `opts.trackers`，磁力链接
    /// 并入 `tr=` 参数。所有向本会话 add 种子的路径都必须经此。
    ///
    /// 私有种子（BEP 27）不追加：把它汇报给种子之外的 tracker 会泄露 info hash，私有站
    /// 据此封号。磁力链接在取得元数据前无从判断，照常追加。
    pub fn add_input(
        &self,
        source: &TorrentSource,
        opts: &mut AddTorrentOptions,
    ) -> AddTorrent<'static> {
        let trackers = self
            .extra_trackers
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        match source {
            TorrentSource::Magnet(url) => {
                AddTorrent::from_url(magnet_with_trackers(&normalize_magnet(url), &trackers))
            }
            TorrentSource::TorrentFileBytes(bytes) => {
                if !torrent_is_private(bytes) {
                    opts.trackers = Some(trackers);
                }
                AddTorrent::from_bytes(Bytes::from(bytes.clone()))
            }
        }
    }

    /// 会话是否已进入关停。
    pub fn is_closing(&self) -> bool {
        self.closing.is_cancelled()
    }

    /// 关停信号：在途的重新挂载据此中止，不再向本会话登记。
    pub fn closing_token(&self) -> CancellationToken {
        self.closing.clone()
    }

    /// 登记一个从磁盘重新挂载做种的在途任务；守卫释放即注销。必须在挂载
    /// 开始前登记、在做种登记之后释放（见 [`Self::reseeding_task_ids`]）。
    pub fn begin_reseed(&self, task_id: &str) -> ReseedGuard {
        self.reseeding
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(task_id.to_owned());
        ReseedGuard {
            reseeding: Arc::clone(&self.reseeding),
            task_id: task_id.to_owned(),
        }
    }

    /// 正在重新挂载做种的任务。会话重建时先读它、再读做种表：任务先完成做种
    /// 登记才释放守卫，按此顺序读取不会漏掉任何任务。
    pub fn reseeding_task_ids(&self) -> Vec<String> {
        self.reseeding
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .cloned()
            .collect()
    }

    /// Store a torrent handle for a task so it can be paused/resumed later.
    pub async fn store_handle(&self, task_id: &str, handle: BtHandle) {
        {
            let seeds = self.web_seeds.lock().await;
            if let Some(seeds) = seeds.get(task_id) {
                self.apply_web_seeds(task_id, &handle, seeds).await;
            }
            self.handles
                .lock()
                .await
                .insert(task_id.to_string(), handle.clone());
        }
        // 入册之后再取登记的选项：与 `set_task_piece_picking` / `set_task_limits`（先登记、
        // 再找句柄）交错时，两边总有一边看到对方，且都在本锁内设定句柄。
        let options = self.task_options.lock().await;
        let registered = options.get(task_id).copied();
        handle.set_piece_picking(registered.unwrap_or_default().piece_picking);
        // 未登记（宿主没有经 manager 启动本任务）时保留 add 时烘焙的限速。
        if let Some(registered) = registered {
            self.apply_ratelimits(task_id, &handle, registered).await;
        }
        drop(options);
        let levels = self.file_levels.lock().await.get(task_id).cloned();
        if let Some(levels) = levels {
            self.apply_file_levels(task_id, &handle, &levels).await;
        }
    }

    /// 登记任务的全部选项（manager 在启动 / 续种前按 DB 调用），并作用于已入册的句柄。
    pub async fn register_task_options(&self, task_id: &str, options: BtTaskOptions) {
        let mut map = self.task_options.lock().await;
        map.insert(task_id.to_owned(), options);
        let handle = self.handles.lock().await.get(task_id).cloned();
        if let Some(handle) = handle {
            handle.set_piece_picking(options.piece_picking);
            self.apply_ratelimits(task_id, &handle, options).await;
            self.apply_super_seeding(task_id, &handle, options.super_seeding)
                .await;
        }
    }

    /// 登记任务的超级做种开关，并立即作用于已入册的句柄：做种中的任务从此后新建立的
    /// 连接起按新模式通告，下载中的任务在完整后才生效。
    pub async fn set_task_super_seeding(&self, task_id: &str, enabled: bool) {
        let mut map = self.task_options.lock().await;
        map.entry(task_id.to_owned()).or_default().super_seeding = enabled;
        let handle = self.handles.lock().await.get(task_id).cloned();
        if let Some(handle) = handle {
            self.apply_super_seeding(task_id, &handle, enabled).await;
        }
    }

    async fn apply_super_seeding(&self, task_id: &str, handle: &BtHandle, enabled: bool) {
        if handle.super_seeding() == enabled {
            return;
        }
        if let Err(error) = self.session.set_super_seeding(handle, enabled).await {
            log_warn!(
                "[BT] task={} could not switch super seeding: {error:#}",
                short_id(task_id)
            );
        }
    }

    /// 登记任务的选片方式，并立即作用于已入册的句柄（下载中从下一个请求的块起生效）。
    pub async fn set_task_piece_picking(&self, task_id: &str, picking: PiecePicking) {
        let mut map = self.task_options.lock().await;
        map.entry(task_id.to_owned()).or_default().piece_picking = picking;
        if let Some(handle) = self.handles.lock().await.get(task_id) {
            handle.set_piece_picking(picking);
        }
    }

    /// 登记任务级限速（B/s，`0` = 不限），并立即作用于已入册的句柄：下载 / 做种中的任务
    /// 当即按新速率收发，暂停中的任务恢复后生效。
    pub async fn set_task_limits(&self, task_id: &str, download_bps: u64, upload_bps: u64) {
        let mut map = self.task_options.lock().await;
        let options = map.entry(task_id.to_owned()).or_default();
        options.download_limit_bps = download_bps;
        options.upload_limit_bps = upload_bps;
        let options = *options;
        let handle = self.handles.lock().await.get(task_id).cloned();
        if let Some(handle) = handle {
            self.apply_ratelimits(task_id, &handle, options).await;
        }
    }

    async fn apply_ratelimits(&self, task_id: &str, handle: &BtHandle, options: BtTaskOptions) {
        if let Err(error) = self
            .session
            .set_torrent_ratelimits(handle, options.ratelimits())
            .await
        {
            log_warn!(
                "[BT] task={} could not apply task speed limits: {error:#}",
                short_id(task_id)
            );
        }
    }

    /// 任务登记的选片方式（未登记 = 最稀有优先）。
    pub async fn task_piece_picking(&self, task_id: &str) -> PiecePicking {
        self.task_options
            .lock()
            .await
            .get(task_id)
            .map(|options| options.piece_picking)
            .unwrap_or_default()
    }

    /// 把任务登记的选项与当前的每任务连接上限烘焙进 add 选项。所有向本会话 add 种子的
    /// 路径都必须经此（与 [`Self::add_input`] 并列）。未登记的任务保留 `opts` 里已有的限速。
    pub async fn apply_task_options(&self, task_id: &str, opts: &mut AddTorrentOptions) {
        opts.peer_limit = Some(self.peer_limit.load(Ordering::Relaxed));
        let registered = self.task_options.lock().await.get(task_id).copied();
        if let Some(registered) = registered {
            opts.piece_picking = registered.piece_picking;
            opts.ratelimits = registered.ratelimits();
            opts.super_seeding = registered.super_seeding;
        }
        if let Some(renames) = self.file_renames.lock().await.get(task_id) {
            opts.renamed_files = renames.clone();
        }
        if let Some(seeds) = self.web_seeds.lock().await.get(task_id) {
            opts.web_seeds = Some(seeds.clone());
        }
        if self.skip_check_once.lock().await.remove(task_id) {
            opts.skip_initial_check = true;
        }
    }

    /// 让任务下一次加入会话时跳过初检（见 `skip_check_once`）。
    pub async fn skip_next_check(&self, task_id: &str) {
        self.skip_check_once.lock().await.insert(task_id.to_owned());
    }

    /// 登记任务落库的文件重命名表（manager 在启动 / 续种前按 DB 调用），此后加入会话时生效。
    pub async fn register_file_renames(&self, task_id: &str, renames: BTreeMap<usize, PathBuf>) {
        let mut map = self.file_renames.lock().await;
        if renames.is_empty() {
            map.remove(task_id);
        } else {
            map.insert(task_id.to_owned(), renames);
        }
    }

    pub(crate) async fn register_web_seeds(&self, task_id: &str, seeds: Vec<String>) {
        let mut registered = self.web_seeds.lock().await;
        if seeds.is_empty() {
            registered.remove(task_id);
            return;
        }
        if let Some(handle) = self.cached_handle(task_id).await {
            self.apply_web_seeds(task_id, &handle, &seeds).await;
        }
        registered.insert(task_id.to_owned(), seeds);
    }

    pub(crate) async fn save_web_seed(
        &self,
        db: &Db,
        task_id: &str,
        url: &str,
        mut seeds: Vec<String>,
    ) -> Result<(), crate::bt_task_files::BtTaskOpError> {
        use crate::bt_task_files::BtTaskOpError;

        let mut registered = self.web_seeds.lock().await;
        let handle = self.cached_handle(task_id).await;
        let mut added = false;
        if let Some(handle) = &handle
            && !handle.web_seeds().iter().any(|seed| seed.url == url)
        {
            self.session
                .add_web_seed(handle, url)
                .await
                .map_err(|error| {
                    // The pinned rqbit API returns an untyped anyhow error for capacity.
                    let message = format!("{error:#}");
                    if message
                        == format!(
                            "a torrent can have at most {} web seeds",
                            crate::bt_local_seed::MAX_WEB_SEEDS
                        )
                    {
                        BtTaskOpError::InvalidArgument(message)
                    } else {
                        BtTaskOpError::Operation(message)
                    }
                })?;
            added = true;
        }
        if seeds.iter().any(|seed| seed == url) {
            registered.insert(task_id.to_owned(), seeds);
            return Ok(());
        }
        seeds.push(url.to_owned());
        if let Err(error) = db.set_task_web_seeds(task_id, &seeds).await {
            if added
                && let Some(handle) = &handle
                && let Err(rollback) = self.session.remove_web_seed(handle, url).await
            {
                return Err(BtTaskOpError::Operation(format!(
                    "could not save web seed: {error:#}; could not undo live addition: {rollback:#}"
                )));
            }
            return Err(error.into());
        }
        registered.insert(task_id.to_owned(), seeds);
        Ok(())
    }

    pub(crate) async fn clear_web_seeds(&self, task_id: &str) {
        self.web_seeds.lock().await.remove(task_id);
    }

    async fn apply_web_seeds(&self, task_id: &str, handle: &BtHandle, seeds: &[String]) {
        for seed in seeds {
            if let Err(error) = self.session.add_web_seed(handle, seed).await {
                log_warn!(
                    "[BT] task={} could not apply a stored web seed: {error:#}",
                    short_id(task_id)
                );
            }
        }
    }

    /// 登记任务落库的逐文件优先级表（manager 在启动 / 恢复前按 DB 调用），并作用于已入册的句柄。
    pub async fn register_file_levels(&self, task_id: &str, levels: BTreeMap<u32, u8>) {
        self.file_levels
            .lock()
            .await
            .insert(task_id.to_owned(), levels.clone());
        let handle = self.handles.lock().await.get(task_id).cloned();
        if let Some(handle) = handle {
            self.apply_file_levels(task_id, &handle, &levels).await;
        }
    }

    /// 把优先级表重放到句柄上：只动当前被选中的文件（没选中的仍是 0），表里越界的下标
    /// （旧库 / 手改库的脏值）忽略。
    async fn apply_file_levels(
        &self,
        task_id: &str,
        handle: &BtHandle,
        levels: &BTreeMap<u32, u8>,
    ) {
        let current = handle.file_priorities();
        let changes: Vec<(usize, u8)> = levels
            .iter()
            .filter_map(|(index, level)| {
                let slot = usize::try_from(*index).ok()?;
                let now = current.get(slot).copied()?;
                (now > 0 && now != *level).then_some((slot, *level))
            })
            .collect();
        if changes.is_empty() {
            return;
        }
        if let Err(error) = self.session.set_file_priorities(handle, &changes).await {
            log_warn!(
                "[BT] task={} could not apply file priorities: {error:#}",
                short_id(task_id)
            );
        }
    }

    /// 会话里的任务的文件表：每个文件的静态事实、当前级别与已校验字节，以及任务是否已
    /// 进入完成收尾。任务不在会话里或还没有元数据返回 `None`。
    pub async fn live_task_files(&self, task_id: &str) -> Option<LiveTaskFiles> {
        let handle = self.cached_handle(task_id).await?;
        let files = handle_file_facts(&handle)?;
        Some(LiveTaskFiles {
            files,
            levels: handle.file_priorities(),
            progress: handle.stats().file_progress,
            finishing: self.is_finishing(task_id),
        })
    }

    /// 修改会话里任务的文件优先级（`(文件下标, 级别)`，只改列出的文件），下载中当即生效。
    /// 成功返回文件事实与改完后每个文件的级别，供调用方落库。
    ///
    /// # Errors
    /// 任务不在会话里 / 没有元数据 / 已进入完成收尾（`StateConflict`），改动无效
    /// （`InvalidArgument`，整批不生效）。
    pub async fn set_file_priorities(
        &self,
        task_id: &str,
        changes: &[(u32, u8)],
    ) -> Result<(Vec<TorrentFileFact>, Vec<u8>), BtTaskOpError> {
        let _ops = self.file_ops_lock.lock().await;
        if self.is_finishing(task_id) {
            return Err(BtTaskOpError::StateConflict(
                "the download is being finalized".to_owned(),
            ));
        }
        let not_running = || BtTaskOpError::StateConflict("the task is not running".to_owned());
        let handle = self.cached_handle(task_id).await.ok_or_else(not_running)?;
        let files = handle_file_facts(&handle).ok_or_else(not_running)?;
        let current = handle.file_priorities();
        let next = crate::bt_task_files::apply_priority_changes(&files, &current, changes)?;
        let diff: Vec<(usize, u8)> = next
            .iter()
            .enumerate()
            .filter(|(slot, level)| current.get(*slot) != Some(*level))
            .map(|(slot, level)| (slot, *level))
            .collect();
        if !diff.is_empty() {
            self.session
                .set_file_priorities(&handle, &diff)
                .await
                .map_err(|error| BtTaskOpError::Operation(format!("{error:#}")))?;
        }
        self.file_levels.lock().await.insert(
            task_id.to_owned(),
            crate::bt_task_files::parse_priority_table(
                &crate::bt_task_files::format_priority_table(&next),
            ),
        );
        Ok((files, next))
    }

    /// 任务是否正在完成收尾（校验 / 搬移到保存目录）。
    pub fn is_finishing(&self, task_id: &str) -> bool {
        self.finishing
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(task_id)
    }

    /// 下载循环看到「数据已下完」后调用：与改文件优先级互斥地再确认一次。仍是下完状态则
    /// 把任务标记为收尾中（此后拒绝改优先级）并返回守卫；刚被改过优先级、又有内容要下则
    /// 返回 `None`，调用方继续下载循环。
    async fn begin_finishing(&self, task_id: &str, handle: &BtHandle) -> Option<FinishingGuard> {
        let _ops = self.file_ops_lock.lock().await;
        if !handle.stats().finished {
            return None;
        }
        self.finishing
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(task_id.to_owned());
        Some(FinishingGuard {
            finishing: Arc::clone(&self.finishing),
            task_id: task_id.to_owned(),
        })
    }

    /// 热改连接数上限：全部任务合计（`0` = 不限）与每个任务。调小不会断开已有连接，只是
    /// 不再补位；调大立即放行等待中的拨号。
    pub async fn set_connection_limits(&self, max_connections: u32, per_torrent: u32) {
        self.session
            .set_global_peer_limit(usize::try_from(max_connections).ok().filter(|n| *n > 0));
        let per_torrent = usize::try_from(per_torrent)
            .ok()
            .filter(|n| *n > 0)
            .unwrap_or(BT_PEER_LIMIT);
        if self.peer_limit.swap(per_torrent, Ordering::Relaxed) == per_torrent {
            return;
        }
        let handles: Vec<(String, BtHandle)> = self
            .handles
            .lock()
            .await
            .iter()
            .map(|(task_id, handle)| (task_id.clone(), handle.clone()))
            .collect();
        for (task_id, handle) in handles {
            if let Err(error) = self
                .session
                .set_torrent_peer_limit(&handle, Some(per_torrent))
                .await
            {
                log_warn!(
                    "[BT] task={} could not apply the connection limit: {error:#}",
                    short_id(&task_id)
                );
            }
        }
        log_info!(
            "[BT] connection limits updated: total={}, per task={}",
            max_connections,
            per_torrent
        );
    }

    /// Pause a BT torrent by task_id.  The handle stays cached so that
    /// `resume_task` can unpause it without re-adding.
    ///
    /// 初检中（Initializing）暂停由 librqbit 记为暂停请求：初检中止，或初检
    /// 已越过最后一个 piece 时校验完落 Paused（fork 补丁），不会转 Live 形成
    /// 幽灵下载；恢复经 `unpause` 重新起检查。
    pub async fn pause_task(&self, task_id: &str) -> Result<(), DownloadError> {
        // Clone the Arc handle and release the lock immediately so that
        // the async session.pause() call doesn't block other handle ops.
        let handle = self.handles.lock().await.get(task_id).cloned();
        let epoch = self.bump_pause_epoch(task_id).await;
        if let Some(handle) = handle {
            return self.pause_handle(task_id, handle).await;
        }
        // 句柄尚未入册（磁力元数据解析 / add 进行中）：登记暂停意图，由 add
        // 闭包在句柄入册后补执行；否则该 add 会以运行态入会话形成幽灵下载。
        self.pending_pauses
            .lock()
            .await
            .insert(task_id.to_string(), epoch);
        log_info!(
            "[BT] task={} pause requested before handle registered — pending",
            short_id(task_id)
        );
        // add 闭包可能恰在上面的 handles 查询之后、登记之前完成入册：复查一次，
        // 命中则由本处接手（pause_handle 幂等）。
        let late = self.handles.lock().await.get(task_id).cloned();
        if let Some(handle) = late
            && self.pending_pauses.lock().await.remove(task_id) == Some(epoch)
        {
            return self.pause_handle(task_id, handle).await;
        }
        Ok(())
    }

    /// add 闭包在句柄入册（并通过 pending-delete 复查）后调用：若存在仍然
    /// 有效（世代未变）的暂停意图，则按 `pause_task` 同一逻辑暂停并保留句柄。
    async fn apply_pending_pause(&self, task_id: &str) {
        let Some(epoch) = self.pending_pauses.lock().await.remove(task_id) else {
            return;
        };
        if self.pause_epochs.lock().await.get(task_id).copied() != Some(epoch) {
            return;
        }
        let handle = self.handles.lock().await.get(task_id).cloned();
        if let Some(handle) = handle
            && let Err(e) = self.pause_handle(task_id, handle).await
        {
            log_info!(
                "[BT] task={} pending pause failed after add: {e}",
                short_id(task_id)
            );
        }
    }

    /// 清除上一轮遗留的 pending delete / pause 意图（新一次 add 之前调用）。
    async fn clear_pending_intents(&self, task_id: &str) {
        self.pending_deletes.lock().await.remove(task_id);
        self.pending_pauses.lock().await.remove(task_id);
    }

    async fn pause_handle(&self, task_id: &str, handle: BtHandle) -> Result<(), DownloadError> {
        if !handle.is_paused()
            && let Err(e) = self.session.pause(&handle).await
        {
            return Err(DownloadError::Other(format!("BT pause failed: {e:#}")));
        }
        log_info!("[BT] task={} paused via session API", short_id(task_id));
        Ok(())
    }

    /// 自增并返回该任务的 pause 世代号（见 `pause_epochs` 字段文档）。
    async fn bump_pause_epoch(&self, task_id: &str) -> u64 {
        let mut map = self.pause_epochs.lock().await;
        let e = map.entry(task_id.to_string()).or_insert(0);
        *e += 1;
        *e
    }

    /// Resume a previously paused BT torrent.  Returns the handle if
    /// successful, or `None` if no cached handle exists **or the cached
    /// torrent cannot be revived in place** (caller falls back to a full
    /// `add_torrent` re-add).
    ///
    /// Error 态的缓存句柄同样经 `unpause` 复活：librqbit 的 start 会从
    /// Error 重建 Initializing（previously_errored：跳过 `.bitv`、全量读盘
    /// 重检）再转 Live——数据保留，只付一次校验。复活失败（如 storage
    /// 重建失败）时把 torrent 从会话摘除（保留磁盘文件）并返回 `None`，
    /// 让调用方走完整 re-add 路径自愈。
    pub async fn resume_task(&self, task_id: &str) -> Result<Option<BtHandle>, DownloadError> {
        // Clone the Arc handle and release the lock immediately.
        let handle = self.handles.lock().await.get(task_id).cloned();
        // 作废元数据窗口内登记的暂停意图（无句柄时同样要作废）。
        self.bump_pause_epoch(task_id).await;
        self.pending_pauses.lock().await.remove(task_id);
        if let Some(handle) = handle {
            let in_error = matches!(handle.stats().state, librqbit::TorrentStatsState::Error);
            if handle.is_paused() || in_error {
                if let Err(e) = self.session.unpause(&handle).await {
                    log_info!(
                        "[BT] task={} unpause failed: {e:#} — evicting cached torrent for re-add",
                        short_id(task_id)
                    );
                    self.delete_task(task_id, false).await?;
                    return Ok(None);
                }
                // 跨暂停窗口恢复：暂停期间磁盘可能被外部改动而内存位图
                // 不知情，完成期保留全量重哈希兜底。
                self.mark_fastresume_tainted(task_id).await;
                log_info!("[BT] task={} resumed via session API", short_id(task_id));
            }
            Ok(Some(handle))
        } else {
            Ok(None)
        }
    }

    /// 是否存在「已暂停（或初检中已请求暂停）的未完成 torrent」。
    ///
    /// download_manager 用它决定 BT 会话保活：拆会话连带丢句柄缓存，恢复
    /// 就得重走 add_torrent + fastresume 采样校验 + peer swarm 冷启动；保留
    /// 会话则恢复只是 unpause（Paused→Live，零校验、秒级）。已完成的
    /// torrent 不计入——做种由 `has_seeders` 单独保活，做种关闭的完成任务
    /// 不应钉住会话。保活并非永久：download_manager 只在该来源独占的空闲期内
    /// 保留会话（15 分钟宽限），超时后释放，恢复走完整重建路径。
    pub async fn has_paused_incomplete(&self) -> bool {
        let handles: Vec<BtHandle> = self.handles.lock().await.values().cloned().collect();
        handles.iter().any(|h| {
            let s = h.stats();
            !s.finished
                && matches!(
                    s.state,
                    librqbit::TorrentStatsState::Paused
                        | librqbit::TorrentStatsState::Initializing { .. }
                )
        })
    }

    /// Get the cached torrent handle without changing its pause state.
    pub async fn cached_handle(&self, task_id: &str) -> Option<BtHandle> {
        self.handles.lock().await.get(task_id).cloned()
    }

    /// 监听端口与端口映射实况（`daemon.bt.portStatus`）。
    pub fn port_status(&self) -> crate::bt_status::BtPortStatusView {
        crate::bt_status::BtPortStatusView {
            running: true,
            listen_port: self.session.listen_addr().map_or(0, |addr| addr.port()),
            mappings: self
                .session
                .port_mappings()
                .into_iter()
                .map(crate::bt_status::PortMappingRow::from)
                .collect(),
        }
    }

    /// 会话里 DHT 路由表的节点数；DHT 没有启动（设置关闭或启动失败已退回）为 `None`。
    pub fn dht_nodes(&self) -> Option<crate::bt_status::DhtNodes> {
        self.session.get_dht().map(|dht| {
            let stats = dht.stats();
            crate::bt_status::DhtNodes {
                ipv4: u32::try_from(stats.routing_table_size).unwrap_or(u32::MAX),
                ipv6: u32::try_from(stats.routing_table_size_v6).unwrap_or(u32::MAX),
            }
        })
    }

    /// 立即向任务当前在用的 tracker 重新汇报（librqbit 对同一 tracker 至少间隔 10 秒）。
    ///
    /// # Errors
    /// 任务不在会话里，或它当前不在汇报（暂停 / 校验中）。
    pub async fn reannounce(&self, task_id: &str) -> Result<(), String> {
        let handle = self
            .cached_handle(task_id)
            .await
            .ok_or_else(|| "the task is not running".to_owned())?;
        self.session
            .reannounce(&handle)
            .map_err(|error| format!("{error:#}"))
    }

    /// 重命名会话里任务的一个文件：按句柄上的当前路径校验 `requested`（见
    /// [`crate::bt_task_files::normalize_rename`]），librqbit 当场在任务目录里挪动文件，之后
    /// 加入会话也按新路径。返回规范化后的新路径（`/` 分隔）供调用方落库；与当前路径相同时
    /// 什么都不做。
    ///
    /// # Errors
    /// 任务不在会话里 / 没有元数据 / 已进入完成收尾（`StateConflict`），路径无效或与其他文件
    /// 冲突（`InvalidArgument`），librqbit 挪动失败（`Operation`，文件留在原处）。
    pub async fn rename_file(
        &self,
        task_id: &str,
        index: u32,
        requested: &str,
    ) -> Result<String, BtTaskOpError> {
        let _ops = self.file_ops_lock.lock().await;
        if self.is_finishing(task_id) {
            return Err(BtTaskOpError::StateConflict(
                "the download is being finalized".to_owned(),
            ));
        }
        let not_running = || BtTaskOpError::StateConflict("the task is not running".to_owned());
        let handle = self.cached_handle(task_id).await.ok_or_else(not_running)?;
        let files = handle_file_facts(&handle).ok_or_else(not_running)?;
        let normalized =
            crate::bt_task_files::normalize_rename(&files, index, requested, cfg!(windows))?;
        let slot = usize::try_from(index)
            .map_err(|_| BtTaskOpError::InvalidArgument(format!("file {index} does not exist")))?;
        if files.get(slot).is_some_and(|file| file.path == normalized) {
            return Ok(normalized);
        }
        self.session
            .rename_file(&handle, slot, PathBuf::from(&normalized))
            .await
            .map_err(|error| BtTaskOpError::Operation(format!("{error:#}")))?;
        self.file_renames
            .lock()
            .await
            .entry(task_id.to_owned())
            .or_default()
            .insert(slot, PathBuf::from(&normalized));
        Ok(normalized)
    }

    /// 强制重新校验会话里的任务：丢弃快速恢复位图，按 staging 里的数据全量重哈希，之后回到
    /// 原状态（下载中的继续下载缺的部分，暂停的停在暂停）。校验在后台进行，返回句柄供调用方
    /// 等它结束。
    ///
    /// # Errors
    /// 任务不在会话里 / 已进入完成收尾（`StateConflict`），librqbit 拒绝（`Operation`）。
    pub async fn force_recheck(&self, task_id: &str) -> Result<BtHandle, BtTaskOpError> {
        let _ops = self.file_ops_lock.lock().await;
        if self.is_finishing(task_id) {
            return Err(BtTaskOpError::StateConflict(
                "the download is being finalized".to_owned(),
            ));
        }
        let handle = self
            .cached_handle(task_id)
            .await
            .ok_or_else(|| BtTaskOpError::StateConflict("the task is not running".to_owned()))?;
        self.session
            .force_recheck(&handle)
            .await
            .map_err(|error| BtTaskOpError::Operation(format!("{error:#}")))?;
        // 位图此后全部来自读盘校验，完成期不必再全量重哈希。
        self.fastresume_tainted.lock().await.remove(task_id);
        self.verified_staging.lock().await.remove(task_id);
        Ok(handle)
    }

    /// 把不在会话里的未完成任务以暂停态加入会话，并按 staging 里的数据全量校验（离线的
    /// 「强制重新校验」）：先删掉快速恢复位图，加入后 librqbit 逐片哈希，校验完停在暂停态、
    /// 句柄入册——之后恢复下载就是同一会话内的暂停 -> 继续。`source` 须带种子字节。
    ///
    /// # Errors
    /// 同一种子已由别的任务加入会话（`Conflict`），加入失败（`Operation`）。
    pub async fn add_paused_for_check(
        &self,
        task_id: &str,
        source: &TorrentSource,
        stage_dir: &Path,
        only_files: Option<Vec<usize>>,
        upload_limit_bps: u64,
    ) -> Result<BtHandle, BtTaskOpError> {
        let operation = |error: &dyn std::fmt::Display| BtTaskOpError::Operation(error.to_string());
        if let Some(hash) = source.info_hash_hex() {
            match tokio::fs::remove_file(self.bitv_path(&hash)).await {
                Ok(()) => {}
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(operation(&format_args!("{error:#}"))),
            }
        }
        create_dir_off_runtime(stage_dir)
            .await
            .map_err(|error| operation(&error))?;
        set_hidden(stage_dir);
        let strategy = match only_files {
            Some(subset) => BtSelectionStrategy::AtAdd(subset),
            None => BtSelectionStrategy::All,
        };
        let mut opts = build_add_torrent_options(
            &strategy,
            stage_dir.to_string_lossy().into_owned(),
            upload_limit_bps,
        );
        opts.paused = true;
        self.apply_task_options(task_id, &mut opts).await;
        let input = self.add_input(source, &mut opts);
        let response = self
            .session
            .add_torrent(input, Some(opts))
            .await
            .map_err(|error| operation(&format_args!("add torrent failed: {error:#}")))?;
        match response {
            AddTorrentResponse::Added(id, handle) => {
                self.register_torrent_id(id, task_id).await;
                self.store_handle(task_id, handle.clone()).await;
                Ok(handle)
            }
            AddTorrentResponse::AlreadyManaged(id, _) => {
                let owner = self
                    .task_for_torrent(id)
                    .await
                    .unwrap_or_else(|| "unknown".to_owned());
                Err(BtTaskOpError::Conflict(format!(
                    "the torrent is already managed by task {owner}"
                )))
            }
            AddTorrentResponse::ListOnly(_) => Err(operation(&"unexpected list-only response")),
        }
    }

    /// 把任务从会话里摘掉，磁盘数据与 parts 边车原样保留（移动数据、离线重新校验前释放文件
    /// 句柄与旧路径）。librqbit 摘除种子时会删掉它持久化的 `{hash}.torrent` 与 `{hash}.bitv`：
    /// 种子元数据总是写回（磁力任务靠它免于重新解析）；快速恢复位图只在 `keep_fastresume`
    /// 时写回（先暂停让它落盘），否则丢弃，下次加入时全量校验。任务不在会话里返回
    /// `Ok(false)`。
    ///
    /// # Errors
    /// 暂停 / 摘除失败，或写回持久化文件失败。
    pub async fn evict(&self, task_id: &str, keep_fastresume: bool) -> Result<bool, DownloadError> {
        let Some(handle) = self.cached_handle(task_id).await else {
            return Ok(false);
        };
        let in_error = matches!(handle.stats().state, librqbit::TorrentStatsState::Error);
        if keep_fastresume
            && !in_error
            && !handle.is_paused()
            && let Err(error) = self.session.pause(&handle).await
        {
            return Err(DownloadError::Other(format!("BT pause failed: {error:#}")));
        }
        let hash = handle.info_hash().as_string();
        let mut keep = vec![self.torrent_path(&hash)];
        if keep_fastresume {
            keep.push(self.bitv_path(&hash));
        }
        let mut saved = Vec::with_capacity(keep.len());
        for path in keep {
            match tokio::fs::read(&path).await {
                Ok(bytes) => saved.push((path, bytes)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(DownloadError::Io(error)),
            }
        }
        if self.session.get(handle.id().into()).is_some() {
            self.session
                .delete(handle.id().into(), false)
                .await
                .map_err(|error| DownloadError::Other(format!("BT delete failed: {error:#}")))?;
        }
        self.handles.lock().await.remove(task_id);
        self.unregister_torrent_id(handle.id()).await;
        self.pause_epochs.lock().await.remove(task_id);
        self.pending_pauses.lock().await.remove(task_id);
        self.fastresume_tainted.lock().await.remove(task_id);
        self.verified_staging.lock().await.remove(task_id);
        for (path, bytes) in saved {
            tokio::fs::write(&path, bytes)
                .await
                .map_err(DownloadError::Io)?;
        }
        log_info!(
            "[BT] task={} evicted from session (keep_fastresume={})",
            short_id(task_id),
            keep_fastresume
        );
        Ok(true)
    }

    /// librqbit 会话目录里缓存的 `{info_hash}.torrent`。
    pub fn torrent_path(&self, info_hash_hex: &str) -> PathBuf {
        self.persistence_folder
            .join(format!("{info_hash_hex}.torrent"))
    }

    /// 磁力任务在会话目录里缓存的种子元数据（`{info_hash}.torrent`，须与磁力链接的
    /// info hash 一致），连同磁力链接原文返回；非磁力来源、无缓存或不一致时为 `None`。
    ///
    /// 重启后续种用它挂载，不必先联网向节点要元数据：启动时网络尚未就绪（路由器
    /// 重启、断网）也能完成本地校验并开始做种，网络恢复后再由 DHT / tracker 找到节点。
    async fn cached_magnet_metadata(&self, source: &TorrentSource) -> Option<(Vec<u8>, String)> {
        let TorrentSource::Magnet(magnet) = source else {
            return None;
        };
        let expected = source.info_hash_hex()?;
        let path = self.torrent_path(&expected);
        let bytes = match tokio::fs::read(&path).await {
            Ok(bytes) => bytes,
            Err(error) => {
                if error.kind() != std::io::ErrorKind::NotFound {
                    log_warn!(
                        "[BT] cached torrent {} unreadable, resolving the magnet instead: {}",
                        path.display(),
                        error
                    );
                }
                return None;
            }
        };
        librqbit::torrent_from_bytes(&bytes)
            .is_ok_and(|parsed| parsed.info_hash.as_string().eq_ignore_ascii_case(&expected))
            .then(|| (bytes, magnet.clone()))
    }

    /// 任务是否正从磁盘重新挂载做种（本地数据校验中）。
    pub fn is_reseeding(&self, task_id: &str) -> bool {
        self.reseeding
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(task_id)
    }

    /// 本任务的 parts 边车路径（与 librqbit 会话数据同目录）。
    pub fn parts_sidecar_path(&self, task_id: &str) -> PathBuf {
        self.persistence_folder.join(format!("{task_id}.parts"))
    }

    /// Register a completed torrent as a seeder.
    ///
    /// `uploaded_at_completion` is the total uploaded bytes observed when the
    /// download completed (post-completion ratio baseline);
    /// `seed_time_base_secs` is the persisted cumulative seeding time. The
    /// outcome tells the caller whether the seeder is active or queued
    /// behind the `seed_max_active` cap.
    pub async fn register_seeder(
        &self,
        task_id: &str,
        handle: BtHandle,
        uploaded_at_completion: i64,
        last_session_uploaded: i64,
        seed_time_base_secs: i64,
    ) -> SeedingRegistration {
        self.seeding
            .register(
                task_id.to_string(),
                handle,
                uploaded_at_completion,
                last_session_uploaded,
                seed_time_base_secs,
            )
            .await
    }

    /// Unregister a seeder (active or queued). Returns its final cumulative
    /// seeding time for persistence, or `None` if it was not registered.
    pub async fn unregister_seeder(&self, task_id: &str) -> Option<UnregisteredSeed> {
        self.seeding.unregister(task_id).await
    }

    /// Access the shared [`SeedingManager`].
    pub fn seeding_manager(&self) -> Arc<SeedingManager> {
        self.seeding.clone()
    }

    /// Returns `true` if any completed torrent is seeding or queued to seed.
    pub async fn has_seeders(&self) -> bool {
        self.seeding.total_count().await > 0
    }

    /// 从磁盘已有数据重新挂载一个已完成的 torrent 用于做种（应用重启后
    /// 句柄丢失时的恢复路径）。
    ///
    /// 以 `paused: true` 添加——librqbit 仍会执行初始文件校验（Initializing
    /// → Paused），随后仅当全部选中数据完整（`stats.finished`）才缓存句柄
    /// 并返回；数据缺失/重命名不匹配时把 torrent 从会话移除（保留磁盘
    /// 文件），**绝不**让它进入下载态。成功返回的句柄处于暂停态，由调用
    /// 方决定解除暂停（活跃做种）或保持暂停（排队做种）。
    ///
    /// `parts_factory`（完成时写下的 parts 边车，见 `bt_partfile`）存在时
    /// 注入为该 torrent 的自定义 storage：选中文件按边车映射的最终路径
    /// 打开（绝不创建新文件），未选文件路由到边车 blob——磁盘上不会
    /// 出现未选文件的 0 字节占位，边界 piece 校验/上传均为真实字节，
    /// 扁平化/重命名后的布局也能通过校验。为 `None` 时使用原路径（Windows 只读，其他平台使用默认存储）（老任务/边车损坏）。
    pub async fn readd_for_seeding(
        &self,
        task_id: &str,
        source: TorrentSource,
        output_folder: String,
        only_files: Option<Vec<usize>>,
        upload_limit_bps: u64,
        parts_factory: Option<crate::bt_partfile::PartsSeedStorageFactory>,
    ) -> Result<BtHandle, String> {
        let mut opts = AddTorrentOptions {
            overwrite: true,
            output_folder: Some(output_folder),
            storage_factory: match parts_factory {
                Some(factory) => Some(factory.into_boxed()),
                #[cfg(windows)]
                None => Some(crate::bt_partfile::original_paths_seed_factory(
                    only_files.clone(),
                )),
                #[cfg(not(windows))]
                None => None,
            },
            only_files,
            paused: true,
            ratelimits: task_ratelimits(upload_limit_bps),
            ..Default::default()
        };
        self.apply_task_options(task_id, &mut opts).await;
        let add_input = match self.cached_magnet_metadata(&source).await {
            Some((bytes, magnet)) => {
                // 磁力链接自带的 tracker 仍要带上（缓存文件不保证带 announce）；
                // 私有种子不追加会话 tracker，与 `add_input` 对种子文件的处理一致。
                let mut trackers = magnet_trackers(&normalize_magnet(&magnet));
                if !torrent_is_private(&bytes) {
                    let extra = self
                        .extra_trackers
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .clone();
                    for tracker in extra {
                        if !trackers.contains(&tracker) {
                            trackers.push(tracker);
                        }
                    }
                }
                opts.trackers = Some(trackers);
                log_info!(
                    "[BT] task={} reseeding from cached torrent metadata",
                    short_id(task_id)
                );
                AddTorrent::from_bytes(Bytes::from(bytes))
            }
            None => self.add_input(&source, &mut opts),
        };
        let response = self
            .session
            .add_torrent(add_input, Some(opts))
            .await
            .map_err(|e| format!("add torrent failed: {e:#}"))?;
        let handle = match response {
            AddTorrentResponse::Added(_, handle)
            | AddTorrentResponse::AlreadyManaged(_, handle) => handle,
            AddTorrentResponse::ListOnly(_) => {
                return Err("unexpected list-only response".to_string());
            }
        };
        // 等初始校验完成。超时按失败处理（校验仍在后台继续，用户可稍后
        // 重试「继续做种」）。
        match tokio::time::timeout(
            Duration::from_secs(15 * 60),
            handle.wait_until_initialized(),
        )
        .await
        {
            Err(_) => return Err("local data check timed out".to_string()),
            Ok(Err(e)) => return Err(format!("local data check failed: {e:#}")),
            Ok(Ok(())) => {}
        }
        let stats = handle.stats();
        if !stats.finished {
            // 数据不完整（被移动/重命名/删除）：移除会话条目、保留磁盘
            // 文件，避免任何形式的重新下载。
            if let Err(e) = self.session.delete(handle.id().into(), false).await {
                log_info!(
                    "[BT] task={} reseed cleanup failed: {}",
                    short_id(task_id),
                    e
                );
            }
            return Err(format!(
                "local data incomplete ({} / {} bytes)",
                stats.progress_bytes, stats.total_bytes
            ));
        }
        self.store_handle(task_id, handle.clone()).await;
        // 归属登记：与正常下载 add 路径对齐。缺了它，重复添加同一种子时
        // 去重守卫查不到占用者（报 "task=unknown"），删除流程的
        // torrent_id → task_id 反查也会落空。
        self.register_torrent_id(handle.id(), task_id).await;
        log_info!(
            "[BT] task={} re-added from disk for seeding",
            short_id(task_id)
        );
        Ok(handle)
    }

    /// Gracefully shut down the BT session.
    ///
    /// Signals [`Self::is_closing`], then stops the librqbit session: every torrent is
    /// paused, the trackers are told we left (bounded), listeners / DHT / port mappings are
    /// released, and — the part that matters for the next start — the fast-resume
    /// bitfields are on disk before this returns. Without that wait up to 16 MiB of
    /// verified pieces per task (everything, for a small torrent) were forgotten and
    /// downloaded again after a restart. The port is released even while stray `Arc`s
    /// (in-flight tasks) keep this object alive; the runtime itself is shut down when the
    /// last `Arc` drops (see `impl Drop`).
    pub fn shutdown(&self) {
        log_info!("[BT] shutting down shared session...");
        self.closing.cancel();
        // 本函数只在同步线程调用。`stop` 内部各步都有上限（tracker 3 秒、位图落盘 10 秒）。
        self.runtime_handle.block_on(self.session.stop());
        // 监听任务在取消后异步退出；限时等端口真正空出，重建的会话才能绑回原
        // 端口（端口映射 / 对端缓存的地址继续有效）。本函数只在同步线程调用。
        if let Some(port) = self.session.listen_addr().map(|addr| addr.port()) {
            let deadline = Instant::now() + LISTENER_RELEASE_TIMEOUT;
            while probe_listener_port(port).is_err() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        log_info!("[BT] shared session shutdown complete");
    }

    /// Delete a torrent and clear cached ownership only after session deletion succeeds.
    /// `Ok(false)` means add_torrent has not published a handle yet; register a deferred deletion.
    /// Failed deletion retains the handle; retry reconciles prior removal from librqbit.
    pub async fn delete_task(
        &self,
        task_id: &str,
        delete_files: bool,
    ) -> Result<bool, DownloadError> {
        let handle = self.handles.lock().await.get(task_id).cloned();
        if let Some(ref handle) = handle {
            // librqbit removes its torrent before reporting a file/storage failure.
            // Reconcile an already-removed torrent on retry instead of looping forever.
            if self.session.get(handle.id().into()).is_some() {
                self.session
                    .delete(handle.id().into(), delete_files)
                    .await
                    .map_err(|error| {
                        DownloadError::Other(format!("BT delete failed: {error:#}"))
                    })?;
            } else {
                tracing::debug!(
                    task_id,
                    "BT torrent already absent from session on deletion retry"
                );
            }
            self.handles.lock().await.remove(task_id);
            self.unregister_torrent_id(handle.id()).await;
            log_info!(
                "[BT] task={} deleted from session (delete_files={})",
                short_id(task_id),
                delete_files
            );
        }
        if self.unregister_seeder(task_id).await.is_some() {
            tracing::debug!(task_id, "BT deleted seeder unregistered");
        }
        self.pause_epochs.lock().await.remove(task_id);
        self.pending_pauses.lock().await.remove(task_id);
        self.fastresume_tainted.lock().await.remove(task_id);
        self.verified_staging.lock().await.remove(task_id);
        // 选片登记保留（见 `piece_picking` 字段注释）。
        crate::bt_partfile::remove_sidecar(&self.parts_sidecar_path(task_id));
        Ok(handle.is_some())
    }

    /// Register a deferred delete for a task whose `add_torrent` is still in
    /// progress.  The detached add_torrent closure will consume this entry and
    /// call `session.delete(id, delete_files)` as soon as metadata resolves.
    pub async fn register_pending_delete(&self, task_id: &str, delete_files: bool) {
        self.pending_deletes
            .lock()
            .await
            .insert(task_id.to_string(), delete_files);
        log_info!(
            "[BT] task={} pending delete registered (delete_files={})",
            short_id(task_id),
            delete_files
        );
    }

    /// Consume and return the pending delete flag for `task_id`, if any.
    pub async fn take_pending_delete(&self, task_id: &str) -> Option<bool> {
        self.pending_deletes.lock().await.remove(task_id)
    }

    /// Record that a librqbit torrent_id is now managed by the given task_id.
    pub async fn register_torrent_id(&self, torrent_id: usize, task_id: &str) {
        self.torrent_ids
            .lock()
            .await
            .insert(torrent_id, task_id.to_string());
    }

    /// Remove the torrent_id mapping when a task is deleted.
    pub async fn unregister_torrent_id(&self, torrent_id: usize) {
        self.torrent_ids.lock().await.remove(&torrent_id);
    }

    /// Look up which task_id owns a given torrent_id.
    pub async fn task_for_torrent(&self, torrent_id: usize) -> Option<String> {
        self.torrent_ids.lock().await.get(&torrent_id).cloned()
    }

    /// Acquire the completion-move serialization lock.
    ///
    /// Callers hold the returned guard across the dedup-destination-name +
    /// `move_path` sequence in the completion stage so that concurrent BT
    /// task completions cannot race on the same `save_dir` destination name
    /// (which would otherwise let one task's file silently overwrite another's).
    pub async fn lock_completion_move(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.completion_move_lock.lock().await
    }

    fn increment_inflight_add(&self) {
        self.inflight_adds.fetch_add(1, Ordering::Relaxed);
    }

    fn decrement_inflight_add(&self) {
        self.inflight_adds.fetch_sub(1, Ordering::Relaxed);
    }

    /// Returns `true` if any detached `add_torrent` task is still running.
    pub fn has_inflight_adds(&self) -> bool {
        self.inflight_adds.load(Ordering::Relaxed) > 0
    }

    /// Increment the counter and return an RAII guard that decrements it on
    /// drop.  Using a guard instead of manual increment/decrement ensures the
    /// counter is always decremented even if the enclosing `tokio::spawn`
    /// closure panics before reaching the end.
    pub fn inflight_guard(self: &Arc<Self>) -> InflightGuard {
        self.increment_inflight_add();
        InflightGuard(Arc::clone(self))
    }
}

/// Decrements `SharedBtSession::inflight_adds` when dropped, guaranteeing
/// the counter is decremented even if the enclosing async task panics.
pub struct InflightGuard(Arc<SharedBtSession>);

impl Drop for InflightGuard {
    fn drop(&mut self) {
        self.0.decrement_inflight_add();
    }
}

impl Drop for SharedBtSession {
    fn drop(&mut self) {
        // 会话级后台任务（防吸血的重连 / 云名单 / 订阅节拍）监听此信号；`shutdown`
        // 之外的释放路径（测试、异常退出）同样要让它们停下。幂等。
        self.closing.cancel();
        let Some(runtime) = self.runtime.take() else {
            return;
        };
        // 最后一个 `Arc` 可能在任意线程释放：本 runtime 的 worker（在途重新
        // 挂载 / 下载任务收尾）、actor 的 async 上下文或同步线程。在 tokio
        // 上下文里阻塞关停 runtime 会 panic（"Cannot drop a runtime in a context
        // where blocking is not allowed"），此时改为不等待的后台关停——需要落盘
        // 的状态已由 `shutdown` 暂停 torrent 时写出。纯同步线程（退出 / 重建
        // 路径）就地限时关停，给在途任务收尾时间。
        if tokio::runtime::Handle::try_current().is_ok() {
            runtime.shutdown_background();
        } else {
            runtime.shutdown_timeout(BT_RUNTIME_SHUTDOWN_TIMEOUT);
        }
    }
}

/// 关停 BT runtime 时等待在途任务收尾（bitv 落盘等）的上限。
const BT_RUNTIME_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

/// 在途重新挂载的登记守卫（[`SharedBtSession::begin_reseed`]），释放即注销。
pub struct ReseedGuard {
    reseeding: Arc<std::sync::Mutex<HashSet<String>>>,
    task_id: String,
}

impl Drop for ReseedGuard {
    fn drop(&mut self) {
        self.reseeding
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.task_id);
    }
}

// ---------------------------------------------------------------------------
// BT download params
// ---------------------------------------------------------------------------

pub struct BtDownloadParams {
    pub task_id: String,
    /// Torrent input source — magnet URI or raw .torrent file bytes.
    pub torrent_source: TorrentSource,
    pub save_dir: String,
    pub db: Db,
    pub progress_tx: mpsc::Sender<ProgressUpdate>,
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
// Main entry point
// ---------------------------------------------------------------------------

/// Run a BT download for a magnet link using the shared session.
///
/// This function is designed to be `tokio::spawn`-ed from the download manager
/// just like `downloader::run_download` or `ftp_downloader::run_ftp_download`.
///
/// The actual BT work (add_torrent, progress polling) runs on the shared BT
/// runtime; this function bridges between the main `current_thread` runtime
/// and the BT runtime.
pub async fn run_bt_download(params: BtDownloadParams) -> Result<(), DownloadError> {
    run_with_discovery(params, Discovery::default(), None).await
}

pub(crate) mod rule_discovery;
use rule_discovery::Discovery;

pub(crate) async fn run_with_discovery(
    params: BtDownloadParams,
    mut discovery: Discovery,
    selection_ready: Option<Arc<AtomicBool>>,
) -> Result<(), DownloadError> {
    let task_id = params.task_id.clone();

    // 1. Switch to "preparing" status
    params
        .db
        .update_task_status(&task_id, STATUS_PREPARING, "")
        .await?;
    if params
        .progress_tx
        .send(ProgressUpdate {
            task_id: task_id.clone(),
            downloaded_bytes: 0,
            total_bytes: 0,
            status: STATUS_PREPARING,
            error_message: String::new(),
            file_name: String::new(),
            segment_details: None,
            ..Default::default()
        })
        .await
        .is_err()
    {
        tracing::debug!("BT progress receiver closed during shutdown");
        return Err(DownloadError::Cancelled);
    }

    log_info!(
        "[BT] task={} starting bt download (shared session)...",
        short_id(&task_id)
    );

    // 2. Run the actual BT download on the shared multi-thread runtime.
    let cancelled = Arc::new(AtomicBool::new(false));
    let cancelled_clone = cancelled.clone();
    let cancel_token = params.cancel_token.clone();

    // Forward cancellation from CancellationToken to AtomicBool
    let cancelled_for_watcher = cancelled.clone();
    let cancel_watcher = tokio::spawn(async move {
        cancel_token.cancelled().await;
        cancelled_for_watcher.store(true, Ordering::SeqCst);
    });

    let mut save_dir = params.save_dir;
    let mut existing_handle = params.existing_handle;
    let mut pre_selected_indices = params.pre_selected_indices;
    let mut skip_file_selection = params.skip_file_selection;
    let mut torrent_source = Some(params.torrent_source);
    let mut relocated = false;
    let db = params.db;
    let progress_tx = params.progress_tx;
    let sink = params.sink;
    let session = params.session;
    let bt_runtime = params.bt_runtime;
    let shared_bt = params.shared_bt;
    let mut custom_name = params.custom_name;
    let selector = params.selector;
    let upload_limit_bps = params.upload_limit_bps;

    // Spawn the BT download on the shared multi-thread BT runtime.
    // The returned JoinHandle can be safely .await-ed from any runtime
    // (including our current_thread main runtime) — it uses waker-based
    // notification, not runtime-specific polling.  This avoids occupying
    // a thread from tokio's blocking thread pool for the entire download
    // duration, which previously caused thread-pool starvation under
    // many concurrent BT tasks.
    //
    // 选择窗改了保存目录时内层返回 Relocate（旧 staging 已清、库已改）。这里最多
    // 重跑一次：新目录、无旧句柄、选择已知，走 Path A/S，不再弹窗。出错时清理的是
    // 当时的 save_dir。
    loop {
        let Some(source) = torrent_source.take() else {
            cancel_watcher.abort();
            return Err(DownloadError::Other(
                "BT restart missing torrent source".into(),
            ));
        };
        let save_dir_now = save_dir.clone();
        let inner_params = BtInnerParams {
            selection_ready: selection_ready.clone(),
            discovery: std::mem::take(&mut discovery),
            task_id: task_id.clone(),
            torrent_source: source,
            save_dir: save_dir_now.clone(),
            db: db.clone(),
            progress_tx: progress_tx.clone(),
            sink: sink.clone(),
            cancelled: cancelled_clone.clone(),
            cancel_token: params.cancel_token.clone(),
            session: session.clone(),
            shared_bt: shared_bt.clone(),
            existing_handle: existing_handle.take(),
            pre_selected_indices: pre_selected_indices.clone(),
            skip_file_selection,
            custom_name: custom_name.clone(),
            selector: selector.clone(),
            upload_limit_bps,
        };
        let result = bt_runtime
            .spawn(async move { bt_download_inner(inner_params).await })
            .await;
        match result {
            Ok(Ok(BtInnerExit::Finished)) => {
                cancel_watcher.abort();
                return Ok(());
            }
            Ok(Ok(BtInnerExit::Relocate {
                save_dir: new_dir,
                indices,
                torrent_source: source,
            })) => {
                if relocated {
                    cancel_watcher.abort();
                    cleanup_empty_stage(&save_dir_now, &task_id).await;
                    return Err(DownloadError::Other(
                        "BT save directory relocation ran twice".into(),
                    ));
                }
                relocated = true;
                torrent_source = Some(source);
                // 选择窗可能同时改了名字（已落库）；重跑沿用它。
                let chosen_name = db.load_bt_custom_name(&task_id).await?;
                if !chosen_name.is_empty() {
                    custom_name = chosen_name;
                }
                // 下一趟的失败清理用 restart.save_dir（新目录），不再碰旧 staging。
                let restart = relocate_restart(new_dir, indices);
                save_dir = restart.save_dir;
                existing_handle = None;
                skip_file_selection = restart.skip_file_selection;
                pre_selected_indices = restart.pre_selected_indices;
                continue;
            }
            Ok(Err(error)) => {
                cancel_watcher.abort();
                cleanup_empty_stage(&save_dir_now, &task_id).await;
                return Err(error);
            }
            // JoinError has two causes:
            //   1. The spawned task panicked → treat as error (existing behaviour).
            //   2. The BT runtime was shut down (e.g. maybe_release_bt_session called
            //      while this task was still winding down after pause_task cancelled it).
            //      In that case cancelled is already true, so treat it as Cancelled to
            //      prevent the task from being marked as failed/error in the DB.
            Err(join_err) => {
                cancel_watcher.abort();
                cleanup_empty_stage(&save_dir_now, &task_id).await;
                if join_err.is_cancelled() && cancelled.load(Ordering::SeqCst) {
                    log_info!(
                        "[BT] task={} JoinError while cancelled (runtime shutdown during pause) — treating as Cancelled",
                        short_id(&task_id)
                    );
                    return Err(DownloadError::Cancelled);
                }
                return Err(DownloadError::Other(format!(
                    "BT task panicked: {join_err}"
                )));
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Inner download logic (runs on the shared BT runtime)
// ---------------------------------------------------------------------------

/// Parameters for the inner BT download loop (avoids too-many-arguments warning).
struct BtInnerParams {
    selection_ready: Option<Arc<AtomicBool>>,
    discovery: Discovery,
    task_id: String,
    torrent_source: TorrentSource,
    save_dir: String,
    db: Db,
    progress_tx: mpsc::Sender<ProgressUpdate>,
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
const FLAT_PRIVATE_PUBLICATION_PREFIX: &str = ".fluxdown-bt-publish-";

/// Build the staging directory path for a BT task.
///
/// `save_dir/.bt_stage_<task_id>/`
pub fn bt_stage_dir(save_dir: &str, task_id: &str) -> PathBuf {
    PathBuf::from(save_dir).join(format!("{}{}", BT_STAGE_PREFIX, task_id))
}

fn landed_residue_path(
    save_path: &Path,
    current_file_name: &str,
    child_name: &std::ffi::OsStr,
) -> Option<PathBuf> {
    let child_path = PathBuf::from(child_name);
    let flat = save_path.join(&child_path);
    if flat.exists() {
        return Some(flat);
    }

    let container_child = save_path.join(current_file_name).join(&child_path);
    if container_child.exists() {
        return Some(container_child);
    }

    None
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

/// At startup, finish any BT tasks that reached `STATUS_COMPLETED` but whose
/// staging directory was left behind (cleanup failed/interrupted after the
/// move loop succeeded, e.g. Windows file handles blocked `remove_dir_all`
/// and the app was killed before the retry succeeded).
///
/// 适用范围(与 download_manager 的 status==3 过滤一致):**仅**"全部 move
/// 成功但 staging 清理失败/中断"。move 中途崩溃时任务 status∈{1,2},不进
/// 本函数——那种情况的恢复路径是 resume + 完成幂等哨兵
/// (`bt_completion_top_<task_id>`,见 bt_download_inner 完成分支)。
///
/// For each task we check whether `save_dir/.bt_stage_<task_id>/` still
/// exists.  If it does:
///
/// 1. Drop empty-shell directories(逐文件降级 move 后残留的空目录骨架,
///    数据已全部移出)——绝不能被当作数据 rescue,否则 dedup 会把空壳移成
///    `<name> (1)/` 并把 DB file_name 指过去,真实数据指针丢失。
/// 2. Look for an entry whose name matches `current_file_name`; move it to
///    `save_dir/<dedup_name>`.  If not found, fall back to moving **every**
///    non-hidden entry individually.
/// 3. Remove the now-empty staging dir.
/// 4. Return `(task_id, final_name)` pairs so the caller can update the DB.
///
/// Uses synchronous I/O — called once at startup (via `spawn_blocking`)
/// before any BT session is active, so there is no concurrency risk.
pub fn rescue_stranded_staging_files(
    completed_bt_tasks: &[(String, String, String)], // (task_id, save_dir, current_file_name)
    // save_dir → 其他任务经完成哨兵声明的顶层名(小写折叠)。errored
    // mid-completion 的任务重启后会带哨兵重试,rescue 的 dedup 必须避开
    // 这些名字,否则 rescue 占名后对方重试复用哨兵会 merge/覆盖进
    // rescue 出的产物(跨任务哨兵劫持,同 compute_completion_layout)。
    claims_by_dir: &HashMap<String, HashSet<String>>,
) -> Vec<(String, String)> {
    let mut updates: Vec<(String, String)> = Vec::new();
    let empty_claims: HashSet<String> = HashSet::new();

    'tasks: for (task_id, save_dir, current_file_name) in completed_bt_tasks {
        let claimed = claims_by_dir.get(save_dir).unwrap_or(&empty_claims);
        let stage_dir = bt_stage_dir(save_dir, task_id);
        if !stage_dir.exists() {
            continue;
        }

        log_info!(
            "[BT] rescue: task={} staging dir still present at '{}', attempting recovery move",
            &task_id[..task_id.len().min(8)],
            stage_dir.display()
        );

        let save_path = Path::new(save_dir);

        // Collect non-hidden entries from the staging dir, dropping
        // empty-shell directories on the spot (see doc item 1).  必须在
        // fast-path 查找之前过滤:container move 的空壳名恰好精确等于
        // current_file_name,否则会命中 fast path 被当数据移动。
        let entries: Vec<std::fs::DirEntry> = match std::fs::read_dir(&stage_dir) {
            Ok(rd) => {
                let mut entries = Vec::new();
                for entry in rd {
                    let entry = match entry {
                        Ok(entry) => entry,
                        Err(error) => {
                            log_warn!(
                                "[BT] rescue cannot enumerate staging directory {}: {}",
                                stage_dir.display(),
                                error
                            );
                            // Never delete a directory after a partial enumeration.
                            continue 'tasks;
                        }
                    };
                    if entry.file_name().to_string_lossy().starts_with('.') {
                        continue;
                    }
                    let path = entry.path();
                    if path.is_dir() && !stage_dir_has_real_data(&path) {
                        if let Err(error) = std::fs::remove_dir_all(&path)
                            && error.kind() != std::io::ErrorKind::NotFound
                        {
                            log_warn!(
                                "[BT] rescue empty shell cleanup failed for {}: {}",
                                path.display(),
                                error
                            );
                        }
                    } else {
                        entries.push(entry);
                    }
                }
                entries
            }
            Err(e) => {
                log_info!(
                    "[BT] rescue: task={} cannot read staging dir: {}",
                    &task_id[..task_id.len().min(8)],
                    e
                );
                continue;
            }
        };

        if entries.is_empty() {
            // Staging dir is empty (or only hidden files) — remove it.
            match std::fs::remove_dir_all(&stage_dir) {
                Ok(()) => log_info!(
                    "[BT] rescue: task={} empty staging directory removed",
                    short_id(task_id)
                ),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    tracing::debug!("BT rescue empty staging directory already absent");
                }
                Err(error) => log_warn!(
                    "[BT] rescue empty staging cleanup failed for {}: {}",
                    stage_dir.display(),
                    error
                ),
            }
            continue;
        }

        // ------------------------------------------------------------------
        // Fast path: an entry whose name exactly matches current_file_name
        // (= resolved_name written to DB in Phase 3 / Phase 3.5).
        // Fires mainly for single-file torrents. Multi-file torrents stage each
        // file at its own relative path (the torrent-name container exists only
        // in save_dir, created by the completion move), so they normally take the
        // fallback path below — an entry matches here only when the torrent has
        // an inner directory named like its root.
        // Mirrors the `stage_item.exists()` branch in bt_download_inner.
        // ------------------------------------------------------------------
        let preferred = entries
            .iter()
            .find(|e| e.file_name().to_string_lossy() == current_file_name.as_str());

        if let Some(entry) = preferred {
            // I-5 防御:save_dir/<current_file_name> 已存在 ⟹ 本任务的 move
            // 循环早已全部成功(status==3 的先决条件),staging 内这个同名条目
            // 只能是"copy 成功但 remove 被第三方句柄阻塞"留下的残留副本。
            // 绝不能 dedup 成 `<name> (1)` 再 move——那会把 DB file_name 覆写
            // 到残留副本上,真正的完整产物反而变成无引用的磁盘孤儿。
            if save_path.join(current_file_name.as_str()).exists() {
                log_info!(
                    "[BT] rescue: task={} final product already present at '{}'; \
                     dropping stale staging residue",
                    &task_id[..task_id.len().min(8)],
                    save_path.join(current_file_name.as_str()).display()
                );
                if let Err(error) = std::fs::remove_dir_all(&stage_dir)
                    && error.kind() != std::io::ErrorKind::NotFound
                {
                    log_warn!(
                        "[BT] staging residue cleanup failed for {}: {}",
                        &stage_dir.display(),
                        error
                    );
                }
                continue;
            }
            let child_name = entry.file_name();
            let child_name_str = child_name.to_string_lossy();
            let final_name = match dedup_name_in_dir(save_path, &child_name_str, claimed, false) {
                Ok(name) => name,
                Err(error) => {
                    log_warn!(
                        "[BT] rescue cannot choose destination name in {}: {}",
                        save_path.display(),
                        error
                    );
                    continue;
                }
            };
            let dst = save_path.join(&final_name);

            match move_path(&entry.path(), &dst) {
                Ok(()) => {
                    log_info!(
                        "[BT] rescue: task={} moved '{}' → '{}' (recovery complete)",
                        &task_id[..task_id.len().min(8)],
                        entry.path().display(),
                        dst.display()
                    );
                    // Remove staging dir; may still contain .pad / hidden files.
                    if let Err(error) = std::fs::remove_dir_all(&stage_dir)
                        && error.kind() != std::io::ErrorKind::NotFound
                    {
                        log_warn!(
                            "[BT] staging residue cleanup failed for {}: {}",
                            &stage_dir.display(),
                            error
                        );
                    }
                    updates.push((task_id.to_string(), final_name));
                }
                Err(e) => {
                    log_info!(
                        "[BT] rescue: task={} failed to move '{}': {}",
                        &task_id[..task_id.len().min(8)],
                        entry.path().display(),
                        e
                    );
                    // Leave staging dir in place for manual recovery.
                }
            }
            continue;
        }

        // ------------------------------------------------------------------
        // Fallback path: no entry matched current_file_name.
        // This mirrors the `stage_dir.exists()` fallback in bt_download_inner:
        // move every non-hidden child individually and report the first
        // successfully moved item as the new file_name.
        // ------------------------------------------------------------------
        log_info!(
            "[BT] rescue: task={} expected item '{}' not found in staging dir; \
             moving all children",
            &task_id[..task_id.len().min(8)],
            current_file_name
        );

        let mut first_moved_name: Option<String> = None;
        let mut all_moves_ok = true;
        for entry in &entries {
            let child_name = entry.file_name();
            let child_name_str = child_name.to_string_lossy();
            // I-5 防御(同 fast path):save_dir 已有同名产物 ⟹ 本条目是
            // "copy 成功 remove 被阻塞"的残留副本,丢弃而非 dedup 成 `(1)`
            // 覆写 DB 指针。全选多文件的新布局会落到
            // save_dir/<current_file_name>/<child>,因此也必须识别 container
            // 子路径,否则重启 rescue 会把残留搬到 save_dir 根目录。
            if let Some(landed) =
                landed_residue_path(save_path, current_file_name.as_str(), &child_name)
            {
                log_info!(
                    "[BT] rescue: task={} child '{}' already present at '{}'; dropping residue",
                    &task_id[..task_id.len().min(8)],
                    child_name_str,
                    landed.display()
                );
                continue;
            }
            let final_child_name =
                match dedup_name_in_dir(save_path, &child_name_str, claimed, false) {
                    Ok(name) => name,
                    Err(error) => {
                        log_warn!(
                            "[BT] rescue cannot choose destination name in {}: {}",
                            save_path.display(),
                            error
                        );
                        continue 'tasks;
                    }
                };
            let dst = save_path.join(&final_child_name);

            match move_path(&entry.path(), &dst) {
                Ok(()) => {
                    log_info!(
                        "[BT] rescue: task={} moved child '{}' → '{}'",
                        &task_id[..task_id.len().min(8)],
                        entry.path().display(),
                        dst.display()
                    );
                    if first_moved_name.is_none() {
                        first_moved_name = Some(final_child_name);
                    }
                }
                Err(e) => {
                    all_moves_ok = false;
                    log_info!(
                        "[BT] rescue: task={} failed to move child '{}': {}",
                        &task_id[..task_id.len().min(8)],
                        entry.path().display(),
                        e
                    );
                }
            }
        }

        // 仅当所有子项都成功迁出才删除 staging 目录；否则保留,避免把迁移
        // 失败(权限/跨盘/瞬时 I/O)的文件随目录一并删掉造成数据丢失——与
        // fast path 及 bt_download_inner 的完成路径行为对齐,留待下次启动重试。
        if all_moves_ok {
            if let Err(error) = std::fs::remove_dir_all(&stage_dir)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                log_warn!(
                    "[BT] staging residue cleanup failed for {}: {}",
                    &stage_dir.display(),
                    error
                );
            }
        } else {
            log_info!(
                "[BT] rescue: task={} some children failed to move; \
                 keeping staging dir for recovery: {}",
                &task_id[..task_id.len().min(8)],
                stage_dir.display()
            );
        }

        if let Some(name) = first_moved_name {
            updates.push((task_id.to_string(), name));
        }
    }

    updates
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
///   探测(见 `downloader::dedup_name_by_probe`),由文件系统自己裁决大小写:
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
    crate::downloader::dedup_name_by_probe(
        dir,
        name,
        &crate::downloader::DedupRules {
            reserved: None,
            avoid: Some(avoid),
            allow_overwrite,
            companion_mp4: false,
            companion_audio: false,
        },
    )
}

#[derive(Clone, Copy)]
struct CompletionLayoutInput<'a> {
    save_dir: &'a Path,
    stage_dir: &'a Path,
    selected_files: &'a [CompletionFileSpec],
    all_selected: bool,
    is_multi_file_torrent: bool,
    custom_name: &'a str,
    torrent_root_name: &'a str,
    reuse_top: Option<&'a str>,
    /// Keep previously published names, even when replacing damaged data.
    reuse_flat: Option<&'a HashMap<PathBuf, String>>,
    /// 「文件已存在时」全局行为(config `file_exists_behavior`):true =
    /// overwrite——fresh dedup 对磁盘上已存在的普通最终文件保留原名,
    /// 移动阶段先删旧文件再落盘;claimed/temp 仍硬冲突。批内 `taken`
    /// 互撞的编号 reconcile 恒按保守语义(编号变体绝不覆盖真实文件)。
    allow_overwrite: bool,
    claimed: &'a HashSet<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CompletionFileSpec {
    relative_path: PathBuf,
    len: u64,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct CompletionMove {
    src: PathBuf,
    dst: PathBuf,
    expected_len: u64,
}

impl CompletionMove {
    fn flat_name(&self) -> std::io::Result<Cow<'_, str>> {
        Ok(self
            .dst
            .file_name()
            .ok_or(std::io::ErrorKind::InvalidInput)?
            .to_string_lossy())
    }

    fn flat_dirs(&self) -> std::io::Result<(&Path, &Path)> {
        Ok((flat_path_parent(&self.dst)?, flat_path_parent(&self.src)?))
    }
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

struct CompletionLayout {
    moves: Vec<CompletionMove>,
    top_level_name: String,
    task_owned_container: bool,
}

struct PlannedCompletion {
    layout: CompletionLayout,
    overwrite_dsts: HashSet<PathBuf>,
    leases: Vec<Arc<Path>>,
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

/// 采集当前所有待移动 staged 文件的 `(path, len, mtime)` 指纹。
/// 任一文件缺失、长度与预期不符、或文件系统不支持读取 `modified` 时返回 `None`。
fn capture_staging_snapshot(moves: &[CompletionMove]) -> Option<Vec<StagedFileStamp>> {
    if moves.is_empty() {
        return None;
    }
    let mut stamps = Vec::with_capacity(moves.len());
    for item in moves {
        let meta = std::fs::metadata(&item.src).ok()?;
        if !meta.is_file() || meta.len() != item.expected_len {
            return None;
        }
        let modified = meta.modified().ok()?;
        stamps.push(StagedFileStamp {
            path: item.src.clone(),
            len: meta.len(),
            modified,
        });
    }
    Some(stamps)
}

/// 预检所有完成目标路径的父目录是否合法且可创建（前置到全量分片校验之前，避免
/// 路径非法/只读卷/权限不足等硬错浪费数十分钟重哈希）。
///
/// 返回本次预检**新创建**的空目录（深到浅顺序），以便后续校验失败时回滚清理。
fn preflight_completion_destinations(
    moves: &[CompletionMove],
    overwrite_dsts: &HashSet<PathBuf>,
) -> std::io::Result<Vec<PathBuf>> {
    let mut seen = HashSet::new();
    let mut created_dirs: Vec<PathBuf> = Vec::new();

    for item in moves {
        let Some(parent) = item.dst.parent() else {
            continue;
        };
        if parent.as_os_str().is_empty() || !seen.insert(parent.to_path_buf()) {
            continue;
        }
        // overwrite 模式下，待删旧普通文件本身会在 move 阶段先被移除；
        // 预检阶段跳过它及其后代目录，避免在删旧文件前误报 AlreadyExists。
        if parent.ancestors().any(|anc| overwrite_dsts.contains(anc)) {
            continue;
        }
        if let Ok(meta) = std::fs::metadata(parent) {
            if meta.is_dir() {
                continue;
            }
            cleanup_preflight_dirs(&created_dirs);
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!(
                    "output parent '{}' exists and is not a directory",
                    parent.display()
                ),
            ));
        }
        let mut missing: Vec<PathBuf> = Vec::new();
        for anc in parent.ancestors() {
            if anc.as_os_str().is_empty() || anc.exists() {
                break;
            }
            missing.push(anc.to_path_buf());
        }
        if let Err(err) = output::ensure_dir_sync(parent) {
            cleanup_preflight_dirs(&created_dirs);
            return Err(err);
        }
        created_dirs.extend(missing);
    }
    Ok(created_dirs)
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

/// 拼接完成移动失败的任务错误文案：透出首条底层失败原因（如非法路径 / 权限不足 / 磁盘满）。
fn format_completion_move_error(stage_dir: &Path, first_error: Option<&str>) -> String {
    match first_error.map(str::trim).filter(|s| !s.is_empty()) {
        Some(reason) => format!(
            "已完成但部分文件移动失败（{reason}）;数据保留在 {}",
            stage_dir.display()
        ),
        None => format!(
            "已完成但部分文件移动失败;数据保留在 {}",
            stage_dir.display()
        ),
    }
}

fn compute_completion_layout(
    input: CompletionLayoutInput<'_>,
) -> std::io::Result<Option<CompletionLayout>> {
    let CompletionLayoutInput {
        save_dir,
        stage_dir,
        selected_files,
        all_selected,
        is_multi_file_torrent,
        custom_name,
        torrent_root_name,
        reuse_top,
        reuse_flat,
        allow_overwrite,
        claimed,
    } = input;

    if selected_files.is_empty() {
        return Ok(None);
    }

    // 路径穿越防护:selected paths 源自 torrent 元数据(file_infos[i].
    // relative_filename),恶意种子可塞入 `..` / 绝对路径 / 盘符前缀,使
    // `stage_dir.join(rel)` 逃出 staging 目录(读到任意位置文件)或破坏 dst 归属。
    // 任一选中路径不安全即整体拒绝(返回 None → 调用方标 STATUS_ERROR),决不
    // 移动可疑数据。空字节无法出现在 String 派生的 Path 中,这里按组件做词法校验
    // (不做 canonicalize 以避免额外 I/O 与文件不存在时的误报)。
    // (BUG-BT-PATH-TRAVERSAL)
    let path_is_safe = |rel: &Path| -> bool {
        use std::path::Component;
        if rel.as_os_str().is_empty() || rel.is_absolute() {
            return false;
        }
        rel.components().all(|c| matches!(c, Component::Normal(_)))
    };
    if let Some(bad) = selected_files
        .iter()
        .map(|f| &f.relative_path)
        .find(|p| !path_is_safe(p))
    {
        log_info!(
            "[BT] completion: rejecting unsafe selected path '{}' (path traversal guard)",
            bad.display(),
        );
        return Ok(None);
    }

    let torrent_root = crate::naming::sanitize_directory_name(torrent_root_name);
    // 防御性清洗 custom_name：即便历史 DB 行（如 0.6.10 写入的未清洗 bt_custom_name）
    // 含 `:` / `/` / Windows 保留名等非法字符，落盘前也一律转为合法单路径组件（#1349）。
    let sanitized_custom = {
        let trimmed = custom_name.trim();
        (!trimmed.is_empty()).then(|| {
            if is_multi_file_torrent {
                crate::naming::sanitize_directory_name(trimmed)
            } else {
                crate::naming::sanitize_filename(trimmed)
            }
        })
    };
    let custom_name = sanitized_custom.as_deref().unwrap_or("");
    // 存量脏哨兵（如旧版写入含 `:` / `/` 的 `bt_completion_top_*`）不得继续复用，
    // 否则升级后重试会继续撞 os error 123；丢弃后由 fresh dedup 生成合法顶层名并覆写哨兵。
    let reuse_top = reuse_top.filter(|n| crate::naming::is_safe_filename_component(n));
    let desired_container = if custom_name.is_empty() {
        torrent_root.as_str()
    } else {
        custom_name
    };

    // Rqbit's default CLI/session behavior places all-selected multi-file
    // torrents under `<torrent name>/`. FluxDown overrides rqbit's
    // output_folder with a hidden staging dir, so we recreate that outer root
    // here and preserve every torrent-relative path below it. If a valid
    // torrent happens to contain an inner directory with the same name as the
    // torrent root, that inner component must remain (`Root/Root/file`).
    //
    // #543: this must also trigger for a *partial* multi-file selection as
    // long as at least one selected file lives under a sub-directory —
    // otherwise the flat per-basename branch below silently drops that
    // sub-directory structure. A partial selection whose files are all
    // top-level keeps the flat-move behavior (no container to build).
    let has_selected_subdir = selected_files.iter().any(|file| {
        file.relative_path
            .parent()
            .is_some_and(|p| !p.as_os_str().is_empty())
    });
    if is_multi_file_torrent && (all_selected || has_selected_subdir || !custom_name.is_empty()) {
        let final_top = match reuse_top.filter(|name| !name.starts_with('.')) {
            Some(n) if !save_dir.join(n).exists() || save_dir.join(n).is_dir() => n.to_string(),
            _ => dedup_name_in_dir(save_dir, desired_container, claimed, allow_overwrite)?,
        };
        let dst_root = save_dir.join(&final_top);
        let moves = selected_files
            .iter()
            .map(|file| CompletionMove {
                src: stage_dir.join(&file.relative_path),
                dst: dst_root.join(&file.relative_path),
                expected_len: file.len,
            })
            .collect();
        return Ok(Some(CompletionLayout {
            moves,
            top_level_name: final_top,
            task_owned_container: true,
        }));
    }

    // Single-file flat move: reached only when the container branch above
    // did not fire — i.e. a genuinely single-file torrent, or a multi-file
    // torrent without a custom name whose one selected file sits at the top
    // level (no sub-dir).
    if selected_files.len() == 1 {
        let file = &selected_files[0];
        let rel = &file.relative_path;
        let basename = rel
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("download")
            .to_string();
        // 改名没写扩展名时借原文件名补上，与 HTTP 显式名同一规则。
        let renamed = (!custom_name.is_empty()).then(|| {
            let completed = crate::naming::complete_extension_from_name(custom_name, &basename)
                .unwrap_or_else(|| custom_name.to_owned());
            crate::naming::sanitize_filename(&completed)
        });
        let desired = renamed.as_deref().unwrap_or(basename.as_str());
        let final_name = match reuse_top {
            // 仅当哨兵名未被占用才复用;dst 已存在(无论类型)⟹ 非本任务
            // 合法重试的残留,fresh dedup 换名,绝不 REPLACE 覆盖(见函数 doc)。
            Some(n) if !save_dir.join(n).exists() => n.to_string(),
            _ => dedup_name_in_dir(save_dir, desired, claimed, allow_overwrite)?,
        };
        let src = stage_dir.join(rel);
        let dst = save_dir.join(&final_name);
        return Ok(Some(CompletionLayout {
            moves: vec![CompletionMove {
                src,
                dst,
                expected_len: file.len,
            }],
            top_level_name: final_name,
            task_owned_container: false,
        }));
    }

    // Partial selection of several top-level files, with no container.
    // Reserve the prior destinations first so a fresh collision cannot
    // displace a later sibling whose staged copy is already gone.
    // `taken` 存小写折叠名:批内两个仅大小写不同的 basename(种子内合法)
    // 在 Windows 上是同一 dst,精确比较会漏判并互相覆盖。
    let mut taken: HashSet<String> = reuse_flat
        .into_iter()
        .flat_map(HashMap::values)
        .map(|name| name.to_lowercase())
        .collect();
    let mut moves: Vec<CompletionMove> = Vec::with_capacity(selected_files.len());
    let mut top_level: Option<String> = None;
    for file in selected_files {
        let rel = &file.relative_path;
        let src = stage_dir.join(rel);
        let basename = rel
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("download");
        let prior = reuse_flat.and_then(|paths| paths.get(&src));
        let mut candidate = match prior {
            Some(name) => name.clone(),
            None => dedup_name_in_dir(save_dir, basename, claimed, allow_overwrite)?,
        };
        // Then dedup against names already chosen in *this* batch.  Use a plain
        // numeric counter on the seed's stem/ext (`stem (n).ext`) rather than
        // prepending `_` to the whole candidate, which previously stacked
        // underscores (`_file (1).ext`, `__file (1).ext`, …) and corrupted the
        // base name.  This keeps the same `name (n).ext` style as
        // `dedup_name_in_dir` itself.
        if prior.is_none() && taken.contains(&candidate.to_lowercase()) {
            let stem = Path::new(basename)
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(basename);
            let ext = Path::new(basename).extension().and_then(|s| s.to_str());
            // 1..=9999 mirrors the bound in `dedup_name_in_dir`, preventing an
            // unbounded loop in the pathological all-collisions case.
            for n in 1..=9999u32 {
                let numbered = match ext {
                    Some(e) => format!("{} ({}).{}", stem, n, e),
                    None => format!("{} ({})", stem, n),
                };
                // Reconcile against disk again so we never overwrite a real file.
                // (恒保守:overwrite 只放行原名,编号变体绝不覆盖真实文件。)
                let deduped = dedup_name_in_dir(save_dir, &numbered, claimed, false)?;
                if !taken.contains(&deduped.to_lowercase()) {
                    candidate = deduped;
                    break;
                }
            }
            // 极端兜底:9999 个编号变体都被占用(需约 1 万个同 basename 文件挤入同一
            // 扁平目录)时,candidate 仍为已占用名,会导致 moves 出现重复目标 → 落盘时
            // 静默覆盖丢数据。此处用 UUID 后缀保证唯一,杜绝覆盖。
            if taken.contains(&candidate.to_lowercase()) {
                let uniq = uuid::Uuid::new_v4();
                candidate = match ext {
                    Some(e) => format!("{} ({}).{}", stem, uniq, e),
                    None => format!("{} ({})", stem, uniq),
                };
            }
        }
        taken.insert(candidate.to_lowercase());
        let dst = save_dir.join(&candidate);
        if top_level.is_none() {
            top_level = Some(candidate.clone());
        }
        moves.push(CompletionMove {
            src,
            dst,
            expected_len: file.len,
        });
    }

    Ok(Some(CompletionLayout {
        moves,
        top_level_name: top_level.unwrap_or_else(|| "download".to_string()),
        task_owned_container: false,
    }))
}

/// Move a file or directory from `src` to `dst` — 零拷贝优先的三级降级链。
///
/// 1. `std::fs::rename`:同卷原子零拷贝。Windows 上目录内存在任何打开的
///    子文件句柄时对**目录** rename 报 ACCESS_DENIED——librqbit 对种子内
///    全部文件持句柄直到任务删除,`pause()` 只把 `File` 转移进
///    `TorrentStatePaused` 而不关闭(BUG-BT-DIR-RENAME-2X),因此多文件
///    种子的整目录 rename 在做种句柄存活期间必然失败。
/// 2. 目录降级:递归**逐文件** rename——文件级 rename 对 FULL-share 句柄
///    (Rust/librqbit 默认打开模式)免疫,仍是同卷零拷贝。性能参考:目录
///    rename ~5ms;逐文件 ~0.1-0.5ms/个,5000 文件最坏 1-2s,典型种子
///    (<100 文件)<50ms,仅降级路径消耗。
/// 3. copy + remove 兜底:仅剩真正跨卷(EXDEV)等场景,逐文件发生于
///    [`move_file`] 内,中途失败清理半成品 dst、保留 src 可重试。
pub(crate) fn move_path(src: &Path, dst: &Path) -> std::io::Result<()> {
    move_path_with_file_replace(src, dst, false)
}

pub(crate) fn move_path_with_file_replace(
    src: &Path,
    dst: &Path,
    replace_file: bool,
) -> std::io::Result<()> {
    if !src.is_dir() {
        let mut budget = RETRY_SLEEP_BUDGET;
        // 顶层文件 move 一律 noreplace(见 move_file doc):dedup 在完成锁内
        // 保证 dst 空闲,此刻 dst 已被占只能是锁外写者(HTTP finalize/外部
        // 程序)在 dedup 与 move 的间隙抢得——占位声明使本次 move 失败重试
        // 换名,决不 REPLACE 覆盖对方产物。
        return move_file(src, dst, &mut budget, replace_file);
    }
    // 防御(实测:Windows `rename(dir, existing_file)` 会静默吞掉该文件):
    // dst 已存在且不是目录 → 不走目录 rename 快路径,直接报错让上层处理
    // (compute_completion_layout 的哨兵类型校验通常已把这种情况引回
    // fresh dedup,此处是最后防线)。
    if dst.exists() && !dst.is_dir() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            "destination exists and is not a directory",
        ));
    }
    if std::fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    let mut budget = RETRY_SLEEP_BUDGET;
    move_dir_recursive(src, dst, &mut budget)?;
    // 移空后清掉 src 残留骨架(空目录树);失败无害——完成路径的 staging
    // 清理(带重试)与启动清理兜底。
    if let Err(error) = std::fs::remove_dir_all(src)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        log_warn!(
            "[BT] moved directory skeleton cleanup failed for {}: {}",
            src.display(),
            error
        );
    }
    Ok(())
}

/// 单次 [`move_path`] 调用内所有瞬时锁(err 32/33)重试的总睡眠次数上限
/// (250ms x 8 = 2s 封顶),防大种子 x AV 批量扫描时重试时间线性叠加。
const RETRY_SLEEP_BUDGET: u32 = 8;
/// 瞬时锁重试的单次退避间隔(对齐 staging 清理重试先例)。
const RETRY_DELAY: Duration = Duration::from_millis(250);

/// 移动单个文件:rename → 对 ERROR_SHARING_VIOLATION(32)/
/// ERROR_LOCK_VIOLATION(33) 在预算内退避重试(第三方独占句柄如 AV 扫描,
/// Rust 默认 FULL-share 句柄不触发)→ copy 兜底。
///
/// `replace` 语义:
/// - `true`(容器 merge 子文件,经 [`move_dir_recursive`]):rename 为
///   Windows `MoveFileExW(MOVEFILE_REPLACE_EXISTING)`,覆盖已存在 dst——
///   重试幂等必需:上次尝试可能留下**截断的**半拷贝子文件,必须能盖写。
///   dst 目录树属于本任务(哨兵复用校验 + create_dir_all 创建),无跨任务
///   覆盖风险。
/// - `false`(顶层文件 move):先以 `create_new(dst)` **原子占名**——两个
///   写者(并发 HTTP finalize、另一 BT 完成)竞争同名时后到者得
///   `AlreadyExists`,决不覆盖;成功后 rename/copy 覆盖的是**自己的**占位
///   文件。占名失败向上传播,completion 标 ERROR,自动重试 fresh dedup
///   换名,自愈。崩溃于占名与 rename 之间会遗留 0 字节占位孤儿(重试
///   dedup 自动避开),属可接受的罕见崩溃残留。
///
/// copy 成功但 remove_file(src) 失败(实测:share=READ 无 DELETE 的第三方
/// 句柄允许读、不允许删)→ 返回 Ok:dst 已是完整副本,任务目标达成;src
/// 残留在 staging 内由 staging 清理(带重试)与启动清理移除——绝不能因
/// "伪失败"把整次 completion 标 ERROR 触发无谓的重验重下。
fn move_file(src: &Path, dst: &Path, budget: &mut u32, replace: bool) -> std::io::Result<()> {
    if !replace {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(dst)
            .map(drop)?;
    }
    let mut last_err;
    loop {
        match std::fs::rename(src, dst) {
            Ok(()) => return Ok(()),
            Err(e) => {
                // 错误码 32/33 = ERROR_SHARING_VIOLATION/ERROR_LOCK_VIOLATION,
                // 是 Win32 专属语义;Unix 的 errno 32/33 是 EPIPE/EDOM(rename
                // 不会返回,但 FUSE 等异常文件系统理论上可能),门控避免在
                // Unix 上对不可恢复错误做无意义的 2s 退避。
                #[cfg(windows)]
                let transient = matches!(e.raw_os_error(), Some(32) | Some(33));
                #[cfg(not(windows))]
                let transient = false;
                last_err = e;
                if !transient || *budget == 0 {
                    break;
                }
                *budget -= 1;
                std::thread::sleep(RETRY_DELAY);
            }
        }
    }
    match std::fs::copy(src, dst) {
        Ok(_) => {
            if let Err(e) = std::fs::remove_file(src) {
                log_info!(
                    "[BT] move_file: copied but could not remove src '{}' ({}); leaving residue for staging cleanup",
                    src.display(),
                    e
                );
            }
            Ok(())
        }
        Err(copy_err) => {
            log_warn!(
                "[BT] copy fallback failed for {} → {}: {}",
                src.display(),
                dst.display(),
                copy_err
            );
            if let Err(error) = std::fs::remove_file(dst)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                log_warn!(
                    "[BT] incomplete copy cleanup failed for {}: {}",
                    dst.display(),
                    error
                );
            }
            Err(last_err) // 报更早的 rename 错误(根因)
        }
    }
}

/// 递归逐文件移动目录内容(merge 语义:dst 已存在目录 → 并入;实测
/// create_dir_all 对已存在目录 Ok、对已存在同名文件 Err(AlreadyExists))。
/// 单个子项失败**不中止兄弟项**(尽量多移,减少下一轮重试量),记录首个
/// 错误于循环结束后返回——上层将本次 completion 标 ERROR 并保留重试。
fn move_dir_recursive(src: &Path, dst: &Path, budget: &mut u32) -> std::io::Result<()> {
    output::ensure_dir_sync(dst)?;
    let mut first_err: Option<std::io::Error> = None;
    for entry in std::fs::read_dir(src)? {
        let entry = entry?;
        let child_dst = dst.join(entry.file_name());
        let result = match entry.file_type() {
            Ok(t) if t.is_dir() => move_dir_recursive(&entry.path(), &child_dst, budget),
            Ok(_) => move_file(&entry.path(), &child_dst, budget, true),
            Err(e) => Err(e),
        };
        if let Err(e) = result
            && first_err.is_none()
        {
            first_err = Some(e);
        }
    }
    match first_err {
        Some(e) => Err(e),
        None => Ok(()),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CompletionMoveOutcome {
    Moved,
    PriorSuccess,
    MissingSource,
}

fn remove_completion_src_residue(src: &Path) {
    let result = if src.is_dir() {
        std::fs::remove_dir_all(src)
    } else {
        std::fs::remove_file(src)
    };
    if let Err(error) = result
        && error.kind() != std::io::ErrorKind::NotFound
    {
        log_warn!(
            "[BT] verified completion residue cleanup failed for {}: {}",
            src.display(),
            error
        );
    }
}

fn path_has_expected_file_len(path: &Path, expected_len: u64) -> bool {
    std::fs::metadata(path)
        .map(|m| m.is_file() && m.len() == expected_len)
        .unwrap_or(false)
}

async fn record_completion_kind(db: &Db, id: &str, path: &Path) -> Result<(), DownloadError> {
    let kind = tokio::fs::metadata(path).await?;
    db.update_task_directory(id, kind.is_dir()).await?;
    Ok(())
}

async fn completion_path_busy(db: &Db, path: &Path) -> bool {
    let busy = db.is_bt_move_path(path).await || db.intermediate_outputs.overlaps(path).await;
    #[cfg(feature = "plugins")]
    let busy = busy || db.completion_hook_outputs.overlaps(path).await;
    busy
}

async fn plan_completion_outputs(
    db: &Db,
    input: CompletionLayoutInput<'_>,
) -> Result<Option<PlannedCompletion>, DownloadError> {
    use crate::download_manager::content_reuse::linked_path_in;

    let _publication = db.lock_bt_publication().await?;
    let busy = |path: &Path| {
        DownloadError::Other(format!("file operations are busy at {}", path.display()))
    };
    let linked = |path: &Path| {
        DownloadError::Other(format!(
            "cannot replace a file referenced by a completed download: {}",
            path.display()
        ))
    };

    // A lease on the directory itself blocks all numbered alternatives.
    if db.moving_outputs.contains(input.save_dir).await
        || db.intermediate_outputs.contains(input.save_dir).await
    {
        return Err(busy(input.save_dir));
    }
    #[cfg(feature = "plugins")]
    if db.completion_hook_outputs.contains(input.save_dir).await {
        return Err(busy(input.save_dir));
    }
    if completion_path_busy(db, input.stage_dir).await {
        return Err(busy(input.stage_dir));
    }

    let links = db.reused_file_paths().await?;
    if linked_path_in(&links, input.stage_dir, &[]).await {
        return Err(linked(input.stage_dir));
    }
    let mut claimed = Cow::Borrowed(input.claimed);
    let mut reuse_top = input.reuse_top;
    let layout = loop {
        let Some(layout) = compute_completion_layout(CompletionLayoutInput {
            claimed: &claimed,
            reuse_top,
            ..input
        })?
        else {
            return Ok(None);
        };
        if layout.task_owned_container {
            break layout;
        }
        let mut retry = false;
        for item in &layout.moves {
            if completion_path_busy(db, &item.dst).await
                || linked_path_in(&links, &item.dst, &[]).await
            {
                if input
                    .reuse_flat
                    .is_some_and(|paths| paths.contains_key(&item.src))
                {
                    return Err(busy(&item.dst));
                }
                let name = output::file_name(&item.dst)?;
                if !claimed.to_mut().insert(name.to_lowercase()) {
                    return Err(busy(&item.dst));
                }
                retry = true;
            }
        }
        if !retry {
            break layout;
        }
        reuse_top = None;
    };

    let mut paths = vec![input.stage_dir.to_owned()];
    let mut overwrite_dsts = HashSet::new();
    if layout.task_owned_container {
        let top = input.save_dir.join(&layout.top_level_name);
        if completion_path_busy(db, &top).await {
            return Err(busy(&top));
        }
        if input.allow_overwrite && top.is_file() {
            if linked_path_in(&links, &top, &[]).await {
                return Err(linked(&top));
            }
            overwrite_dsts.insert(top.clone());
        }
        paths.push(top);
    } else {
        paths.extend(layout.moves.iter().map(|item| item.dst.clone()));
    }
    for item in &layout.moves {
        // A previously moved, verified destination can be used when the
        // source is missing. Never replace a linked child during retry.
        if item.src.exists() {
            if layout.task_owned_container
                && (input.allow_overwrite || input.reuse_top.is_some())
                && linked_path_in(&links, &item.dst, &[]).await
            {
                return Err(linked(&item.dst));
            }
            if input.allow_overwrite
                && item.dst.is_file()
                && !input
                    .reuse_flat
                    .is_some_and(|paths| paths.contains_key(&item.src))
            {
                overwrite_dsts.insert(item.dst.clone());
            }
        }
    }
    db.ensure_no_path_edits(paths.iter().map(PathBuf::as_path))
        .await
        .map_err(DownloadError::Other)?;
    Ok(Some(PlannedCompletion {
        layout,
        overwrite_dsts,
        leases: db.moving_outputs.protect_many(paths),
    }))
}

#[derive(Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub(crate) struct FlatFileStamp {
    identity: (u64, u64),
    len: u64,
    created: Option<SystemTime>,
    modified: Option<SystemTime>,
}

impl FlatFileStamp {
    pub(crate) fn read(path: &Path) -> std::io::Result<Option<Self>> {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() => {}
            Ok(_) => return Ok(None),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        }
        let file = std::fs::File::open(path)?;
        Self::from_file(&file).map(Some)
    }

    pub(crate) fn from_file(file: &std::fs::File) -> std::io::Result<Self> {
        let meta = file.metadata()?;
        let identity = crate::file_hash::handle_file_identity(file)?;
        Ok(Self {
            identity,
            len: meta.len(),
            created: meta.created().ok(),
            modified: meta.modified().ok(),
        })
    }

    fn same_file(&self, other: &Self) -> bool {
        self.identity.1 != 0 && self == other
    }

    pub(crate) fn same_owner(&self, other: &Self) -> bool {
        // Contents and length can change in place; the task still owns the file.
        self.identity.1 != 0 && self.identity == other.identity && self.created == other.created
    }
    #[cfg(windows)]
    pub(crate) fn matches_ntfs_publication(
        &self,
        path: &Path,
        observed: &Self,
        digest: Option<&str>,
    ) -> std::io::Result<bool> {
        if self.same_file(observed) {
            return Ok(true);
        }
        // NTFS preserves the volume/file ID across rename, but the new
        // name may inherit a deleted file's cached creation timestamp.
        if self.identity.1 == 0
            || self.identity != observed.identity
            || self.len != observed.len
            || self.modified != observed.modified
        {
            return Ok(false);
        }
        match digest {
            Some(digest) => Ok(flat_move_digest(path, observed)? == digest),
            None => Ok(false),
        }
    }

    fn same_volume_and_metadata(&self, other: &Self) -> bool {
        self.identity.0 == other.identity.0 && self.same_metadata(other)
    }

    fn same_metadata(&self, other: &Self) -> bool {
        self.len == other.len && self.created == other.created && self.modified == other.modified
    }
}

/// The UUID is registered before touching this private path. Once `ready` is
/// saved, only publication may consume it until reconciliation.
#[derive(serde::Deserialize, serde::Serialize)]
struct FlatPrivatePublication {
    token: [u8; 16],
    /// A staged file to restore, rather than a scratch copy to discard.
    source: Option<String>,
    /// Original staged identity, saved before the private rename on NTFS.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    staged: Option<FlatFileStamp>,
    ready: Option<FlatFileStamp>,
    // Deletion found a live staged or scratch binding before purging it.
    // Its later absence cannot be used as evidence of publication.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    deletion_disarmed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    digest: Option<String>,
    // Relocation has a separate directory proof. Older completion intents
    // without this proof must not interpret a missing name as cleanup.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    storage: Option<FlatPublicationStorage>,
}

#[derive(Clone, serde::Deserialize, serde::Serialize)]
struct FlatPublicationStorage {
    save: FlatMoveDir,
    stage: Option<FlatMoveDir>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    anchors: Option<FlatPublicationAnchors>,
}

// One witness per save directory, shared by tasks. The second is scoped to
// the task's staging directory and is cleaned up with it.
use crate::naming::FLAT_STORAGE_ANCHOR;

#[derive(Clone, serde::Deserialize, serde::Serialize)]
struct FlatPublicationAnchors {
    save: [u8; 16],
    stage: Option<[u8; 16]>,
}

fn read_flat_storage_anchor(path: &Path) -> std::io::Result<Option<[u8; 16]>> {
    use std::io::Read as _;
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && meta.len() == 16 => {}
        Ok(_) => return Err(flat_publication_waiting()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    }
    let mut token = [0; 16];
    std::fs::File::open(path)?.read_exact(&mut token)?;
    Ok(Some(token))
}

fn register_flat_storage_anchor(dir: &Path, path: &Path) -> std::io::Result<[u8; 16]> {
    use std::io::Write as _;
    if let Some(token) = read_flat_storage_anchor(path)? {
        return Ok(token);
    }
    let token = *uuid::Uuid::new_v4().as_bytes();
    let mut scratch = tempfile::NamedTempFile::new_in(dir)?;
    scratch.write_all(&token)?;
    scratch.as_file().sync_all()?;
    let scratch = scratch.into_temp_path();
    match publish_flat_path(scratch.as_ref(), path, false) {
        Ok(()) => Ok(token),
        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
            read_flat_storage_anchor(path)?.ok_or_else(flat_publication_waiting)
        }
        Err(error) => Err(error),
    }
}

impl FlatPublicationStorage {
    fn stage_anchor(stage_dir: &Path, save: [u8; 16]) -> PathBuf {
        stage_dir.join(format!(
            "{FLAT_STORAGE_ANCHOR}-{}",
            uuid::Uuid::from_bytes(save)
        ))
    }

    fn register(save_dir: &Path, stage_dir: &Path, with_stage: bool) -> std::io::Result<Self> {
        let save = FlatMoveDir::read(save_dir)?;
        let stage = with_stage
            .then(|| FlatMoveDir::read(stage_dir))
            .transpose()?;
        let save_anchor =
            register_flat_storage_anchor(save_dir, &save_dir.join(FLAT_STORAGE_ANCHOR))?;
        #[cfg(not(windows))]
        sync_flat_move_dir(save_dir)?;
        let stage_anchor = if with_stage {
            let token = register_flat_storage_anchor(
                stage_dir,
                &Self::stage_anchor(stage_dir, save_anchor),
            )?;
            #[cfg(not(windows))]
            sync_flat_move_dir(stage_dir)?;
            Some(token)
        } else {
            None
        };
        let storage = Self {
            save,
            stage,
            anchors: Some(FlatPublicationAnchors {
                save: save_anchor,
                stage: stage_anchor,
            }),
        };
        if storage.verify(save_dir, stage_dir, with_stage)?
            || (with_stage && Some(FlatMoveDir::read(stage_dir)?) != storage.stage)
        {
            return Err(flat_publication_waiting());
        }
        Ok(storage)
    }

    /// Return whether the save identity changed after verifying the same
    /// on-volume witness and rechecking the directories observed during it.
    fn verify(&self, save_dir: &Path, stage_dir: &Path, with_stage: bool) -> std::io::Result<bool> {
        let save = FlatMoveDir::read(save_dir)?;
        let stage = with_stage
            .then(|| FlatMoveDir::read(stage_dir))
            .transpose()?;
        if let Some(anchors) = &self.anchors {
            if read_flat_storage_anchor(&save_dir.join(FLAT_STORAGE_ANCHOR))? != Some(anchors.save)
                || (with_stage
                    && read_flat_storage_anchor(&Self::stage_anchor(stage_dir, anchors.save))?
                        != Some(anchors.stage.ok_or_else(flat_publication_waiting)?))
            {
                return Err(flat_publication_waiting());
            }
        } else if save.identity.1 == 0 || save != self.save || (with_stage && stage != self.stage) {
            // Legacy private intents have no witness to recognize a remount.
            return Err(flat_publication_waiting());
        }
        if FlatMoveDir::read(save_dir)? != save
            || (with_stage && Some(FlatMoveDir::read(stage_dir)?) != stage)
        {
            return Err(flat_publication_waiting());
        }
        Ok(save != self.save)
    }

    fn verify_for_deletion(
        &self,
        save_dir: &Path,
        stage_dir: &Path,
        with_stage: bool,
        finishing_purge: bool,
    ) -> std::io::Result<bool> {
        let with_stage = with_stage && !finishing_purge;
        // The task row may survive an interrupted stage purge. An absent
        // stage is conclusive only when it was on the verified save volume.
        let stage_already_removed = with_stage
            && self
                .stage
                .as_ref()
                .is_some_and(|stage| stage.identity.0 == self.save.identity.0)
            && flat_path_missing(stage_dir)?;
        self.verify(save_dir, stage_dir, with_stage && !stage_already_removed)
    }

    fn deletion_anchor(&self, stage_dir: &Path) -> Option<(PathBuf, [u8; 16])> {
        let anchors = self.anchors.as_ref()?;
        Some((Self::stage_anchor(stage_dir, anchors.save), anchors.stage?))
    }
}

impl FlatPrivatePublication {
    fn verify_storage(&self, save_dir: &Path, stage_dir: &Path) -> std::io::Result<()> {
        let storage = self.storage.as_ref().ok_or_else(flat_publication_waiting)?;
        storage.verify(save_dir, stage_dir, self.source.is_some())?;
        Ok(())
    }

    fn parent<'a>(&self, save_dir: &'a Path, stage_dir: &'a Path) -> &'a Path {
        if self.source.is_some() {
            stage_dir
        } else {
            save_dir
        }
    }

    fn path(&self, save_dir: &Path, stage_dir: &Path) -> PathBuf {
        self.parent(save_dir, stage_dir).join(format!(
            "{FLAT_PRIVATE_PUBLICATION_PREFIX}{}",
            uuid::Uuid::from_bytes(self.token)
        ))
    }

    fn deletion_bindings_consumed(
        &self,
        save_dir: &Path,
        stage_dir: &Path,
    ) -> std::io::Result<bool> {
        let private = self.path(save_dir, stage_dir);
        if !flat_path_missing(&private)? {
            return Ok(false);
        }
        if let Some(source) = &self.source {
            if !crate::naming::is_safe_filename_component(source) {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            flat_path_missing(&stage_dir.join(source))
        } else {
            flat_path_missing(&private.with_extension("copying"))
        }
    }

    fn matches_delete_binding(
        &self,
        path: &Path,
        observed: &FlatFileStamp,
        recorded: &FlatFileStamp,
    ) -> std::io::Result<bool> {
        if recorded.same_file(observed) {
            return Ok(true);
        }
        #[cfg(windows)]
        if crate::bt_durability::require_local_ntfs(flat_path_parent(path)?).is_ok() {
            return recorded.matches_ntfs_publication(path, observed, self.digest.as_deref());
        }
        #[cfg(not(windows))]
        let _ = path;
        Ok(false)
    }

    fn verify_delete_bindings(&self, save_dir: &Path, stage_dir: &Path) -> std::io::Result<()> {
        let verify = |path: &Path, proofs: [&Option<FlatFileStamp>; 2], unarmed: bool| {
            if unarmed {
                // The verified staging/scratch directory owns this private
                // name. An unarmed intent says nothing about the public name.
                return match std::fs::symlink_metadata(path) {
                    Ok(meta) if meta.is_file() => Ok(true),
                    Ok(_) => Err(flat_publication_waiting()),
                    Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
                    Err(error) => Err(error),
                };
            }
            if flat_path_missing(path)? {
                return Ok(false);
            }
            let observed = FlatFileStamp::read(path)?.ok_or_else(flat_publication_waiting)?;
            for recorded in proofs.into_iter().flatten() {
                if self.matches_delete_binding(path, &observed, recorded)? {
                    return Ok(true);
                }
            }
            Err(flat_publication_waiting())
        };
        let private = self.path(save_dir, stage_dir);
        if let Some(source) = &self.source {
            if !crate::naming::is_safe_filename_component(source) {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            let proofs = [&self.staged, &self.ready];
            let original = stage_dir.join(source);
            let unarmed = self.staged.is_none() && self.ready.is_none();
            // FAT/exFAT can save an intent before parking either name, but
            // an atomic park cannot have left both names occupied.
            let private_exists = verify(&private, proofs, unarmed)?;
            let original_exists = verify(&original, proofs, unarmed)?;
            if unarmed && private_exists && original_exists {
                return Err(std::io::ErrorKind::AlreadyExists.into());
            }
        } else {
            verify(&private, [&self.ready, &None], self.ready.is_none())?;
        }
        Ok(())
    }
}

#[cfg(all(test, unix))]
std::thread_local! {
    static MODEL_FAT_DELETION: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

#[cfg(windows)]
fn flat_deletion_rename_can_change_file_id(save_dir: &Path) -> std::io::Result<bool> {
    crate::bt_durability::rename_can_change_file_id(save_dir)
}

#[cfg(not(windows))]
fn flat_deletion_rename_can_change_file_id(_save_dir: &Path) -> std::io::Result<bool> {
    #[cfg(all(test, unix))]
    let modeled_fat = MODEL_FAT_DELETION.get();
    #[cfg(not(all(test, unix)))]
    let modeled_fat = false;
    Ok(modeled_fat)
}

fn remove_flat_deletion_output(path: &Path, stamp: &FlatFileStamp) -> std::io::Result<()> {
    if FlatFileStamp::read(path)?.is_some_and(|current| stamp.same_owner(&current)) {
        remove_flat_publication_scratch(path)?;
    }
    Ok(())
}

fn flat_publication_waiting() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "flat publication is waiting for its original save storage",
    )
}

#[derive(Clone, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub(crate) struct FlatMoveDir {
    identity: (u64, u64),
    created: Option<SystemTime>,
}

impl FlatMoveDir {
    pub(crate) fn read(path: &Path) -> std::io::Result<Self> {
        #[cfg(unix)]
        let (identity, meta) = {
            use std::os::unix::fs::MetadataExt as _;
            let meta = std::fs::metadata(path)?;
            ((meta.dev(), meta.ino()), meta)
        };
        #[cfg(not(unix))]
        let (identity, meta) = {
            let mut options = std::fs::OpenOptions::new();
            options.read(true);
            #[cfg(windows)]
            {
                use std::os::windows::fs::OpenOptionsExt as _;
                use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_BACKUP_SEMANTICS;
                options
                    .access_mode(0)
                    .custom_flags(FILE_FLAG_BACKUP_SEMANTICS);
            }
            let dir = options.open(path)?;
            (
                crate::file_hash::handle_file_identity(&dir)?,
                dir.metadata()?,
            )
        };
        if !meta.is_dir() {
            return Err(std::io::ErrorKind::NotADirectory.into());
        }
        Ok(Self {
            identity,
            created: meta.created().ok(),
        })
    }

    pub(crate) fn verify_marker_cleanup(
        dir: &Path,
        token: &[u8; 16],
        role: &str,
        expected: Option<&Self>,
    ) -> std::io::Result<Self> {
        let observed = Self::read(dir)?;
        if expected != Some(&observed)
            && !has_flat_move_marker(&flat_move_marker(dir, token, role))?
        {
            return Err(flat_move_waiting());
        }
        if Self::read(dir)? != observed {
            return Err(flat_move_waiting());
        }
        Ok(observed)
    }

    pub(crate) fn clean_marker(
        &self,
        dir: &Path,
        token: &[u8; 16],
        role: &str,
    ) -> std::io::Result<()> {
        if Self::read(dir)? != *self {
            return Err(flat_move_waiting());
        }
        let marker = flat_move_marker(dir, token, role);
        #[cfg(windows)]
        if crate::bt_durability::require_local_ntfs(dir).is_ok() {
            let pinned_path = dir.canonicalize()?;
            let pin = crate::bt_durability::pin_stage_parent(&pinned_path)?;
            if crate::file_hash::handle_file_identity(&pin)? != self.identity
                || pin.metadata()?.created().ok() != self.created
            {
                return Err(flat_move_waiting());
            }
            let marker = flat_move_marker(&pinned_path, token, role);
            // On replay the old public proof can already be gone without a
            // durable receipt of its unlink. Retire a fresh empty proof
            // through the same no-clobber write-through rename in that case.
            if flat_path_missing(&marker)? {
                create_flat_move_marker(&pinned_path, &marker)?;
            }
            let file = open_empty_flat_move_marker(&marker)?;
            let retired = marker.with_extension(format!("retired-{}", uuid::Uuid::new_v4()));
            crate::bt_durability::rename_open_file(&file, &retired, false)?;
            if Self::read(&retired)?.identity != crate::file_hash::handle_file_identity(&file)?
                || Self::read(dir)? != *self
            {
                return Err(flat_move_waiting());
            }
            drop(file);
            // The original proof name is durable; the private directory
            // cannot be used as a live move marker even if it resurfaces.
            return std::fs::remove_dir(retired);
        }
        if has_flat_move_marker(&marker)? {
            std::fs::remove_dir(marker)?;
        }
        sync_flat_move_dir(dir)?;
        if Self::read(dir)? != *self {
            return Err(flat_move_waiting());
        }
        Ok(())
    }
}

#[derive(PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub(crate) struct FlatMoveDirs {
    source: FlatMoveDir,
    destination: FlatMoveDir,
}

impl FlatMoveDirs {
    pub(crate) fn read(from: &Path, to: &Path) -> std::io::Result<Self> {
        let dirs = Self {
            source: FlatMoveDir::read(from)?,
            destination: FlatMoveDir::read(to)?,
        };
        let aliased = if dirs.source.identity.1 != 0 && dirs.destination.identity.1 != 0 {
            dirs.source.identity == dirs.destination.identity
        } else {
            std::fs::canonicalize(from)? == std::fs::canonicalize(to)?
        };
        if aliased {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "flat move source and destination are the same directory",
            ));
        }
        Ok(dirs)
    }
}

fn flat_path_missing(path: &Path) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error),
    }
}

/// Unlike dev/ino, these markers follow the directories across an unmount.
/// All tracked entries share these two markers until the outer move commits.
/// They are registered before creation and armed before any file can move.
#[derive(serde::Deserialize, serde::Serialize)]
struct FlatMoveBatch {
    token: [u8; 16],
    directories: FlatMoveDirs,
    armed: bool,
    files: HashMap<String, FlatMoveEntry>,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct FlatMoveEntry {
    digest: String,
    at_destination: bool,
}

#[derive(serde::Deserialize, serde::Serialize)]
struct FlatMoveProof {
    // Old or standalone relocations own their proof. Batch relocations borrow
    // the digest and directory markers from the move-wide record.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    digest: Option<String>,
    phase: FlatMovePhase,
}

#[derive(PartialEq, Eq, serde::Deserialize, serde::Serialize)]
enum FlatMovePhase {
    Preparing,
    Armed,
    Settled { published: bool },
}

fn flat_move_marker(dir: &Path, token: &[u8; 16], role: &str) -> PathBuf {
    dir.join(format!(
        ".fluxdown-bt-move-{}-{role}",
        uuid::Uuid::from_bytes(*token)
    ))
}

fn flat_move_markers(from: &Path, to: &Path, token: &[u8; 16]) -> [PathBuf; 2] {
    [
        flat_move_marker(from, token, "from"),
        flat_move_marker(to, token, "to"),
    ]
}

fn cleanup_flat_move_markers(
    from: &Path,
    to: &Path,
    token: &[u8; 16],
    directories: Option<&FlatMoveDirs>,
) -> std::io::Result<()> {
    for (dir, role, expected) in [
        (from, "from", directories.map(|dirs| &dirs.source)),
        (to, "to", directories.map(|dirs| &dirs.destination)),
    ] {
        FlatMoveDir::verify_marker_cleanup(dir, token, role, expected)?
            .clean_marker(dir, token, role)?;
    }
    Ok(())
}

fn has_flat_move_marker(path: &Path) -> std::io::Result<bool> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => Ok(meta.is_dir()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error),
    }
}

#[cfg(windows)]
fn open_empty_flat_move_marker(path: &Path) -> std::io::Result<std::fs::File> {
    let file = crate::bt_durability::open_rename_directory(path)?;
    if std::fs::read_dir(path)?.next().transpose()?.is_some() {
        return Err(std::io::ErrorKind::DirectoryNotEmpty.into());
    }
    Ok(file)
}

fn create_flat_move_marker(dir: &Path, path: &Path) -> std::io::Result<()> {
    #[cfg(windows)]
    if crate::bt_durability::require_local_ntfs(dir).is_ok() {
        let pinned_path = dir.canonicalize()?;
        let _pin = crate::bt_durability::pin_stage_parent(&pinned_path)?;
        let path = pinned_path.join(path.file_name().ok_or(std::io::ErrorKind::InvalidInput)?);
        if flat_path_missing(&path)? {
            let scratch = tempfile::tempdir_in(&pinned_path)?;
            let file = open_empty_flat_move_marker(scratch.path())?;
            return crate::bt_durability::rename_open_file(&file, &path, false);
        }
        // A Preparing journal does not prove an existing marker reached
        // stable storage. Reassert it by renaming the same open directory;
        // a crash halfway through can recreate the missing marker on retry.
        let file = open_empty_flat_move_marker(&path)?;
        let parked = path.with_extension(format!("preparing-{}", uuid::Uuid::new_v4()));
        crate::bt_durability::rename_open_file(&file, &parked, false)?;
        return crate::bt_durability::rename_open_file(&file, &path, false);
    }
    match std::fs::create_dir(path) {
        Ok(()) => {}
        Err(error)
            if error.kind() == std::io::ErrorKind::AlreadyExists && has_flat_move_marker(path)? => {
        }
        Err(error) => return Err(error),
    }
    sync_flat_move_dir(dir)
}

pub(crate) fn flat_move_digest(path: &Path, stamp: &FlatFileStamp) -> std::io::Result<String> {
    let (digest, file) =
        crate::file_hash::hash_verified_file(path, crate::file_hash::HashAlgorithm::Sha256, || {
            false
        })
        .map_err(std::io::Error::other)?;
    if !stamp.same_file(&FlatFileStamp::from_file(file.handle())?)
        || !FlatFileStamp::read(path)?.is_some_and(|current| stamp.same_file(&current))
    {
        return Err(std::io::ErrorKind::InvalidData.into());
    }
    Ok(digest)
}

/// At most one flat file is in flight per storage move, including rollback.
#[derive(serde::Deserialize, serde::Serialize)]
struct FlatRelocation {
    name: String,
    reverse: bool,
    source: FlatFileStamp,
    #[serde(default)]
    directories: Option<FlatMoveDirs>,
    #[serde(default)]
    rename_to_private: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    write_through: Option<FlatWriteThrough>,
    #[serde(alias = "copy")]
    private: Option<FlatPrivatePublication>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    proof: Option<FlatMoveProof>,
}

#[derive(Clone, Copy, serde::Deserialize, serde::Serialize)]
enum FlatWriteThrough {
    Parked,
    Copied,
}

impl FlatRelocation {
    fn token(&self) -> std::io::Result<&[u8; 16]> {
        self.private
            .as_ref()
            .map(|private| &private.token)
            .ok_or_else(|| std::io::ErrorKind::InvalidData.into())
    }

    #[cfg(windows)]
    fn source_tombstone(&self, from: &Path) -> std::io::Result<PathBuf> {
        Ok(from.join(format!(
            "{FLAT_PRIVATE_PUBLICATION_PREFIX}{}.retired",
            uuid::Uuid::from_bytes(*self.token()?)
        )))
    }

    fn markers(&self, from: &Path, to: &Path) -> std::io::Result<[PathBuf; 2]> {
        Ok(flat_move_markers(from, to, self.token()?))
    }
}

fn flat_move_waiting() -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::NotFound,
        "flat move is waiting for its original source and destination directories",
    )
}

fn flat_move_unverified(name: &str) -> std::io::Error {
    std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        format!("could not verify the flat move file '{name}' at its source or destination"),
    )
}

#[derive(serde::Deserialize, serde::Serialize)]
struct FlatStagePurge {
    directory: FlatMoveDir,
    same_save_volume: bool,
    #[serde(default)]
    link: bool,
    // Change the stored value on a retry even when all identities match:
    // an identical SQLite update can skip writing a WAL frame.
    #[serde(default)]
    commit_nonce: [u8; 16],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    retirement: Option<FlatStageRetirement>,
}

/// The NTFS proof binds the no-follow leaf, not a directory link's target.
/// It remains valid at either name while the write-through rename is pending.
#[derive(serde::Deserialize, serde::Serialize)]
struct FlatStageRetirement {
    parent: FlatMoveDir,
    entry: FlatMoveDir,
    anchor: Option<FlatPublicationAnchors>,
    settled: bool,
}

#[cfg(windows)]
impl FlatStageRetirement {
    fn entry(file: &std::fs::File) -> std::io::Result<FlatMoveDir> {
        Ok(FlatMoveDir {
            identity: crate::file_hash::handle_file_identity(file)?,
            created: Some(file.metadata()?.created()?),
        })
    }
}

enum FlatStageCleanup {
    Unanchored,
    Absent,
    Empty(FlatMoveDir),
    Retiring,
    Witnessed {
        purge: FlatStagePurge,
        save_directory: FlatMoveDir,
    },
}

impl FlatStagePurge {
    fn new(directory: FlatMoveDir, parent: &FlatMoveDir, link: bool) -> Self {
        Self {
            same_save_volume: directory.identity.0 == parent.identity.0,
            directory,
            link,
            commit_nonce: *uuid::Uuid::new_v4().as_bytes(),
            retirement: None,
        }
    }

    #[cfg(windows)]
    fn tombstone(&self, parent: &Path) -> PathBuf {
        parent.join(format!(
            "{FLAT_PRIVATE_PUBLICATION_PREFIX}{}.stage-retired",
            uuid::Uuid::from_bytes(self.commit_nonce)
        ))
    }

    #[cfg(windows)]
    fn clean_stage_tombstone(
        &self,
        path: &Path,
        verified: Option<std::fs::File>,
    ) -> std::io::Result<()> {
        use crate::bt_durability::{delete_open_file, open_rename_file, open_rename_stage};
        use std::io::Read as _;

        let retirement = self
            .retirement
            .as_ref()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        let file = if let Some(file) = verified {
            file
        } else {
            match open_rename_stage(path) {
                Ok((file, link)) => {
                    if link != self.link || FlatStageRetirement::entry(&file)? != retirement.entry {
                        return Ok(());
                    }
                    file
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
                Err(error) => return Err(error),
            }
        };
        if !self.link
            && let Some(anchors) = &retirement.anchor
            && let Some(token) = anchors.stage
        {
            let anchor = FlatPublicationStorage::stage_anchor(path, anchors.save);
            match open_rename_file(&anchor) {
                Ok(mut file) => {
                    let mut observed = [0; 16];
                    if file.metadata()?.len() != observed.len() as u64 {
                        return Err(flat_publication_waiting());
                    }
                    file.read_exact(&mut observed)?;
                    if token != observed {
                        return Err(flat_publication_waiting());
                    }
                    FlatCompletionPaths::verify_stage_anchor_only(path, &anchor)?;
                    delete_open_file(file)?;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error),
            }
        }
        // An unrecognized or nonempty directory must never be removed
        // recursively. FileDispositionInfo rejects a nonempty directory.
        delete_open_file(file)
    }

    fn inspect(
        previous: Option<&Self>,
        save_dir: &Path,
        stage_dir: &Path,
        anchor: Option<&(PathBuf, [u8; 16])>,
    ) -> std::io::Result<FlatStageCleanup> {
        let link = match std::fs::symlink_metadata(stage_dir) {
            Ok(meta) => meta.file_type().is_symlink(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                if previous.is_none_or(|purge| purge.link || purge.same_save_volume) {
                    return Ok(FlatStageCleanup::Absent);
                }
                return Err(flat_publication_waiting());
            }
            Err(error) => return Err(error),
        };
        if previous.is_some_and(|purge| purge.link != link) {
            return Err(flat_publication_waiting());
        }
        let directory = FlatMoveDir::read(stage_dir)?;
        if let Some((anchor, token)) = anchor {
            match read_flat_storage_anchor(anchor)? {
                // A surviving token proves the original staging even when
                // a remount has changed the identity in the old receipt.
                Some(observed) if observed == *token => {}
                None if !link && previous.is_some_and(|purge| purge.directory == directory) => {
                    return Ok(FlatStageCleanup::Empty(directory));
                }
                _ => return Err(flat_publication_waiting()),
            }
        } else if !link && previous.is_none() {
            return Ok(FlatStageCleanup::Unanchored);
        } else if !link || previous.is_some_and(|purge| purge.directory != directory) {
            return Err(flat_publication_waiting());
        }
        let save_directory = FlatMoveDir::read(save_dir)?;
        Ok(FlatStageCleanup::Witnessed {
            purge: Self::new(directory, &save_directory, link),
            save_directory,
        })
    }

    fn verify(
        &self,
        stage_dir: &Path,
        anchor: Option<&(PathBuf, [u8; 16])>,
    ) -> std::io::Result<()> {
        if std::fs::symlink_metadata(stage_dir)?
            .file_type()
            .is_symlink()
            != self.link
            || FlatMoveDir::read(stage_dir)? != self.directory
        {
            return Err(flat_publication_waiting());
        }
        if let Some((path, token)) = anchor
            && read_flat_storage_anchor(path)? != Some(*token)
        {
            return Err(flat_publication_waiting());
        }
        Ok(())
    }

    fn prepare_contents(
        &self,
        stage_dir: &Path,
        anchor: Option<&(PathBuf, [u8; 16])>,
        finishing: bool,
    ) -> std::io::Result<()> {
        self.verify(stage_dir, anchor)?;
        if !self.link {
            let (path, _) = anchor.ok_or(std::io::ErrorKind::InvalidData)?;
            if finishing {
                // A surviving anchor may refresh a receipt after remount,
                // but it cannot authorize a second recursive purge.
                FlatCompletionPaths::verify_stage_anchor_only(stage_dir, path)?;
            } else {
                FlatCompletionPaths::purge_stage_contents(stage_dir, Some(path))?;
            }
            self.verify(stage_dir, anchor)?;
        }
        Ok(())
    }
}

/// At most one verified public name is being retired by explicit deletion.
#[derive(serde::Deserialize, serde::Serialize)]
struct FlatOutputRetirement {
    name: String,
    token: [u8; 16],
    parent: FlatMoveDir,
    entry: FlatFileStamp,
    settled: bool,
}

#[cfg(windows)]
impl FlatOutputRetirement {
    fn tombstone(&self, parent: &Path) -> PathBuf {
        flat_output_tombstone(parent, self.token)
    }
}

#[cfg(windows)]
struct FlatOutputParent {
    path: PathBuf,
    binding: FlatMoveDir,
    _pin: std::fs::File,
}

#[cfg(windows)]
impl FlatOutputParent {
    fn pin(save_dir: &Path) -> std::io::Result<Self> {
        let path = save_dir.canonicalize()?;
        let pin = crate::bt_durability::pin_stage_parent(&path)?;
        let binding = FlatStageRetirement::entry(&pin)?;
        if binding.identity.1 == 0 || FlatMoveDir::read(save_dir)? != binding {
            return Err(flat_publication_waiting());
        }
        Ok(Self {
            path,
            binding,
            _pin: pin,
        })
    }
}

#[cfg(windows)]
const FLAT_OUTPUT_CLEANUP_PREFIX: &str = "bt_flat_output_cleanup_";

#[cfg(windows)]
#[derive(serde::Deserialize, serde::Serialize)]
struct FlatOutputCleanup<'a> {
    save_dir: Cow<'a, Path>,
    proof: FlatOutputCleanupProof,
}

#[cfg(windows)]
#[derive(serde::Deserialize, serde::Serialize)]
struct FlatOutputCleanupProof {
    token: [u8; 16],
    parent: FlatMoveDir,
    entry: FlatFileStamp,
    // Force a durable write even when a replay is re-registering the same proof.
    commit_nonce: [u8; 16],
}

#[cfg(windows)]
impl FlatOutputCleanupProof {
    fn key(&self) -> String {
        format!(
            "{FLAT_OUTPUT_CLEANUP_PREFIX}{}",
            uuid::Uuid::from_bytes(self.token)
        )
    }
}

#[cfg(windows)]
fn flat_output_tombstone(parent: &Path, token: [u8; 16]) -> PathBuf {
    parent.join(format!(
        ".fluxdown-bt-output-retired-{}",
        uuid::Uuid::from_bytes(token)
    ))
}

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

#[cfg(windows)]
pub(crate) async fn recover_flat_output_cleanups(db: &Db) {
    if let Err(error) = recover_flat_output_cleanups_with(db, |dir| {
        crate::bt_durability::WindowsVolumeBarrier::open(dir)?.sync()
    })
    .await
    {
        log_warn!("[BT] recover retired flat outputs: {error}");
    }
}

#[cfg(windows)]
async fn recover_flat_output_cleanups_with(
    db: &Db,
    confirm_unlink: impl Fn(&Path) -> std::io::Result<()> + Send + 'static,
) -> Result<(), DownloadError> {
    let records = db
        .list_config_with_prefix(FLAT_OUTPUT_CLEANUP_PREFIX)
        .await?;
    if records.is_empty() {
        return Ok(());
    }
    let confirmed = tokio::task::spawn_blocking(move || {
        let mut groups = HashMap::<PathBuf, Vec<(String, FlatOutputCleanupProof)>>::new();
        for (key, text) in records {
            match serde_json::from_str::<FlatOutputCleanup<'_>>(&text) {
                Ok(cleanup) if cleanup.proof.key() == key => {
                    groups
                        .entry(cleanup.save_dir.into_owned())
                        .or_default()
                        .push((key, cleanup.proof));
                }
                Ok(_) => log_warn!("[BT] retired flat output receipt has a mismatched key: {key}"),
                Err(error) => log_warn!("[BT] invalid retired flat output receipt {key}: {error}"),
            }
        }
        let mut confirmed = Vec::new();
        for (dir, batch) in groups {
            let Ok(parent) = FlatOutputParent::pin(&dir) else {
                continue;
            };
            let mut absent = Vec::new();
            for (key, proof) in batch {
                if proof.parent != parent.binding {
                    continue;
                }
                let tombstone = flat_output_tombstone(&parent.path, proof.token);
                if let Err(error) = unlink_owned_output_tombstone(&tombstone, &proof.entry) {
                    log_warn!(
                        "[BT] retain retired output cleanup for {}: {error}",
                        tombstone.display()
                    );
                    continue;
                }
                if flat_path_missing(&tombstone).is_ok_and(std::convert::identity) {
                    absent.push((key, tombstone));
                }
            }
            // Ordinary NTFS accounts can reclaim the payload without a
            // volume handle. Keep their receipts until an actual namespace
            // barrier can confirm absence, including on later replay.
            if absent.is_empty()
                || confirm_unlink(&parent.path).is_err()
                || !FlatMoveDir::read(&dir).is_ok_and(|current| current == parent.binding)
            {
                continue;
            }
            for (key, tombstone) in absent {
                if flat_path_missing(&tombstone).is_ok_and(std::convert::identity) {
                    confirmed.push(key);
                }
            }
        }
        confirmed
    })
    .await
    .map_err(|error| DownloadError::Other(error.to_string()))?;
    for key in confirmed {
        db.delete_config(&key).await?;
    }
    Ok(())
}

#[derive(serde::Deserialize, serde::Serialize)]
pub(crate) struct FlatCompletionPaths {
    info_hash: String,
    names: HashMap<PathBuf, String>,
    // Legacy `published` was only a list of names and cannot prove ownership.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    published_files: HashMap<String, FlatFileStamp>,
    // The intent identifies the file; the witness identifies the storage
    // on which either presence or absence can be trusted.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    publishing: HashMap<String, FlatFileStamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    direct_storage: Option<FlatPublicationStorage>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    private_publications: HashMap<String, FlatPrivatePublication>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relocation: Option<FlatRelocation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    move_batch: Option<FlatMoveBatch>,
    // Written after preparing a real directory or verifying a link.
    // A receipt never authorizes another recursive purge.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stage_purge: Option<FlatStagePurge>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    output_retirement: Option<FlatOutputRetirement>,
    #[serde(default, skip_serializing_if = "HashSet::is_empty")]
    rejected: HashSet<String>,
}

pub(crate) enum FlatDeletionDisposition {
    KeepOutputs,
    /// Names permitted by the manager's other-task ownership and reservation checks.
    Files(HashSet<String>),
}

impl FlatCompletionPaths {
    pub(crate) async fn load(db: &Db, task_id: &str) -> Result<Option<Self>, crate::db::DbError> {
        let raw = db.get_config(&Self::config_key(task_id)).await?;
        Self::decode(task_id, raw.as_deref())
    }

    pub(crate) fn decode(
        task_id: &str,
        raw: Option<&str>,
    ) -> Result<Option<Self>, crate::db::DbError> {
        raw.map(|text| {
            serde_json::from_str(text).map_err(|error| {
                crate::db::DbError::InvalidConfig(format!(
                    "flat completion journal for {task_id}: {error}"
                ))
            })
        })
        .transpose()
    }

    pub(crate) async fn save(&self, db: &Db, task_id: &str) -> Result<(), DownloadError> {
        self.save_with(db, task_id, false).await
    }

    /// Persist proof before a storage operation can make it the only way to
    /// recover a staged name or recognize an already published output.
    pub(crate) async fn save_durable(&self, db: &Db, task_id: &str) -> Result<(), DownloadError> {
        self.save_with(db, task_id, true).await
    }

    async fn save_with(&self, db: &Db, task_id: &str, durable: bool) -> Result<(), DownloadError> {
        let json = self.encode().map_err(|error| {
            DownloadError::Other(format!("record flat completion paths: {error}"))
        })?;
        let key = Self::config_key(task_id);
        if durable {
            db.set_config_durable(&key, &json).await?;
        } else {
            db.set_config(&key, &json).await?;
        }
        Ok(())
    }

    pub(crate) fn config_key(task_id: &str) -> String {
        format!("bt_completion_flat_{task_id}")
    }

    pub(crate) fn encode(&self) -> Result<String, serde_json::Error> {
        serde_json::to_string(self)
    }

    pub(crate) fn take_move_batch(&mut self) -> Option<([u8; 16], [FlatMoveDir; 2])> {
        self.move_batch.take().map(|batch| {
            let FlatMoveDirs {
                source,
                destination,
            } = batch.directories;
            (batch.token, [source, destination])
        })
    }

    pub(crate) fn prepare_move_batch(
        &mut self,
        from: &Path,
        to: &Path,
        names: &[String],
        stage: &Path,
        resume: bool,
        save: &dyn Fn(&Self) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        if self.deletion_pending() {
            return Err(flat_publication_waiting());
        }
        if self.move_batch.is_none() {
            let mut names = names
                .iter()
                .filter(|name| self.published_files.contains_key(*name) && from.join(name) != stage)
                .peekable();
            if names.peek().is_none() {
                return Ok(());
            }
            let directories = FlatMoveDirs::read(from, to)?;
            let mut prepared = Vec::new();
            for name in names {
                let src = from.join(name);
                let (path, stamp, at_destination) = match self.owned_file(name, &src)? {
                    Some(stamp) => (src, stamp, false),
                    None if resume => {
                        let dst = to.join(name);
                        let stamp = self
                            .owned_file(name, &dst)?
                            .ok_or_else(|| flat_move_unverified(name))?;
                        (dst, stamp, true)
                    }
                    // No longer ours before a fresh move touched any files.
                    // Leave it in place, as when the preview omits it.
                    None => continue,
                };
                let digest = flat_move_digest(&path, &stamp)?;
                prepared.push((
                    name,
                    stamp,
                    FlatMoveEntry {
                        digest,
                        at_destination,
                    },
                ));
            }
            if FlatMoveDirs::read(from, to)? != directories {
                return Err(flat_move_waiting());
            }
            let mut files = HashMap::with_capacity(prepared.len());
            for (name, stamp, entry) in prepared {
                *self
                    .published_files
                    .get_mut(name)
                    .ok_or_else(|| flat_move_unverified(name))? = stamp;
                files.insert(name.clone(), entry);
            }
            self.move_batch = Some(FlatMoveBatch {
                token: *uuid::Uuid::new_v4().as_bytes(),
                directories,
                armed: false,
                files,
            });
            save(self)?;
        }
        let batch = self
            .move_batch
            .as_ref()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        let directories = FlatMoveDirs::read(from, to)?;
        let source_changed = directories.source != batch.directories.source;
        let destination_changed = directories.destination != batch.directories.destination;
        for (dir, marker, changed) in [
            (
                from,
                flat_move_marker(from, &batch.token, "from"),
                source_changed,
            ),
            (
                to,
                flat_move_marker(to, &batch.token, "to"),
                destination_changed,
            ),
        ] {
            if !batch.armed && !changed {
                create_flat_move_marker(dir, &marker)?;
            }
            if !has_flat_move_marker(&marker)? {
                return Err(flat_move_waiting());
            }
        }
        let mut refreshed = Vec::new();
        if source_changed || destination_changed {
            for (name, entry) in &batch.files {
                let (dir, changed) = if entry.at_destination {
                    (to, destination_changed)
                } else {
                    (from, source_changed)
                };
                if !changed {
                    continue;
                }
                let path = dir.join(name);
                let recorded = self
                    .published_files
                    .get(name)
                    .ok_or_else(|| flat_move_unverified(name))?;
                let observed =
                    FlatFileStamp::read(&path)?.ok_or_else(|| flat_move_unverified(name))?;
                if !recorded.same_metadata(&observed)
                    || flat_move_digest(&path, &observed)? != entry.digest
                {
                    return Err(flat_move_unverified(name));
                }
                if !recorded.same_file(&observed) {
                    refreshed.push((name.as_str(), observed));
                }
            }
        }
        if FlatMoveDirs::read(from, to)? != directories {
            return Err(flat_move_waiting());
        }
        if !batch.armed || source_changed || destination_changed {
            for (name, stamp) in refreshed {
                *self
                    .published_files
                    .get_mut(name)
                    .ok_or_else(|| flat_move_unverified(name))? = stamp;
            }
            let batch = self
                .move_batch
                .as_mut()
                .ok_or(std::io::ErrorKind::InvalidData)?;
            batch.armed = true;
            batch.directories = directories;
            save(self)?;
        }
        Ok(())
    }

    fn relocation_matches_file(
        &self,
        path: &Path,
        recorded: &FlatFileStamp,
        observed: &FlatFileStamp,
        directory_changed: bool,
        renamed: bool,
    ) -> std::io::Result<bool> {
        if !directory_changed && recorded.same_file(observed) {
            return Ok(true);
        }
        #[cfg(windows)]
        if recorded.identity.0 == observed.identity.0
            && crate::bt_durability::require_local_ntfs(flat_path_parent(path)?).is_ok()
        {
            return recorded.matches_ntfs_publication(path, observed, self.relocation_digest()?);
        }
        let fallback = if directory_changed {
            recorded.same_metadata(observed)
        } else {
            renamed && recorded.same_volume_and_metadata(observed)
        };
        if !fallback {
            return Ok(false);
        }
        match self.relocation_digest()? {
            Some(digest) => Ok(flat_move_digest(path, observed)? == digest),
            None => Ok(!directory_changed),
        }
    }

    fn relocation_digest(&self) -> std::io::Result<Option<&str>> {
        let pending = self
            .relocation
            .as_ref()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        Ok(pending
            .proof
            .as_ref()
            .and_then(|proof| proof.digest.as_deref())
            .or_else(|| {
                self.move_batch
                    .as_ref()
                    .and_then(|batch| batch.files.get(&pending.name))
                    .map(|entry| entry.digest.as_str())
            }))
    }

    fn relocation_matches_link_pair(
        &self,
        path: &Path,
        other: &Path,
        recorded: &FlatFileStamp,
        observed: &FlatFileStamp,
        remounted: bool,
    ) -> std::io::Result<bool> {
        if !FlatFileStamp::read(other)?.is_some_and(|stamp| observed.same_file(&stamp))
            || !recorded.same_metadata(observed)
        {
            return Ok(false);
        }
        match self.relocation_digest()? {
            Some(digest) => Ok((remounted || recorded.same_file(observed))
                && flat_move_digest(path, observed)? == digest),
            None => Ok(!remounted && recorded.same_file(observed)),
        }
    }

    fn relocation_markers(&self, from: &Path, to: &Path) -> std::io::Result<[PathBuf; 2]> {
        let pending = self
            .relocation
            .as_ref()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        if let Some(batch) = &self.move_batch
            && pending
                .proof
                .as_ref()
                .is_some_and(|proof| proof.digest.is_none())
        {
            if pending.reverse {
                let [original, target] = flat_move_markers(to, from, &batch.token);
                return Ok([target, original]);
            }
            return Ok(flat_move_markers(from, to, &batch.token));
        }
        pending.markers(from, to)
    }

    fn plan_publications(&mut self, moves: &[CompletionMove]) -> std::io::Result<()> {
        let mut claims = moves.iter().filter_map(|item| {
            let name = item.dst.file_name()?.to_str()?;
            let stamp = FlatFileStamp::read(&item.src).ok()??;
            (stamp.len == item.expected_len).then_some((item, name, stamp))
        });
        if let Some((item, name, stamp)) = claims.next() {
            let (save_dir, stage_dir) = item.flat_dirs()?;
            self.direct_storage =
                Some(FlatPublicationStorage::register(save_dir, stage_dir, true)?);
            self.publishing.insert(name.to_owned(), stamp);
            self.publishing
                .extend(claims.map(|(_, name, stamp)| (name.to_owned(), stamp)));
        }
        Ok(())
    }

    fn verify_direct_storage(&self, save_dir: &Path, stage_dir: &Path) -> std::io::Result<bool> {
        self.direct_storage
            .as_ref()
            .ok_or_else(flat_publication_waiting)?
            .verify(save_dir, stage_dir, true)
    }

    /// Observe ownership without touching disk data (also used by Move storage's
    /// live preview). Save the reconciled journal before cleaning private files.
    pub(crate) fn reconcile(&mut self, save_dir: &Path, stage_dir: &Path) -> std::io::Result<bool> {
        if self.deletion_pending() {
            return Err(flat_publication_waiting());
        }
        // A disconnected mount (with or without a placeholder directory)
        // cannot tell us whether the original staged name was consumed.
        let legacy_direct = !self.publishing.is_empty() && self.direct_storage.is_none();
        let direct_remounted =
            self.direct_storage.is_some() && self.verify_direct_storage(save_dir, stage_dir)?;
        for pending in self.private_publications.values() {
            pending.verify_storage(save_dir, stage_dir)?;
        }
        let mut published = false;
        for (name, stamp) in self.publishing.drain() {
            if !crate::naming::is_safe_filename_component(&name) {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            if let Some(dst) = FlatFileStamp::read(&save_dir.join(&name))?
                && (stamp.same_file(&dst)
                    || (direct_remounted
                        && stamp.identity.1 != 0
                        && stamp.identity.1 == dst.identity.1
                        && stamp.same_metadata(&dst)))
            {
                self.published_files.insert(name, dst);
                published = true;
            } else if legacy_direct {
                // Old records have no mount witness; only a positive file
                // identity at the original staged name can resolve this one.
                let staged = self
                    .names
                    .iter()
                    .filter(|(_, target)| *target == &name)
                    .find_map(|(path, _)| {
                        path.to_str()
                            .filter(|part| crate::naming::is_safe_filename_component(part))
                    });
                if let Some(staged) = staged
                    && FlatFileStamp::read(&stage_dir.join(staged))?
                        .is_some_and(|current| stamp.same_file(&current))
                {
                    continue;
                }
                return Err(flat_publication_waiting());
            }
        }
        for (name, pending) in &mut self.private_publications {
            if let Some(stamp) = pending.ready.take()
                && crate::naming::is_safe_filename_component(name)
            {
                let path = save_dir.join(name);
                let Some(dst) = FlatFileStamp::read(&path)? else {
                    continue;
                };
                // Windows filesystems such as FAT can change the file ID when
                // a directory entry moves. The consumed, journaled private
                // source distinguishes publication from an occupied destination.
                #[cfg(windows)]
                let local_ntfs = stamp.identity.0 == dst.identity.0
                    && crate::bt_durability::require_local_ntfs(save_dir).is_ok();
                #[cfg(not(windows))]
                let local_ntfs = false;
                let proven = if stamp.same_file(&dst) {
                    true
                } else if !pending.deletion_bindings_consumed(save_dir, stage_dir)? {
                    false
                } else if local_ntfs {
                    #[cfg(windows)]
                    {
                        stamp.matches_ntfs_publication(&path, &dst, pending.digest.as_deref())?
                    }
                    #[cfg(not(windows))]
                    false
                } else if stamp.same_metadata(&dst) {
                    match &pending.digest {
                        Some(digest) => flat_move_digest(&path, &dst)? == *digest,
                        None => stamp.same_volume_and_metadata(&dst),
                    }
                } else {
                    false
                };
                if proven {
                    self.published_files.insert(name.clone(), dst);
                    published = true;
                }
            }
        }
        Ok(published)
    }

    #[cfg(windows)]
    fn replay_windows_publications(
        &mut self,
        save_dir: &Path,
        stage_dir: &Path,
    ) -> std::io::Result<()> {
        self.replay_windows_publications_with_rename(
            save_dir,
            stage_dir,
            crate::bt_durability::rename_open_file,
        )
    }

    #[cfg(windows)]
    fn replay_windows_publications_with_rename(
        &mut self,
        save_dir: &Path,
        stage_dir: &Path,
        rename: impl Fn(&std::fs::File, &Path, bool) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let mut confirmed = Vec::new();
        for (name, pending) in &self.private_publications {
            pending.verify_storage(save_dir, stage_dir)?;
            if let Some(source) = &pending.source
                && (pending.staged.is_some()
                    || crate::bt_durability::require_local_ntfs(stage_dir).is_ok())
            {
                if !crate::naming::is_safe_filename_component(source)
                    || !crate::naming::is_safe_filename_component(name)
                {
                    return Err(std::io::ErrorKind::InvalidData.into());
                }
                let original = stage_dir.join(source);
                let public = save_dir.join(name);
                let private = pending.path(save_dir, stage_dir);
                if let Some(ready) = &pending.ready {
                    if flat_path_missing(&original)?
                        && let Some(stamp) = reassert_windows_flat_binding_with_parked_rename(
                            &public,
                            &private,
                            |path, observed| {
                                ready.matches_ntfs_publication(
                                    path,
                                    observed,
                                    pending.digest.as_deref(),
                                )
                            },
                            |file, dst| match rename(file, dst, false) {
                                // Only the first rename of a proven parked file may
                                // decline publication. Restore it below so the next
                                // completion attempt can fall back to copying.
                                Err(error)
                                    if error.kind() == std::io::ErrorKind::CrossesDevices =>
                                {
                                    Ok(false)
                                }
                                result => result.map(|()| true),
                            },
                        )?
                    {
                        pending.verify_storage(save_dir, stage_dir)?;
                        confirmed.push((name.clone(), Some(stamp)));
                        continue;
                    }
                    if let Some(dst) = FlatFileStamp::read(&public)?
                        && ready.matches_ntfs_publication(
                            &public,
                            &dst,
                            pending.digest.as_deref(),
                        )?
                    {
                        // The final name looks owned, but another staged
                        // binding prevented safe replay.
                        return Err(flat_publication_waiting());
                    }
                }
                cleanup_private_publication(pending, save_dir, stage_dir)?;
                confirmed.push((name.clone(), None));
                continue;
            }
            let Some(ready) = &pending.ready else {
                continue;
            };
            if !crate::naming::is_safe_filename_component(name) {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            let public = save_dir.join(name);
            let private = pending.path(save_dir, stage_dir);
            if pending.source.is_none() && !flat_path_missing(&private.with_extension("copying"))? {
                continue;
            }
            if let Some(stamp) =
                reassert_windows_flat_binding(&public, &private, |path, observed| {
                    ready.matches_ntfs_publication(path, observed, pending.digest.as_deref())
                })?
            {
                pending.verify_storage(save_dir, stage_dir)?;
                confirmed.push((name.clone(), Some(stamp)));
            }
        }
        for (name, stamp) in confirmed {
            // The final binding or the original staged binding is durable.
            self.private_publications.remove(&name);
            if let Some(stamp) = stamp {
                self.published_files.insert(name, stamp);
            }
        }
        Ok(())
    }

    pub(crate) async fn recover(
        mut self,
        db: &Db,
        task_id: &str,
        save_dir: PathBuf,
        stage_dir: PathBuf,
    ) -> Result<Self, DownloadError> {
        if self.deletion_pending() {
            return Err(flat_publication_waiting().into());
        }
        if self.publishing.is_empty() && self.private_publications.is_empty() {
            return Ok(self);
        }
        let (this, save_dir, stage_dir) = tokio::task::spawn_blocking(move || {
            let had_direct = !self.publishing.is_empty();
            let legacy_dirs = (had_direct && self.direct_storage.is_none())
                .then(|| FlatMoveDirs::read(&stage_dir, &save_dir))
                .transpose()?;
            #[cfg(windows)]
            self.replay_windows_publications(&save_dir, &stage_dir)?;
            if self.reconcile(&save_dir, &stage_dir)? {
                // The final name must be durable before disarming cleanup
                // evidence or removing an extra link to the private file.
                sync_flat_move_dir(&save_dir)?;
                if had_direct {
                    sync_flat_move_dir(&stage_dir)?;
                }
            }
            if let Some(dirs) = legacy_dirs
                && FlatMoveDirs::read(&stage_dir, &save_dir)? != dirs
            {
                return Err(flat_publication_waiting());
            }
            if had_direct && self.direct_storage.is_some() {
                self.verify_direct_storage(&save_dir, &stage_dir)?;
                self.direct_storage = None;
            }
            for pending in self.private_publications.values() {
                pending.verify_storage(&save_dir, &stage_dir)?;
            }
            Ok::<_, std::io::Error>((self, save_dir, stage_dir))
        })
        .await
        .map_err(|error| DownloadError::Other(error.to_string()))??;
        // Disarm the intents durably before removing a private source, so
        // another interruption cannot make cleanup look like publication.
        this.save_durable(db, task_id).await?;
        if this.private_publications.is_empty() {
            return Ok(this);
        }
        let this = tokio::task::spawn_blocking(move || {
            let mut this = this;
            for pending in this.private_publications.values() {
                cleanup_private_publication(pending, &save_dir, &stage_dir)?;
            }
            this.private_publications.clear();
            Ok::<_, std::io::Error>(this)
        })
        .await
        .map_err(|error| DownloadError::Other(error.to_string()))??;
        this.save_durable(db, task_id).await?;
        Ok(this)
    }

    pub(crate) fn tracked_deletion_names(&self) -> impl Iterator<Item = &str> {
        self.names
            .values()
            .chain(self.published_files.keys())
            .chain(self.publishing.keys())
            .chain(self.private_publications.keys())
            .map(String::as_str)
    }

    pub(crate) fn tracks_deletion_name(&self, name: &str) -> bool {
        self.published_files.contains_key(name)
            || self.publishing.contains_key(name)
            || self.private_publications.contains_key(name)
            || self.names.values().any(|own_name| own_name == name)
    }

    pub(crate) fn deletion_pending(&self) -> bool {
        self.stage_purge.is_some()
            || self.output_retirement.is_some()
            || self
                .private_publications
                .values()
                .any(|pending| pending.deletion_disarmed)
    }

    /// Delete never restores or publishes a private staged file. Keep the
    /// journal until the caller deletes the task row after successful cleanup.
    pub(crate) async fn cleanup_for_deletion(
        self,
        db: &Db,
        task_id: &str,
        save_dir: &str,
        disposition: FlatDeletionDisposition,
    ) -> Result<(), DownloadError> {
        let runtime = tokio::runtime::Handle::current();
        let db = db.clone();
        let stage_dir = bt_stage_dir(save_dir, task_id);
        let save_dir = PathBuf::from(save_dir);
        let journal_key = Self::config_key(task_id);
        tokio::task::spawn_blocking(move || {
            #[cfg(windows)]
            let mut registered_output = None;
            self.delete_flat_files(&save_dir, &stage_dir, disposition, |paths| {
                let json = paths.encode().map_err(std::io::Error::other)?;
                #[cfg(windows)]
                if let Some(retired) = paths
                    .output_retirement
                    .as_ref()
                    .filter(|retired| retired.settled && registered_output != Some(retired.token))
                {
                    let cleanup = FlatOutputCleanup {
                        save_dir: Cow::Borrowed(save_dir.as_path()),
                        proof: FlatOutputCleanupProof {
                            token: retired.token,
                            parent: retired.parent.clone(),
                            entry: retired.entry.clone(),
                            commit_nonce: *uuid::Uuid::new_v4().as_bytes(),
                        },
                    };
                    let key = cleanup.proof.key();
                    let proof = serde_json::to_string(&cleanup).map_err(std::io::Error::other)?;
                    runtime
                        .block_on(
                            db.commit_config_cleanup_handoff([
                                (&journal_key, &json),
                                (&key, &proof),
                            ]),
                        )
                        .map_err(std::io::Error::other)?;
                    registered_output = Some(retired.token);
                    return Ok(());
                }
                runtime
                    .block_on(db.set_config_durable(&journal_key, &json))
                    .map_err(std::io::Error::other)
            })
        })
        .await
        .map_err(|error| DownloadError::Other(error.to_string()))??;
        Ok(())
    }

    fn delete_flat_files(
        mut self,
        save_dir: &Path,
        stage_dir: &Path,
        disposition: FlatDeletionDisposition,
        mut save: impl FnMut(&Self) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        if self.relocation.is_some() || self.move_batch.is_some() {
            return Err(flat_move_waiting());
        }
        let finishing = self.stage_purge.is_some();
        let mut has_stage_witness = self.direct_storage.is_some();
        let mut anchor = None;
        #[cfg(windows)]
        let mut stage_anchors = self
            .direct_storage
            .as_ref()
            .and_then(|storage| storage.anchors.clone());
        let direct_remounted = if let Some(storage) = &self.direct_storage {
            anchor = storage.deletion_anchor(stage_dir);
            storage.verify_for_deletion(save_dir, stage_dir, true, finishing)?
        } else {
            false
        };
        for pending in self.private_publications.values() {
            let storage = pending
                .storage
                .as_ref()
                .ok_or_else(flat_publication_waiting)?;
            let with_stage = pending.source.is_some() || storage.stage.is_some();
            has_stage_witness |= with_stage;
            storage.verify_for_deletion(save_dir, stage_dir, with_stage, finishing)?;
            if anchor.is_none() {
                anchor = storage.deletion_anchor(stage_dir);
                #[cfg(windows)]
                if anchor.is_some() {
                    stage_anchors = storage.anchors.clone();
                }
            }
            if !finishing || pending.source.is_none() {
                pending.verify_delete_bindings(save_dir, stage_dir)?;
            }
        }
        let stage_cleanup = if self
            .stage_purge
            .as_ref()
            .is_some_and(|purge| purge.retirement.is_some())
        {
            FlatStageCleanup::Retiring
        } else if has_stage_witness {
            FlatStagePurge::inspect(
                self.stage_purge.as_ref(),
                save_dir,
                stage_dir,
                anchor.as_ref(),
            )?
        } else if finishing {
            return Err(std::io::ErrorKind::InvalidData.into());
        } else if flat_path_missing(stage_dir)? {
            FlatStageCleanup::Absent
        } else {
            FlatStageCleanup::Unanchored
        };
        #[cfg(windows)]
        let local_ntfs = match crate::bt_durability::require_local_ntfs(save_dir) {
            Ok(()) => true,
            Err(error) if error.kind() == std::io::ErrorKind::Unsupported => false,
            Err(error) => return Err(error),
        };
        #[cfg(windows)]
        let fallback = match local_ntfs {
            true if !finishing || !matches!(stage_cleanup, FlatStageCleanup::Absent) => None,
            false if matches!(stage_cleanup, FlatStageCleanup::Retiring) => {
                return Err(std::io::ErrorKind::Unsupported.into());
            }
            // Non-NTFS storage (or a legacy already-unlinked NTFS stage)
            // needs a working volume barrier. Prove it before deleting.
            _ => {
                let directory = FlatMoveDir::read(save_dir)?;
                let volume = crate::bt_durability::WindowsVolumeBarrier::open(save_dir)?;
                if FlatMoveDir::read(save_dir)? != directory {
                    return Err(flat_publication_waiting());
                }
                volume.sync()?;
                Some((directory, volume))
            }
        };
        #[cfg(not(any(unix, windows)))]
        crate::bt_durability::sync_dir(save_dir)?;
        let names = match disposition {
            FlatDeletionDisposition::Files(names) => Some(names),
            FlatDeletionDisposition::KeepOutputs => None,
        };
        #[cfg(windows)]
        let mut names = names;
        #[cfg(windows)]
        let output_parent = if local_ntfs
            && (self.output_retirement.is_some() || names.as_ref().is_some_and(|n| !n.is_empty()))
        {
            Some(FlatOutputParent::pin(save_dir)?)
        } else {
            None
        };
        #[cfg(windows)]
        if let Some(pending) = self.output_retirement.as_ref() {
            let parent = output_parent
                .as_ref()
                .ok_or(std::io::ErrorKind::Unsupported)?;
            let permitted = names
                .as_mut()
                .is_some_and(|names| names.remove(&pending.name));
            if !pending.settled && !permitted {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    "finish the interrupted output deletion before keeping its files",
                ));
            }
            self.finish_output_retirement(parent, None, &mut save)?;
        }
        #[cfg(not(windows))]
        if self.output_retirement.is_some() {
            return Err(std::io::ErrorKind::Unsupported.into());
        }
        if let Some(names) = names {
            // Prove public ownership before deleting any scratch name.
            for name in names {
                if !crate::naming::is_safe_filename_component(&name) {
                    continue;
                }
                if let Some((path, stamp)) =
                    self.deletion_output(save_dir, stage_dir, &name, direct_remounted)?
                {
                    #[cfg(windows)]
                    if let Some(parent) = &output_parent {
                        self.retire_output(parent, name, &stamp, &mut save)?;
                        continue;
                    }
                    remove_flat_deletion_output(&path, &stamp)?;
                }
            }
        }
        // Removing staging ourselves cannot provide evidence that an
        // interrupted publication consumed one of its own private names.
        if self.disarm_deletion_proofs(save_dir, stage_dir)? {
            save(&self)?;
        }
        for pending in self.private_publications.values() {
            if pending.source.is_none() {
                cleanup_private_publication(pending, save_dir, stage_dir)?;
            }
        }
        #[cfg(windows)]
        let sync_parent = match fallback {
            Some((directory, volume)) => {
                let verify_parent = move || {
                    if FlatMoveDir::read(save_dir)? != directory {
                        return Err(flat_publication_waiting());
                    }
                    Ok(())
                };
                verify_parent()?;
                move || {
                    verify_parent()?;
                    volume.sync()
                }
            }
            None => {
                let anchors = match &stage_cleanup {
                    FlatStageCleanup::Witnessed { purge, .. } if !purge.link => stage_anchors,
                    _ => None,
                };
                return self.finish_stage_ntfs(
                    stage_cleanup,
                    save_dir,
                    stage_dir,
                    anchor.as_ref(),
                    anchors,
                    &mut save,
                );
            }
        };
        #[cfg(not(windows))]
        let sync_parent = || crate::bt_durability::sync_dir(save_dir);
        self.finish_stage_unlink(
            stage_cleanup,
            save_dir,
            stage_dir,
            anchor.as_ref(),
            save,
            sync_parent,
        )
    }

    #[cfg(windows)]
    fn retire_output(
        &mut self,
        parent: &FlatOutputParent,
        name: String,
        stamp: &FlatFileStamp,
        save: &mut impl FnMut(&Self) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        use crate::bt_durability::open_rename_file;

        let file = match open_rename_file(&parent.path.join(&name)) {
            Ok(file) => file,
            // A foreign reparse point/nonfile or absence is not ours.
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::InvalidInput | std::io::ErrorKind::NotFound
                ) =>
            {
                return Ok(());
            }
            Err(error) => return Err(error),
        };
        let entry = FlatFileStamp::from_file(&file)?;
        if !stamp.same_owner(&entry) {
            return Ok(());
        }
        self.output_retirement = Some(FlatOutputRetirement {
            name,
            token: *uuid::Uuid::new_v4().as_bytes(),
            parent: parent.binding.clone(),
            entry,
            settled: false,
        });
        save(self)?;
        self.finish_output_retirement(parent, Some(file), save)
    }

    #[cfg(windows)]
    fn finish_output_retirement(
        &mut self,
        parent: &FlatOutputParent,
        opened: Option<std::fs::File>,
        save: &mut impl FnMut(&Self) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        use crate::bt_durability::{delete_open_file, open_rename_file, rename_open_file};

        let pending = self
            .output_retirement
            .as_ref()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        if pending.parent != parent.binding
            || !crate::naming::is_safe_filename_component(&pending.name)
        {
            return Err(flat_publication_waiting());
        }
        let tombstone = pending.tombstone(&parent.path);
        if pending.settled {
            // Also register a cleanup proof when replaying an older settled
            // journal written before independent receipts were available.
            save(self)?;
            return unlink_owned_output_tombstone(&tombstone, &pending.entry);
        }
        let public = parent.path.join(&pending.name);
        let file = if let Some(file) = opened {
            file
        } else {
            let parked = flat_path_missing(&public)?;
            let file = open_rename_file(if parked { &tombstone } else { &public })?;
            if !pending.entry.same_owner(&FlatFileStamp::from_file(&file)?) {
                return Err(flat_publication_waiting());
            }
            if parked {
                // Reassert the retirement using the exact journaled file.
                // Appearance of either name is not a durability receipt.
                rename_open_file(&file, &public, false)?;
            }
            file
        };
        rename_open_file(&file, &tombstone, false)?;
        if !flat_path_missing(&public)? {
            return Err(flat_publication_waiting());
        }
        let pending = self
            .output_retirement
            .as_mut()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        pending.entry = FlatFileStamp::from_file(&file)?;
        pending.settled = true;
        // Commit the independent cleanup receipt with settlement before
        // attempting an unlink that can be lost even after this task is gone.
        save(self)?;
        delete_open_file(file)
    }

    fn finish_stage_unlink(
        &mut self,
        cleanup: FlatStageCleanup,
        save_dir: &Path,
        stage_dir: &Path,
        anchor: Option<&(PathBuf, [u8; 16])>,
        save: impl FnOnce(&Self) -> std::io::Result<()>,
        sync_parent: impl FnOnce() -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let finishing = self.stage_purge.is_some();
        match cleanup {
            FlatStageCleanup::Unanchored => match std::fs::remove_dir_all(stage_dir) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
                result => result,
            },
            FlatStageCleanup::Absent => Ok(()),
            FlatStageCleanup::Retiring => Err(std::io::ErrorKind::Unsupported.into()),
            FlatStageCleanup::Empty(directory) => {
                // An ID may be recycled after the anchor is gone. Never
                // recurse or delete any entries using the receipt alone.
                if std::fs::symlink_metadata(stage_dir)?
                    .file_type()
                    .is_symlink()
                    || FlatMoveDir::read(stage_dir)? != directory
                {
                    return Err(flat_publication_waiting());
                }
                std::fs::remove_dir(stage_dir)
            }
            FlatStageCleanup::Witnessed {
                purge,
                save_directory,
            } => {
                if FlatMoveDir::read(save_dir)? != save_directory {
                    return Err(flat_publication_waiting());
                }
                purge.prepare_contents(stage_dir, anchor, finishing)?;
                self.stage_purge = Some(purge);
                // Retry the journal barrier before dropping any witness.
                save(self)?;
                let purge = self
                    .stage_purge
                    .as_ref()
                    .ok_or(std::io::ErrorKind::InvalidData)?;
                if FlatMoveDir::read(save_dir)? != save_directory {
                    return Err(flat_publication_waiting());
                }
                purge.verify(stage_dir, anchor)?;
                if purge.link {
                    #[cfg(windows)]
                    {
                        std::fs::remove_dir(stage_dir)
                    }
                    #[cfg(not(windows))]
                    {
                        std::fs::remove_file(stage_dir)
                    }
                } else {
                    let (path, _) = anchor.ok_or(std::io::ErrorKind::InvalidData)?;
                    std::fs::remove_file(path)?;
                    std::fs::remove_dir(stage_dir)
                }
            }
        }?;
        // Absence on replay may be the result of an earlier unlink whose
        // directory barrier failed. Keep the task journal until this succeeds.
        sync_parent()
    }

    #[cfg(windows)]
    fn finish_stage_ntfs(
        &mut self,
        cleanup: FlatStageCleanup,
        save_dir: &Path,
        stage_dir: &Path,
        anchor: Option<&(PathBuf, [u8; 16])>,
        anchors: Option<FlatPublicationAnchors>,
        save: &mut impl FnMut(&Self) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        use crate::bt_durability::{open_rename_stage, pin_stage_parent};

        if matches!(cleanup, FlatStageCleanup::Absent) {
            // No earlier unlink is pending: this task never armed retirement.
            return Ok(());
        }
        let pinned_path = save_dir.canonicalize()?;
        let pin = pin_stage_parent(&pinned_path)?;
        let parent = FlatStageRetirement::entry(&pin)?;
        let verify_parent = || {
            if parent.identity.1 == 0 || FlatMoveDir::read(save_dir)? != parent {
                return Err(flat_publication_waiting());
            }
            Ok(())
        };
        verify_parent()?;
        let stage_name = stage_dir
            .file_name()
            .ok_or(std::io::ErrorKind::InvalidInput)?;
        let stage = pinned_path.join(stage_name);
        let open_stage = || {
            let (file, link) = open_rename_stage(&stage)?;
            let entry = FlatStageRetirement::entry(&file)?;
            if entry.identity.1 == 0 || entry.identity.0 != parent.identity.0 {
                return Err(flat_publication_waiting());
            }
            Ok((file, link, entry))
        };

        let (file, entry, mut purge, anchors) = match cleanup {
            FlatStageCleanup::Absent => return Ok(()),
            FlatStageCleanup::Retiring => {
                self.commit_stage_retirement(&pinned_path, &stage, &parent, None, save)?;
                return verify_parent();
            }
            FlatStageCleanup::Unanchored => {
                let (file, link, entry) = open_stage()?;
                if !link {
                    Self::purge_stage_contents(&stage, None)?;
                }
                let purge = FlatStagePurge::new(entry.clone(), &parent, link);
                (file, entry, purge, None)
            }
            FlatStageCleanup::Empty(directory) => {
                let (file, link, entry) = open_stage()?;
                if link || entry != directory {
                    return Err(flat_publication_waiting());
                }
                if std::fs::read_dir(&stage)?.next().transpose()?.is_some() {
                    return Err(std::io::ErrorKind::DirectoryNotEmpty.into());
                }
                let purge = FlatStagePurge::new(directory, &parent, false);
                (file, entry, purge, None)
            }
            FlatStageCleanup::Witnessed {
                purge,
                save_directory,
            } => {
                let (file, link, entry) = open_stage()?;
                if save_directory != parent
                    || purge.link != link
                    || (!link && purge.directory != entry)
                {
                    return Err(flat_publication_waiting());
                }
                let anchor = anchor
                    .map(|(path, token)| {
                        let name = path.file_name().ok_or(std::io::ErrorKind::InvalidData)?;
                        Ok::<_, std::io::Error>((stage.join(name), *token))
                    })
                    .transpose()?;
                purge.prepare_contents(&stage, anchor.as_ref(), self.stage_purge.is_some())?;
                (file, entry, purge, if link { None } else { anchors })
            }
        };
        purge.retirement = Some(FlatStageRetirement {
            parent: parent.clone(),
            entry,
            anchor: anchors,
            settled: false,
        });
        verify_parent()?;
        self.stage_purge = Some(purge);
        // Arm the no-follow binding before the original name can disappear.
        save(self)?;
        self.commit_stage_retirement(&pinned_path, &stage, &parent, Some(file), save)?;
        verify_parent()
    }

    #[cfg(windows)]
    fn commit_stage_retirement(
        &mut self,
        parent_path: &Path,
        stage: &Path,
        parent: &FlatMoveDir,
        original: Option<std::fs::File>,
        save: &mut impl FnMut(&Self) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        use crate::bt_durability::{open_rename_stage, rename_open_file};

        let purge = self
            .stage_purge
            .as_mut()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        let tombstone = purge.tombstone(parent_path);
        let retirement = purge
            .retirement
            .as_mut()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        if *parent != retirement.parent {
            return Err(flat_publication_waiting());
        }
        let tomb_handle = if retirement.settled {
            None
        } else {
            let file = if let Some(file) = original {
                file
            } else {
                let parked = flat_path_missing(stage)?;
                let (file, link) = open_rename_stage(if parked { &tombstone } else { stage })?;
                if link != purge.link || FlatStageRetirement::entry(&file)? != retirement.entry {
                    return Err(flat_publication_waiting());
                }
                if parked {
                    // Do not infer that a previous call finished its barrier.
                    // Reassert the rename using the exact recorded tombstone.
                    rename_open_file(&file, stage, false)?;
                }
                file
            };
            rename_open_file(&file, &tombstone, false)?;
            if !flat_path_missing(stage)? {
                return Err(flat_publication_waiting());
            }
            retirement.settled = true;
            // From here replay no longer needs either the original or the
            // tombstone to be present, even if physical cleanup is interrupted.
            save(self)?;
            Some(file)
        };
        if !flat_path_missing(stage)? {
            return Err(flat_publication_waiting());
        }
        let purge = self
            .stage_purge
            .as_ref()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        if let Err(error) = purge.clean_stage_tombstone(&tombstone, tomb_handle) {
            // The original name is durably retired. Cleanup of the private
            // entry may fail, but must never recurse on a replay target.
            log_warn!(
                "[bt] unable to clean retired staging name {:?}: {}",
                tombstone,
                error
            );
        }
        Ok(())
    }

    fn is_stage_anchor(entry: &std::fs::DirEntry, anchor: &Path) -> bool {
        let name = entry.file_name();
        anchor.file_name().is_some_and(|anchor_name| {
            if cfg!(windows) {
                name.as_encoded_bytes()
                    .eq_ignore_ascii_case(anchor_name.as_encoded_bytes())
            } else {
                name.as_os_str() == anchor_name
            }
        })
    }

    fn purge_stage_contents(stage_dir: &Path, anchor: Option<&Path>) -> std::io::Result<()> {
        for entry in std::fs::read_dir(stage_dir)? {
            let entry = entry?;
            if anchor.is_some_and(|path| Self::is_stage_anchor(&entry, path)) {
                continue;
            }
            let path = entry.path();
            let file_type = entry.file_type()?;
            let is_dir = file_type.is_dir();
            #[cfg(windows)]
            let is_dir = {
                use std::os::windows::fs::FileTypeExt as _;
                is_dir || file_type.is_symlink_dir()
            };
            if is_dir {
                std::fs::remove_dir_all(path)?;
            } else {
                std::fs::remove_file(path)?;
            }
        }
        if let Some(anchor) = anchor {
            Self::verify_stage_anchor_only(stage_dir, anchor)?;
        }
        #[cfg(unix)]
        sync_flat_move_dir(stage_dir)?;
        Ok(())
    }

    fn verify_stage_anchor_only(stage_dir: &Path, anchor: &Path) -> std::io::Result<()> {
        let mut remaining = std::fs::read_dir(stage_dir)?;
        if !remaining
            .next()
            .transpose()?
            .as_ref()
            .is_some_and(|entry| Self::is_stage_anchor(entry, anchor))
            || remaining.next().transpose()?.is_some()
        {
            return Err(std::io::ErrorKind::DirectoryNotEmpty.into());
        }
        Ok(())
    }

    fn disarm_deletion_proofs(
        &mut self,
        save_dir: &Path,
        stage_dir: &Path,
    ) -> std::io::Result<bool> {
        let mut changed = false;
        for pending in self.private_publications.values_mut() {
            if pending.ready.is_some()
                && !pending.deletion_disarmed
                && !pending.deletion_bindings_consumed(save_dir, stage_dir)?
            {
                pending.deletion_disarmed = true;
                changed = true;
            }
        }
        Ok(changed)
    }

    fn deletion_output(
        &self,
        save_dir: &Path,
        stage_dir: &Path,
        name: &str,
        direct_remounted: bool,
    ) -> std::io::Result<Option<(PathBuf, FlatFileStamp)>> {
        let path = save_dir.join(name);
        let observed = FlatFileStamp::read(&path)?;
        let ready = self
            .private_publications
            .get(name)
            .and_then(|pending| Some((pending, pending.ready.as_ref()?)));
        if let Some(stamp) = &observed {
            if self
                .published_files
                .get(name)
                .is_some_and(|owned| owned.same_owner(stamp))
                || self.publishing.get(name).is_some_and(|staged| {
                    staged.same_file(stamp)
                        || (direct_remounted
                            && staged.identity.1 != 0
                            && staged.identity.1 == stamp.identity.1
                            && staged.same_metadata(stamp))
                })
            {
                return Ok(observed.map(|stamp| (path, stamp)));
            }
            if let Some((pending, ready)) = ready
                && pending.matches_delete_binding(&path, stamp, ready)?
            {
                return Ok(observed.map(|stamp| (path, stamp)));
            }
        }
        let Some((pending, ready)) = ready else {
            return Ok(None);
        };
        if pending.deletion_disarmed
            || (observed.is_none() && flat_path_missing(&path)?)
            || !pending.deletion_bindings_consumed(save_dir, stage_dir)?
        {
            return Ok(None);
        }
        if let Some(observed) = observed {
            let rename_changes_id = flat_deletion_rename_can_change_file_id(save_dir)?;
            // A different nonzero ID on the same stable-ID volume is a
            // replacement, not an ambiguous interrupted publication.
            if !rename_changes_id
                && ready.identity.0 == observed.identity.0
                && ready.identity.1 != 0
                && observed.identity.1 != 0
                && ready.identity.1 != observed.identity.1
            {
                return Ok(None);
            }
            // Only FAT/exFAT may substitute consumed names, matching metadata
            // and content for an ID, on already verified storage.
            if rename_changes_id
                && ready.same_volume_and_metadata(&observed)
                && let Some(digest) = &pending.digest
                && flat_move_digest(&path, &observed)? == *digest
            {
                return Ok(Some((path, observed)));
            }
        }
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("could not verify ownership of interrupted flat publication '{name}'"),
        ))
    }

    fn record_published(&mut self, item: &CompletionMove) -> std::io::Result<()> {
        let name = item.flat_name()?;
        let observed = FlatFileStamp::read(&item.dst)?;
        let recorded = self.publishing.get(name.as_ref());
        let private = self.private_publications.get(name.as_ref());
        let ready = private.and_then(|pending| pending.ready.as_ref());
        let proven = match observed {
            Some(dst)
                if recorded.is_some_and(|stamp| stamp.same_file(&dst))
                    || ready.is_some_and(|stamp| stamp.same_file(&dst)) =>
            {
                Some(dst)
            }
            #[cfg(windows)]
            Some(dst)
                if ready.is_some_and(|stamp| stamp.same_volume_and_metadata(&dst))
                    && crate::bt_durability::rename_can_change_file_id(flat_path_parent(
                        &item.dst,
                    )?)? =>
            {
                Some(dst)
            }
            _ => None,
        };
        let Some(stamp) = proven else {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "published file changed before its identity could be recorded",
            ));
        };
        if let Some(private) = private {
            let (save_dir, stage_dir) = item.flat_dirs()?;
            // Windows publishes both staged files and scratch copies with
            // write-through renames and leaves the duplicate staging to cleanup.
            if !cfg!(windows) {
                sync_flat_move_dir(save_dir)?;
                sync_flat_move_dir(stage_dir)?;
            }
            private.verify_storage(save_dir, stage_dir)?;
        } else {
            let (save_dir, stage_dir) = item.flat_dirs()?;
            sync_flat_move_dir(save_dir)?;
            sync_flat_move_dir(stage_dir)?;
            self.verify_direct_storage(save_dir, stage_dir)?;
        }
        self.publishing.remove(name.as_ref());
        if self.publishing.is_empty() {
            self.direct_storage = None;
        }
        self.private_publications.remove(name.as_ref());
        self.rejected.remove(name.as_ref());
        self.published_files.insert(name.into_owned(), stamp);
        Ok(())
    }

    fn owned_file(&self, name: &str, path: &Path) -> std::io::Result<Option<FlatFileStamp>> {
        let Some(published) = self.published_files.get(name) else {
            return Ok(None);
        };
        Ok(FlatFileStamp::read(path)?.filter(|current| published.same_owner(current)))
    }

    pub(crate) fn owns_move_source(&self, name: &str, path: &Path) -> bool {
        self.owned_file(name, path)
            .is_ok_and(|stamp| stamp.is_some())
    }

    pub(crate) fn replace_edit_owner(
        &mut self,
        name: &str,
        source: &FlatFileStamp,
        target: FlatFileStamp,
    ) -> std::io::Result<()> {
        if self.relocation_pending() {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        let owner = self
            .published_files
            .get_mut(name)
            .filter(|owner| owner.same_owner(source))
            .ok_or(std::io::ErrorKind::InvalidData)?;
        *owner = target;
        Ok(())
    }

    pub(crate) fn relocation_pending(&self) -> bool {
        self.relocation.is_some()
    }

    pub(crate) fn recover_relocation(
        &mut self,
        from: &Path,
        to: &Path,
        save: &dyn Fn(&Self) -> std::io::Result<()>,
    ) -> std::io::Result<bool> {
        self.recover_relocation_with_sync(from, to, save, sync_flat_move_dir)
    }

    fn recover_relocation_with_sync(
        &mut self,
        from: &Path,
        to: &Path,
        save: &dyn Fn(&Self) -> std::io::Result<()>,
        sync_dir: impl Fn(&Path) -> std::io::Result<()>,
    ) -> std::io::Result<bool> {
        let Some(pending) = &self.relocation else {
            return Ok(false);
        };
        if !crate::naming::is_safe_filename_component(&pending.name) {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        let (from, to) = if pending.reverse {
            (to, from)
        } else {
            (from, to)
        };
        let directories = FlatMoveDirs::read(from, to)?;
        let (source_remounted, destination_remounted) =
            self.check_relocation_dirs(from, to, &directories, save)?;
        let pending = self
            .relocation
            .as_ref()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        if let Some(FlatMoveProof {
            phase: FlatMovePhase::Settled { published },
            ..
        }) = &pending.proof
        {
            let published = *published;
            let (dir, remounted) = if published {
                (to, destination_remounted)
            } else {
                (from, source_remounted)
            };
            let path = dir.join(&pending.name);
            let recorded = self
                .published_files
                .get(&pending.name)
                .ok_or(std::io::ErrorKind::InvalidData)?;
            let observed = FlatFileStamp::read(&path)?.ok_or(std::io::ErrorKind::NotFound)?;
            if remounted {
                let markers = self.relocation_markers(from, to)?;
                if !has_flat_move_marker(&markers[usize::from(published)])?
                    || !self.relocation_matches_file(&path, recorded, &observed, true, false)?
                {
                    return Err(std::io::ErrorKind::InvalidData.into());
                }
                self.published_files.insert(pending.name.clone(), observed);
                self.relocation
                    .as_mut()
                    .ok_or(std::io::ErrorKind::InvalidData)?
                    .directories = Some(directories);
                save(self)?;
            } else if !recorded.same_owner(&observed) {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            self.finish_relocation(from, to, published, save)?;
            return Ok(published);
        }
        let src = from.join(&pending.name);
        let dst = to.join(&pending.name);
        let private = pending.private.as_ref().map(|state| state.path(to, from));
        let just_published = if pending.rename_to_private {
            self.advance_rename(
                &src,
                &dst,
                private.as_deref().ok_or(std::io::ErrorKind::InvalidData)?,
                source_remounted,
                destination_remounted,
                save,
            )?
        } else {
            #[cfg(windows)]
            let replayed = if let Some(private) = private.as_deref() {
                self.replay_windows_relocation_copy(&src, &dst, private, save)?
            } else {
                None
            };
            #[cfg(not(windows))]
            let replayed = None;
            replayed
        };
        let pending = self
            .relocation
            .as_ref()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        let existing_private = match private.as_deref() {
            Some(path) if !flat_path_missing(path)? => Some(path),
            _ => None,
        };
        if pending.directories.is_none()
            && let Some(private) = &pending.private
            && match &private.ready {
                Some(stamp) => stamp.identity.0 != directories.destination.identity.0,
                None => existing_private.is_none(),
            }
        {
            // Older copy intents did not identify the destination directory.
            // Do not discard ambiguous evidence on an unverified mount.
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "cannot identify the destination of the interrupted flat copy",
            ));
        }
        let destination = match FlatFileStamp::read(&dst)? {
            Some(stamp) => {
                let proven = match &pending.private {
                    None => pending.source.same_file(&stamp),
                    Some(publication) => match (&publication.ready, existing_private) {
                        (Some(ready), Some(path)) => self.relocation_matches_link_pair(
                            &dst,
                            path,
                            just_published.as_ref().unwrap_or(ready),
                            &stamp,
                            destination_remounted,
                        )?,
                        (Some(ready), None) => {
                            just_published
                                .as_ref()
                                .is_some_and(|current| current.same_file(&stamp))
                                || self.relocation_matches_file(
                                    &dst,
                                    ready,
                                    &stamp,
                                    destination_remounted,
                                    true,
                                )?
                        }
                        (None, _) => false,
                    },
                };
                proven.then_some(stamp)
            }
            None => None,
        };
        if pending.rename_to_private && destination.is_none() {
            // The private name can hold the sole copy. Never disarm or
            // discard it like a scratch copy.
            return Err(std::io::ErrorKind::AlreadyExists.into());
        }
        let source = FlatFileStamp::read(&src)?;
        let source_unchanged = match &source {
            Some(stamp) => {
                // A rename only leaves both public names via link/unlink,
                // never via a distinct copy of the source.
                (!pending.rename_to_private
                    || destination.as_ref().is_some_and(|dst| dst.same_file(stamp)))
                    && self.relocation_matches_file(
                        &src,
                        &pending.source,
                        stamp,
                        source_remounted,
                        false,
                    )?
            }
            None => false,
        };
        if !source_unchanged
            && (destination.is_none()
                || source
                    .as_ref()
                    .is_some_and(|src| pending.source.same_owner(src)))
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "flat move source changed before relocation could be confirmed",
            ));
        }
        // In particular, do not mistake two aliases of a directory entry
        // for two hard links, one of which can be removed.
        if FlatMoveDirs::read(from, to)? != directories {
            return Err(std::io::ErrorKind::NotFound.into());
        }
        let published = destination.is_some();
        let write_through = cfg!(windows)
            && matches!(pending.write_through, Some(FlatWriteThrough::Parked))
            && just_published.is_some()
            && existing_private.is_none()
            && flat_path_missing(&src)?;
        let write_through_copy = cfg!(windows)
            && matches!(pending.write_through, Some(FlatWriteThrough::Copied))
            && pending.proof.is_some()
            && existing_private.is_none();
        if published && !write_through && !write_through_copy {
            // Publication must reach the destination volume before a copy
            // can be the only remaining file.
            sync_dir(to)?;
            #[cfg(windows)]
            // Preflight the source before any unlink: a destination volume's
            // flush permission says nothing about access to the source volume.
            if source_unchanged {
                sync_dir(from)?;
            }
        }
        #[cfg(windows)]
        let local_scratch = !published
            && private.is_some()
            && !pending.rename_to_private
            && crate::bt_durability::require_local_ntfs(to).is_ok();
        #[cfg(not(windows))]
        let local_scratch = false;
        #[cfg(windows)]
        if !published && existing_private.is_some() && !local_scratch {
            sync_dir(to)?;
        }
        if let Some(private) = existing_private {
            if let Some(ready) = pending
                .private
                .as_ref()
                .and_then(|entry| entry.ready.as_ref())
            {
                let stamp = FlatFileStamp::read(private)?.ok_or(std::io::ErrorKind::InvalidData)?;
                let owned = if let Some(published) = &destination {
                    published.same_file(&stamp)
                } else {
                    self.relocation_matches_file(
                        private,
                        ready,
                        &stamp,
                        destination_remounted,
                        false,
                    )?
                };
                if !owned {
                    return Err(std::io::ErrorKind::InvalidData.into());
                }
            }
            // An unconsumed copy must never become evidence of publication
            // through cleanup. Disarm it durably before deleting it.
            if destination.is_none() {
                self.relocation
                    .as_mut()
                    .and_then(|entry| entry.private.as_mut())
                    .ok_or(std::io::ErrorKind::InvalidData)?
                    .ready = None;
                save(self)?;
            }
            if !local_scratch {
                std::fs::remove_file(private)?;
            }
        }
        #[cfg(windows)]
        if local_scratch {
            // The original still owns the bytes. Reassert retirement of the
            // reserved scratch binding even if the previous unlink is visible.
            discard_windows_flat_scratch(
                private.as_deref().ok_or(std::io::ErrorKind::InvalidData)?,
            )?;
        }
        if !local_scratch && (existing_private.is_some() || !published) {
            // If the private name was already missing on replay, the
            // publication sync above also covers an earlier unlink.
            sync_dir(to)?;
        }
        #[cfg(windows)]
        let pending = self
            .relocation
            .as_ref()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        #[cfg(windows)]
        let retired_source = if published && write_through_copy {
            let tombstone = pending.source_tombstone(from)?;
            // If interrupted after retirement, restore the known tombstone
            // to the unoccupied old name and retire it again. This reasserts
            // the unlink itself, not just the existence of some sibling.
            reassert_windows_flat_binding(&tombstone, &src, |path, stamp| {
                pending
                    .source
                    .matches_ntfs_publication(path, stamp, self.relocation_digest()?)
            })?
        } else {
            None
        };
        #[cfg(not(windows))]
        let retired_source: Option<FlatFileStamp> = None;
        if published && !write_through && retired_source.is_none() {
            if source_unchanged {
                #[cfg(windows)]
                if write_through_copy {
                    sync_dir(from)?;
                }
                std::fs::remove_file(&src)?;
            }
            // Replay can see an unlink that has not reached stable storage.
            sync_dir(from)?;
        }
        if FlatMoveDirs::read(from, to)? != directories {
            return Err(flat_move_waiting());
        }
        let pending = self
            .relocation
            .as_mut()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        if let Some(retired) = retired_source {
            pending.source = retired;
        }
        if let Some(stamp) = destination.or_else(|| source.filter(|_| source_unchanged)) {
            self.published_files.insert(pending.name.clone(), stamp);
        }
        if let Some(proof) = &mut pending.proof {
            proof.phase = FlatMovePhase::Settled { published };
            save(self)?;
        }
        self.finish_relocation(from, to, published, save)?;
        Ok(published)
    }

    fn check_relocation_dirs(
        &mut self,
        from: &Path,
        to: &Path,
        directories: &FlatMoveDirs,
        save: &dyn Fn(&Self) -> std::io::Result<()>,
    ) -> std::io::Result<(bool, bool)> {
        let pending = self
            .relocation
            .as_ref()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        let changed = pending
            .directories
            .as_ref()
            .map_or((false, false), |recorded| {
                (
                    recorded.source != directories.source,
                    recorded.destination != directories.destination,
                )
            });

        match pending.proof.as_ref().map(|proof| &proof.phase) {
            None if changed.0 || changed.1 => Err(flat_move_waiting()),
            None | Some(FlatMovePhase::Settled { .. }) => Ok(changed),
            Some(phase) => {
                let markers = self.relocation_markers(from, to)?;
                if *phase == FlatMovePhase::Preparing && !changed.0 && !changed.1 {
                    for (dir, marker) in [from, to].into_iter().zip(&markers) {
                        create_flat_move_marker(dir, marker)?;
                    }
                }
                if !has_flat_move_marker(&markers[0])?
                    || !has_flat_move_marker(&markers[1])?
                    || FlatMoveDirs::read(from, to)? != *directories
                {
                    return Err(flat_move_waiting());
                }
                if *phase == FlatMovePhase::Preparing {
                    self.relocation
                        .as_mut()
                        .and_then(|pending| pending.proof.as_mut())
                        .ok_or(std::io::ErrorKind::InvalidData)?
                        .phase = FlatMovePhase::Armed;
                    save(self)?;
                }
                Ok(changed)
            }
        }
    }

    fn finish_relocation(
        &mut self,
        from: &Path,
        to: &Path,
        published: bool,
        save: &dyn Fn(&Self) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        #[cfg(windows)]
        if published
            && let Some(pending) = &self.relocation
            && matches!(pending.write_through, Some(FlatWriteThrough::Copied))
        {
            let tombstone = pending.source_tombstone(from)?;
            if let Some(stamp) = FlatFileStamp::read(&tombstone)? {
                if !pending.source.same_owner(&stamp)
                    || pending.directories.as_ref() != Some(&FlatMoveDirs::read(from, to)?)
                {
                    return Err(flat_move_unverified(&pending.name));
                }
                // Settled confirms the public unlink. Physical cleanup can
                // retry without ever deleting an unowned tombstone.
                remove_flat_publication_scratch(&tombstone)?;
            }
        }
        let pending = self
            .relocation
            .take()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        // Settle the batch's expected side and disarm the per-file intent in
        // one journal write. The move-wide markers remain armed.
        let old_side = if published {
            self.move_batch
                .as_mut()
                .and_then(|batch| batch.files.get_mut(&pending.name))
                .map(|entry| std::mem::replace(&mut entry.at_destination, !pending.reverse))
        } else {
            None
        };
        if let Err(error) = save(self) {
            if let Some(old_side) = old_side
                && let Some(entry) = self
                    .move_batch
                    .as_mut()
                    .and_then(|batch| batch.files.get_mut(&pending.name))
            {
                entry.at_destination = old_side;
            }
            self.relocation = Some(pending);
            return Err(error);
        }
        // Only old standalone intents have their own markers. Clearing the
        // intent must be durable before cleanup can remove its evidence.
        if pending
            .proof
            .as_ref()
            .is_some_and(|proof| proof.digest.is_some())
            && let Err(error) =
                cleanup_flat_move_markers(from, to, pending.token()?, pending.directories.as_ref())
        {
            log_warn!("[BT] clean obsolete flat move markers: {error}");
        }
        Ok(())
    }

    pub(crate) fn relocate(
        &mut self,
        name: &str,
        from: &Path,
        to: &Path,
        reverse: bool,
        save: &dyn Fn(&Self) -> std::io::Result<()>,
        #[cfg(test)] force_copy: bool,
    ) -> std::io::Result<bool> {
        let (source_dir, dest_dir) = if reverse { (to, from) } else { (from, to) };
        let src = source_dir.join(name);
        let dst = dest_dir.join(name);
        let batch_entry = self
            .move_batch
            .as_ref()
            .and_then(|batch| batch.files.get(name));
        if self.move_batch.is_some()
            && batch_entry.is_none_or(|entry| entry.at_destination != reverse)
        {
            return Ok(false);
        }
        let Some(source) = self.owned_file(name, &src)? else {
            if batch_entry.is_some() {
                return Err(flat_move_unverified(name));
            }
            return Ok(false);
        };
        if batch_entry.is_some()
            && !self
                .published_files
                .get(name)
                .is_some_and(|recorded| recorded.same_file(&source))
        {
            return Err(flat_move_unverified(name));
        }
        let directories = FlatMoveDirs::read(source_dir, dest_dir)?;
        if !flat_path_missing(&dst)? {
            return Err(std::io::ErrorKind::AlreadyExists.into());
        }
        #[cfg(not(test))]
        let force_copy = false;
        let rename_to_private =
            !force_copy && directories.source.identity.0 == directories.destination.identity.0;
        #[cfg(windows)]
        if crate::bt_durability::require_local_ntfs(source_dir).is_err()
            || crate::bt_durability::require_local_ntfs(dest_dir).is_err()
        {
            sync_flat_move_dir(source_dir)?;
            sync_flat_move_dir(dest_dir)?;
        }
        let private = FlatPrivatePublication {
            token: *uuid::Uuid::new_v4().as_bytes(),
            source: None,
            staged: None,
            ready: None,
            deletion_disarmed: false,
            digest: None,
            storage: None,
        };
        let private_path = private.path(dest_dir, source_dir);
        let proof = FlatMoveProof {
            digest: if batch_entry.is_some() {
                None
            } else {
                Some(flat_move_digest(&src, &source)?)
            },
            phase: if batch_entry.is_some() {
                FlatMovePhase::Armed
            } else {
                FlatMovePhase::Preparing
            },
        };
        self.relocation = Some(FlatRelocation {
            name: name.to_owned(),
            reverse,
            source,
            directories: Some(directories),
            rename_to_private,
            write_through: None,
            private: Some(private),
            proof: Some(proof),
        });
        save(self)?;
        let directories = FlatMoveDirs::read(source_dir, dest_dir)?;
        self.check_relocation_dirs(source_dir, dest_dir, &directories, save)?;
        let publication = if rename_to_private {
            Ok(())
        } else {
            self.copy_relocation(&src, &dst, &private_path, save)
        };
        if self.recover_relocation(from, to, save)? {
            return Ok(true);
        }
        publication?;
        Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "flat move destination changed before publication could be confirmed",
        ))
    }

    fn advance_rename(
        &mut self,
        src: &Path,
        dst: &Path,
        path: &Path,
        source_remounted: bool,
        destination_remounted: bool,
        save: &dyn Fn(&Self) -> std::io::Result<()>,
    ) -> std::io::Result<Option<FlatFileStamp>> {
        let pending = self
            .relocation
            .as_ref()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        let private = pending
            .private
            .as_ref()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        let needs_ready_stamp = private.ready.is_none();
        if needs_ready_stamp {
            let freshly_parked = if flat_path_missing(path)? {
                if !flat_path_missing(dst)? {
                    return Err(std::io::ErrorKind::AlreadyExists.into());
                }
                let current = FlatFileStamp::read(src)?.ok_or(std::io::ErrorKind::InvalidData)?;
                if !self.relocation_matches_file(
                    src,
                    &pending.source,
                    &current,
                    source_remounted,
                    false,
                )? {
                    return Err(std::io::ErrorKind::InvalidData.into());
                }
                // Atomic no-clobber rename on platforms that support it;
                // tempfile also supports link/unlink when rename is absent.
                match publish_flat_path(src, path, false) {
                    Ok(()) => true,
                    Err(error) if error.kind() == std::io::ErrorKind::CrossesDevices => {
                        #[cfg(windows)]
                        if crate::bt_durability::require_local_ntfs(flat_path_parent(src)?).is_err()
                            || crate::bt_durability::require_local_ntfs(flat_path_parent(dst)?)
                                .is_err()
                        {
                            sync_flat_move_dir(flat_path_parent(src)?)?;
                            sync_flat_move_dir(flat_path_parent(dst)?)?;
                        }
                        self.relocation
                            .as_mut()
                            .ok_or(std::io::ErrorKind::InvalidData)?
                            .rename_to_private = false;
                        save(self)?;
                        self.copy_relocation(src, dst, path, save)?;
                        return Ok(None);
                    }
                    Err(error) => return Err(error),
                }
            } else {
                false
            };
            let stamp = FlatFileStamp::read(path)?.ok_or(std::io::ErrorKind::InvalidData)?;
            if destination_remounted || !pending.source.same_file(&stamp) {
                let proven = if flat_path_missing(src)? {
                    self.relocation_matches_file(
                        path,
                        &pending.source,
                        &stamp,
                        destination_remounted,
                        true,
                    )?
                } else {
                    self.relocation_matches_link_pair(
                        path,
                        src,
                        &pending.source,
                        &stamp,
                        destination_remounted,
                    )?
                };
                if !proven {
                    return Err(std::io::ErrorKind::InvalidData.into());
                }
            }
            #[cfg(windows)]
            let write_through = crate::bt_durability::require_local_ntfs(flat_path_parent(src)?)
                .is_ok()
                && crate::bt_durability::require_local_ntfs(flat_path_parent(path)?).is_ok();
            #[cfg(not(windows))]
            let write_through = {
                let _ = freshly_parked;
                false
            };
            #[cfg(windows)]
            let (freshly_parked, stamp) = if write_through && !freshly_parked {
                match reassert_windows_flat_binding(path, src, |file, observed| {
                    pending.source.matches_ntfs_publication(
                        file,
                        observed,
                        self.relocation_digest()?,
                    )
                })? {
                    Some(confirmed) => (true, confirmed),
                    None => (freshly_parked, stamp),
                }
            } else {
                (freshly_parked, stamp)
            };
            if !(write_through && freshly_parked) && (cfg!(windows) || pending.proof.is_some()) {
                sync_flat_move_dir(flat_path_parent(path)?)?;
                sync_flat_move_dir(flat_path_parent(src)?)?;
            }
            self.arm_relocation(stamp, write_through, save)?;
        }
        #[cfg(windows)]
        if let Some(pending) = &self.relocation
            && matches!(pending.write_through, Some(FlatWriteThrough::Parked))
            && flat_path_missing(src)?
            && let Some(ready) = pending
                .private
                .as_ref()
                .and_then(|private| private.ready.as_ref())
            && let Some(stamp) = reassert_windows_flat_binding(dst, path, |file, observed| {
                ready.matches_ntfs_publication(file, observed, self.relocation_digest()?)
            })?
        {
            return Ok(Some(stamp));
        }
        if !flat_path_missing(path)? && flat_path_missing(dst)? {
            let ready = self
                .relocation
                .as_ref()
                .and_then(|pending| pending.private.as_ref())
                .and_then(|private| private.ready.as_ref())
                .ok_or(std::io::ErrorKind::InvalidData)?;
            let stamp = FlatFileStamp::read(path)?.ok_or(std::io::ErrorKind::InvalidData)?;
            if !self.relocation_matches_file(
                path,
                ready,
                &stamp,
                destination_remounted && !needs_ready_stamp,
                false,
            )? {
                return Err(std::io::ErrorKind::InvalidData.into());
            }
            publish_flat_path(path, dst, false)?;
            return Ok(Some(stamp));
        }
        Ok(None)
    }

    #[cfg(windows)]
    fn replay_windows_relocation_copy(
        &mut self,
        source: &Path,
        destination: &Path,
        private: &Path,
        save: &dyn Fn(&Self) -> std::io::Result<()>,
    ) -> std::io::Result<Option<FlatFileStamp>> {
        let pending = self
            .relocation
            .as_ref()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        if pending.proof.is_none()
            || pending.write_through.is_some()
            || crate::bt_durability::require_local_ntfs(flat_path_parent(source)?).is_err()
        {
            return Ok(None);
        }
        let Some(ready) = pending
            .private
            .as_ref()
            .and_then(|private| private.ready.as_ref())
        else {
            return Ok(None);
        };
        if let Some(stamp) =
            reassert_windows_flat_binding(destination, private, |file, observed| {
                ready.matches_ntfs_publication(file, observed, self.relocation_digest()?)
            })?
        {
            let pending = self
                .relocation
                .as_mut()
                .ok_or(std::io::ErrorKind::InvalidData)?;
            pending.write_through = Some(FlatWriteThrough::Copied);
            save(self)?;
            return Ok(Some(stamp));
        }
        Ok(None)
    }

    fn copy_relocation(
        &mut self,
        src: &Path,
        dst: &Path,
        path: &Path,
        save: &dyn Fn(&Self) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let pending = self
            .relocation
            .as_ref()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        copy_flat_private(src, path)?;
        let stamp = FlatFileStamp::read(path)?.ok_or(std::io::ErrorKind::NotFound)?;
        let current = FlatFileStamp::read(src)?;
        if stamp.len != pending.source.len
            || !current
                .as_ref()
                .is_some_and(|src| pending.source.same_file(src))
        {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        self.arm_relocation(stamp, false, save)?;
        #[cfg(windows)]
        if self
            .replay_windows_relocation_copy(src, dst, path, save)?
            .is_some()
        {
            return Ok(());
        }
        publish_flat_path(path, dst, false)
    }

    fn arm_relocation(
        &mut self,
        stamp: FlatFileStamp,
        write_through_parked: bool,
        save: &dyn Fn(&Self) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let relocation = self
            .relocation
            .as_mut()
            .ok_or(std::io::ErrorKind::InvalidData)?;
        relocation
            .private
            .as_mut()
            .ok_or(std::io::ErrorKind::InvalidData)?
            .ready = Some(stamp);
        relocation.write_through = write_through_parked.then_some(FlatWriteThrough::Parked);
        save(self)
    }

    pub(crate) fn check_relocated_destination(&self, name: &str, to: &Path) -> std::io::Result<()> {
        // A resumed journaled output may already be at the destination.
        // Never treat an unverifiable source as moved just because it exists.
        if self
            .move_batch
            .as_ref()
            .is_some_and(|batch| !batch.files.contains_key(name))
        {
            return Ok(());
        }
        if let Some(owner) = self.published_files.get(name)
            && !FlatFileStamp::read(&to.join(name))?.is_some_and(|stamp| owner.same_owner(&stamp))
        {
            return Err(flat_move_unverified(name));
        }
        Ok(())
    }

    fn verification_stamp(&self, item: &CompletionMove) -> Option<FlatFileStamp> {
        let name = item.flat_name().ok()?;
        if self.rejected.contains(name.as_ref()) {
            return None;
        }
        self.owned_file(&name, &item.dst)
            .ok()?
            .filter(|stamp| stamp.len == item.expected_len && stamp.modified.is_some())
    }

    fn reject_destinations(&mut self, paths: &HashSet<PathBuf>) {
        self.rejected.extend(
            paths
                .iter()
                .filter_map(|path| Some(path.file_name()?.to_str()?.to_owned())),
        );
    }

    pub(crate) fn moved_names(&self, save_dir: &Path) -> std::io::Result<Vec<String>> {
        let mut names = Vec::new();
        for name in self.published_files.keys() {
            if crate::naming::is_safe_filename_component(name)
                && self.owned_file(name, &save_dir.join(name))?.is_some()
            {
                names.push(name.clone());
            }
        }
        Ok(names)
    }

    fn retry_paths(
        &self,
        selected: &[CompletionFileSpec],
        save_dir: &Path,
        stage_dir: &Path,
        claimed: &HashSet<String>,
    ) -> HashMap<PathBuf, String> {
        let mut destinations = HashSet::new();
        selected
            .iter()
            .filter_map(|file| {
                let name = self.names.get(&file.relative_path)?;
                let folded = name.to_lowercase();
                let src = stage_dir.join(&file.relative_path);
                if !crate::naming::is_safe_filename_component(name)
                    || claimed.contains(&folded)
                    || !self
                        .owned_file(name, &save_dir.join(name))
                        .is_ok_and(|stamp| stamp.is_some())
                    || !destinations.insert(folded)
                {
                    return None;
                }
                Some((src, name.clone()))
            })
            .collect()
    }
}

pub(crate) async fn recover_flat_completion(
    db: &Db,
    task_id: &str,
    save_dir: &str,
) -> Result<(), DownloadError> {
    if let Some(paths) = FlatCompletionPaths::load(db, task_id).await? {
        paths
            .recover(
                db,
                task_id,
                PathBuf::from(save_dir),
                bt_stage_dir(save_dir, task_id),
            )
            .await?;
    }
    Ok(())
}

fn flat_path_parent(path: &Path) -> std::io::Result<&Path> {
    path.parent().ok_or(std::io::ErrorKind::InvalidInput.into())
}

#[cfg(windows)]
pub(crate) fn reassert_windows_flat_binding(
    public: &Path,
    parked: &Path,
    verify: impl FnOnce(&Path, &FlatFileStamp) -> std::io::Result<bool>,
) -> std::io::Result<Option<FlatFileStamp>> {
    reassert_windows_flat_binding_with_parked_rename(public, parked, verify, |file, dst| {
        crate::bt_durability::rename_open_file(file, dst, false).map(|()| true)
    })
}

/// `rename_parked` may decline publication by reporting `false` only if it
/// left the original binding untouched. Replay from the public name always
/// performs both renames; its second rename must not be treated as a decline.
#[cfg(windows)]
fn reassert_windows_flat_binding_with_parked_rename(
    public: &Path,
    parked: &Path,
    verify: impl FnOnce(&Path, &FlatFileStamp) -> std::io::Result<bool>,
    rename_parked: impl FnOnce(&std::fs::File, &Path) -> std::io::Result<bool>,
) -> std::io::Result<Option<FlatFileStamp>> {
    use crate::bt_durability::{open_rename_file, rename_open_file, require_local_ntfs};

    let public_dir = flat_path_parent(public)?;
    let private_dir = flat_path_parent(parked)?;
    if require_local_ntfs(public_dir).is_err() || require_local_ntfs(private_dir).is_err() {
        return Ok(None);
    }
    let original_public = FlatMoveDir::read(public_dir)?;
    let original_private = FlatMoveDir::read(private_dir)?;
    let same_directories = || -> std::io::Result<bool> {
        Ok(FlatMoveDir::read(public_dir)? == original_public
            && FlatMoveDir::read(private_dir)? == original_private)
    };
    let original = match (flat_path_missing(public)?, flat_path_missing(parked)?) {
        (false, true) => public,
        (true, false) => parked,
        _ => return Ok(None),
    };
    let file = open_rename_file(original)?;
    let original_stamp = FlatFileStamp::from_file(&file)?;
    if !verify(original, &original_stamp)? {
        return Ok(None);
    }
    if !same_directories()? {
        return Err(flat_move_waiting());
    }
    if original == public {
        rename_open_file(&file, parked, false)?;
        if !same_directories()? {
            return Err(flat_move_waiting());
        }
        rename_open_file(&file, public, false)?;
    } else if !rename_parked(&file, public)? {
        if !same_directories()?
            || !flat_path_missing(public)?
            || !FlatFileStamp::read(parked)?
                .is_some_and(|observed| original_stamp.same_file(&observed))
        {
            return Err(flat_move_waiting());
        }
        return Ok(None);
    }
    let stamp = FlatFileStamp::from_file(&file)?;
    if !same_directories()?
        || !FlatFileStamp::read(public)?.is_some_and(|observed| stamp.same_file(&observed))
        || !flat_path_missing(parked)?
    {
        return Err(flat_move_waiting());
    }
    Ok(Some(stamp))
}

#[cfg(not(windows))]
fn publish_flat_path(src: &Path, dst: &Path, replace: bool) -> std::io::Result<()> {
    if replace {
        return std::fs::rename(src, dst);
    }
    let mut source = tempfile::TempPath::try_from_path(src)?;
    source.disable_cleanup(true);
    source
        .persist_noclobber(dst)
        .map_err(|failure| failure.error)
}

/// Use a write-through move, preserving no-clobber and same-volume semantics.
/// Extended paths keep this usable for Windows paths longer than MAX_PATH.
#[cfg(windows)]
pub(crate) fn publish_flat_path(src: &Path, dst: &Path, replace: bool) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt as _;
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };
    fn extended_path(path: &Path) -> std::io::Result<Vec<u16>> {
        let parent = flat_path_parent(path)?;
        let parent = if parent.as_os_str().is_empty() {
            Path::new(".")
        } else {
            parent
        };
        Ok(parent
            .canonicalize()?
            .join(path.file_name().ok_or(std::io::ErrorKind::InvalidInput)?)
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect())
    }
    let (src, dst) = (extended_path(src)?, extended_path(dst)?);
    let flags = MOVEFILE_WRITE_THROUGH
        | if replace {
            MOVEFILE_REPLACE_EXISTING
        } else {
            0
        };
    let mut budget = RETRY_SLEEP_BUDGET;
    loop {
        // SAFETY: both buffers are NUL-terminated and live across the call.
        if unsafe { MoveFileExW(src.as_ptr(), dst.as_ptr(), flags) } != 0 {
            return Ok(());
        }
        let error = std::io::Error::last_os_error();
        if !matches!(error.raw_os_error(), Some(32 | 33)) || budget == 0 {
            return Err(error);
        }
        budget -= 1;
        std::thread::sleep(RETRY_DELAY);
    }
}

fn cleanup_private_publication(
    pending: &FlatPrivatePublication,
    save_dir: &Path,
    stage_dir: &Path,
) -> std::io::Result<()> {
    pending.verify_storage(save_dir, stage_dir)?;
    let path = pending.path(save_dir, stage_dir);
    if let Some(source) = &pending.source {
        if !crate::naming::is_safe_filename_component(source) {
            return Err(std::io::ErrorKind::InvalidData.into());
        }
        #[cfg(windows)]
        if pending.staged.is_some() || crate::bt_durability::require_local_ntfs(stage_dir).is_ok() {
            crate::bt_durability::require_local_ntfs(stage_dir)?;
            let restored = stage_dir.join(source);
            let stamp = pending
                .staged
                .as_ref()
                .or(pending.ready.as_ref())
                .ok_or_else(flat_publication_waiting)?;
            let verify = |path: &Path, observed: &FlatFileStamp| {
                stamp.matches_ntfs_publication(path, observed, pending.digest.as_deref())
            };
            if !flat_path_missing(&path)? {
                // A parked staged file must be ours, and restoring it must
                // never overwrite a file that appeared at the original name.
                reassert_windows_flat_binding(&restored, &path, verify)?
                    .ok_or_else(flat_publication_waiting)?;
            } else {
                let observed =
                    FlatFileStamp::read(&restored)?.ok_or_else(flat_publication_waiting)?;
                if !verify(&restored, &observed)? || !flat_path_missing(&path)? {
                    return Err(flat_publication_waiting());
                }
                // No rename is needed: either parking never ran, or a
                // write-through restore already put the file back.
            }
            return pending.verify_storage(save_dir, stage_dir);
        }
        if !flat_path_missing(&path)? {
            let restored = stage_dir.join(source);
            if flat_path_missing(&restored)? {
                publish_flat_path(&path, &restored, false)?;
                if cfg!(windows) && !flat_path_missing(&restored)? && flat_path_missing(&path)? {
                    return pending.verify_storage(save_dir, stage_dir);
                }
            }
            // A link/unlink fallback can leave both names, including on
            // replay. Never remove the private name for a different file.
            if !flat_path_missing(&path)? {
                let stamp = FlatFileStamp::read(&path)?.ok_or(std::io::ErrorKind::InvalidData)?;
                if !FlatFileStamp::read(&restored)?.is_some_and(|other| stamp.same_file(&other)) {
                    return Err(std::io::ErrorKind::AlreadyExists.into());
                }
                sync_flat_move_dir(stage_dir)?;
                std::fs::remove_file(&path)?;
            }
        }
    } else {
        #[cfg(windows)]
        if crate::bt_durability::require_local_ntfs(save_dir).is_ok() {
            // These names are registered scratch copies, never the sole
            // staged file. Reassert their absence without a volume handle.
            for scratch in [&path.with_extension("copying"), &path] {
                pending.verify_storage(save_dir, stage_dir)?;
                discard_windows_flat_scratch(scratch)?;
            }
            return pending.verify_storage(save_dir, stage_dir);
        }
        #[cfg(windows)]
        remove_flat_publication_scratch(&path.with_extension("copying"))?;
        remove_flat_publication_scratch(&path)?;
    }
    sync_flat_move_dir(pending.parent(save_dir, stage_dir))?;
    pending.verify_storage(save_dir, stage_dir)
}

#[cfg(windows)]
fn discard_windows_flat_scratch(path: &Path) -> std::io::Result<()> {
    let mut discarded = path
        .file_name()
        .ok_or(std::io::ErrorKind::InvalidInput)?
        .to_os_string();
    discarded.push(".discard");
    let discarded = path.with_file_name(discarded);
    let stamp = if !flat_path_missing(path)? {
        FlatFileStamp::read(path)?.ok_or(std::io::ErrorKind::InvalidData)?
    } else if !flat_path_missing(&discarded)? {
        FlatFileStamp::read(&discarded)?.ok_or(std::io::ErrorKind::InvalidData)?
    } else {
        // An absent entry has no write-through receipt. Retire a new empty
        // file from the reserved name to establish durable absence on replay.
        let empty = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path)?;
        FlatFileStamp::from_file(&empty)?
    };
    let confirmed = reassert_windows_flat_binding(&discarded, path, |_, observed| {
        Ok(stamp.same_file(observed))
    })?
    .ok_or_else(flat_publication_waiting)?;
    if !FlatFileStamp::read(&discarded)?.is_some_and(|observed| confirmed.same_owner(&observed)) {
        return Err(flat_publication_waiting());
    }
    // The owned tombstone is not recovery evidence once the public scratch
    // binding is retired. Physical removal is safe and idempotent.
    remove_flat_publication_scratch(&discarded)
}

fn remove_flat_publication_scratch(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn prepare_private_publication(
    item: &CompletionMove,
    journal: &mut FlatCompletionPaths,
    name: &str,
    source: Option<String>,
    save: &impl Fn(&FlatCompletionPaths) -> std::io::Result<()>,
) -> std::io::Result<PathBuf> {
    let (save_dir, stage_dir) = item.flat_dirs()?;
    let storage = if let Some(storage) = &journal.direct_storage {
        storage.verify(save_dir, stage_dir, source.is_some())?;
        storage.clone()
    } else {
        FlatPublicationStorage::register(save_dir, stage_dir, source.is_some())?
    };
    #[cfg(windows)]
    let (staged, digest) =
        if source.is_some() && crate::bt_durability::require_local_ntfs(stage_dir).is_ok() {
            let stamp = FlatFileStamp::read(&item.src)?.ok_or_else(flat_publication_waiting)?;
            if stamp.len != item.expected_len
                || journal
                    .publishing
                    .get(name)
                    .is_some_and(|claim| !claim.same_file(&stamp))
            {
                return Err(flat_publication_waiting());
            }
            let digest = flat_move_digest(&item.src, &stamp)?;
            (Some(stamp), Some(digest))
        } else {
            (None, None)
        };
    #[cfg(not(windows))]
    let (staged, digest) = (None, None);
    let pending = FlatPrivatePublication {
        token: *uuid::Uuid::new_v4().as_bytes(),
        source,
        staged,
        ready: None,
        deletion_disarmed: false,
        digest,
        storage: Some(storage),
    };
    let path = pending.path(save_dir, stage_dir);
    pending.verify_storage(save_dir, stage_dir)?;
    journal.publishing.remove(name);
    if journal.publishing.is_empty() {
        journal.direct_storage = None;
    }
    journal
        .private_publications
        .insert(name.to_owned(), pending);
    save(journal)?;
    journal
        .private_publications
        .get(name)
        .ok_or(std::io::ErrorKind::InvalidData)?
        .verify_storage(save_dir, stage_dir)?;
    Ok(path)
}

fn finish_private_publication(
    item: &CompletionMove,
    journal: &mut FlatCompletionPaths,
    name: &str,
    path: &Path,
    replace: bool,
    save: &impl Fn(&FlatCompletionPaths) -> std::io::Result<()>,
) -> std::io::Result<()> {
    #[cfg(windows)]
    let file = crate::bt_durability::require_local_ntfs(flat_path_parent(path)?)
        .is_ok()
        .then(|| crate::bt_durability::open_rename_file(path))
        .transpose()?;
    #[cfg(windows)]
    let stamp = match &file {
        Some(file) => FlatFileStamp::from_file(file)?,
        None => FlatFileStamp::read(path)?.ok_or(std::io::ErrorKind::NotFound)?,
    };
    #[cfg(not(windows))]
    let stamp = FlatFileStamp::read(path)?.ok_or(std::io::ErrorKind::NotFound)?;
    if stamp.len != item.expected_len {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "staged file length changed during publication",
        ));
    }
    let digest = if let Some(staged) = journal
        .private_publications
        .get(name)
        .and_then(|pending| pending.staged.as_ref().zip(pending.digest.as_deref()))
    {
        #[cfg(windows)]
        if !staged
            .0
            .matches_ntfs_publication(path, &stamp, Some(staged.1))?
        {
            return Err(flat_publication_waiting());
        }
        #[cfg(not(windows))]
        if !staged.0.same_file(&stamp) {
            return Err(flat_publication_waiting());
        }
        None
    } else {
        Some(flat_move_digest(path, &stamp)?)
    };
    let pending = journal
        .private_publications
        .get_mut(name)
        .ok_or(std::io::ErrorKind::InvalidData)?;
    // On Windows the private name was installed by a write-through rename.
    #[cfg(not(windows))]
    sync_flat_move_dir(flat_path_parent(path)?)?;
    pending.ready = Some(stamp);
    if digest.is_some() {
        pending.digest = digest;
    }
    save(journal)?;
    let (save_dir, stage_dir) = item.flat_dirs()?;
    let pending = journal
        .private_publications
        .get(name)
        .ok_or(std::io::ErrorKind::InvalidData)?;
    pending.verify_storage(save_dir, stage_dir)?;
    if replace && !journal.owns_move_source(name, &item.dst) {
        return Err(std::io::Error::from(std::io::ErrorKind::AlreadyExists));
    }
    #[cfg(windows)]
    if let Some(file) = file {
        crate::bt_durability::rename_open_file(&file, &item.dst, replace)?;
        // Read the identity after NTFS had a chance to tunnel creation time.
        let stamp = FlatFileStamp::from_file(&file)?;
        if !FlatFileStamp::read(&item.dst)?.is_some_and(|observed| stamp.same_file(&observed))
            || !flat_path_missing(path)?
        {
            return Err(flat_publication_waiting());
        }
        journal
            .private_publications
            .get_mut(name)
            .ok_or(std::io::ErrorKind::InvalidData)?
            .ready = Some(stamp);
        return Ok(());
    }
    publish_flat_path(path, &item.dst, replace)?;
    // tempfile's Unix link/unlink fallback reports success even when unlink
    // fails. Keep the journal entry until the scratch file is actually gone.
    #[cfg(not(windows))]
    pending.verify_storage(save_dir, stage_dir)?;
    #[cfg(not(windows))]
    if let Err(error) = std::fs::remove_file(path)
        && error.kind() != std::io::ErrorKind::NotFound
    {
        return Err(error);
    }
    Ok(())
}

fn publish_flat_completion_item(
    item: &CompletionMove,
    journal: &mut FlatCompletionPaths,
    verified: Option<&FlatFileStamp>,
    replace: bool,
    save: &impl Fn(&FlatCompletionPaths) -> std::io::Result<()>,
) -> std::io::Result<CompletionMoveOutcome> {
    let name = item.flat_name()?;
    if verified.is_some() || replace {
        let owned = journal.owned_file(&name, &item.dst)?;
        if !owned.is_some_and(|stamp| verified.is_none_or(|before| before.same_file(&stamp))) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "flat completion destination changed during retry",
            ));
        }
    }
    if verified.is_some() {
        if item.src.exists() {
            remove_completion_src_residue(&item.src);
        }
        return Ok(CompletionMoveOutcome::PriorSuccess);
    }
    let Some(stamp) = FlatFileStamp::read(&item.src)? else {
        return Ok(CompletionMoveOutcome::MissingSource);
    };
    if journal.publishing.get(name.as_ref()) != Some(&stamp) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "staged file changed or could not be recorded before publication",
        ));
    }

    let error = if cfg!(windows) {
        // Keep the staged data on its volume until the final rename. If that
        // rename cannot go through, restore the staged name before copying.
        let source = item
            .src
            .file_name()
            .ok_or(std::io::ErrorKind::InvalidInput)?
            .to_string_lossy();
        let private =
            prepare_private_publication(item, journal, &name, Some(source.into_owned()), save)?;
        #[cfg(windows)]
        let park = || {
            let pending = &journal.private_publications[name.as_ref()];
            if let Some(staged) = &pending.staged {
                let file = crate::bt_durability::open_rename_file(&item.src)?;
                if !staged.same_file(&FlatFileStamp::from_file(&file)?) {
                    return Err(flat_publication_waiting());
                }
                let (save_dir, stage_dir) = item.flat_dirs()?;
                pending.verify_storage(save_dir, stage_dir)?;
                crate::bt_durability::rename_open_file(&file, &private, false)
            } else {
                publish_flat_path(&item.src, &private, false)
            }
        };
        #[cfg(not(windows))]
        let park = || publish_flat_path(&item.src, &private, false);
        match park() {
            Ok(()) => {
                match finish_private_publication(item, journal, &name, &private, replace, save) {
                    Ok(()) => return Ok(CompletionMoveOutcome::Moved),
                    Err(error) => {
                        if flat_path_missing(&private)? {
                            // Rename might have succeeded before its identity
                            // could be read. Keep the armed recovery evidence.
                            return Err(error);
                        }
                        journal
                            .private_publications
                            .get_mut(name.as_ref())
                            .ok_or(std::io::ErrorKind::InvalidData)?
                            .ready = None;
                        save(journal)?;
                        let (save_dir, stage_dir) = item.flat_dirs()?;
                        let pending = journal
                            .private_publications
                            .get(name.as_ref())
                            .ok_or(std::io::ErrorKind::InvalidData)?;
                        cleanup_private_publication(pending, save_dir, stage_dir)?;
                        error
                    }
                }
            }
            Err(error) => {
                let pending = &journal.private_publications[name.as_ref()];
                if pending.staged.is_some() {
                    let (save_dir, stage_dir) = item.flat_dirs()?;
                    cleanup_private_publication(pending, save_dir, stage_dir)?;
                }
                error
            }
        }
    } else {
        let (save_dir, stage_dir) = item.flat_dirs()?;
        journal.verify_direct_storage(save_dir, stage_dir)?;
        match publish_flat_path(&item.src, &item.dst, replace) {
            Ok(()) => return Ok(CompletionMoveOutcome::Moved),
            Err(error) => error,
        }
    };
    if error.kind() == std::io::ErrorKind::AlreadyExists {
        return Err(error);
    }
    log_info!(
        "[BT] flat publication copying '{}' after rename failed: {error}",
        item.src.display()
    );
    copy_flat_completion_item(item, journal, &name, replace, save)?;
    #[cfg(not(windows))]
    remove_completion_src_residue(&item.src);
    Ok(CompletionMoveOutcome::Moved)
}

fn copy_flat_completion_item(
    item: &CompletionMove,
    journal: &mut FlatCompletionPaths,
    name: &str,
    replace: bool,
    save: &impl Fn(&FlatCompletionPaths) -> std::io::Result<()>,
) -> std::io::Result<()> {
    // Copy on the destination volume, with the path recorded before any bytes
    // can be written. Never arm a short or interrupted copy for publication.
    let path = prepare_private_publication(item, journal, name, None, save)?;
    #[cfg(windows)]
    {
        // The UUID already registers both names. Do not arm a scratch name
        // until the namespace change itself has reached the destination disk.
        let copying = path.with_extension("copying");
        copy_flat_private(&item.src, &copying)?;
        publish_flat_path(&copying, &path, false)?;
    }
    #[cfg(not(windows))]
    copy_flat_private(&item.src, &path)?;
    finish_private_publication(item, journal, name, &path, replace, save)?;
    // Unix callers may unlink the original immediately after this returns.
    #[cfg(not(windows))]
    sync_flat_move_dir(flat_path_parent(&item.dst)?)?;
    Ok(())
}

fn copy_flat_private(src: &Path, path: &Path) -> std::io::Result<()> {
    let copy = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    std::fs::copy(src, path)?;
    copy.sync_all()
}

fn move_completion_item(
    src: &Path,
    dst: &Path,
    expected_len: u64,
    retrying_completion: bool,
    task_owned_container: bool,
    dst_verified: bool,
) -> std::io::Result<CompletionMoveOutcome> {
    if !src.exists() {
        return if retrying_completion
            && dst_verified
            && dst.exists()
            && path_has_expected_file_len(dst, expected_len)
        {
            Ok(CompletionMoveOutcome::PriorSuccess)
        } else {
            Ok(CompletionMoveOutcome::MissingSource)
        };
    }

    if retrying_completion
        && task_owned_container
        && dst_verified
        && dst.exists()
        && path_has_expected_file_len(dst, expected_len)
    {
        remove_completion_src_residue(src);
        return Ok(CompletionMoveOutcome::PriorSuccess);
    }

    if !path_has_expected_file_len(src, expected_len) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!(
                "staged source length mismatch: expected {} bytes",
                expected_len
            ),
        ));
    }

    if let Some(parent) = dst.parent() {
        output::ensure_dir_sync(parent)?;
    }
    if retrying_completion && task_owned_container && dst.exists() {
        move_path_with_file_replace(src, dst, true)?;
    } else {
        move_path(src, dst)?;
    }
    Ok(CompletionMoveOutcome::Moved)
}

const STATUS_PREPARING: i32 = 5;

/// Number of virtual segments for single-file BT progress visualization.
const BT_VIRTUAL_SEGMENTS: i32 = 16;

/// 重复种子占位任务的 DB 错误标记前缀，后接占用任务的完整 task_id。
/// download_manager 的 `on_task_done` 据此识别：删除占位任务行（不进
/// 自动重试 / 插件 onError / task.failed webhook），并发
/// `EngineEvent::DuplicateTorrentDetected` 供宿主提示用户。
pub const DUPLICATE_TORRENT_MSG_PREFIX: &str = "duplicate torrent: already managed by task ";

/// 按重复种子拒绝本任务：只写 DB 标记（status=4 + 前缀消息），**不**发
/// STATUS_ERROR 进度信号——该占位行不该以「失败」示人，manager 识别标记
/// 后会删除它并通知 UI。返回错误供调用方 `return Err(...)`。
async fn mark_duplicate_torrent(db: &Db, task_id: &str, owner_task_id: &str) -> DownloadError {
    let msg = format!("{DUPLICATE_TORRENT_MSG_PREFIX}{owner_task_id}");
    if let Err(error) = db.update_task_status(task_id, STATUS_ERROR, &msg).await {
        crate::logger::report_error("BT", "persist duplicate torrent rejection", &error);
        return error.into();
    }
    DownloadError::Other(msg)
}

/// Minimum interval between verbose `[BT]` progress log lines per task.
/// Progress is still reported to the UI every poll cycle; only the log
/// file output is throttled to keep logs compact and useful.
const PROGRESS_LOG_INTERVAL: Duration = Duration::from_secs(30);

/// Maximum time to wait for magnet metadata (DHT / peer) resolution before
/// failing the task (#379).
///
/// `session.add_torrent` for a magnet link blocks until metadata is fetched
/// from peers.  A dead magnet (no peers, DHT blocked by firewall/ISP, all
/// trackers unreachable) never resolves, which previously left the task in
/// "preparing" forever and the new-download dialog spinning on
/// "resolving magnet link" with no feedback or error.  Torrent-file tasks
/// are exempt — their metadata is local and `add_torrent` returns quickly.
const MAGNET_METADATA_TIMEOUT: Duration = Duration::from_secs(300);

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
) -> crate::transfer_activity::TaskRuntime {
    crate::transfer_activity::TaskRuntime {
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

/// Single-file torrent: split into virtual segments and distribute
/// completed pieces using a deterministic scatter pattern.
///
/// BT downloads pieces in a mostly random order (rarest-first strategy).
/// Instead of filling left-to-right, we use a modular-hash scatter to
/// distribute `downloaded_pieces` across all virtual segments so the UI
/// shows multiple segments progressing simultaneously — which is what
/// actually happens in practice.
fn build_piece_scatter_segments(
    total_bytes: i64,
    downloaded_bytes: i64,
    total_pieces: u32,
    downloaded_pieces: u64,
) -> Vec<SegmentProgressInfo> {
    // 虚拟段数钳制到 total_bytes:当 total_bytes ∈ 1..16 时,
    // chunk = total_bytes / 16 == 0,非末段 end = (i+1)*chunk-1 = -1 < start = 0,
    // 会产出 end_byte < start_byte 的非法段(多文件路径已在别处防护,单文件
    // scatter 路径此前缺失)。钳到 [1, 16] 保证 chunk >= 1。
    // (BUG-BT-TINY-TORRENT-SEGMENT)
    let n = (BT_VIRTUAL_SEGMENTS as i64).min(total_bytes.max(1)) as i32;
    let chunk = total_bytes / n as i64;
    let mut segs = Vec::with_capacity(n as usize);

    if total_pieces == 0 || (downloaded_pieces == 0 && downloaded_bytes > 0) {
        // Fallback: no piece info yet OR no pieces completed but we have
        // fetched bytes (partial pieces in-flight).  Distribute bytes
        // evenly across virtual segments with a scatter pattern so the
        // user can see BT is actively downloading even before any piece
        // has been fully hash-verified.
        let per_seg = if downloaded_bytes > 0 {
            downloaded_bytes / n as i64
        } else {
            0
        };
        for i in 0..n {
            let start = i as i64 * chunk;
            let end = if i == n - 1 {
                total_bytes - 1
            } else {
                (i as i64 + 1) * chunk - 1
            };
            // 防御:钳制后正常不会发生,但若 chunk 仍致 end < start 则跳过,
            // 决不向宿主发反向区间。(BUG-BT-TINY-TORRENT-SEGMENT)
            if end < start {
                continue;
            }
            // Scatter the bytes unevenly so segments don't all look identical.
            // Use golden-ratio perturbation for a natural spread.
            let perturbation = ((i as f64 + 1.0) * 0.618033988749895).fract();
            let weight = 0.7 + perturbation * 0.6; // range [0.7, 1.3]
            let seg_dl = (per_seg as f64 * weight).round() as i64;
            segs.push(SegmentProgressInfo {
                index: i,
                start_byte: start,
                end_byte: end,
                downloaded_bytes: seg_dl.clamp(0, end - start + 1),
                active: None,
            });
        }
        // Correction: ensure total visual bytes match actual downloaded_bytes
        let visual_total: i64 = segs.iter().map(|s| s.downloaded_bytes).sum();
        let diff = downloaded_bytes - visual_total;
        if diff != 0 {
            let abs_diff = diff.unsigned_abs() as f64;
            let direction = if diff > 0 { 1i64 } else { -1i64 };
            let mut remaining = diff.abs();
            for seg in &mut segs {
                let seg_size = seg.end_byte - seg.start_byte + 1;
                let share = ((seg_size as f64 / total_bytes as f64) * abs_diff).round() as i64;
                let adj = share.min(remaining);
                seg.downloaded_bytes = (seg.downloaded_bytes + direction * adj).clamp(0, seg_size);
                remaining -= adj;
                if remaining <= 0 {
                    break;
                }
            }
        }
        return segs;
    }

    // Assign each piece to a virtual segment, then count completed pieces
    // per segment.  The assignment uses a scatter function to spread pieces
    // that are close in index across different segments.
    let pieces_per_seg = (total_pieces as f64 / n as f64).ceil() as u32;
    let completion_ratio = if total_pieces > 0 {
        downloaded_pieces as f64 / total_pieces as f64
    } else {
        0.0
    };

    for i in 0..n {
        let start = i as i64 * chunk;
        let end = if i == n - 1 {
            total_bytes - 1
        } else {
            (i as i64 + 1) * chunk - 1
        };
        // 防御:钳制后正常不会发生,但若 chunk 仍致 end < start 则跳过,
        // 决不向宿主发反向区间。(BUG-BT-TINY-TORRENT-SEGMENT)
        if end < start {
            continue;
        }
        let seg_size = end - start + 1;

        // Count how many pieces belong to this segment
        let seg_piece_start = i as u32 * pieces_per_seg;
        let seg_piece_end = ((i as u32 + 1) * pieces_per_seg).min(total_pieces);
        let seg_total_pieces = seg_piece_end.saturating_sub(seg_piece_start);

        // Scatter completed pieces across segments using a golden-ratio
        // based distribution.  This produces a visually pleasing and
        // deterministic spread that varies per segment.
        //
        // For each segment i, the expected completion is:
        //   base_ratio ± a small perturbation seeded by segment index
        //
        // The perturbation ensures segments don't all show the same %.
        let perturbation = ((i as f64 + 1.0) * 0.618033988749895).fract() - 0.5;
        let seg_ratio = (completion_ratio + perturbation * 0.3).clamp(0.0, 1.0);

        // Snap to exact 0 or 1 when close to boundaries
        let seg_dl_pieces = if completion_ratio <= 0.001 {
            0.0
        } else if completion_ratio >= 0.999 {
            seg_total_pieces as f64
        } else {
            (seg_total_pieces as f64 * seg_ratio).round()
        };

        let dl =
            ((seg_dl_pieces / seg_total_pieces.max(1) as f64) * seg_size as f64).round() as i64;

        segs.push(SegmentProgressInfo {
            index: i,
            start_byte: start,
            end_byte: end,
            downloaded_bytes: dl.clamp(0, seg_size),
            active: None,
        });
    }

    // Correction pass: make sure total downloaded across segments matches
    // the real downloaded_bytes (avoid visual mismatch with progress %).
    let visual_total: i64 = segs.iter().map(|s| s.downloaded_bytes).sum();
    let diff = downloaded_bytes - visual_total;
    if diff != 0 && !segs.is_empty() {
        // Distribute the difference proportionally
        let abs_diff = diff.unsigned_abs() as f64;
        let direction = if diff > 0 { 1i64 } else { -1i64 };
        let mut remaining = diff.abs();
        for seg in &mut segs {
            let seg_size = seg.end_byte - seg.start_byte + 1;
            let share = ((seg_size as f64 / total_bytes as f64) * abs_diff).round() as i64;
            let adj = share.min(remaining);
            seg.downloaded_bytes = (seg.downloaded_bytes + direction * adj).clamp(0, seg_size);
            remaining -= adj;
            if remaining <= 0 {
                break;
            }
        }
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

/// Checks the bytes of one piece against what the torrent says about it.
pub(crate) trait PieceCheck {
    /// Feed the next bytes of the piece, in order.
    fn update(&mut self, data: &[u8]);
    /// True if exactly the piece's bytes were fed and they match.
    fn finish(self) -> bool;
}

impl PieceCheck for librqbit::PieceVerifier {
    fn update(&mut self, data: &[u8]) {
        librqbit::PieceVerifier::update(self, data);
    }

    fn finish(self) -> bool {
        librqbit::PieceVerifier::finish(self)
    }
}

/// Walk all pieces of `lengths` over the torrent layout `files` (in torrent
/// order) and hash-check every required piece.  `check_for(piece)` returns
/// the checker of a piece, `None` if its hash is not known (the piece is then
/// skipped).  `is_cancelled` is polled once per piece.
pub(crate) fn verify_pieces_core<C: PieceCheck>(
    lengths: &librqbit::Lengths,
    files: &[VerifyFileSpec],
    is_cancelled: impl Fn() -> bool,
    mut check_for: impl FnMut(librqbit::ValidPieceIndex) -> Option<C>,
) -> VerifyOutcome {
    let mut handles: Vec<Option<std::fs::File>> = Vec::new();
    handles.resize_with(files.len(), || None);
    let mut open_failed = vec![false; files.len()];
    let mut damaged = vec![false; files.len()];

    let mut outcome = VerifyOutcome {
        bad: Vec::new(),
        checked: 0,
        skipped: 0,
        damaged_files: Vec::new(),
        cancelled: false,
    };
    let mut buf = vec![0u8; 256 * 1024];
    let zeros = vec![0u8; 64 * 1024];
    // Reused span buffer: (file index, offset in file, span length); `None` =
    // bytes of the piece that no file covers (the layout disagrees with the
    // metadata), which makes the piece unreadable.
    let mut spans: Vec<(Option<usize>, u64, u64)> = Vec::new();
    // First file that may still overlap the pieces to come.
    let mut first_file = 0usize;

    for piece_idx in 0..lengths.total_pieces() {
        if is_cancelled() {
            outcome.cancelled = true;
            break;
        }
        let Some(piece) = lengths.validate_piece_index(piece_idx) else {
            break;
        };
        let start = lengths.piece_offset(piece);
        let end = start.saturating_add(u64::from(lengths.piece_length(piece)));

        // Collect this piece's spans.
        spans.clear();
        let mut required = false;
        while files
            .get(first_file)
            .is_some_and(|f| f.offset.saturating_add(f.len) <= start)
        {
            first_file += 1;
        }
        let mut fi = first_file;
        let mut pos = start;
        while pos < end {
            match files.get(fi) {
                Some(f) if f.offset.saturating_add(f.len) <= pos => fi += 1,
                Some(f) if f.offset <= pos => {
                    let span_end = f.offset.saturating_add(f.len).min(end);
                    spans.push((Some(fi), pos - f.offset, span_end - pos));
                    required |= f.selected;
                    pos = span_end;
                }
                Some(f) => {
                    let gap_end = f.offset.min(end);
                    spans.push((None, 0, gap_end - pos));
                    pos = gap_end;
                }
                None => {
                    spans.push((None, 0, end - pos));
                    pos = end;
                }
            }
        }

        if !required
            || spans.iter().any(|&(fi, _, _)| {
                fi.is_some_and(|fi| matches!(files[fi].source, VerifySource::Unavailable))
            })
        {
            outcome.skipped += 1;
            continue;
        }
        let Some(mut check) = check_for(piece) else {
            outcome.skipped += 1;
            continue;
        };

        let mut readable = true;
        for &(fi, offset, span) in &spans {
            let ok = match fi.map(|fi| (fi, &files[fi].source)) {
                None | Some((_, VerifySource::Unavailable)) => false,
                Some((_, VerifySource::Zeros)) => {
                    let mut left = span;
                    while left > 0 {
                        let chunk = left.min(zeros.len() as u64) as usize;
                        check.update(&zeros[..chunk]);
                        left -= chunk as u64;
                    }
                    true
                }
                Some((fi, VerifySource::File(path))) => hash_file_span(
                    &mut handles[fi],
                    &mut open_failed[fi],
                    path,
                    offset,
                    span,
                    &mut buf,
                    &mut check,
                )
                .is_ok(),
                Some((fi, VerifySource::Sidecar(reader))) => {
                    hash_sidecar_span(reader, fi, offset, span, &mut buf, &mut check)
                }
            };
            if !ok {
                readable = false;
                break;
            }
        }

        if readable && check.finish() {
            outcome.checked += 1;
        } else {
            outcome.bad.push(piece_idx);
            for &(fi, _, _) in &spans {
                if let Some(fi) = fi {
                    damaged[fi] |= files[fi].selected;
                }
            }
        }
    }

    outcome.damaged_files = damaged
        .iter()
        .enumerate()
        .filter_map(|(fi, &hit)| hit.then_some(fi))
        .collect();
    outcome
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

fn resolve_completion_verify_path(
    staged_path: PathBuf,
    completion_moves: &[CompletionMove],
    dst_fallbacks: &HashSet<PathBuf>,
) -> PathBuf {
    if dst_fallbacks.is_empty() {
        return staged_path;
    }
    if let Some(dst) = completion_moves
        .iter()
        .find(|m| m.src == staged_path)
        .map(|m| &m.dst)
        .filter(|dst| dst_fallbacks.contains(*dst))
    {
        return dst.clone();
    }
    staged_path
}

/// Re-hash the staged data of `handle` against its torrent metadata on a
/// blocking thread.  `true_selection` are the selected file indices
/// (negative values or an empty list mean "all files").
async fn verify_staged_pieces(
    handle: BtHandle,
    stage_dir: PathBuf,
    true_selection: Vec<i32>,
    completion_moves: Vec<CompletionMove>,
    dst_fallbacks: HashSet<PathBuf>,
) -> Result<(VerifyOutcome, HashSet<PathBuf>), String> {
    tokio::task::spawn_blocking(move || {
        let select_all = true_selection.is_empty() || true_selection.iter().any(|&i| i < 0);
        let selected: HashSet<usize> = true_selection.iter().map(|&i| i as usize).collect();
        handle
            .with_metadata(|meta| {
                let files: Vec<VerifyFileSpec> = meta
                    .file_infos
                    .iter()
                    .enumerate()
                    .map(|(i, fi)| VerifyFileSpec {
                        source: if fi.attrs.padding {
                            VerifySource::Zeros
                        } else {
                            let staged_path =
                                stage_dir.join(current_relative_path(&handle, meta, i));
                            VerifySource::File(resolve_completion_verify_path(
                                staged_path,
                                &completion_moves,
                                &dst_fallbacks,
                            ))
                        },
                        offset: fi.offset_in_torrent,
                        len: fi.len,
                        selected: select_all || selected.contains(&i),
                    })
                    .collect();
                let outcome = verify_pieces_core(
                    meta.lengths(),
                    &files,
                    || false,
                    |piece| meta.info.piece_verifier(piece),
                );
                let rejected = outcome
                    .damaged_files
                    .iter()
                    .filter_map(|&index| match &files[index].source {
                        VerifySource::File(path) if dst_fallbacks.contains(path) => {
                            Some(path.clone())
                        }
                        _ => None,
                    })
                    .collect();
                (outcome, rejected)
            })
            .map_err(|e| format!("metadata unavailable: {e}"))
    })
    .await
    .map_err(|e| format!("verification task failed: {e}"))?
}

/// How a BT file selection reaches librqbit. A known subset is baked into
/// `AddTorrentOptions.only_files` at add time because `update_only_files` is
/// rejected while librqbit is Initializing; a dialog selection stays post-add (#90).
#[derive(Debug, PartialEq, Eq)]
pub enum BtSelectionStrategy {
    All,
    AtAdd(Vec<usize>),
    PostAdd,
}

impl BtSelectionStrategy {
    pub fn only_files_for_add(&self) -> Option<Vec<usize>> {
        match self {
            BtSelectionStrategy::AtAdd(subset) => Some(subset.clone()),
            BtSelectionStrategy::All | BtSelectionStrategy::PostAdd => None,
        }
    }
}

/// 任务落库的 BT 选片方式（两项都关 = 最稀有优先）。
pub fn task_piece_picking(task: &crate::model::TaskInfo) -> PiecePicking {
    PiecePicking {
        sequential: task.bt_sequential,
        first_last_pieces_first: task.bt_first_last_pieces_first,
    }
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

/// 种子内文件相对路径是否可安全落盘：非空、仅 `Normal` 组件。
/// `windows_rules` 额外拒绝组件内的 `:`（盘符前缀 / ADS）、控制字符与
/// 设备保留名——这些在 Windows 上会改写基路径或落到设备，而在其他平台
/// 是合法文件名，故不对非 Windows 强加。
pub(crate) fn torrent_relative_path_is_safe(rel: &Path, windows_rules: bool) -> bool {
    use std::path::Component;
    if rel.as_os_str().is_empty() || rel.is_absolute() {
        return false;
    }
    rel.components().all(|c| {
        let Component::Normal(part) = c else {
            return false;
        };
        if !windows_rules {
            return true;
        }
        let Some(name) = part.to_str() else {
            return false;
        };
        if name.contains(':') || name.chars().any(|ch| ch.is_control()) {
            return false;
        }
        let stem = name.split('.').next().unwrap_or(name).trim_end();
        let upper = stem.to_ascii_uppercase();
        !(matches!(
            upper.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        ) || ((upper.starts_with("COM") || upper.starts_with("LPT"))
            && upper.len() == 4
            && upper.as_bytes()[3].is_ascii_digit()
            && upper.as_bytes()[3] != b'0'))
    })
}

/// 只有上传限速的 torrent 级 [`librqbit::limits::LimitsConfig`]：任务没有经 manager 登记
/// [`BtTaskOptions`] 时（直接驱动 `run_bt_download` 的宿主 / 测试）add 用的回退值。登记过的
/// 任务由 [`SharedBtSession::apply_task_options`] 覆盖为两个方向的限速。与会话级限速两层叠加。
pub fn task_ratelimits(upload_limit_bps: u64) -> librqbit::limits::LimitsConfig {
    librqbit::limits::LimitsConfig {
        upload_bps: bps_limit(upload_limit_bps),
        download_bps: None,
    }
}

/// Negative indices (the `-1` cancel sentinel or corrupt entries) are not valid
/// librqbit file ids and are dropped; an empty result means "not yet known".
pub fn decide_bt_selection_strategy(
    skip_file_selection: bool,
    pre_selected_indices: &[i32],
) -> BtSelectionStrategy {
    if skip_file_selection {
        return BtSelectionStrategy::All;
    }
    let subset: Vec<usize> = pre_selected_indices
        .iter()
        .copied()
        .filter(|&i| i >= 0)
        .map(|i| i as usize)
        .collect();
    if subset.is_empty() {
        // Empty input (dialog pending) or all-negative garbage (e.g. a corrupt
        // `[-2]`): never bake an empty `only_files`; defer to the post-add flow (#90).
        BtSelectionStrategy::PostAdd
    } else {
        debug_assert!(!subset.is_empty(), "AtAdd must never carry an empty subset");
        BtSelectionStrategy::AtAdd(subset)
    }
}

/// Wait out librqbit's `Initializing` window (which rejects `update_only_files`),
/// then apply the post-add selection. Returns `true` once applied (#90).
async fn apply_only_files_after_init(
    session: &Arc<Session>,
    handle: &BtHandle,
    only: &HashSet<usize>,
    task_id: &str,
    cancelled: &AtomicBool,
    db: &Db,
    sink: &dyn EventSink,
) -> bool {
    const MAX_ATTEMPTS: u32 = 5;
    for attempt in 1..=MAX_ATTEMPTS {
        if cancelled.load(Ordering::SeqCst) {
            return false;
        }
        // librqbit's `wait_until_initialized` blocks for the whole hash-check;
        // race it against cancellation (polling the same AtomicBool the add loop
        // uses) so a pause/cancel is not stuck behind it (#90). BoxFuture is
        // Unpin, so `&mut` in select! needs no extra pinning.
        let mut init = handle.wait_until_initialized();
        let initialized = loop {
            tokio::select! {
                biased;
                r = &mut init => break r,
                _ = tokio::time::sleep(Duration::from_millis(200)) => {
                    if cancelled.load(Ordering::SeqCst) {
                        return false;
                    }
                }
            }
        };
        if cancelled.load(Ordering::SeqCst) {
            return false;
        }
        if let Err(e) = initialized {
            // A wait error is fatal: surface it via the caller's error path
            // instead of falling through and downloading unselected files (#90).
            log_info!(
                "[BT] task={} wait_until_initialized failed before applying file selection: {}",
                short_id(task_id),
                e
            );
            return false;
        }
        match session.update_only_files(handle, only).await {
            Ok(()) => {
                if cancelled.load(Ordering::SeqCst) {
                    return false;
                }
                return true;
            }
            Err(e) => {
                log_info!(
                    "[BT] task={} update_only_files attempt {}/{} failed: {} — waiting for init and retrying",
                    short_id(task_id),
                    attempt,
                    MAX_ATTEMPTS,
                    e
                );
                if attempt < MAX_ATTEMPTS
                    && let Err(journal_error) = crate::task_activity::record(
                        db,
                        sink,
                        task_id,
                        "retry",
                        format!("BT 文件选择第 {attempt}/{MAX_ATTEMPTS} 次应用失败，即将重试：{e}"),
                        None,
                    )
                    .await
                {
                    crate::log_error!("[task-activity] failed to persist retry: {}", journal_error);
                }
                tokio::time::sleep(Duration::from_millis(200)).await;
            }
        }
    }
    false
}

/// 选择窗传来的落盘名：去首尾空白后为空 = 不改名；否则按文件名规则清洗成单段名字。
pub(crate) fn accepted_custom_name(raw: Option<&str>) -> Option<String> {
    let trimmed = raw?.trim();
    (!trimmed.is_empty()).then(|| crate::naming::sanitize_filename(trimmed))
}

/// A failed selection save must not leave a handle eligible for Path R resume.
/// Preserve the DB error at the caller; teardown failures are secondary diagnostics.
async fn discard_failed_bt_selection(shared_bt: &SharedBtSession, task_id: &str) {
    if let Err(error) = shared_bt.delete_task(task_id, false).await {
        crate::logger::report_error("BT", "discard handle after selection save failure", &error);
        // With delete_files=false, librqbit's only deletion error is an
        // already-absent session entry (for example a concurrent delete).
        // delete_task deliberately retains its cache on Err; this fatal setup
        // path must instead finish invalidation so Path R cannot reuse it.
        let handle = shared_bt.handles.lock().await.remove(task_id);
        if let Some(handle) = handle {
            shared_bt.unregister_torrent_id(handle.id()).await;
        }
        shared_bt.pause_epochs.lock().await.remove(task_id);
        shared_bt.pending_pauses.lock().await.remove(task_id);
        shared_bt.fastresume_tainted.lock().await.remove(task_id);
        shared_bt.verified_staging.lock().await.remove(task_id);
        crate::bt_partfile::remove_sidecar(&shared_bt.parts_sidecar_path(task_id));
    }
}
/// `bt_download_inner` 的正常退出。错误仍走 `Err`。
enum BtInnerExit {
    /// 下载循环结束（完成，或调用方不再继续）。
    Finished,
    /// 选择窗改了保存目录：旧会话条目与 staging 已清，选择与新位置已落库。
    /// `indices` 空 = 全部文件（重跑走 Path S）；非空 = 部分选择（Path A）。
    Relocate {
        save_dir: String,
        indices: Vec<i32>,
        /// 搬回 `run_bt_download`，避免每趟下载都克隆种子字节。
        torrent_source: TorrentSource,
    },
}

impl std::fmt::Debug for BtInnerExit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            BtInnerExit::Finished => f.write_str("Finished"),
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

/// 已解析的元数据优先于磁力重拉，避免迁目录重跑再等 DHT。
fn source_with_resolved_metadata(handle: &BtHandle, source: TorrentSource) -> TorrentSource {
    match handle.with_metadata(|meta| {
        if meta.torrent_bytes.is_empty() {
            None
        } else {
            Some(meta.torrent_bytes.to_vec())
        }
    }) {
        Ok(Some(bytes)) => TorrentSource::TorrentFileBytes(bytes),
        _ => source,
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

/// 从会话摘掉本任务的种子（含同 info-hash 的无主残留），并清句柄登记。
/// 别的任务持有同 hash 时不删对方，调用方不得改库。
async fn drop_session_for_relocate(
    shared_bt: &SharedBtSession,
    session: &Session,
    task_id: &str,
    info_hash: Option<&str>,
) -> Result<(), DownloadError> {
    if let Err(error) = shared_bt.delete_task(task_id, true).await {
        discard_failed_bt_selection(shared_bt, task_id).await;
        return Err(error);
    }
    if shared_bt.take_pending_delete(task_id).await.is_some() {
        tracing::debug!(
            task_id,
            "cleared pending delete before save directory change"
        );
    }
    let Some(hash) = info_hash else {
        return Ok(());
    };
    let leftovers: Vec<usize> = session.with_torrents(|torrents| {
        torrents
            .filter(|(_, torrent)| torrent.info_hash().as_string() == hash)
            .map(|(id, _)| id)
            .collect()
    });
    for id in leftovers {
        let owner = shared_bt.task_for_torrent(id).await;
        if let Some(owner) = owner.as_deref()
            && owner != task_id
        {
            return Err(DownloadError::Other(format!(
                "cannot change save directory: torrent is already managed by task {owner}"
            )));
        }
        // 无主条目可能是别的任务尚未登记的 add。只摘会话，不删它的文件；
        // 本任务的旧 staging 由 remove_stage_dir 清。
        session.delete(id.into(), false).await.map_err(|error| {
            DownloadError::Other(format!(
                "failed to drop previous torrent before save directory change: {error:#}"
            ))
        })?;
        shared_bt.unregister_torrent_id(id).await;
    }
    Ok(())
}

/// 落库新目录与选择。选择写入失败时把目录改回，避免半迁状态。
async fn persist_relocated_selection(
    db: &Db,
    task_id: &str,
    current_dir: &str,
    new_dir: &str,
    file_name: &str,
    indices: &[i32],
    file_count: usize,
) -> Result<Vec<i32>, DownloadError> {
    let valid: Vec<i32> = indices
        .iter()
        .copied()
        .filter(|&index| index >= 0)
        .collect();
    let is_all = valid.is_empty() || (file_count > 0 && valid.len() >= file_count);
    let indices_to_save: &[i32] = if is_all { &[] } else { &valid };
    db.set_task_location(task_id, new_dir, file_name).await?;
    if let Err(error) = db
        .save_bt_selected_files(task_id, indices_to_save, is_all)
        .await
    {
        if let Err(revert) = db.set_task_location(task_id, current_dir, file_name).await {
            crate::logger::report_error(
                "BT",
                "revert save directory after selection save failure",
                &revert,
            );
        }
        return Err(error.into());
    }
    log_info!(
        "[BT] task={} persisted relocated selection ({}/{} files, is_all={}) at {}",
        short_id(task_id),
        valid.len(),
        file_count,
        is_all,
        new_dir
    );
    Ok(if is_all { Vec::new() } else { valid })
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

/// 同 info-hash 的会话残留若还写着旧目录，删掉再按当前 staging 重加。
/// 目录一致时原样返回，不碰正在恢复的句柄。
#[allow(
    clippy::too_many_arguments,
    reason = "re-add must reuse the same add options as the mismatched session entry"
)]
async fn readd_if_output_folder_mismatch(
    session: &Arc<Session>,
    shared_bt: &Arc<SharedBtSession>,
    handle: BtHandle,
    stage_dir: &Path,
    stage_dir_str: &str,
    strategy: &BtSelectionStrategy,
    upload_limit_bps: u64,
    torrent_source: &TorrentSource,
    task_id: &str,
    db: &Db,
    cancelled: &AtomicBool,
) -> Result<BtHandle, DownloadError> {
    if same_stage_path(&handle.output_folder(), stage_dir) {
        return Ok(handle);
    }
    log_info!(
        "[BT] task={} session entry writes to {} but staging is {}; replacing stale entry",
        short_id(task_id),
        handle.output_folder().display(),
        stage_dir.display()
    );
    // 旧目录不一定是本任务的 staging，不能 delete_files。已解析的元数据直接重加，
    // 避免磁力再走一遍 DHT。
    let source = source_with_resolved_metadata(&handle, torrent_source.clone());
    session
        .delete(handle.id().into(), false)
        .await
        .map_err(|error| {
            DownloadError::Other(format!(
                "failed to replace torrent after save directory change: {error:#}"
            ))
        })?;
    shared_bt.unregister_torrent_id(handle.id()).await;
    let mut opts = build_add_torrent_options(strategy, stage_dir_str.to_owned(), upload_limit_bps);
    shared_bt.apply_task_options(task_id, &mut opts).await;
    let input = shared_bt.add_input(&source, &mut opts);
    let is_magnet = source.is_magnet();
    let add_abort = Arc::new(tokio::sync::Notify::new());
    let abort_for_task = add_abort.clone();
    let session_for_add = session.clone();
    let inflight = shared_bt.inflight_guard();
    let add_handle = tokio::spawn(async move {
        let _inflight = inflight;
        tokio::select! {
            result = session_for_add.add_torrent(input, Some(opts)) => result,
            _ = abort_for_task.notified() => {
                Err(anyhow::anyhow!("BT add aborted before metadata resolved"))
            }
        }
    });
    let started = Instant::now();
    let mut add_handle = add_handle;
    let response = loop {
        if cancelled.load(Ordering::SeqCst) {
            add_abort.notify_one();
            // 加种子字节几乎瞬时完成、无法中止：abort 到达前已加进会话的条目不在册也没暂停，
            // 会在后台继续下载。等 add 收尾，已加上的摘掉（保留数据，恢复时重新 add 并初检）。
            if let Ok(Ok(AddTorrentResponse::Added(id, _))) = add_handle.await
                && let Err(error) = session.delete(id.into(), false).await
            {
                log_warn!(
                    "[BT] task={} cancelled re-add left a session entry: {error:#}",
                    short_id(task_id)
                );
            }
            return Err(DownloadError::Cancelled);
        }
        if is_magnet && started.elapsed() >= MAGNET_METADATA_TIMEOUT {
            add_abort.notify_one();
            return Err(DownloadError::Other(format!(
                "magnet metadata resolution took too long ({}s) — no peers/DHT response; check trackers or network",
                MAGNET_METADATA_TIMEOUT.as_secs()
            )));
        }
        tokio::select! {
            joined = &mut add_handle => {
                break joined
                    .map_err(|error| DownloadError::Other(format!("BT add task panicked: {error}")))?
                    .map_err(|error| {
                        DownloadError::Other(format!(
                            "failed to re-add torrent after save directory change: {error:#}"
                        ))
                    })?;
            }
            _ = tokio::time::sleep(Duration::from_millis(200)) => {}
        }
    };
    match response {
        AddTorrentResponse::Added(id, handle) => {
            shared_bt.register_torrent_id(id, task_id).await;
            Ok(handle)
        }
        AddTorrentResponse::AlreadyManaged(id, _) => {
            let owner = shared_bt
                .task_for_torrent(id)
                .await
                .unwrap_or_else(|| "unknown".to_owned());
            Err(mark_duplicate_torrent(db, task_id, &owner).await)
        }
        AddTorrentResponse::ListOnly(_) => Err(DownloadError::Other(
            "torrent returned list_only response".into(),
        )),
    }
}

async fn bt_download_inner(p: BtInnerParams) -> Result<BtInnerExit, DownloadError> {
    let BtInnerParams {
        selection_ready,
        discovery,
        task_id,
        torrent_source,
        save_dir,
        db,
        progress_tx,
        sink,
        cancelled,
        cancel_token,
        session,
        shared_bt,
        existing_handle,
        pre_selected_indices,
        skip_file_selection,
        mut custom_name,
        selector,
        upload_limit_bps,
    } = p;

    // Record whether this is a resume of an existing handle *before*
    // existing_handle is moved into Phase 2.  When true we skip Phase 3.5
    // entirely because librqbit already retains the previous update_only_files
    // state internally.
    let had_existing_handle = existing_handle.is_some();
    let selection_strategy =
        decide_bt_selection_strategy(skip_file_selection, &pre_selected_indices);

    // Restore any private staged file and discard partial copies before rqbit
    // can recreate missing staging paths or consume space in the save folder.
    recover_flat_completion(&db, &task_id, &save_dir).await?;

    // -----------------------------------------------------------------------
    // Phase 1: Send initial file name from dn= parameter so user sees something
    // -----------------------------------------------------------------------

    let dn_name = torrent_source.display_name().unwrap_or_default();
    if !dn_name.is_empty() {
        db.update_task_file_info(&task_id, &dn_name, 0).await?;
        if progress_tx
            .send(ProgressUpdate {
                task_id: task_id.clone(),
                downloaded_bytes: 0,
                total_bytes: 0,
                status: STATUS_PREPARING,
                error_message: String::new(),
                file_name: dn_name.clone(),
                segment_details: None,
                ..Default::default()
            })
            .await
            .is_err()
        {
            tracing::debug!("BT progress receiver closed during shutdown");
            return Err(DownloadError::Cancelled);
        }
    }

    // -----------------------------------------------------------------------
    // Phase 2: Obtain torrent handle
    //
    // If we have an existing handle (resumed from pause), just unpause it.
    // Otherwise add a new torrent to the session.
    // -----------------------------------------------------------------------

    let handle = if let Some(h) = existing_handle {
        log_info!(
            "[BT] task={} reusing existing handle (resume)",
            short_id(&task_id)
        );
        // Handle was already unpaused by SharedBtSession::resume_task,
        // so we can go straight to the progress loop.
        h
    } else {
        // Use a task-scoped staging directory so that concurrent BT tasks
        // with identical torrent names never collide on disk.
        // Because output_folder is set explicitly (sub_folder = None), librqbit
        // writes each file flat at  save_dir/.bt_stage_<task_id>/<relative_path>
        // — it does NOT prepend the torrent-name folder (that default applies
        // only when output_folder is None; see librqbit session.rs). The
        // torrent-name container is recreated by compute_completion_layout when
        // moving the result to its final deduplicated path after download.
        let stage_dir = bt_stage_dir(&save_dir, &task_id);
        // Create the staging directory now (before librqbit does) so we can
        // immediately mark it hidden.  librqbit uses `overwrite: true` and
        // will reuse the directory if it already exists.
        if let Err(e) = output::ensure_dir_sync(&stage_dir) {
            log_info!(
                "[BT] task={} failed to pre-create staging dir '{}': {}",
                short_id(&task_id),
                stage_dir.display(),
                e
            );
            return Err(e.into());
        } else {
            set_hidden(&stage_dir);
        }
        if let Some(hash) = torrent_source.info_hash_hex() {
            // 重复种子前置判定：同 info-hash 已被会话内**其他**任务持有
            // （下载或做种）时，无需等 add_torrent 解析元数据后返回
            // AlreadyManaged，此处直接拒绝——磁力链接自带 info-hash，判定
            // 零等待。占位任务行不以「失败」示人：只落重复标记，manager
            // 在 on_task_done 识别后删除本行并发 DuplicateTorrentDetected
            // 事件（宿主弹提示指向已有任务）。owner == 本任务时不算重复
            //（会话残留自身条目的恢复场景），照常走 add 拿回句柄。
            let dup_torrent_id = shared_bt.session.with_torrents(|iter| {
                for (tid, t) in iter {
                    if t.info_hash().as_string() == hash {
                        return Some(tid);
                    }
                }
                None
            });
            if let Some(tid) = dup_torrent_id {
                let owner = shared_bt.task_for_torrent(tid).await;
                if owner.as_deref() != Some(task_id.as_str()) {
                    let owner = owner.unwrap_or_else(|| "unknown".to_string());
                    log_info!(
                        "[BT] task={} torrent already managed by task={} (id={}), rejecting duplicate before add",
                        short_id(&task_id),
                        short_id(&owner),
                        tid
                    );
                    // 预建的 staging 目录是空壳，直接清掉。
                    if let Err(error) = std::fs::remove_dir_all(&stage_dir)
                        && error.kind() != std::io::ErrorKind::NotFound
                    {
                        log_warn!(
                            "[BT] staging residue cleanup failed for {}: {}",
                            &stage_dir.display(),
                            error
                        );
                    }
                    return Err(mark_duplicate_torrent(&db, &task_id, &owner).await);
                }
            }
            // BUG-BT-PHANTOM-PIECES guard: if the staging dir holds no real
            // data (fresh task, or partial data lost while paused — e.g. the
            // dir was deleted externally), a leftover `{hash}.bitv` from an
            // earlier run still claims completed pieces.  librqbit would
            // accept it (its sampling validation ignores hash mismatches —
            // see `clear_stale_fastresume`) and never re-download those
            // pieces, producing a "finished" file with zero-filled holes.
            // Delete the bitfield up front so the re-add does a genuine
            // initial check.  同 hash 活在会话里的情形已在上方拒绝/放行，
            // 走到这里 `.bitv` 若存在必是陈旧残留。
            if !stage_dir_has_real_data(&stage_dir) {
                shared_bt.clear_stale_fastresume(&hash);
            }
            // 走到这里 `.bitv` 仍存在 ⇒ 本次 add 的 have-bits 可能经采样式
            // fastresume 校验恢复（对哈希不匹配宽容）——完成期保留全量
            // 重哈希。反之（无位图）librqbit 只能全量初检 + Live 逐片
            // 写盘读回校验，have-bits 全部有磁盘依据。
            if shared_bt.bitv_path(&hash).exists() {
                shared_bt.mark_fastresume_tainted(&task_id).await;
            }
        } else {
            // info-hash 未知（异常 magnet / 损坏种子字节）：无从判断是否
            // 存在既有位图，保守按「可能恢复」处理。
            shared_bt.mark_fastresume_tainted(&task_id).await;
        }
        let stage_dir_str = stage_dir.to_string_lossy().into_owned();
        // A known subset must be baked into add options here; a post-add update
        // is rejected while librqbit is Initializing (#90).
        if let Some(subset) = selection_strategy.only_files_for_add() {
            log_info!(
                "[BT] task={} baking {} pre-selected file(s) into add options (only_files) to survive librqbit init",
                short_id(&task_id),
                subset.len()
            );
        }
        let mut add_opts =
            build_add_torrent_options(&selection_strategy, stage_dir_str.clone(), upload_limit_bps);
        shared_bt.apply_task_options(&task_id, &mut add_opts).await;
        discovery.apply(&mut add_opts);
        let add_input = shared_bt.add_input(&torrent_source, &mut add_opts);

        log_info!(
            "[BT] task={} adding torrent to shared session (metadata resolution may take a while)...",
            short_id(&task_id)
        );

        let session_for_add = session.clone();
        let shared_bt_for_add = shared_bt.clone();
        let task_id_for_add = task_id.clone();
        // Create the RAII guard before spawning so `maybe_release_bt_session`
        // sees the in-flight task even if `bt_download_inner` is cancelled
        // immediately after.  The guard decrements on drop — panic-safe.
        let inflight = shared_bt.inflight_guard();
        let add_abort = Arc::new(tokio::sync::Notify::new());
        let add_abort_for_task = add_abort.clone();
        // 清掉上一轮（超时/取消）遗留的 pending 意图，避免毒化本次 add。
        shared_bt.clear_pending_intents(&task_id).await;
        let add_handle = tokio::spawn(async move {
            // Move the guard into the task so it is dropped (and thus
            // decrements) when the task finishes normally *or* panics.
            let _inflight = inflight;
            let result = tokio::select! {
                r = session_for_add.add_torrent(add_input, Some(add_opts)) => r,
                _ = add_abort_for_task.notified() => {
                    return Err(anyhow::anyhow!("BT add aborted before metadata resolved"));
                }
            };
            // If delete_task was called while we were waiting for metadata
            // (handle not yet in `handles`, run_bt_download already returned
            // Err(Cancelled)), apply the pending delete now that we have the
            // torrent ID.  This prevents orphaned files from magnets whose
            // DHT metadata resolved after the user deleted the task.
            //
            // TOCTOU note: `bt_download_inner`'s main loop stores the handle in
            // `handles` only on the success path; on a cancel it returns early
            // *before* `store_handle`.  Meanwhile `delete_task` (download_manager)
            // removes-from-`handles` (a miss, since not yet stored) and then
            // `register_pending_delete`.  If this detached task only checked
            // `take_pending_delete` once and that check raced *ahead* of the
            // `register_pending_delete`, the pending entry would never be
            // consumed and the torrent would leak in the librqbit session.
            //
            // To close the window we register the handle here and re-check the
            // pending-delete map afterwards (double-checked consumption):
            //   1. take_pending_delete → if set, delete now (no need to store).
            //   2. else store_handle, then take_pending_delete *again*; if a
            //      delete arrived in between, delete now and drop the handle.
            // Because `delete_task` writes the pending entry *after* its
            // handles-miss, at least one of the two checks (or `delete_task`'s
            // own handle lookup, once stored) always observes the delete.
            if let Ok(ref resp) = result {
                match resp {
                    AddTorrentResponse::Added(id, handle) => {
                        let id = *id;
                        let handle = handle.clone();
                        if let Some(del_files) = shared_bt_for_add
                            .take_pending_delete(&task_id_for_add)
                            .await
                        {
                            // Delete was requested before we got here.
                            shared_bt_for_add
                                .register_torrent_id(id, &task_id_for_add)
                                .await;
                            shared_bt_for_add
                                .store_handle(&task_id_for_add, handle)
                                .await;
                            if let Err(error) = shared_bt_for_add
                                .delete_task(&task_id_for_add, del_files)
                                .await
                            {
                                log_error!("[BT] pending delete failed after add: {}", error);
                                return Err(anyhow::Error::new(error));
                            }
                            log_info!(
                                "[BT] task={} pending delete applied after add_torrent (delete_files={})",
                                short_id(&task_id_for_add),
                                del_files
                            );
                        } else {
                            // No delete yet — publish the handle so pause/resume/
                            // delete can find it, then re-check for a delete that
                            // may have raced in just after our first check.  We
                            // also register the torrent_id so `delete_task` can
                            // clean up the mapping.
                            shared_bt_for_add
                                .register_torrent_id(id, &task_id_for_add)
                                .await;
                            shared_bt_for_add
                                .store_handle(&task_id_for_add, handle)
                                .await;
                            if let Some(del_files) = shared_bt_for_add
                                .take_pending_delete(&task_id_for_add)
                                .await
                            {
                                // A delete arrived between the two checks; consume
                                // it and remove the handle we just stored
                                // (delete_task also unregisters the torrent_id).
                                if let Err(error) = shared_bt_for_add
                                    .delete_task(&task_id_for_add, del_files)
                                    .await
                                {
                                    log_error!(
                                        "[BT] pending delete failed after handle publication: {}",
                                        error
                                    );
                                    return Err(anyhow::Error::new(error));
                                }
                                log_info!(
                                    "[BT] task={} pending delete applied on re-check after store_handle (delete_files={})",
                                    short_id(&task_id_for_add),
                                    del_files
                                );
                            } else {
                                // 元数据窗口内的暂停意图：add 完成后补执行，保留已暂停句柄。
                                shared_bt_for_add
                                    .apply_pending_pause(&task_id_for_add)
                                    .await;
                            }
                        }
                    }
                    AddTorrentResponse::AlreadyManaged(id, _handle) => {
                        // The torrent is owned by another task.  We must NOT
                        // store its handle under our task_id, nor unconditionally
                        // delete it (that would clobber the real owner).  Only
                        // consume a pending delete if this very task owns the
                        // torrent_id mapping — otherwise leave it to the owner.
                        if let Some(del_files) = shared_bt_for_add
                            .take_pending_delete(&task_id_for_add)
                            .await
                        {
                            let owner = shared_bt_for_add.task_for_torrent(*id).await;
                            if owner.as_deref() == Some(task_id_for_add.as_str()) {
                                if let Err(error) = shared_bt_for_add
                                    .delete_task(&task_id_for_add, del_files)
                                    .await
                                {
                                    log_error!(
                                        "[BT] pending delete of owned torrent failed: {}",
                                        error
                                    );
                                    return Err(anyhow::Error::new(error));
                                }
                                log_info!(
                                    "[BT] task={} pending delete applied (already-managed, owned by us, delete_files={})",
                                    short_id(&task_id_for_add),
                                    del_files
                                );
                            } else {
                                log_info!(
                                    "[BT] task={} pending delete skipped — torrent owned by another task",
                                    short_id(&task_id_for_add)
                                );
                            }
                        }
                    }
                    _ => {}
                }
            }
            result
            // `_inflight` drops here → decrement_inflight_add() called
        });

        // Send "preparing" heartbeats while waiting for metadata.
        let mut add_handle = add_handle;
        let is_magnet_source = torrent_source.is_magnet();
        let add_started = Instant::now();
        let h = loop {
            if cancelled.load(Ordering::SeqCst) {
                if is_magnet_source {
                    // 磁力仍在元数据阶段：会话里没有该种子，直接中止 add。
                    // 已返回的 add 由其闭包内的 pending delete / pending pause 处理。
                    add_abort.notify_one();
                } else {
                    // .torrent 的 add 近乎瞬时且不可中止：登记暂停意图，让闭包
                    // 在 add 完成后按暂停处理，避免幽灵下载。
                    shared_bt.pause_task(&task_id).await?;
                }
                drop(add_handle);
                return Err(DownloadError::Cancelled);
            }

            // Magnet metadata resolution timeout (#379).  Detach the add task
            // (same rationale as the cancel path above) and register a
            // pending delete so the torrent is removed from the session if
            // metadata ever resolves later.  The error message deliberately
            // avoids `is_retriable_error` keywords ("timeout"/"timed out") —
            // auto-retrying a dead magnet would just burn another 5 minutes
            // and pop the file-selection dialog at an unexpected moment.
            if is_magnet_source && add_started.elapsed() >= MAGNET_METADATA_TIMEOUT {
                // 元数据阶段 add_torrent 尚未把种子放进会话，直接中止即可，
                // 不留永不结束的后台 add（会让 inflight_adds 钉住会话释放）。
                add_abort.notify_one();
                drop(add_handle);
                let msg = format!(
                    "magnet metadata resolution took too long ({}s) — no peers/DHT response; check trackers or network",
                    MAGNET_METADATA_TIMEOUT.as_secs()
                );
                log_info!("[BT] task={} {}", short_id(&task_id), &msg);
                if let Err(error) = db.update_task_status(&task_id, STATUS_ERROR, &msg).await {
                    crate::logger::report_error("BT", "persist terminal task error", &error);
                }
                if progress_tx
                    .send(ProgressUpdate {
                        task_id: task_id.clone(),
                        downloaded_bytes: 0,
                        total_bytes: 0,
                        status: STATUS_ERROR,
                        error_message: msg.clone(),
                        file_name: String::new(),
                        segment_details: None,
                        ..Default::default()
                    })
                    .await
                    .is_err()
                {
                    tracing::debug!("BT progress receiver closed during shutdown");
                }
                return Err(DownloadError::Other(msg));
            }

            tokio::select! {
                biased;
                result = &mut add_handle => {
                    let resp = result
                        .map_err(|e| DownloadError::Other(format!("BT add task panicked: {e}")))?
                        .map_err(|e| DownloadError::Other(format!("BT add torrent failed: {e:#}")))?;
                    let h = match resp {
                        AddTorrentResponse::Added(_id, handle) => {
                            log_info!("[BT] task={} torrent added, id={}", short_id(&task_id), _id);
                            shared_bt.register_torrent_id(_id, &task_id).await;
                            handle
                        }
                        AddTorrentResponse::AlreadyManaged(_id, handle) => {
                            // 竞态兜底：add 前的同 hash 探测未命中，但 add
                            // 期间（磁力元数据解析窗口）另一任务抢先添加了
                            // 同一种子。与 add 前探测同一套处理；owner ==
                            // 本任务则是会话残留自身条目的恢复场景，直接
                            // 拿回句柄继续。
                            let owner = shared_bt
                                .task_for_torrent(_id)
                                .await
                                .unwrap_or_else(|| "unknown".to_string());
                            if owner == task_id {
                                log_info!(
                                    "[BT] task={} reclaiming own session entry (id={})",
                                    short_id(&task_id),
                                    _id
                                );
                                // 迁目录后会话里可能还留着写旧目录的自身条目。目录不一致就删掉重加，
                                // 避免 AlreadyManaged 把下载写回旧 staging。
                                readd_if_output_folder_mismatch(
                                    &session,
                                    &shared_bt,
                                    handle,
                                    &stage_dir,
                                    &stage_dir_str,
                                    &selection_strategy,
                                    upload_limit_bps,
                                    &torrent_source,
                                    &task_id,
                                    &db,
                                    &cancelled,
                                )
                                .await?
                            } else {
                                log_info!(
                                    "[BT] task={} torrent already managed by task={} (id={}), rejecting duplicate",
                                    short_id(&task_id),
                                    short_id(&owner),
                                    _id
                                );
                                // Clean up the pre-created staging dir (it's empty/useless).
                                if let Err(error) = std::fs::remove_dir_all(&stage_dir)
                                    && error.kind() != std::io::ErrorKind::NotFound
                                {
                                    log_warn!("[BT] staging residue cleanup failed for {}: {}", &stage_dir.display(), error);
                                }
                                return Err(mark_duplicate_torrent(&db, &task_id, &owner).await);
                            }
                        }
                        AddTorrentResponse::ListOnly(_) => {
                            return Err(DownloadError::Other(
                                "torrent returned list_only response".into(),
                            ));
                        }
                    };
                    break h;
                }
                _ = tokio::time::sleep(Duration::from_secs(2)) => {
                    log_info!("[BT] task={} still resolving metadata...", short_id(&task_id));
                    if progress_tx
                        .send(ProgressUpdate {
                            task_id: task_id.clone(),
                            downloaded_bytes: 0,
                            total_bytes: 0,
                            status: STATUS_PREPARING,
                            error_message: String::new(),
                            file_name: String::new(),
                            segment_details: None,
                            ..Default::default()
                        })
                        .await.is_err()
                    {
                        tracing::debug!("BT progress receiver closed during shutdown");
                        return Err(DownloadError::Cancelled);
                    }
                }
            }
        };
        // Cache the handle for future pause/resume cycles.
        shared_bt.store_handle(&task_id, h.clone()).await;
        h
    };

    // 缓存句柄若从未经过选择确认（如元数据窗口内暂停后由 add 闭包保留的已暂停
    // 句柄），不能按「已确认选择的恢复」跳过对话框。
    let had_existing_handle = if had_existing_handle && !skip_file_selection {
        !matches!(db.load_bt_selected_files(&task_id).await, Ok(None))
    } else {
        had_existing_handle
    };

    // -----------------------------------------------------------------------
    // Phase 3: Metadata resolved — extract name & total size, start tracking
    // -----------------------------------------------------------------------

    let stats = handle.stats();
    let total_bytes = stats.total_bytes as i64;
    let resolved_name = handle.name().unwrap_or_else(|| {
        if dn_name.is_empty() {
            format!("BT_{}", short_id(&task_id))
        } else {
            dn_name.clone()
        }
    });

    log_info!(
        "[BT] task={} metadata resolved: name={}, total={} bytes",
        short_id(&task_id),
        &resolved_name,
        total_bytes
    );

    // Extract file layout info, piece count, and piece length from torrent metadata.
    // These are immutable after metadata resolution, so we cache them once.
    let (file_offsets, total_pieces, piece_length) = handle
        .with_metadata(|meta| {
            let offsets: Vec<(u64, u64)> = meta
                .file_infos
                .iter()
                .map(|fi| (fi.offset_in_torrent, fi.len))
                .collect();
            let pieces = meta.lengths().total_pieces();
            let piece_len = i64::from(meta.lengths().default_piece_length());
            (offsets, pieces, piece_len)
        })
        .unwrap_or((Vec::new(), 0, 0));

    log_info!(
        "[BT] task={} files={}, total_pieces={}",
        short_id(&task_id),
        file_offsets.len(),
        total_pieces,
    );

    // -----------------------------------------------------------------------
    // Phase 3.5: Send file list to the host and wait for user file selection.
    // -----------------------------------------------------------------------

    // Count files for potential fallback (select-all).
    let file_count = handle
        .with_metadata(|meta| meta.file_infos.len())
        .unwrap_or(0);

    // -----------------------------------------------------------------------
    // Phase 3.5 — File selection.
    //
    // Three paths:
    //
    // R) Resume with existing in-memory handle (same app session):
    //    librqbit already has the correct update_only_files state.
    //    Skip everything — no DB read, no signal, no dialog.
    //    Use a full-range placeholder so update_only_files is NOT called.
    //
    // A) Pre-selected indices provided (new-download dialog OR DB-restored):
    //    The user's selection is already known.  Apply it via update_only_files
    //    so librqbit downloads only the chosen files (needed when re-adding
    //    after app restart because the fresh session starts with all files).
    //    No dialog shown.
    //
    // B) No pre-selection (first-time magnet link with no prior choice):
    //    Send BtFilesInfo to the host so the file-selection dialog is shown.
    //    Persist the confirmed selection to DB so future resumes use Path A.
    //    Poll until the user confirms or the task is cancelled.
    // -----------------------------------------------------------------------

    // ---- 对话框期间暂停(防「全部文件」抢跑)----------------------------
    // 交互式选择是 post-add 应用的,而 add 后 librqbit 立即按「全部文件」
    // 开始下载:用户浏览大种子文件列表的几分钟里,未选文件的数据白下
    // (带宽 + staging 磁盘)。Path B 弹框前把 torrent 暂停,选择应用后恢复。
    // 只暂停已转 Live 的种子:Initializing 期间 librqbit 接受 pause 但做法是
    // 中止初检,种子停在 Initializing 且无检查在跑,随后 post-add 的
    // `apply_only_files_after_init` 会永远等不到初检结束(部分选择 / 种子含
    // padding 文件时必经此路,表现为「准备中」卡死、手动暂停再继续才恢复)。
    // 故初检期间放到后台短退避重试,不阻塞对话框弹出;始终未转 Live 则退回
    // 旧行为(边选边下)。
    // 状态机:0=尝试中, 1=已暂停, 2=结束(需恢复), 3=结束(保持暂停,用户取消)。
    const DIALOG_PAUSE_TRYING: u8 = 0;
    const DIALOG_PAUSE_PAUSED: u8 = 1;
    const DIALOG_PAUSE_DONE_RESUME: u8 = 2;
    const DIALOG_PAUSE_DONE_KEEP: u8 = 3;
    let dialog_pause_state = Arc::new(AtomicU8::new(DIALOG_PAUSE_TRYING));
    let selected_indices: Vec<i32> = if had_existing_handle {
        // Path R — in-memory handle reused, librqbit state intact.
        log_info!(
            "[BT] task={} resumed from existing handle, skipping file selection",
            short_id(&task_id)
        );
        (0..file_count as i32).collect()
    } else if skip_file_selection {
        // Path S — user previously confirmed "all files"; DB recorded this.
        // librqbit defaults to downloading everything after re-add, which is
        // exactly what we want — no update_only_files call needed.
        // Use a full-range vec so the len == file_count guard skips the call.
        log_info!(
            "[BT] task={} skip_file_selection=true, downloading all files (no dialog)",
            short_id(&task_id)
        );
        (0..file_count as i32).collect()
    } else if !pre_selected_indices.is_empty() {
        // Path A — partial selection already known (new-download dialog or DB restore).
        log_info!(
            "[BT] task={} using pre-selected {} file(s) (no dialog)",
            short_id(&task_id),
            pre_selected_indices.len()
        );
        pre_selected_indices
    } else {
        // Path B — no pre-selection: build file list and send to the host.
        // Filter out BEP-47 padding files — they are an implementation detail
        // and must not be shown to the user.  We keep the true meta index
        // (idx from enumerate) so that the indices forwarded to
        // update_only_files always refer to the correct meta.file_infos slot.
        let bt_files: Vec<BtFileEntry> = handle
            .with_metadata(|meta| {
                meta.file_infos
                    .iter()
                    .enumerate()
                    .filter(|(_, fi)| !fi.attrs.padding)
                    .map(|(idx, fi)| BtFileEntry {
                        index: idx as i32,
                        path: torrent_wire_path(&fi.relative_filename),
                        size: fi.len as i64,
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();

        // 暂停若落在元数据等待循环两次检查之间而 add 同时完成，任务会带着取消态走到这里。
        // 这时再询问只会挂出一个无主的对话框（宿主可以不设上限地等），按「暂停期间未作答」
        // 处理：丢弃未确认选择的句柄，恢复时重新 add 并重新询问。从这里到宿主登记请求之间
        // 没有 await。
        if cancelled.load(Ordering::SeqCst) {
            log_info!(
                "[BT] task={} paused before file selection → not asking",
                short_id(&task_id)
            );
            shared_bt.delete_task(&task_id, false).await?;
            return Err(DownloadError::Cancelled);
        }

        {
            let state = dialog_pause_state.clone();
            let session = session.clone();
            let handle = handle.clone();
            let tid = task_id.clone();
            let cancelled = cancelled.clone();
            tokio::spawn(async move {
                for _ in 0..20u8 {
                    if state.load(Ordering::SeqCst) != DIALOG_PAUSE_TRYING
                        || cancelled.load(Ordering::SeqCst)
                    {
                        return;
                    }
                    // 初检中不暂停(见上方状态机注释),等转 Live 后再试。
                    if handle.live().is_some() && session.pause(&handle).await.is_ok() {
                        // 主流程已越过选择阶段(CAS 失败)则按其意图回滚/保留,
                        // 绝不把任务卡在意外的暂停态。
                        match state.compare_exchange(
                            DIALOG_PAUSE_TRYING,
                            DIALOG_PAUSE_PAUSED,
                            Ordering::SeqCst,
                            Ordering::SeqCst,
                        ) {
                            Ok(_) => {
                                log_info!(
                                    "[BT] task={} paused during file-selection dialog",
                                    short_id(&tid)
                                );
                            }
                            Err(DIALOG_PAUSE_DONE_RESUME) => {
                                if let Err(error) = session.unpause(&handle).await {
                                    log_error!(
                                        "[BT] task={} file-selection pause rollback failed: {error:#}",
                                        short_id(&tid)
                                    );
                                }
                            }
                            Err(_) => {}
                        }
                        return;
                    }
                    tokio::time::sleep(Duration::from_millis(500)).await;
                }
            });
        }

        log_info!(
            "[BT] task={} requesting file selection ({} files) via HostSelection...",
            short_id(&task_id),
            file_count
        );

        // `timeout: None` 保留现状"无限等待"语义——由 HostSelection 的具体
        // 实现(各宿主 daemon 内的 HostSelection 实现)决定是否在内部包一个
        // 较长但有限的超时,engine 侧不臆断产品行为。
        //
        // 询问与取消信号竞争：宿主可以不设上限地等（daemon 关闭「自动选择默认项」），
        // 暂停 / 删除不能指望对方答复或超时才结束——否则任务停在「准备中」、暂停帧
        // 要等 TaskDone 才发，恢复也被挡住。取消时丢弃询问 future（宿主据此撤销待选项
        // 并通知客户端关闭对话框），按「暂停期间未作答」处理：摘掉句柄，恢复时重新 add
        // 并重新询问。答复与取消同时就绪时优先答复，交给下面「暂停期间已作答」落库。
        let outcome = tokio::select! {
            biased;
            outcome = selector.select_bt_files(&task_id, &bt_files, &save_dir, None) => outcome,
            () = cancel_token.cancelled() => {
                log_info!(
                    "[BT] task={} paused during file selection → withdrawing the request",
                    short_id(&task_id)
                );
                dialog_pause_state.store(DIALOG_PAUSE_DONE_KEEP, Ordering::SeqCst);
                shared_bt.delete_task(&task_id, false).await?;
                return Err(DownloadError::Cancelled);
            }
        };
        match &outcome {
            SelectionOutcome::UserChose(choice) => {
                log_info!(
                    "[BT] task={} file selection received: {:?} save_dir={:?}",
                    short_id(&task_id),
                    choice.indices,
                    choice.save_dir
                );
            }
            SelectionOutcome::TimedOutDefaulted(choice) => {
                log_info!(
                    "[BT] task={} file selection timed out, defaulting to {:?} save_dir={:?}",
                    short_id(&task_id),
                    choice.indices,
                    choice.save_dir
                );
            }
            SelectionOutcome::NoSelectorConfigured(choice) => {
                log_info!(
                    "[BT] task={} no selector configured, defaulting to {:?} save_dir={:?}",
                    short_id(&task_id),
                    choice.indices,
                    choice.save_dir
                );
            }
        }
        // 用户在选择窗改了名字：先落库（恢复、迁目录重跑都从库里读），再用于本次完成落盘。
        if let SelectionOutcome::UserChose(choice) = &outcome
            && choice.indices.first().copied() != Some(-1)
            && let Some(name) = accepted_custom_name(choice.custom_name.as_deref())
        {
            if let Err(error) = db.save_bt_custom_name(&task_id, &name).await {
                dialog_pause_state.store(DIALOG_PAUSE_DONE_KEEP, Ordering::SeqCst);
                discard_failed_bt_selection(&shared_bt, &task_id).await;
                return Err(error.into());
            }
            custom_name = name;
        }
        if cancelled.load(Ordering::SeqCst) {
            // 暂停期间用户已作答：选择必须落库，且丢弃尚未应用 only_files 的
            // 句柄，使恢复经 AtAdd 重新 add 并遵循该选择（否则 Path R 会下载全部）。
            // 若同时改了保存目录，走与正常迁目录相同的落库（先建目录，成功后才摘会话、
            // 改库、清旧 staging），但不在取消态下开跑。目录非法或建目录失败则不落选择，
            // 下次重新弹窗，避免静默下回旧目录。
            dialog_pause_state.store(DIALOG_PAUSE_DONE_KEEP, Ordering::SeqCst);
            if let SelectionOutcome::UserChose(choice) = &outcome
                && choice.indices.first().copied() != Some(-1)
                && choice.indices.iter().any(|&index| index >= 0)
            {
                if let Some(requested) = choice.save_dir.as_deref()
                    && save_dirs_differ(&save_dir, requested).await
                {
                    let source = source_with_resolved_metadata(&handle, torrent_source);
                    // 本分支任务已处于取消态；`relocate_bt_save_dir` 见到取消会在落库前直接
                    // 退出，所以这里给它一个未取消的标志，让位置与选择照常落库，下面再按取消返回。
                    let not_cancelled = AtomicBool::new(false);
                    match relocate_bt_save_dir(
                        &task_id,
                        &save_dir,
                        requested,
                        &choice.indices,
                        file_count,
                        &db,
                        sink.as_ref(),
                        &shared_bt,
                        &session,
                        source,
                        &not_cancelled,
                    )
                    .await
                    {
                        Ok(_) => return Err(DownloadError::Cancelled),
                        Err(error) => {
                            if !matches!(error, DownloadError::Cancelled) {
                                log_info!(
                                    "[BT] task={} paused during selection; save directory change not applied ({error:#}), dialog will return",
                                    short_id(&task_id)
                                );
                            }
                            // 落库前失败：库未改，不写选择。落库后才取消：位置与选择已写入。
                            // 句柄若还在则丢掉，避免 Path R 下全部文件。
                            shared_bt.delete_task(&task_id, false).await?;
                            return Err(DownloadError::Cancelled);
                        }
                    }
                }
                let is_all = choice.indices.len() >= file_count;
                let indices_to_save: &[i32] = if is_all { &[] } else { &choice.indices };
                if let Err(error) = db
                    .save_bt_selected_files(&task_id, indices_to_save, is_all)
                    .await
                {
                    discard_failed_bt_selection(&shared_bt, &task_id).await;
                    return Err(error.into());
                }
            }
            shared_bt.delete_task(&task_id, false).await?;
            return Err(DownloadError::Cancelled);
        }
        let choice = outcome.into_inner();
        if choice.indices.first().copied() != Some(-1)
            && let Some(requested) = choice.save_dir.as_deref()
            && save_dirs_differ(&save_dir, requested).await
        {
            // 后台暂停任务若已 pause，KEEP 让它停在暂停态后随 delete 一起消失，
            // 不会在删除后把种子 unpause 回来。
            dialog_pause_state.store(DIALOG_PAUSE_DONE_KEEP, Ordering::SeqCst);
            let source = source_with_resolved_metadata(&handle, torrent_source);
            return relocate_bt_save_dir(
                &task_id,
                &save_dir,
                requested,
                &choice.indices,
                file_count,
                &db,
                sink.as_ref(),
                &shared_bt,
                &session,
                source,
                &cancelled,
            )
            .await;
        }
        choice.indices
    };

    // Persist the confirmed selection to DB immediately so that future
    // resumes (including across app restarts) bypass the file-selection
    // dialog entirely.  We only persist when the selection came from user
    // interaction (Path B) or was pre-supplied (Path A when !had_existing_handle).
    // Path R (had_existing_handle) skips this because selected_indices is a
    // placeholder full-range vec and the real selection is already in the DB.
    // Persist the confirmed selection so future resumes skip the dialog.
    // Skip when:
    //   - had_existing_handle: DB already has the right value from the first run.
    //   - skip_file_selection: already persisted as "all", no change needed.
    //   - selected_indices starts with -1: user cancelled, leave DB empty so
    //     the dialog reappears on next resume (user can pick again).
    if !had_existing_handle && !skip_file_selection && selected_indices.first().copied() != Some(-1)
    {
        let is_all = selected_indices.len() >= file_count;
        let indices_to_save: &[i32] = if is_all { &[] } else { &selected_indices };
        if let Err(error) = db
            .save_bt_selected_files(&task_id, indices_to_save, is_all)
            .await
        {
            // Stop the dialog's background pause attempt without unpausing a
            // handle whose user selection was never committed.
            dialog_pause_state.store(DIALOG_PAUSE_DONE_KEEP, Ordering::SeqCst);
            discard_failed_bt_selection(&shared_bt, &task_id).await;
            return Err(error.into());
        }
        log_info!(
            "[BT] task={} persisted file selection ({}/{} files, is_all={}) to DB",
            short_id(&task_id),
            selected_indices.len(),
            file_count,
            is_all
        );
    }

    // [-1] is the sentinel sent by the client when the user explicitly cancels the
    // file selection dialog.  Pause the task (status=2) so the user can
    // resume it later and pick files again, rather than leaving it in an
    // ambiguous state or marking it as error.
    // 用户取消(-1)会走暂停归宿:叫停对话框暂停尝试并**保持**暂停态
    // (下面的 pause_task 与 spawn 侧已成功的 pause 目标一致)。
    if selected_indices.first().copied() == Some(-1) {
        dialog_pause_state.store(DIALOG_PAUSE_DONE_KEEP, Ordering::SeqCst);
    }
    if selected_indices.first().copied() == Some(-1) {
        log_info!(
            "[BT] task={} file selection cancelled by user → pausing",
            short_id(&task_id)
        );
        // Persist paused status to DB so it survives app restart.
        // Drop the unconfirmed handle before declaring the task paused.
        shared_bt.delete_task(&task_id, false).await?;
        db.update_task_status(&task_id, STATUS_PAUSED, "").await?;
        // Notify the host so the UI immediately shows "Paused".
        if progress_tx
            .send(ProgressUpdate {
                task_id: task_id.clone(),
                downloaded_bytes: 0,
                total_bytes,
                status: STATUS_PAUSED,
                error_message: String::new(),
                file_name: resolved_name.clone(),
                segment_details: None,
                ..Default::default()
            })
            .await
            .is_err()
        {
            tracing::debug!("BT progress receiver closed during shutdown");
        }
        // Return Cancelled so the manager does not overwrite our status=2.
        return Err(DownloadError::Cancelled);
    }

    // If the selection is empty or holds no valid (non-negative) index — e.g. a
    // corrupt persisted `[-2]`; the `-1` cancel sentinel already returned above —
    // fall back to all files rather than applying an empty only_files that would
    // download nothing (#90).
    let selected_indices = if selected_indices.iter().all(|&i| i < 0) {
        (0..file_count as i32).collect::<Vec<_>>()
    } else {
        selected_indices
    };

    // Path R (had_existing_handle) yields selected_indices.len() == file_count,
    // so this block is skipped — librqbit already has the right state.
    if selected_indices.len() < file_count {
        match selection_strategy {
            // Already applied at add time (#90); skip the post-add update.
            BtSelectionStrategy::AtAdd(_) => {
                log_info!(
                    "[BT] task={} file selection ({} file(s)) applied at add time — skipping post-add update_only_files",
                    short_id(&task_id),
                    selected_indices.len()
                );
            }
            // Dialog selection known only post-add: wait out Initializing, then apply (#90).
            BtSelectionStrategy::All | BtSelectionStrategy::PostAdd => {
                let _local_work = crate::transfer_activity::LocalWorkGuard::new(sink.clone());
                let only: HashSet<usize> = selected_indices
                    .iter()
                    .copied()
                    .filter(|&i| i >= 0)
                    .map(|i| i as usize)
                    .collect();
                if apply_only_files_after_init(
                    &session,
                    &handle,
                    &only,
                    &task_id,
                    &cancelled,
                    &db,
                    sink.as_ref(),
                )
                .await
                {
                    log_info!(
                        "[BT] task={} file selection applied post-add ({} file(s))",
                        short_id(&task_id),
                        only.len()
                    );
                } else if cancelled.load(Ordering::SeqCst) {
                    // Drop the handle with unapplied only_files so resume re-adds via AtAdd.
                    shared_bt.delete_task(&task_id, false).await?;
                    return Err(DownloadError::Cancelled);
                } else {
                    // Surface the failure instead of silently downloading unselected
                    // files (#90); mirrors the other fatal BT setup error paths.
                    let msg = format!(
                        "failed to apply file selection ({} file(s)) after librqbit init",
                        only.len()
                    );
                    log_info!("[BT] task={} {}", short_id(&task_id), &msg);
                    shared_bt.delete_task(&task_id, false).await?;
                    // Pause landed during teardown — keep status=2 (the bad
                    // handle is already gone; resume re-adds with AtAdd).
                    if cancelled.load(Ordering::SeqCst) {
                        log_info!(
                            "[BT] task={} cancelled during selection-failure teardown → keeping paused state",
                            short_id(&task_id)
                        );
                        return Err(DownloadError::Cancelled);
                    }
                    if let Err(error) = db.update_task_status(&task_id, STATUS_ERROR, &msg).await {
                        crate::logger::report_error("BT", "persist terminal task error", &error);
                    }
                    if progress_tx
                        .send(ProgressUpdate {
                            task_id: task_id.clone(),
                            downloaded_bytes: 0,
                            total_bytes,
                            status: STATUS_ERROR,
                            error_message: msg.clone(),
                            file_name: resolved_name.clone(),
                            segment_details: None,
                            ..Default::default()
                        })
                        .await
                        .is_err()
                    {
                        tracing::debug!("BT progress receiver closed during shutdown");
                    }
                    return Err(DownloadError::Other(msg));
                }
            }
        }
    }

    // 结束对话框暂停:已暂停则恢复下载;仍在尝试中则叫停(spawn 侧 CAS
    // 失败会按 DONE_RESUME 自行回滚)。用户取消路径在上面已 return。
    if dialog_pause_state.swap(DIALOG_PAUSE_DONE_RESUME, Ordering::SeqCst) == DIALOG_PAUSE_PAUSED {
        match session.unpause(&handle).await {
            Ok(()) => {
                log_info!(
                    "[BT] task={} resumed after file selection",
                    short_id(&task_id)
                );
            }
            Err(e) => {
                log_info!(
                    "[BT] task={} unpause after file selection failed: {e:#} — continuing",
                    short_id(&task_id)
                );
            }
        }
    }

    // -----------------------------------------------------------------------
    // Snapshot the relative paths and expected lengths of selected non-padding files.
    //
    // This is the SOLE source of truth for the completion-time move:
    //   - Path R (had_existing_handle): `selected_indices` is a (0..file_count)
    //     placeholder.  Load the real selection from DB.
    //   - Path S (skip_file_selection): `selected_indices` is (0..file_count)
    //     meaning "all" — already correct.
    //   - Path A / Path B: `selected_indices` is the real user choice.
    // -----------------------------------------------------------------------
    let true_selection: Vec<i32> = if had_existing_handle {
        match db.load_bt_selected_files(&task_id).await? {
            Some(v) if v.is_empty() => (0..file_count as i32).collect(), // "all" sentinel
            Some(v) => v,
            None => (0..file_count as i32).collect(), // never confirmed → all
        }
    } else {
        selected_indices.clone()
    };
    let (selected_files, non_padding_count, is_multi_file_torrent) =
        completion_plan(&handle, &true_selection);
    let all_selected = !selected_files.is_empty() && selected_files.len() == non_padding_count;
    log_info!(
        "[BT] task={} completion plan: {} selected file(s), all_selected={}, non_padding_total={}, multi_file_meta={}",
        short_id(&task_id),
        selected_files.len(),
        all_selected,
        non_padding_count,
        is_multi_file_torrent
    );

    // Recompute total_bytes based on selected files only for accurate progress display.
    let total_bytes = {
        let selected_total: i64 = handle
            .with_metadata(|meta| {
                // 用 true_selection(从 DB 载入的真实选择)而非 selected_indices
                // (Path R 同会话续传时被置为全量占位 0..file_count),否则部分选择
                // 续传会把 total_bytes 误算成所有文件之和,导致进度百分比与 DB 元数据错误。
                true_selection
                    .iter()
                    .filter_map(|&i| meta.file_infos.get(i as usize))
                    .map(|fi| fi.len as i64)
                    .sum()
            })
            .unwrap_or(total_bytes);
        if selected_total > 0 && selected_total <= total_bytes {
            selected_total
        } else {
            total_bytes
        }
    };

    db.update_task_file_info(&task_id, &resolved_name, total_bytes)
        .await?;
    // Don't clobber a pause (status=2) that landed during the awaits above.
    if cancelled.load(Ordering::SeqCst) {
        log_info!(
            "[BT] task={} cancelled before downloading-status write → keeping paused state",
            short_id(&task_id)
        );
        return Err(DownloadError::Cancelled);
    }
    db.update_task_status(&task_id, STATUS_DOWNLOADING, "")
        .await?;

    // Notify the host of the transition to "downloading" with resolved info
    let init_progress = stats.progress_bytes as i64;
    let init_pieces = stats
        .live
        .as_ref()
        .map(|l| l.snapshot.downloaded_and_checked_pieces)
        .unwrap_or(0);
    if progress_tx
        .send(ProgressUpdate {
            task_id: task_id.clone(),
            downloaded_bytes: init_progress,
            download_baseline: Some(init_progress),
            total_bytes,
            status: STATUS_DOWNLOADING,
            error_message: String::new(),
            file_name: resolved_name.clone(),
            segment_details: Some(build_bt_segments(
                total_bytes,
                init_progress,
                &stats.file_progress,
                &file_offsets,
                total_pieces,
                init_pieces,
            )),
            runtime: Some(bt_runtime(
                &task_id,
                total_bytes,
                stats.live.as_ref().map(|l| l.snapshot.peer_stats.live),
            )),
            ..Default::default()
        })
        .await
        .is_err()
    {
        tracing::debug!("BT progress receiver closed during shutdown");
        return Err(DownloadError::Cancelled);
    }

    // -----------------------------------------------------------------------
    // Phase 4: Download progress loop
    // -----------------------------------------------------------------------
    if let Some(ready) = selection_ready {
        ready.store(true, Ordering::Release);
    }

    let mut last_report = Instant::now();
    let mut last_db_save = Instant::now();
    let mut display_progress = BtDisplayProgress::default();
    // Throttle the verbose progress log line: logging on every 500ms poll
    // floods the log file with megabytes of near-identical lines on long
    // downloads.  Log immediately on state transitions, otherwise emit a
    // periodic summary at PROGRESS_LOG_INTERVAL.
    let mut last_progress_log: Option<Instant> = None;
    let mut last_logged_status: i32 = -1;
    let mut previous_connections = None;
    let pex_allowed = handle
        .with_metadata(|metadata| !metadata.info.info().private)
        .ok();
    let mut initialization_work = None;

    loop {
        // Check cancellation — the manager layer (pause_task / cancel_task)
        // is responsible for calling session.pause() on the torrent handle,
        // so we only need to exit the loop here.  This avoids a double-pause
        // race where both the inner loop and the manager call session.pause().
        if cancelled.load(Ordering::SeqCst) {
            log_info!(
                "[BT] task={} cancelled → exiting download loop",
                short_id(&task_id)
            );
            return Err(DownloadError::Cancelled);
        }

        let stats = handle.stats();
        if matches!(
            stats.state,
            librqbit::TorrentStatsState::Initializing { .. }
        ) {
            initialization_work
                .get_or_insert_with(|| crate::transfer_activity::LocalWorkGuard::new(sink.clone()));
        } else {
            initialization_work = None;
        }
        // Guard: if this is the very first iteration of the loop (i.e. the
        // torrent just came back from add_torrent / AlreadyManaged + unpause)
        // and librqbit hasn't transitioned to Live yet, spin-wait up to 1s
        // instead of treating the transient Paused state as a cancellation.
        // This closes the race window where unpause() is called but the
        // state machine hasn't updated before we read stats below.
        let is_paused_state = matches!(stats.state, librqbit::TorrentStatsState::Paused);
        if is_paused_state && !cancelled.load(Ordering::SeqCst) {
            // Only spin on the very first poll (before any progress has been
            // reported) to avoid masking a genuine post-pause state.
            if stats.progress_bytes == 0 && stats.total_bytes > 0 {
                tokio::time::sleep(Duration::from_millis(200)).await;
                continue; // re-check stats on next iteration
            }
        }
        let checked_progress = stats.progress_bytes as i64;
        let total = if stats.total_bytes > 0 {
            stats.total_bytes as i64
        } else {
            total_bytes
        };

        // Surface fetched_bytes only while no piece is verified yet (capped
        // below one piece), holding that provisional floor until checked
        // progress catches up so a short tail piece verifying first cannot
        // jump progress backward.
        let fetched = stats
            .live
            .as_ref()
            .map(|l| l.snapshot.fetched_bytes as i64)
            .unwrap_or(0);
        let progress = display_progress.update(
            checked_progress,
            fetched,
            total,
            piece_length,
            stats.finished,
        );

        // Check for error — but ONLY when the torrent is not in Paused state.
        //
        // Race window: pause_task() calls entry.token.cancel() then session.pause().
        // Between those two calls the progress loop may wake up, see cancelled=false
        // (the AtomicBool watcher fires on the next await), and read stats while
        // librqbit is transitioning through its internal states.  During that
        // transition stats.state can transiently be Error before settling on Paused,
        // which would cause us to report STATUS_ERROR and write status=4 to the DB
        // even though the user only asked to pause.
        //
        // Guarding on `!cancelled` is sufficient for the common case, but the
        // watcher task fires asynchronously so there is still a narrow window where
        // cancelled=false while the session is already shutting down.  The additional
        // `stats.state != Paused` guard eliminates that window: a torrent that
        // librqbit has already placed in the Paused state cannot be in error.
        if let Some(ref err) = stats.error {
            // If we are already cancelled (pause/cancel in progress), or the
            // torrent state is Paused, do not treat this as a hard error —
            // exit cleanly as Cancelled so the manager keeps status=2.
            if cancelled.load(Ordering::SeqCst) || is_paused_state {
                log_info!(
                    "[BT] task={} stats.error='{}' ignored — task is being paused/cancelled",
                    short_id(&task_id),
                    err
                );
                return Err(DownloadError::Cancelled);
            }
            let msg = format!("BT error: {err}");
            tracing::debug!(task_id = short_id(&task_id), "BT transfer attempt failed");
            if let Err(db_error) = db.update_task_status(&task_id, STATUS_ERROR, &msg).await {
                crate::logger::report_error(
                    "bt-download",
                    "persist terminal error status",
                    &db_error,
                );
            }
            if progress_tx
                .send(ProgressUpdate {
                    task_id: task_id.clone(),
                    downloaded_bytes: progress,
                    total_bytes: total,
                    status: STATUS_ERROR,
                    error_message: msg.clone(),
                    file_name: String::new(),
                    segment_details: None,
                    ..Default::default()
                })
                .await
                .is_err()
            {
                tracing::debug!("BT progress receiver closed during shutdown");
            }
            return Err(DownloadError::Other(msg));
        }

        // Check if finished
        if stats.finished {
            // 与「改文件优先级」互斥地确认：下载期间用户可能改过选择，收尾（校验 / 搬移 /
            // 边车）一律按进入收尾这一刻句柄上的选择与总量来做，此后的改动被拒绝。
            let Some(_finishing) = shared_bt.begin_finishing(&task_id, &handle).await else {
                continue;
            };
            let _local_work = crate::transfer_activity::LocalWorkGuard::new(sink.clone());
            let stats = handle.stats();
            let total = if stats.total_bytes > 0 {
                stats.total_bytes as i64
            } else {
                total_bytes
            };
            let progress = display_progress.update(
                stats.progress_bytes as i64,
                stats.progress_bytes as i64,
                total,
                piece_length,
                stats.finished,
            );
            let true_selection =
                current_selection(&handle).unwrap_or_else(|| true_selection.clone());
            let (selected_files, non_padding_count, is_multi_file_torrent) =
                completion_plan(&handle, &true_selection);
            let all_selected =
                !selected_files.is_empty() && selected_files.len() == non_padding_count;
            log_info!(
                "[BT] task={} finished! total={}, {} selected file(s), all_selected={}",
                short_id(&task_id),
                total,
                selected_files.len(),
                all_selected
            );

            // Capture the live upload counter so the UI can keep showing upload
            // speed while we verify/move pieces. librqbit is still active and
            // seeding during this phase.
            let uploaded_bytes = stats
                .live
                .as_ref()
                .map(|l| l.snapshot.uploaded_bytes as i64)
                .unwrap_or(0);

            // BT 数据已全部下完，但校验与 staging→save_dir 搬移尚未开始，任务
            // 仍未进终态——这正是 aria2 `onBtDownloadComplete` 通知对应的时刻。
            // 立即补发一条带 `bt_data_finished` 标记的进度（progress_reporter
            // 侧按 task_id 去重并绕过节流）。
            if progress_tx
                .send(ProgressUpdate {
                    task_id: task_id.clone(),
                    downloaded_bytes: progress,
                    total_bytes: total,
                    status: STATUS_DOWNLOADING,
                    bt_data_finished: true,
                    uploaded_bytes,
                    ..Default::default()
                })
                .await
                .is_err()
            {
                tracing::debug!("BT progress receiver closed during shutdown");
                return Err(DownloadError::Cancelled);
            }

            let final_total = if total > 0 { total } else { progress };
            // 注意:此处**不再**无条件写 STATUS_COMPLETED。BT 数据此刻仍在 staging
            // 目录,只有当下面的移动循环把所有选中文件成功落到 save_dir 后,才会写
            // STATUS_COMPLETED 并发完成信号;否则改写 STATUS_ERROR 并返回 Err,
            // 避免"未真正落盘的任务"显示为已完成(BUG-BT-COMPLETE-BEFORE-MOVE)。
            // progress / total_bytes 只记录已下载字节数,与完成与否无关,可先写。
            db.update_task_progress(&task_id, final_total).await?;
            db.update_task_total_bytes(&task_id, final_total).await?;

            // Build fully-completed segments — used in the single STATUS_COMPLETED
            // signal sent after the staging-dir move is resolved.
            let finished_segs = build_bt_segments(
                final_total,
                final_total,
                &stats.file_progress,
                &file_offsets,
                total_pieces,
                total_pieces as u64,
            );

            // Download complete.
            //
            // Move the user-selected files from the staging directory into
            // save_dir.  The move is driven by `selected_files` (a snapshot
            // of `meta.file_infos[i].relative_filename` + len for selected indices,
            // taken right after the user confirmed the file selection).
            //
            // We send the single STATUS_COMPLETED signal AFTER the move so
            // that the file_name field already reflects the true disk name.
            let save_path = PathBuf::from(&save_dir);
            let stage_dir = bt_stage_dir(&save_dir, &task_id);

            #[cfg(windows)]
            let mut wrote_sidecar = false;
            let has_staging = stage_dir.exists();
            let completion = if !has_staging {
                // No staging dir at all — resumed download that was already
                // moved in a previous session, or existing_handle path where
                // output_folder == save_dir.  The DB file_name is already
                // correct; just return resolved_name for the signal.
                (resolved_name.clone(), true, None, Vec::new())
            } else {
                let sentinel_key = format!("bt_completion_top_{}", task_id);
                let flat_key = format!("bt_completion_flat_{task_id}");
                let info_hash = handle.info_hash().as_string();
                // 「文件已存在时」全局行为(config `file_exists_behavior`,默认
                // rename):完成时实时读库(对齐 bt_seed_enabled 先例),用户下载
                // 途中切换也能生效。overwrite 时 fresh dedup 仅对磁盘上已存在的
                // 普通最终文件保留原名,移动前删除旧文件;temp/claimed 照旧改名。
                let allow_overwrite = db
                    .get_config("file_exists_behavior")
                    .await?
                    .map(|v| v == "overwrite")
                    .unwrap_or(false);
                let planned_completion = {
                    // Serialize dedup-name + sentinel declaration against other
                    // BT task completions sharing this session's save_dir. The
                    // expensive piece verification runs after this guard drops;
                    // the persisted sentinel is the claim that makes concurrent
                    // fresh dedup avoid this top-level name.
                    let _move_guard = shared_bt.lock_completion_move().await;
                    // 完成幂等哨兵:首次尝试把 dedup 选定的顶层名记入 config,
                    // 部分失败重试时复用同名让降级链 merge 进同一 dst,防 fresh
                    // dedup 撞名把数据分裂到 `Name (1)/`(BUG-BT-COMPLETION-SPLIT)。
                    // 锁内读写,与并发同名任务的完成序列全局串行化,无 TOCTOU。
                    let reuse_top = db.get_config(&sentinel_key).await?;
                    // Claim-aware dedup:采集**其他**任务的活跃哨兵名(同
                    // save_dir,小写折叠)。这些名字已被声明但可能尚未在磁盘留下
                    // 足迹(对方首次 move 零足迹失败、等待重试中),fresh dedup 若
                    // 占用它们,对方重试复用哨兵时会 merge 进/覆盖本任务产物
                    // (跨任务哨兵劫持)。锁内读取,与哨兵写入全局串行,无 TOCTOU。
                    let retrying_completion = reuse_top.is_some();
                    let claimed: HashSet<String> = {
                        let mut set = HashSet::new();
                        for (key, value) in db.list_config_with_prefix("bt_completion_top_").await?
                        {
                            let Some(tid) = key.strip_prefix("bt_completion_top_") else {
                                continue;
                            };
                            if tid == task_id {
                                continue;
                            }
                            if let Some(task) = db.load_task_by_id(tid).await?
                                && task.status != STATUS_COMPLETED
                                && task.save_dir == save_dir
                            {
                                set.insert(value.to_lowercase());
                                if let Some(other) = FlatCompletionPaths::load(&db, tid).await? {
                                    set.extend(
                                        other.names.into_values().map(|name| name.to_lowercase()),
                                    );
                                }
                            }
                        }
                        set
                    };
                    let previous_flat = if retrying_completion {
                        FlatCompletionPaths::load(&db, &task_id)
                            .await?
                            .filter(|paths| paths.info_hash == info_hash)
                    } else {
                        None
                    };
                    let flat_paths = previous_flat.as_ref().map(|paths| {
                        paths.retry_paths(&selected_files, &save_path, &stage_dir, &claimed)
                    });
                    let plan = plan_completion_outputs(
                        &db,
                        CompletionLayoutInput {
                            save_dir: &save_path,
                            stage_dir: &stage_dir,
                            selected_files: &selected_files,
                            all_selected,
                            is_multi_file_torrent,
                            custom_name: &custom_name,
                            torrent_root_name: &resolved_name,
                            reuse_top: reuse_top.as_deref(),
                            reuse_flat: flat_paths.as_ref(),
                            allow_overwrite,
                            claimed: &claimed,
                        },
                    )
                    .await;
                    match plan {
                        Ok(Some(PlannedCompletion {
                            layout,
                            overwrite_dsts,
                            leases,
                        })) => {
                            let flat_journal =
                                if !layout.task_owned_container && layout.moves.len() > 1 {
                                    // Record exact destinations before any file escapes staging. The
                                    // parts sidecar is an optional seeding aid, not the retry journal.
                                    let names = selected_files
                                        .iter()
                                        .zip(&layout.moves)
                                        .map(|(file, item)| {
                                            Ok((
                                                file.relative_path.clone(),
                                                item.flat_name()?.into_owned(),
                                            ))
                                        })
                                        .collect::<std::io::Result<_>>()?;
                                    let mut paths = FlatCompletionPaths {
                                        info_hash,
                                        names,
                                        published_files: HashMap::new(),
                                        publishing: HashMap::new(),
                                        direct_storage: None,
                                        private_publications: HashMap::new(),
                                        relocation: None,
                                        move_batch: None,
                                        stage_purge: None,
                                        output_retirement: None,
                                        rejected: HashSet::new(),
                                    };
                                    if let Some(previous) = previous_flat {
                                        paths.published_files = previous.published_files;
                                        paths.rejected = previous.rejected;
                                    }
                                    paths.save(&db, &task_id).await?;
                                    Some(paths)
                                } else {
                                    if previous_flat.is_some() {
                                        db.delete_config(&flat_key).await?;
                                    }
                                    None
                                };
                            if reuse_top.as_deref() != Some(layout.top_level_name.as_str()) {
                                db.set_config(&sentinel_key, &layout.top_level_name).await?;
                            }
                            Ok(Some((
                                layout,
                                retrying_completion,
                                overwrite_dsts,
                                flat_journal,
                                flat_paths,
                                leases,
                            )))
                        }
                        Ok(None) => Ok(None),
                        Err(error) => Err(error),
                    }
                };
                'completion_plan: {
                    match planned_completion {
                        Err(error) => (
                            resolved_name.clone(),
                            false,
                            Some(error.to_string()),
                            Vec::new(),
                        ),
                        Ok(None) => {
                            // Empty selection — should not happen in practice.
                            log_info!(
                                "[BT] task={} completion: empty selection, falling back to resolved_name='{}'",
                                short_id(&task_id),
                                &resolved_name,
                            );
                            (
                                resolved_name.clone(),
                                false,
                                Some("empty file selection".to_owned()),
                                Vec::new(),
                            )
                        }
                        Ok(Some((
                            layout,
                            retrying_completion,
                            overwrite_dsts,
                            mut flat_journal,
                            flat_paths,
                            leases,
                        ))) => {
                            let move_count = layout.moves.len();
                            // 前置预检目标父目录：在跑分钟级的全量 SHA1 校验之前先验证
                            // 目标路径合法且可创建，非法路径/只读卷/权限不足等硬错 0 秒失败（#1349）。
                            let preflight_moves = layout.moves.clone();
                            let preflight_overwrites = overwrite_dsts.clone();
                            let preflight_leases = leases.clone();
                            let preflight_outcome = tokio::task::spawn_blocking(move || {
                                let _leases = preflight_leases;
                                preflight_completion_destinations(
                                    &preflight_moves,
                                    &preflight_overwrites,
                                )
                            })
                            .await;
                            let preflight_created_dirs = match preflight_outcome {
                                Ok(Ok(dirs)) => Ok(dirs),
                                Ok(Err(error)) => Err(error.to_string()),
                                Err(join_err) => {
                                    Err(format!("destination preflight panicked: {join_err}"))
                                }
                            };
                            let preflight_created_dirs = match preflight_created_dirs {
                                Ok(dirs) => dirs,
                                Err(reason) => {
                                    log_info!(
                                        "[BT] task={} completion destination preflight failed: {} — skipping piece verification",
                                        short_id(&task_id),
                                        &reason
                                    );
                                    db.update_task_file_info(
                                        &task_id,
                                        &layout.top_level_name,
                                        final_total,
                                    )
                                    .await?;
                                    break 'completion_plan (
                                        layout.top_level_name,
                                        false,
                                        Some(reason),
                                        leases,
                                    );
                                }
                            };
                            let mut verification_stamps = HashMap::new();
                            let dst_fallback_candidates: HashSet<PathBuf> = if retrying_completion {
                                layout
                                    .moves
                                    .iter()
                                    .filter(|m| {
                                        if let Some(journal) = &flat_journal {
                                            if flat_paths
                                                .as_ref()
                                                .is_some_and(|paths| paths.contains_key(&m.src))
                                                && let Some(stamp) = journal.verification_stamp(m)
                                            {
                                                verification_stamps.insert(m.dst.clone(), stamp);
                                                true
                                            } else {
                                                false
                                            }
                                        } else {
                                            !m.src.exists() && m.dst.exists()
                                        }
                                    })
                                    .map(|m| m.dst.clone())
                                    .collect()
                            } else {
                                HashSet::new()
                            };
                            // BUG-BT-PHANTOM-PIECES: `stats.finished` can lie when
                            // have-bits were restored from a stale `{hash}.bitv`
                            // whose data no longer exists. Re-hash every required
                            // piece before moving. On a completion retry, some
                            // selected files may already have been moved to `dst`
                            // (or copied there while `src` could not be removed);
                            // verify those final files before counting them as a
                            // prior successful move.
                            //
                            // 全量重哈希只在 have-bits 缺乏磁盘依据时才必要：
                            // add 时存在既有位图（采样校验对哈希不匹配宽容）、
                            // 或经缓存句柄跨暂停恢复（暂停期磁盘可能被外部改动
                            // 而内存位图不知情）、或完成重试（需要验证既有 dst
                            // 才能算 PriorSuccess）。首次完成且无上述污点时，
                            // 每个 have 位都来自「全量初检读盘」或「Live 下载的
                            // 写盘后读回 SHA1 校验」，重哈希是纯冗余——大种子
                            // 因此省下分钟级的完成尾巴。
                            let full_verify_needed = retrying_completion
                                || shared_bt.is_fastresume_tainted(&task_id).await;
                            let mut fresh_staging_snapshot: Option<Vec<StagedFileStamp>> = None;
                            let verified_existing_dsts = if !full_verify_needed {
                                log_info!(
                                    "[BT] task={} skipping completion re-hash — every piece was disk-verified in this session",
                                    short_id(&task_id)
                                );
                                HashSet::new()
                            } else if dst_fallback_candidates.is_empty()
                                && shared_bt
                                    .matches_verified_staging(&task_id, &layout.moves)
                                    .await
                            {
                                log_info!(
                                    "[BT] task={} skipping completion re-hash — staging files unchanged since prior verified attempt",
                                    short_id(&task_id)
                                );
                                HashSet::new()
                            } else {
                                shared_bt.clear_verified_staging(&task_id).await;
                                log_info!(
                                    "[BT] task={} verifying {} pieces before completing...",
                                    short_id(&task_id),
                                    total_pieces
                                );
                                let verify_started = Instant::now();
                                match verify_staged_pieces(
                                    handle.clone(),
                                    stage_dir.clone(),
                                    true_selection.clone(),
                                    layout.moves.clone(),
                                    dst_fallback_candidates.clone(),
                                )
                                .await
                                {
                                    Ok((outcome, _)) if outcome.bad.is_empty() => {
                                        log_info!(
                                            "[BT] task={} piece verification passed ({} hashed, {} skipped) in {:.1}s",
                                            short_id(&task_id),
                                            outcome.checked,
                                            outcome.skipped,
                                            verify_started.elapsed().as_secs_f64()
                                        );
                                        if dst_fallback_candidates.is_empty() {
                                            let moves_for_snap = layout.moves.clone();
                                            fresh_staging_snapshot =
                                                tokio::task::spawn_blocking(move || {
                                                    capture_staging_snapshot(&moves_for_snap)
                                                })
                                                .await
                                                .ok()
                                                .flatten();
                                        }
                                        dst_fallback_candidates
                                    }
                                    Ok((outcome, rejected)) => {
                                        cleanup_preflight_dirs(&preflight_created_dirs);
                                        if !rejected.is_empty()
                                            && let Some(paths) = &mut flat_journal
                                        {
                                            paths.reject_destinations(&rejected);
                                            paths.save(&db, &task_id).await?;
                                        }
                                        let preview: Vec<u32> =
                                            outcome.bad.iter().take(16).copied().collect();
                                        log_info!(
                                            "[BT] task={} piece verification FAILED: {}/{} pieces bad (first: {:?}) in {:.1}s — clearing fastresume state, bad pieces will be re-downloaded",
                                            short_id(&task_id),
                                            outcome.bad.len(),
                                            total_pieces,
                                            preview,
                                            verify_started.elapsed().as_secs_f64()
                                        );
                                        shared_bt.delete_task(&task_id, false).await?;
                                        let msg = format!(
                                            "BT piece verification failed: {} bad piece(s) — data will be re-checked and re-downloaded",
                                            outcome.bad.len()
                                        );
                                        if let Err(error) = db
                                            .update_task_status(&task_id, STATUS_ERROR, &msg)
                                            .await
                                        {
                                            crate::logger::report_error(
                                                "BT",
                                                "persist piece verification failure",
                                                &error,
                                            );
                                        }
                                        if progress_tx
                                            .send(ProgressUpdate {
                                                task_id: task_id.clone(),
                                                downloaded_bytes: progress,
                                                total_bytes: total,
                                                status: STATUS_ERROR,
                                                error_message: msg.clone(),
                                                file_name: String::new(),
                                                segment_details: None,
                                                ..Default::default()
                                            })
                                            .await
                                            .is_err()
                                        {
                                            tracing::debug!(
                                                "BT progress receiver closed during shutdown"
                                            );
                                        }
                                        return Err(DownloadError::Other(msg));
                                    }
                                    Err(error) => {
                                        cleanup_preflight_dirs(&preflight_created_dirs);
                                        // A required disk verification may not be skipped on failure.
                                        return Err(DownloadError::Other(format!(
                                            "BT piece verification failed: {error}"
                                        )));
                                    }
                                }
                            };
                            // parts 边车：记录「选中 file_id → 最终磁盘路径」映射，
                            // 并从 staging 副产物提取跨文件边界 piece 中未选文件的
                            // 字节（这些字节属于已 have 的边界 piece：要么刚被上面
                            // 的全量重哈希验证过，要么在 Live 下载时经写盘后读回
                            // 校验）。重启续种 re-add 依赖它：不再按 torrent 内部
                            // 布局在 save_dir 重建未选文件的 0 字节占位，且边界
                            // piece 校验/上传拿到真实数据；扁平化/去重/重命名后的
                            // 路径也能对上。写失败仅记日志——续种回退到无边车的
                            // 旧行为，不阻塞完成。
                            {
                                let selected_ids: Vec<usize> = handle
                                    .with_metadata(|meta| {
                                        true_selection
                                            .iter()
                                            .filter_map(|&i| {
                                                let idx = usize::try_from(i).ok()?;
                                                let fi = meta.file_infos.get(idx)?;
                                                (!fi.attrs.padding).then_some(idx)
                                            })
                                            .collect()
                                    })
                                    .unwrap_or_default();
                                if selected_ids.len() == layout.moves.len() {
                                    let files_meta = handle.with_metadata(|meta| {
                                        (
                                            meta.lengths().default_piece_length(),
                                            meta.lengths().total_length(),
                                            meta.file_infos
                                                .iter()
                                                .enumerate()
                                                .map(|(index, fi)| {
                                                    crate::bt_partfile::PartsFileMeta {
                                                        relative_path: current_relative_path(
                                                            &handle, meta, index,
                                                        ),
                                                        len: fi.len,
                                                        offset_in_torrent: fi.offset_in_torrent,
                                                        piece_range: fi.piece_range.clone(),
                                                        padding: fi.attrs.padding,
                                                    }
                                                })
                                                .collect::<Vec<_>>(),
                                        )
                                    });
                                    if let Ok((piece_length, total_length, files)) = files_meta {
                                        let req = crate::bt_partfile::SidecarWriteRequest {
                                            sidecar_path: shared_bt.parts_sidecar_path(&task_id),
                                            info_hash_hex: handle.info_hash().as_string(),
                                            piece_length,
                                            total_length,
                                            files,
                                            selected: selected_ids
                                                .iter()
                                                .copied()
                                                .zip(layout.moves.iter().map(|m| m.dst.clone()))
                                                .collect(),
                                            save_dir: save_path.clone(),
                                            stage_dir: stage_dir.clone(),
                                        };
                                        let result = tokio::task::spawn_blocking(move || {
                                            crate::bt_partfile::write_sidecar(&req)
                                        })
                                        .await;
                                        match result {
                                            Ok(Ok(n)) => {
                                                #[cfg(windows)]
                                                {
                                                    wrote_sidecar = true;
                                                }
                                                log_info!(
                                                    "[BT] task={} parts sidecar written ({} boundary segment(s))",
                                                    short_id(&task_id),
                                                    n
                                                );
                                            }
                                            Ok(Err(e)) => log_info!(
                                                "[BT] task={} parts sidecar write failed: {} — reseed will fall back",
                                                short_id(&task_id),
                                                e
                                            ),
                                            Err(e) => log_info!(
                                                "[BT] task={} parts sidecar write panicked: {}",
                                                short_id(&task_id),
                                                e
                                            ),
                                        }
                                    }
                                } else {
                                    log_info!(
                                        "[BT] task={} parts sidecar skipped: selection/move count mismatch ({} vs {})",
                                        short_id(&task_id),
                                        selected_ids.len(),
                                        layout.moves.len()
                                    );
                                }
                            }
                            // Path leases protect the staging and output paths
                            // throughout the move and DB publication.
                            let CompletionLayout {
                                moves,
                                top_level_name,
                                task_owned_container,
                            } = layout;
                            let flat_artifact_names: Vec<String> = if task_owned_container {
                                Vec::new()
                            } else {
                                moves
                                    .iter()
                                    .skip(1)
                                    .filter_map(|m| {
                                        m.dst
                                            .file_name()
                                            .and_then(|n| n.to_str())
                                            .map(str::to_owned)
                                    })
                                    .collect()
                            };
                            let tid_for_move = task_id.clone();
                            let db_for_move = db.clone();
                            let runtime = tokio::runtime::Handle::current();
                            let worker_leases = leases.clone();
                            let move_result = tokio::task::spawn_blocking(move || {
                            let _leases = worker_leases;
                            let mut succeeded = 0usize;
                            let mut first_error: Option<String> = None;
                            let mut journal_changed = false;
                            let save_flat = |paths: &FlatCompletionPaths| {
                                runtime
                                    .block_on(paths.save_durable(&db_for_move, &tid_for_move))
                                    .map_err(std::io::Error::other)
                            };
                            if let Some(paths) = &mut flat_journal {
                                let planned = paths.plan_publications(&moves).and_then(|()| {
                                    if paths.publishing.is_empty() {
                                        Ok(())
                                    } else {
                                        // Direct publication may remove the source
                                        // without creating a private intent first.
                                        save_flat(paths)
                                    }
                                });
                                if let Err(error) = planned {
                                    return (0, Some(error.to_string()), None);
                                }
                            }
                            // overwrite 模式:先删规划时点快照到的旧最终文件(仍是
                            // 普通文件才删;已变目录/消失则跳过),给 move 的
                            // create_new 原子占名让路。删除失败不中止——对应 move
                            // 会照旧 AlreadyExists 失败,走既有 ERROR+重试路径。
                            for dst in &overwrite_dsts {
                                if !dst.is_file() {
                                    continue;
                                }
                                match std::fs::remove_file(dst) {
                                    Ok(()) => log_info!(
                                        "[BT] task={} removed existing file '{}' before move (file_exists_behavior=overwrite)",
                                        short_id(&tid_for_move),
                                        dst.display(),
                                    ),
                                    Err(e) => log_info!(
                                        "[BT] task={} failed to remove existing '{}' for overwrite: {}",
                                        short_id(&tid_for_move),
                                        dst.display(),
                                        e,
                                    ),
                                }
                            }
                            for item in &moves {
                                let dst_verified = verified_existing_dsts.contains(&item.dst);
                                let outcome = if let Some(paths) = &mut flat_journal {
                                    let replace = flat_paths
                                        .as_ref()
                                        .and_then(|reuse| reuse.get(&item.src))
                                        .is_some_and(|name| {
                                            item.dst
                                                .file_name()
                                                .is_some_and(|dst| dst == name.as_str())
                                        });
                                    publish_flat_completion_item(
                                        item, paths, verification_stamps.get(&item.dst), replace, &save_flat,
                                    )
                                    .and_then(|outcome| {
                                        if outcome == CompletionMoveOutcome::Moved {
                                            paths.record_published(item)?;
                                            journal_changed = true;
                                        }
                                        Ok(outcome)
                                    })
                                } else {
                                    move_completion_item(
                                        &item.src,
                                        &item.dst,
                                        item.expected_len,
                                        retrying_completion,
                                        task_owned_container,
                                        dst_verified,
                                    )
                                };
                                match outcome {
                                    Ok(CompletionMoveOutcome::Moved) => {
                                        log_info!(
                                            "[BT] task={} moved '{}' → '{}'",
                                            short_id(&tid_for_move),
                                            item.src.display(),
                                            item.dst.display(),
                                        );
                                        succeeded += 1;
                                    }
                                    Ok(CompletionMoveOutcome::PriorSuccess) => {
                                        log_info!(
                                            "[BT] task={} completion: verified dst already exists '{}'; treating as prior successful move",
                                            short_id(&tid_for_move),
                                            item.dst.display(),
                                        );
                                        succeeded += 1;
                                    }
                                    Ok(CompletionMoveOutcome::MissingSource) => {
                                        if first_error.is_none() {
                                            first_error = Some(format!(
                                                "staged file missing: {}",
                                                item.src.display()
                                            ));
                                        }
                                        log_info!(
                                            "[BT] task={} completion: expected staged file missing '{}'",
                                            short_id(&tid_for_move),
                                            item.src.display(),
                                        );
                                    }
                                    Err(e) => {
                                        if first_error.is_none() {
                                            first_error = Some(e.to_string());
                                        }
                                        log_info!(
                                            "[BT] task={} move failed: {} ({})",
                                            short_id(&tid_for_move),
                                            item.src.display(),
                                            e
                                        );
                                    }
                                }
                            }
                            let updated_journal = if journal_changed { flat_journal } else { None };
                            (succeeded, first_error, updated_journal)
                        })
                        .await;
                            // spawn_blocking 内部 panic → JoinError。保守按全部失败处理
                            // (succeeded=0 → all_ok=false → 走 STATUS_ERROR 分支),
                            // 决不会把未落盘任务标成已完成。
                            let (succeeded, first_error, updated_flat_journal) = match move_result {
                                Ok(res) => res,
                                Err(join_err) => {
                                    log_info!(
                                        "[BT] task={} completion move task panicked: {}",
                                        short_id(&task_id),
                                        join_err,
                                    );
                                    (
                                        0,
                                        Some(format!("completion move task panicked: {join_err}")),
                                        None,
                                    )
                                }
                            };
                            if let Some(paths) = updated_flat_journal {
                                paths.save_durable(&db, &task_id).await?;
                            }
                            let all_ok = move_count > 0 && succeeded == move_count;
                            if all_ok {
                                log_info!(
                                    "[BT] task={} all {} selected file(s) moved; top_level='{}'",
                                    short_id(&task_id),
                                    move_count,
                                    &top_level_name,
                                );
                            } else {
                                log_info!(
                                    "[BT] task={} completion: {}/{} files moved — leaving staging dir for recovery",
                                    short_id(&task_id),
                                    succeeded,
                                    move_count,
                                );
                            }
                            // Persist the resolved top-level name so that the UI
                            // and "open file location" agree with what's on disk.
                            db.update_task_file_info(&task_id, &top_level_name, final_total)
                                .await?;
                            // 扁平部分选择落盘为多个顶层文件，DB file_name 只记首个；
                            // 其余登记为产物，「删除任务并删除文件」才能清干净。
                            if all_ok {
                                shared_bt.clear_verified_staging(&task_id).await;
                                db.update_task_directory(&task_id, task_owned_container)
                                    .await?;
                                for name in &flat_artifact_names {
                                    db.add_task_artifact(&task_id, name).await?;
                                }
                            } else if succeeded == 0 {
                                if let Some(snapshot) = fresh_staging_snapshot {
                                    shared_bt.store_verified_staging(&task_id, snapshot).await;
                                }
                            } else {
                                shared_bt.clear_verified_staging(&task_id).await;
                            }
                            (top_level_name, all_ok, first_error, leases)
                        }
                    }
                }
            };
            let (completed_name, all_moves_succeeded, move_failure_reason, _completion_paths) =
                completion;

            // 移动失败兜底:数据仍在 staging,绝不能标已完成。
            //
            // 写 STATUS_ERROR(DB)、发 STATUS_ERROR 信号(而非 COMPLETED,且
            // file_name 留空——最终磁盘名并不存在),停止做种后 return Err,使
            // on_task_done 能感知失败(并在错误可重试时触发自动重试)。
            // (BUG-BT-COMPLETE-BEFORE-MOVE)
            if !all_moves_succeeded {
                let msg = format_completion_move_error(&stage_dir, move_failure_reason.as_deref());
                log_info!(
                    "[BT] task={} completion move failed — marking STATUS_ERROR: {}",
                    short_id(&task_id),
                    &msg,
                );
                if let Err(error) = db.update_task_status(&task_id, STATUS_ERROR, &msg).await {
                    crate::logger::report_error("BT", "persist terminal task error", &error);
                }
                if progress_tx
                    .send(ProgressUpdate {
                        task_id: task_id.clone(),
                        downloaded_bytes: final_total,
                        total_bytes: final_total,
                        status: STATUS_ERROR,
                        error_message: msg.clone(),
                        file_name: String::new(),
                        segment_details: None,
                        ..Default::default()
                    })
                    .await
                    .is_err()
                {
                    tracing::debug!("BT progress receiver closed during shutdown");
                }
                // 仍要停止做种,但保留 staging 供恢复(下方清理已被
                // all_moves_succeeded 守卫,此分支不会删 staging)。
                if let Err(error) = shared_bt.pause_task(&task_id).await {
                    crate::logger::report_error(
                        "BT",
                        "pause after completion move failure",
                        &error,
                    );
                }
                return Err(DownloadError::Other(msg));
            }

            // 全部移动成功:此刻文件确已落到 save_dir,才写 STATUS_COMPLETED 并
            // 发完成信号——file_name 指向真实存在的磁盘名。
            // Completion is committed below, after the seeding transition also succeeds.

            // The selected layout can be a single file even for multi-file metadata.
            record_completion_kind(&db, &task_id, &save_path.join(&completed_name)).await?;

            // Compute the upload stats that accompany the completed signal.
            let uploaded_bytes = db.get_task_uploaded_bytes(&task_id).await?;
            let completed_uploaded_bytes = stats
                .live
                .as_ref()
                .map(|l| l.snapshot.uploaded_bytes as i64)
                .unwrap_or(uploaded_bytes);
            // 分享率基线必须与 tasks.uploaded_bytes 同尺度（跨会话累计）：
            // 会话计数器在暂停/恢复或跨重启续传后从零重计，直接用它做基线
            // 会把先前会话的上传量算进「做种后分享率」。会话计数器只作
            // last_session_uploaded 的增量基线。
            let uploaded_at_completion = uploaded_bytes.max(completed_uploaded_bytes);

            // Retain the handle in the cache (do NOT call take_handle); the
            // cached handle also lets future delete_task(delete_files=true)
            // reach session.delete.
            shared_bt.store_handle(&task_id, handle.clone()).await;
            let seed_time_base = db.get_task_seeding_time(&task_id).await?;
            db.update_task_uploaded_at_completion(&task_id, uploaded_at_completion)
                .await?;
            // 「完成后自动做种」开关（config `bt_seed_enabled`，默认开）：
            // 完成时实时读库，用户下载途中切换也能生效。关闭时不注册做种
            // 者，直接暂停 torrent 并落 UserStopped——与手动停止做种同态，
            // 自动续种（bt_auto_reseed）也不会再捞起它。
            let seed_enabled = db
                .get_config("bt_seed_enabled")
                .await?
                .map(|v| v != "0")
                .unwrap_or(true);
            // 新一轮下载完成：清掉上一轮手动恢复做种遗留的限制豁免，新完成的做种照常受限制约束。
            db.set_task_seed_limits_exempt(&task_id, false).await?;
            // 完成阶段（重哈希/搬移可持续数分钟）内用户或队列要求暂停时，
            // 不能再登记为活动做种者：暂停不会被撤销，登记会让 UI 显示
            // 「做种中」而实际不上传。
            let user_paused = cancelled.load(Ordering::SeqCst) || handle.is_paused();
            let start_seeding = async {
                #[cfg(windows)]
                {
                    let seed_handle = handle.clone();
                    let sidecar_path = shared_bt.parts_sidecar_path(&task_id);
                    tokio::task::spawn_blocking(move || {
                        anyhow::ensure!(
                            !has_staging || wrote_sidecar,
                            "completed torrent sidecar unavailable"
                        );
                        let factory =
                            crate::bt_partfile::load_seed_factory(&sidecar_path, &save_path)
                                .map_err(anyhow::Error::msg)?;
                        anyhow::ensure!(
                            !has_staging || factory.is_some(),
                            "completed torrent sidecar missing"
                        );
                        crate::bt_sparse::switch_to_seed_files(&seed_handle, factory)
                    })
                    .await
                    .map_err(|e| DownloadError::Other(format!("{e:#}")))?
                    .map_err(|e| {
                        DownloadError::Other(format!("open completed files for seeding: {e:#}"))
                    })?;
                }
                Ok::<_, DownloadError>(if !seed_enabled || user_paused {
                    shared_bt.pause_task(&task_id).await?;
                    let stopped = crate::bt_seeding::SeedingStopReason::UserStopped;
                    db.update_task_seeding_status(&task_id, stopped.as_i32(), stopped.message())
                        .await?;
                    log_info!(
                        "[BT] task={} seeding not started (disabled by config or task paused/cancelled during completion) — torrent paused",
                        short_id(&task_id)
                    );
                    (stopped.as_i32(), stopped.message())
                } else {
                    // Register the completed torrent as a seeder.  The torrent
                    // stays live so it can upload to peers.  When the
                    // active-seeder cap is reached the torrent is queued and
                    // paused instead; a later reconcile activates it in FIFO
                    // order.
                    let registration = shared_bt
                        .register_seeder(
                            &task_id,
                            handle.clone(),
                            uploaded_at_completion,
                            completed_uploaded_bytes,
                            seed_time_base,
                        )
                        .await;
                    match registration {
                        SeedingRegistration::Activated | SeedingRegistration::AlreadyPresent => {
                            db.set_task_seeding_active(&task_id, chrono::Local::now().timestamp())
                                .await?;
                            (crate::bt_seeding::SEEDING_STATUS_ACTIVE, "")
                        }
                        SeedingRegistration::Queued => {
                            shared_bt.pause_task(&task_id).await?;
                            if shared_bt.seeding_manager().is_seeding(&task_id).await {
                                // 与 actor 侧 reconcile 的升级竞争：注册后、暂停前它
                                // 可能已被提升为活跃做种者。以 SeedingManager 内存态
                                // 为准，重新解除暂停并落活跃状态，避免三方失配。
                                if shared_bt.resume_task(&task_id).await?.is_none() {
                                    return Err(DownloadError::Other(
                                        "BT seeding resume lost its handle".into(),
                                    ));
                                }
                                db.set_task_seeding_active(
                                    &task_id,
                                    chrono::Local::now().timestamp(),
                                )
                                .await?;
                                (crate::bt_seeding::SEEDING_STATUS_ACTIVE, "")
                            } else {
                                db.set_task_seeding_queued(&task_id).await?;
                                (
                                    crate::bt_seeding::SEEDING_STATUS_QUEUED,
                                    crate::bt_seeding::SEEDING_QUEUED_MESSAGE,
                                )
                            }
                        }
                    }
                })
            };
            let start_error;
            let (seeding_status, seeding_message) = match start_seeding.await {
                Ok(state) => state,
                Err(error) => {
                    start_error = format!("could not start seeding: {error:#}");
                    log_info!("[BT] task={} {start_error}", short_id(&task_id));
                    if shared_bt.unregister_seeder(&task_id).await.is_some() {
                        tracing::debug!(task_id, "rolled back seeding registration");
                    }
                    if let Err(error) = shared_bt.evict(&task_id, false).await {
                        log_info!(
                            "[BT] task={} evict after seeding failure: {error:#}",
                            short_id(&task_id)
                        );
                    }
                    let stopped = crate::bt_seeding::SeedingStopReason::UserStopped.as_i32();
                    db.update_task_seeding_status(&task_id, stopped, &start_error)
                        .await?;
                    (stopped, start_error.as_str())
                }
            };
            db.update_task_status(&task_id, STATUS_COMPLETED, "")
                .await?;
            // The completed row is durable; a leftover retry sentinel is now harmless.
            for prefix in ["bt_completion_top_", "bt_completion_flat_"] {
                if let Err(error) = db.delete_config(&format!("{prefix}{task_id}")).await {
                    crate::logger::report_error("BT", "remove completion retry journal", &error);
                }
            }
            // Send the single STATUS_COMPLETED signal with the true file name
            // and the actual seeding state so the UI reflects it immediately.
            if progress_tx
                .send(ProgressUpdate {
                    task_id: task_id.clone(),
                    downloaded_bytes: final_total,
                    download_baseline: None,
                    transfer_bytes: None,
                    total_bytes: final_total,
                    status: STATUS_COMPLETED,
                    error_message: String::new(),
                    file_name: completed_name,
                    segment_details: Some(finished_segs),
                    runtime: Some(bt_runtime(
                        &task_id,
                        final_total,
                        stats.live.as_ref().map(|l| l.snapshot.peer_stats.live),
                    )),
                    bt_data_finished: false,
                    uploaded_bytes: completed_uploaded_bytes,
                    seeding_status,
                    seeding_message: seeding_message.to_string(),
                    seeding_time_secs: seed_time_base,
                    ..Default::default()
                })
                .await
                .is_err()
            {
                tracing::debug!("BT progress receiver closed during shutdown");
            }

            // Clean up the staging directory after the torrent entered seeding.
            // librqbit keeps file handles open while seeding the moved files,
            // so on Windows open handles inside the staging dir could prevent
            // deletion (ERROR_SHARING_VIOLATION).  We retry a few times with a
            // short delay to handle the case where the runtime thread hasn't
            // fully released handles yet.
            let stage_dir_for_cleanup = bt_stage_dir(&save_dir, &task_id);
            // Only clean up staging when every selected file was successfully
            // moved out.  If any move failed, leaving the staging dir intact
            // lets the user (or `rescue_stranded_staging_files` on next start)
            // recover the data manually.
            if all_moves_succeeded && stage_dir_for_cleanup.exists() {
                let mut removed = false;
                for attempt in 0u8..4 {
                    if attempt > 0 {
                        tokio::time::sleep(Duration::from_millis(250)).await;
                    }
                    match tokio::fs::remove_dir_all(&stage_dir_for_cleanup).await {
                        Ok(()) => {
                            log_info!(
                                "[BT] task={} staging dir removed after seeding registration (attempt {})",
                                short_id(&task_id),
                                attempt + 1
                            );
                            removed = true;
                            break;
                        }
                        Err(e) => {
                            log_info!(
                                "[BT] task={} staging dir remove attempt {} failed: {}",
                                short_id(&task_id),
                                attempt + 1,
                                e
                            );
                        }
                    }
                }
                if !removed {
                    log_info!(
                        "[BT] task={} staging dir '{}' could not be removed — left for startup cleanup",
                        short_id(&task_id),
                        stage_dir_for_cleanup.display()
                    );
                }
            }

            return Ok(BtInnerExit::Finished);
        }

        // Progress reporting — runs on every poll cycle (500ms).
        // The elapsed check is kept as a safety guard against sleep jitter.
        if last_report.elapsed() >= Duration::from_millis(450) {
            // Speed: librqbit Speed.mbps is actually MiB/s
            let speed_bps = stats
                .live
                .as_ref()
                .map(|l| (l.download_speed.mbps * 1024.0 * 1024.0) as i64)
                .unwrap_or(0);

            let (peers_live, peers_connecting, peers_queued, peers_seen, peers_dead) = stats
                .live
                .as_ref()
                .map(|l| {
                    let ps = &l.snapshot.peer_stats;
                    (ps.live, ps.connecting, ps.queued, ps.seen, ps.dead)
                })
                .unwrap_or((0, 0, 0, 0, 0));

            let downloaded_pieces = stats
                .live
                .as_ref()
                .map(|l| l.snapshot.downloaded_and_checked_pieces)
                .unwrap_or(0);

            let upload_speed_bps = stats
                .live
                .as_ref()
                .map(|l| (l.upload_speed.mbps * 1024.0 * 1024.0) as i64)
                .unwrap_or(0);

            // If the torrent has entered Paused state while we are still in
            // the progress loop, it means pause_task() already called
            // session.pause() and the handle is now frozen.  The loop is
            // about to exit on the next cancelled-flag check (the watcher
            // task fires asynchronously), but we must not send STATUS_ERROR
            // or STATUS_PREPARING for a genuinely paused torrent.
            // Exit early and let the manager's explicit status=2 signal
            // (sent in pause_task) be the last word on the UI state.
            if is_paused_state {
                log_info!(
                    "[BT] task={} stats.state=Paused while in progress loop — exiting early (pause in progress)",
                    short_id(&task_id)
                );
                return Err(DownloadError::Cancelled);
            }

            let status_code = match stats.state {
                librqbit::TorrentStatsState::Live => STATUS_DOWNLOADING,
                librqbit::TorrentStatsState::Initializing { .. } => STATUS_PREPARING,
                librqbit::TorrentStatsState::Paused => STATUS_PREPARING, // unreachable after guard above
                librqbit::TorrentStatsState::Error => STATUS_ERROR,
            };

            let should_log = status_code != last_logged_status
                || last_progress_log.is_none_or(|t| t.elapsed() >= PROGRESS_LOG_INTERVAL);
            if should_log {
                log_info!(
                    "[BT] task={} state={:?} progress={}/{} (checked={}, fetched={}) pieces={}/{} down={} B/s up={} B/s peers(live={} connecting={} queued={} seen={} dead={})",
                    short_id(&task_id),
                    stats.state,
                    progress,
                    total,
                    checked_progress,
                    fetched,
                    downloaded_pieces,
                    total_pieces,
                    speed_bps,
                    upload_speed_bps,
                    peers_live,
                    peers_connecting,
                    peers_queued,
                    peers_seen,
                    peers_dead
                );
                if tracing::enabled!(tracing::Level::INFO) {
                    let mut working = 0;
                    let mut peers_reported = None;
                    for tracker in handle.trackers() {
                        if matches!(tracker.state, librqbit::TrackerState::Working) {
                            working += 1;
                            if let Some(peers) = tracker.peers_received {
                                peers_reported =
                                    Some(peers_reported.unwrap_or(0_u64) + u64::from(peers));
                            }
                        }
                    }
                    let dht_nodes = session.get_dht().map(|dht| {
                        let stats = dht.stats();
                        (stats.routing_table_size, stats.routing_table_size_v6)
                    });
                    let connections = session.stats_snapshot().connections;
                    let counters = [
                        connections.tcp.v4,
                        connections.tcp.v6,
                        connections.utp.v4,
                        connections.utp.v6,
                        connections.socks.v4,
                        connections.socks.v6,
                        connections.http_proxy.v4,
                        connections.http_proxy.v6,
                        connections.i2p,
                    ]
                    .into_iter()
                    .fold((0_u64, 0_u64), |(success, failure), count| {
                        (
                            success.saturating_add(count.successes),
                            failure.saturating_add(count.errors),
                        )
                    });
                    let session_transport_window = previous_connections.replace(counters).map(
                        |(success, failure): (u64, u64)| {
                            (
                                counters.0.saturating_sub(success),
                                counters.1.saturating_sub(failure),
                            )
                        },
                    );
                    let session_transport_fail_rate =
                        session_transport_window.and_then(|(success, failure)| {
                            let completed = success.saturating_add(failure);
                            (completed > 0).then(|| failure as f64 / completed as f64)
                        });
                    tracing::info!(
                        task_id = short_id(&task_id),
                        working_trackers = working,
                        ?dht_nodes,
                        ?pex_allowed,
                        ?session_transport_window,
                        ?session_transport_fail_rate,
                        latest_peer_sum = ?peers_reported,
                        "BT tracker discovery summary"
                    );
                }
                last_progress_log = Some(Instant::now());
                last_logged_status = status_code;
            }

            let seg_details = build_bt_segments(
                total,
                progress,
                &stats.file_progress,
                &file_offsets,
                total_pieces,
                downloaded_pieces,
            );

            // Persist cumulative upload for seeding ratio accounting.
            let cumulative_upload = stats
                .live
                .as_ref()
                .map(|l| l.snapshot.uploaded_bytes as i64)
                .unwrap_or(0);

            if progress_tx
                .send(ProgressUpdate {
                    task_id: task_id.clone(),
                    downloaded_bytes: progress,
                    total_bytes: total,
                    status: status_code,
                    error_message: String::new(),
                    file_name: String::new(),
                    segment_details: Some(seg_details),
                    runtime: Some(bt_runtime(
                        &task_id,
                        total,
                        stats.live.as_ref().map(|l| l.snapshot.peer_stats.live),
                    )),
                    uploaded_bytes: cumulative_upload,
                    ..Default::default()
                })
                .await
                .is_err()
            {
                tracing::debug!("BT progress receiver closed during shutdown");
                return Err(DownloadError::Cancelled);
            }

            last_report = Instant::now();
        }

        // Periodic DB save (every 3s).
        // Use checked_progress for DB persistence (not fetched_bytes) to
        // avoid inflating progress with partial pieces that would need
        // re-download after restart.
        if checked_progress > 0 && last_db_save.elapsed() >= Duration::from_secs(3) {
            db.update_task_progress(&task_id, checked_progress).await?;
            if total > 0 {
                db.update_task_total_bytes(&task_id, total).await?;
            }
            // 上传量不在此落库：progress_reporter 对 ProgressUpdate.uploaded_bytes
            // 做增量累计（add_task_uploaded_bytes），绝对值覆盖写会在 librqbit
            // 计数器因暂停/恢复归零后清掉已累计值。
            last_db_save = Instant::now();
        }

        // Poll interval — aligned with the progress reporting interval (500ms)
        // to avoid wasted cycles.  Cancel detection latency of 500ms is
        // acceptable since the manager layer handles session.pause() directly.
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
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

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::BtDisplayProgress;
    use std::collections::{HashMap, HashSet};
    use std::path::PathBuf;

    fn completion_files(paths: &[&str]) -> Vec<super::CompletionFileSpec> {
        paths
            .iter()
            .map(|path| super::CompletionFileSpec {
                relative_path: std::path::PathBuf::from(path),
                len: 1,
            })
            .collect()
    }

    fn completion_files_with_len(paths: &[(&str, u64)]) -> Vec<super::CompletionFileSpec> {
        paths
            .iter()
            .map(|(path, len)| super::CompletionFileSpec {
                relative_path: std::path::PathBuf::from(path),
                len: *len,
            })
            .collect()
    }

    /// 追加 tracker 并入磁力链接后，librqbit 解析出的 tracker = 原有 + 追加
    /// （含需转义的查询串），已有的不重复。
    #[test]
    fn magnet_with_trackers_round_trips_through_librqbit_parser() {
        let magnet = "magnet:?xt=urn:btih:def7006974f228ca39c44c806a0fb839a0469c97\
                      &dn=ubuntu&tr=udp%3A%2F%2Fa.example%3A80%2Fannounce";
        let extra = vec![
            "udp://a.example:80/announce".to_string(),
            "https://b.example/announce?passkey=x&y=1".to_string(),
        ];
        let merged = super::magnet_with_trackers(magnet, &extra);
        let parsed = librqbit::Magnet::parse(&merged).expect("valid magnet");
        assert_eq!(
            parsed.trackers,
            [
                "udp://a.example:80/announce",
                "https://b.example/announce?passkey=x&y=1"
            ]
        );
        assert_eq!(parsed.name.as_deref(), Some("ubuntu"));
    }

    /// 私有标记（BEP 27）只认 info 字典里的 `private = 1`；据此决定是否追加会话 tracker。
    #[test]
    fn private_flag_is_read_from_the_info_dictionary() {
        let torrent = |private: &str| {
            format!(
                "d8:announce22:http://t.example/annou4:infod6:lengthi16384e4:name1:a\
                 12:piece lengthi16384e6:pieces20:AAAAAAAAAAAAAAAAAAAA{private}ee"
            )
            .into_bytes()
        };
        assert!(super::torrent_is_private(&torrent("7:privatei1e")));
        assert!(!super::torrent_is_private(&torrent("7:privatei0e")));
        assert!(!super::torrent_is_private(&torrent("")));
        assert!(!super::torrent_is_private(b"not a torrent"));
    }
    #[test]
    fn bt_mse_mode_parses_supported_values_without_allocating() {
        assert_eq!(
            super::BtMseMode::from("disabled"),
            super::BtMseMode::Disabled
        );
        assert_eq!(super::BtMseMode::from(" FORCED "), super::BtMseMode::Forced);
        assert_eq!(super::BtMseMode::from("Enabled"), super::BtMseMode::Enabled);
        assert_eq!(super::BtMseMode::from("invalid"), super::BtMseMode::Enabled);
        assert_eq!(super::BtMseMode::default(), super::BtMseMode::Enabled);
    }

    #[test]
    fn shared_bt_session_uses_next_port_when_range_start_is_occupied() {
        let (occupied, port_start, port_end) = (0..64)
            .find_map(|_| {
                let mut occupied = Vec::with_capacity(2);
                let port_start = match std::net::TcpListener::bind(("[::]", 0)) {
                    Ok(listener) => {
                        let port = listener
                            .local_addr()
                            .expect("bound IPv6 listener address")
                            .port();
                        occupied.push(listener);
                        if let Ok(ipv4_listener) = std::net::TcpListener::bind(("0.0.0.0", port)) {
                            occupied.push(ipv4_listener);
                        }
                        port
                    }
                    Err(_) => {
                        let listener = match std::net::TcpListener::bind(("0.0.0.0", 0)) {
                            Ok(listener) => listener,
                            Err(error) => {
                                tracing::debug!(%error, "IPv4 test listener candidate unavailable");
                                return None;
                            }
                        };
                        let port = listener
                            .local_addr()
                            .expect("bound IPv4 listener address")
                            .port();
                        occupied.push(listener);
                        port
                    }
                };
                let port_end = port_start.checked_add(1)?;
                let probe = match std::net::TcpListener::bind(("0.0.0.0", port_end)) {
                    Ok(listener) => listener,
                    Err(error) => {
                        tracing::debug!(%error, "Adjacent test listener port unavailable");
                        return None;
                    }
                };
                drop(probe);
                Some((occupied, port_start, port_end))
            })
            .expect("the OS must provide two adjacent ephemeral test ports");
        let work = unique_test_dir("listener_port_fallback");
        std::fs::create_dir_all(&work).expect("the test directory must be creatable");
        let work_string = work.to_string_lossy().into_owned();
        let config = super::BtConfig {
            enable_dht: false,
            enable_upnp: false,
            port_start,
            port_end,
            ..Default::default()
        };

        let session =
            super::SharedBtSession::new(&work_string, &work_string, 0, 0, &config, None, None)
                .expect("the free successor port must allow BT session creation");
        let listen_addr = session
            .session
            .listen_addr()
            .expect("a configured BT listener must expose its bound address");

        assert_eq!(listen_addr.port(), port_end);
        let status = session.port_status();
        assert!(status.running);
        assert_eq!(status.listen_port, port_end);
        assert!(status.mappings.is_empty());
        drop(session);
        drop(occupied);
        std::fs::remove_dir_all(work).expect("the BT session test directory must be removable");
    }

    /// 生产构造路径：策略对象经 `SharedBtSession::new` 装进 librqbit 会话——被封禁的地址在握手前
    /// 就被拒绝（计入拦截数）、受限队列速率在挂接时下发、会话关停后宿主的会话任务随之结束。
    #[test]
    fn session_with_the_guard_policy_refuses_banned_peers_and_stops_with_the_session() {
        use crate::bt_guard::{BtGuard, BtGuardConfig, BtGuardHost, FilterAction, NewEntry};
        use std::io::Read as _;
        use std::sync::Arc;
        use std::time::Duration;

        let runtime = tokio::runtime::Runtime::new().expect("test runtime");
        let guard = Arc::new(BtGuard::new(BtGuardConfig {
            skip_lan: false,
            throttle_kib: 48,
            ..BtGuardConfig::default()
        }));
        let host = runtime.block_on(async {
            let db = crate::db::Db::connect("sqlite::memory:")
                .await
                .expect("memory db");
            BtGuardHost::new(
                Arc::clone(&guard),
                db,
                Arc::new(crate::NoopSink),
                crate::proxy_config::ProxyConfig::default(),
            )
        });
        guard
            .add_entry(NewEntry {
                cidr: "127.0.0.1/32".to_owned(),
                action: FilterAction::Ban,
                duration_secs: None,
                reason: String::new(),
            })
            .expect("ban entry");

        let port = std::net::TcpListener::bind(("127.0.0.1", 0))
            .expect("probe port")
            .local_addr()
            .expect("probe addr")
            .port();
        let work = unique_test_dir("guard_policy_session");
        std::fs::create_dir_all(&work).expect("test directory");
        let work_string = work.to_string_lossy().into_owned();
        let config = super::BtConfig {
            enable_dht: false,
            enable_upnp: false,
            port_start: port,
            port_end: port,
            ..Default::default()
        };
        let session = Arc::new(
            super::SharedBtSession::new(
                &work_string,
                &work_string,
                0,
                0,
                &config,
                None,
                Some(host.policy()),
            )
            .expect("BT session with a policy"),
        );
        let bound = session
            .session()
            .listen_addr()
            .expect("listener address")
            .port();
        runtime.block_on(async { host.attach(&session.session(), session.closing_token()) });
        assert!(host.session_active());
        assert_eq!(
            session
                .session()
                .throttled_upload_bps()
                .map(std::num::NonZeroU32::get),
            Some(48 * 1024)
        );

        // 被封禁的回环地址：连接被接受后立即丢弃（读到 EOF / 复位），不会进入握手。
        let mut stream = std::net::TcpStream::connect(("127.0.0.1", bound)).expect("connect");
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .expect("read timeout");
        let mut buf = [0u8; 1];
        assert!(matches!(stream.read(&mut buf), Ok(0) | Err(_)));
        assert_eq!(guard.stats().blocked_connections, 1);

        session.shutdown();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while host.session_active() {
            assert!(
                std::time::Instant::now() < deadline,
                "the guard session task must stop with the session"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        runtime.block_on(host.shutdown());
        drop(session);
        drop(runtime);
        std::fs::remove_dir_all(work).expect("remove test directory");
    }

    // -------------------------------------------------------------------------
    // 种子文件路径校验 / 元数据窗口暂停意图。
    // -------------------------------------------------------------------------

    #[test]
    fn torrent_path_guard_rejects_non_normal_components() {
        use std::path::Path;
        assert!(super::torrent_relative_path_is_safe(
            Path::new("a/b.txt"),
            false
        ));
        assert!(!super::torrent_relative_path_is_safe(
            Path::new("../a"),
            false
        ));
        assert!(!super::torrent_relative_path_is_safe(
            Path::new("a/../b"),
            false
        ));
        assert!(!super::torrent_relative_path_is_safe(
            Path::new("/etc/x"),
            false
        ));
        assert!(!super::torrent_relative_path_is_safe(Path::new(""), false));
    }

    #[test]
    fn torrent_path_guard_windows_rules_reject_drive_and_reserved() {
        use std::path::Path;
        assert!(!super::torrent_relative_path_is_safe(
            Path::new("C:evil/x"),
            true
        ));
        assert!(!super::torrent_relative_path_is_safe(
            Path::new("dir/a:stream"),
            true
        ));
        assert!(!super::torrent_relative_path_is_safe(
            Path::new("dir/NUL.txt"),
            true
        ));
        assert!(!super::torrent_relative_path_is_safe(
            Path::new("com1"),
            true
        ));
        assert!(super::torrent_relative_path_is_safe(
            Path::new("dir/COM0.txt"),
            true
        ));
        assert!(super::torrent_relative_path_is_safe(
            Path::new("dir/console.txt"),
            true
        ));
        // 非 Windows 上 `:` 是合法文件名字符，不得误杀。
        #[cfg(not(windows))]
        assert!(super::torrent_relative_path_is_safe(
            Path::new("a:b"),
            false
        ));
    }

    #[test]
    fn pause_before_handle_registers_pending_and_resume_invalidates_it() {
        let port = {
            let l = std::net::TcpListener::bind(("0.0.0.0", 0)).expect("ephemeral port");
            l.local_addr().expect("addr").port()
        };
        let work = unique_test_dir("pending_pause");
        std::fs::create_dir_all(&work).expect("test dir");
        let work_string = work.to_string_lossy().into_owned();
        let config = super::BtConfig {
            enable_dht: false,
            enable_upnp: false,
            port_start: port.max(1024),
            port_end: port.max(1024).saturating_add(8),
            ..Default::default()
        };
        let session =
            super::SharedBtSession::new(&work_string, &work_string, 0, 0, &config, None, None)
                .expect("BT session");
        session.runtime_handle.block_on(async {
            assert!(session.pause_task("t1").await.is_ok());
            assert!(session.pending_pauses.lock().await.contains_key("t1"));
            // 暂停 → 恢复：意图必须作废，否则新一轮 add 会被误暂停。
            assert!(session.resume_task("t1").await.expect("resume").is_none());
            assert!(!session.pending_pauses.lock().await.contains_key("t1"));
            // 暂停 → 恢复 → 暂停：只有最新一次意图有效。
            assert!(session.pause_task("t1").await.is_ok());
            let epoch = *session
                .pending_pauses
                .lock()
                .await
                .get("t1")
                .expect("pending");
            assert_eq!(
                session.pause_epochs.lock().await.get("t1").copied(),
                Some(epoch)
            );
            // 删除同样作废。
            assert!(
                !session
                    .delete_task("t1", false)
                    .await
                    .expect("delete pending task")
            );
            assert!(!session.pending_pauses.lock().await.contains_key("t1"));
        });
        drop(session);
        if let Err(error) = std::fs::remove_dir_all(work)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    mod selection_save_lifecycle {
        use super::super::{
            AddTorrent, AddTorrentOptions, AddTorrentResponse, Arc, AtomicBool, AtomicUsize,
            BtFileEntry, BtHandle, BtInnerExit, BtInnerParams, BtSelectionStrategy, Bytes, Db,
            DownloadError, Duration, HashMap, HashSet, HostSelection, ListenerMode,
            ListenerOptions, Mutex, Ordering, Path, ProgressUpdate, STATUS_DOWNLOADING,
            SeedingManager, SelectionOutcome, Session, SessionOptions, SessionPersistenceConfig,
            SharedBtSession, SocketAddr, TorrentSource, bt_download_inner, bt_stage_dir,
            build_add_torrent_options, mpsc, probe_torrent_meta, relocate_restart,
            stage_dir_has_real_data,
        };
        use crate::events::{EngineEvent, EventSink};
        use crate::selection::BtFileChoice;
        use sqlx::Connection;

        #[derive(Clone, Copy)]
        enum DialogExit {
            SaveRejected,
            PausedSaveRejected,
            Cancel,
        }

        struct DialogChoice {
            shared_bt: Arc<SharedBtSession>,
            cancelled: Arc<AtomicBool>,
            pause_on_choice: bool,
            indices: Vec<i32>,
            /// `Some` = 选择窗改了保存目录（可带首尾空白 / 尾部分隔符）。
            save_dir: Option<String>,
            /// `Some` = 选择窗改了名字。
            custom_name: Option<String>,
            seen_save_dir: Mutex<String>,
            observed_handle: Mutex<Option<BtHandle>>,
            /// 模拟用户浏览文件列表的时长：给对话框的后台暂停留出尝试窗口。
            answer_delay: Duration,
            web_seed_db: Option<Db>,
        }

        #[async_trait::async_trait]
        impl HostSelection for DialogChoice {
            async fn select_hls_quality(
                &self,
                _: &str,
                _: &[crate::model::HlsQualityOption],
                _: Duration,
            ) -> SelectionOutcome<i32> {
                panic!("BT fixture must not request HLS selection");
            }

            async fn select_bt_files(
                &self,
                task_id: &str,
                _: &[BtFileEntry],
                save_dir: &str,
                _: Option<Duration>,
            ) -> SelectionOutcome<BtFileChoice> {
                let handle = self
                    .shared_bt
                    .cached_handle(task_id)
                    .await
                    .expect("dialog handle");
                // A real answer can arrive while the dialog's background task
                // pauses initial checking; waiting for initialization here
                // would make the selector wait for its own answer to resume it.
                *self.observed_handle.lock().await = Some(handle);
                if let Some(db) = &self.web_seed_db {
                    self.shared_bt
                        .save_web_seed(db, task_id, RELOCATE_WEB_SEED, Vec::new())
                        .await
                        .expect("add HTTP source while choosing files");
                }
                *self.seen_save_dir.lock().await = save_dir.to_owned();
                tokio::time::sleep(self.answer_delay).await;
                if self.pause_on_choice {
                    self.cancelled.store(true, Ordering::SeqCst);
                }
                SelectionOutcome::UserChose(BtFileChoice {
                    indices: self.indices.clone(),
                    save_dir: self.save_dir.clone(),
                    custom_name: self.custom_name.clone(),
                })
            }

            async fn select_resolve_variant(
                &self,
                _: &str,
                _: &[crate::model::ResolveVariantOption],
                _: i32,
                _: Duration,
            ) -> SelectionOutcome<i32> {
                panic!("BT fixture must not request variant selection");
            }

            fn provide_hls_selection(&self, _: &str, _: i32) {
                panic!("BT fixture does not accept HLS answers");
            }

            fn provide_bt_selection(&self, _: &str, _: Vec<i32>) {
                panic!("BT fixture supplies its answer in select_bt_files");
            }

            fn provide_variant_selection(&self, _: &str, _: i32) {
                panic!("BT fixture does not accept variant answers");
            }
        }

        fn local_session(root: &Path) -> Arc<SharedBtSession> {
            let runtime = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .worker_threads(2)
                .build()
                .expect("fixture runtime");
            let persistence_folder = root.join("bt_session");
            // Same real-session fixture as bt_parts_reseed/bt_sparse_add, with
            // all peer discovery disabled and a kernel-assigned loopback port.
            let session = runtime
                .block_on(Session::new_with_opts(
                    root.join("save"),
                    SessionOptions {
                        dht: None,
                        disable_trackers: true,
                        connect: None,
                        listen: Some(ListenerOptions {
                            mode: ListenerMode::TcpOnly,
                            listen_addr: SocketAddr::from(([127, 0, 0, 1], 0)),
                            enable_upnp_port_forwarding: false,
                            ipv4_only: true,
                            ..Default::default()
                        }),
                        ipv4_only: true,
                        persistence: Some(SessionPersistenceConfig::Json {
                            folder: Some(persistence_folder.clone()),
                        }),
                        ..Default::default()
                    },
                ))
                .expect("local BT session");
            let runtime_handle = runtime.handle().clone();
            Arc::new(SharedBtSession {
                runtime: Some(runtime),
                runtime_handle,
                extra_trackers: std::sync::Mutex::new(Vec::new()),
                closing: tokio_util::sync::CancellationToken::new(),
                reseeding: Arc::new(std::sync::Mutex::new(HashSet::new())),
                session,
                web_seeds_enabled: true,
                handles: Mutex::new(HashMap::new()),
                pending_deletes: Mutex::new(HashMap::new()),
                inflight_adds: AtomicUsize::new(0),
                torrent_ids: Mutex::new(HashMap::new()),
                completion_move_lock: Mutex::new(()),
                seeding: Arc::new(SeedingManager::new()),
                pause_epochs: Mutex::new(HashMap::new()),
                pending_pauses: Mutex::new(HashMap::new()),
                fastresume_tainted: Mutex::new(HashSet::new()),
                verified_staging: Mutex::new(HashMap::new()),
                task_options: Mutex::new(HashMap::new()),
                peer_limit: AtomicUsize::new(crate::bt_config::DEFAULT_BT_PEER_LIMIT as usize),
                file_levels: Mutex::new(HashMap::new()),
                file_renames: Mutex::new(HashMap::new()),
                web_seeds: Mutex::new(HashMap::new()),
                skip_check_once: Mutex::new(HashSet::new()),
                file_ops_lock: Mutex::new(()),
                finishing: Arc::new(std::sync::Mutex::new(HashSet::new())),
                persistence_folder,
            })
        }

        async fn local_torrent(
            root: &Path,
            name: &str,
            file_count: usize,
            file_len: usize,
        ) -> Bytes {
            let content = root.join(name);
            std::fs::create_dir_all(&content).expect("torrent content directory");
            for index in 0..file_count {
                let payload: Vec<u8> = (0..file_len)
                    .map(|offset| {
                        (offset as u8)
                            .wrapping_mul(31)
                            .wrapping_add(index as u8 + 1)
                    })
                    .collect();
                std::fs::write(content.join(format!("file-{index}.bin")), payload)
                    .expect("torrent source file");
            }
            librqbit::create_torrent(
                &content,
                librqbit::CreateTorrentOptions {
                    name: Some(name),
                    piece_length: Some(16 * 1024),
                    ..Default::default()
                },
                &librqbit::spawn_utils::BlockingSpawner::new(1),
            )
            .await
            .expect("create local torrent")
            .as_bytes()
            .expect("serialize local torrent")
        }

        fn inner_params(
            shared_bt: &Arc<SharedBtSession>,
            db: &Db,
            save_dir: &Path,
            torrent: &Bytes,
            cancelled: &Arc<AtomicBool>,
            selector: Arc<dyn HostSelection>,
        ) -> (BtInnerParams, mpsc::Receiver<ProgressUpdate>) {
            let (progress_tx, progress_rx) = mpsc::channel(32);
            (
                BtInnerParams {
                    selection_ready: None,
                    discovery: Default::default(),
                    task_id: "selection-task".to_string(),
                    torrent_source: TorrentSource::TorrentFileBytes(torrent.to_vec()),
                    save_dir: save_dir.to_string_lossy().into_owned(),
                    db: db.clone(),
                    progress_tx,
                    sink: Arc::new(crate::NoopSink),
                    cancelled: cancelled.clone(),
                    session: shared_bt.session.clone(),
                    shared_bt: shared_bt.clone(),
                    existing_handle: None,
                    pre_selected_indices: Vec::new(),
                    skip_file_selection: false,
                    custom_name: String::new(),
                    selector,
                    upload_limit_bps: 0,
                    cancel_token: tokio_util::sync::CancellationToken::new(),
                },
                progress_rx,
            )
        }

        #[test]
        fn flat_bt_completion_publishes_even_when_parts_sidecar_cannot_be_written() {
            exercise_flat_bt_completion(FlatRetry::Fresh);
        }

        #[test]
        fn flat_bt_completion_retries_corrupt_destination_from_repaired_staging() {
            exercise_flat_bt_completion(FlatRetry::Corrupt);
        }

        #[test]
        fn flat_bt_completion_retry_does_not_replace_unrelated_file() {
            exercise_flat_bt_completion(FlatRetry::Replaced);
        }

        #[derive(Clone, Copy)]
        enum FlatRetry {
            Fresh,
            Corrupt,
            Replaced,
        }

        fn exercise_flat_bt_completion(retry: FlatRetry) {
            use super::super::FlatCompletionPaths;

            let fixture = tempfile::tempdir().expect("create flat completion fixture");
            let root = fixture.path().to_owned();
            let save_dir = root.join("save");
            let shared_bt = local_session(&root);
            shared_bt.runtime_handle.block_on(async {
                let db = Db::open(&root).await.expect("fixture DB");
                let task_id = "selection-task";
                db.insert_task(
                    task_id,
                    "torrent-file://fixture.torrent",
                    "selection",
                    &save_dir.to_string_lossy(),
                    STATUS_DOWNLOADING,
                    0,
                    "",
                    "",
                    "",
                    0,
                )
                .await
                .expect("insert BT task");
                db.set_config("bt_seed_enabled", "0")
                    .await
                    .expect("disable automatic seeding");
                let torrent = local_torrent(&root, "selection", 3, 16_384).await;
                let stage = bt_stage_dir(&save_dir.to_string_lossy(), task_id);
                std::fs::create_dir_all(&stage).expect("staging directory");
                let meta = probe_torrent_meta("fixture".into(), torrent.to_vec());
                for file in &meta.files {
                    std::fs::copy(
                        root.join("selection").join(&file.path),
                        stage.join(&file.path),
                    )
                    .expect("stage verified bytes");
                }
                let unrelated = b"unrelated replacement";
                if !matches!(retry, FlatRetry::Fresh) {
                    let name = &meta.files[0].path;
                    let info_hash = TorrentSource::TorrentFileBytes(torrent.to_vec())
                        .info_hash_hex()
                        .expect("fixture info hash");
                    let dst = save_dir.join(name);
                    let mut bytes = std::fs::read(stage.join(name)).unwrap();
                    std::fs::write(&dst, &bytes).unwrap();
                    let stamp = super::super::FlatFileStamp::read(&dst).unwrap().unwrap();
                    match retry {
                        FlatRetry::Corrupt => {
                            bytes[0] ^= 1;
                            std::fs::write(&dst, bytes).unwrap();
                        }
                        FlatRetry::Replaced => {
                            std::fs::rename(&dst, root.join("moved-original")).unwrap();
                            std::fs::write(&dst, unrelated).unwrap();
                        }
                        FlatRetry::Fresh => unreachable!(),
                    }
                    db.set_config(&format!("bt_completion_top_{task_id}"), name)
                        .await
                        .unwrap();
                    FlatCompletionPaths {
                        info_hash,
                        names: [(std::path::PathBuf::from(name), name.clone())].into(),
                        published_files: [(name.clone(), stamp)].into(),
                        publishing: Default::default(),
                        direct_storage: None,
                        private_publications: Default::default(),
                        relocation: None,
                        move_batch: None,
                        stage_purge: None,
                        output_retirement: None,
                        rejected: Default::default(),
                    }
                    .save(&db, task_id)
                    .await
                    .unwrap();
                }
                // Make the sidecar's temp file impossible to open, even as a privileged user.
                std::fs::create_dir_all(
                    shared_bt
                        .parts_sidecar_path(task_id)
                        .with_extension("parts.tmp"),
                )
                .expect("block sidecar creation");
                let cancelled = Arc::new(AtomicBool::new(false));
                let selector = Arc::new(DialogChoice {
                    shared_bt: shared_bt.clone(),
                    cancelled: cancelled.clone(),
                    pause_on_choice: false,
                    indices: vec![0, 1],
                    save_dir: None,
                    custom_name: None,
                    seen_save_dir: Mutex::new(String::new()),
                    observed_handle: Mutex::new(None),
                    answer_delay: Duration::ZERO,
                    web_seed_db: None,
                });
                if matches!(retry, FlatRetry::Corrupt) {
                    let (mut params, _progress_rx) = inner_params(
                        &shared_bt,
                        &db,
                        &save_dir,
                        &torrent,
                        &cancelled,
                        selector.clone(),
                    );
                    params.pre_selected_indices = vec![0, 1];
                    let error =
                        tokio::time::timeout(Duration::from_secs(8), bt_download_inner(params))
                            .await
                            .expect("verification timed out")
                            .expect_err("corrupt destination must not be reused");
                    assert!(error.to_string().contains("piece verification failed"));
                }
                let (mut params, _progress_rx) =
                    inner_params(&shared_bt, &db, &save_dir, &torrent, &cancelled, selector);
                params.pre_selected_indices = vec![0, 1];
                tokio::time::timeout(Duration::from_secs(8), bt_download_inner(params))
                    .await
                    .expect("completion timed out")
                    .expect("complete BT task");
                let row = db
                    .load_task_by_id(task_id)
                    .await
                    .unwrap()
                    .expect("completed task");
                assert_eq!(row.status, super::super::STATUS_COMPLETED);
                if matches!(retry, FlatRetry::Replaced) {
                    assert_ne!(row.file_name, meta.files[0].path);
                    assert_eq!(
                        std::fs::read(save_dir.join(&meta.files[0].path)).unwrap(),
                        unrelated,
                    );
                } else {
                    assert_eq!(row.file_name, meta.files[0].path);
                }
                assert_eq!(
                    db.load_task_artifacts(task_id).await.unwrap(),
                    [meta.files[1].path.clone()]
                );
                for (file, published_name) in meta.files[..2]
                    .iter()
                    .zip([&row.file_name, &meta.files[1].path])
                {
                    assert_eq!(
                        std::fs::read(save_dir.join(published_name)).unwrap(),
                        std::fs::read(root.join("selection").join(&file.path)).unwrap(),
                    );
                }
                assert!(!save_dir.join(&meta.files[2].path).exists());
            });
            shared_bt.shutdown();
            drop(shared_bt);
            fixture.close().expect("remove flat completion fixture");
        }

        // Keep rejection and the real resume-cache lookup in the companion's live
        // session so teardown cannot hide an incorrectly retained all-files handle.
        fn exercise_dialog_exit(exit: DialogExit) {
            let root = super::unique_test_dir("selection_save_lifecycle");
            let save_dir = root.join("save");
            std::fs::create_dir_all(&save_dir).expect("fixture save directory");
            let shared_bt = local_session(&root);
            shared_bt.runtime_handle.block_on(async {
                let db = Db::open(&root).await.expect("fixture DB");
                db.insert_task(
                    "selection-task",
                    "bt://local-fixture",
                    "selection",
                    &save_dir.to_string_lossy(),
                    STATUS_DOWNLOADING,
                    0,
                    "",
                    "",
                    "",
                    0,
                )
                .await
                .expect("insert BT task");
                let mut sqlite = sqlx::SqliteConnection::connect_with(
                    &sqlx::sqlite::SqliteConnectOptions::new().filename(root.join("flux_down.db")),
                )
                .await
                .expect("fixture trigger connection");
                sqlx::query(
                    "CREATE TRIGGER reject_bt_selection BEFORE UPDATE OF bt_selected_files ON tasks
                     BEGIN SELECT RAISE(FAIL, 'selection write rejected'); END",
                )
                .execute(&mut sqlite)
                .await
                .expect("install selection failure trigger");

                // An independent incomplete, paused torrent keeps the same
                // shared session alive across the rejected choice and resume.
                let companion_torrent = local_torrent(&root, "companion", 1, 16_384).await;
                let companion_dir = root.join("companion-stage");
                std::fs::create_dir_all(&companion_dir).expect("companion staging");
                let mut companion_opts = build_add_torrent_options(
                    &BtSelectionStrategy::All,
                    companion_dir.to_string_lossy().into_owned(),
                    0,
                );
                companion_opts.paused = true;
                let response = shared_bt
                    .session
                    .add_torrent(
                        AddTorrent::from_bytes(companion_torrent),
                        Some(companion_opts),
                    )
                    .await
                    .expect("add companion torrent");
                let companion = match response {
                    AddTorrentResponse::Added(_, handle) => handle,
                    _ => panic!("companion must be newly added"),
                };
                tokio::time::timeout(Duration::from_secs(10), companion.wait_until_initialized())
                    .await
                    .expect("companion initial check timed out")
                    .expect("companion initial check");
                shared_bt
                    .store_handle("companion-task", companion.clone())
                    .await;
                shared_bt
                    .register_torrent_id(companion.id(), "companion-task")
                    .await;

                let torrent = local_torrent(&root, "selection", 2, 16_384).await;
                let stage = bt_stage_dir(&save_dir.to_string_lossy(), "selection-task");
                std::fs::create_dir_all(&stage).expect("selection staging");
                let metadata = probe_torrent_meta("fixture".to_string(), torrent.to_vec());
                assert!(
                    metadata.error.is_empty(),
                    "fixture metadata: {}",
                    metadata.error
                );
                assert_eq!(metadata.files.len(), 2);
                let staged = stage.join(&metadata.files[0].path);
                std::fs::create_dir_all(staged.parent().expect("staged parent"))
                    .expect("staged directories");
                std::fs::write(&staged, [0x55; 1024]).expect("existing partial data");
                assert!(stage_dir_has_real_data(&stage));

                let cancelled = Arc::new(AtomicBool::new(false));
                let selector = Arc::new(DialogChoice {
                    shared_bt: shared_bt.clone(),
                    cancelled: cancelled.clone(),
                    pause_on_choice: matches!(exit, DialogExit::PausedSaveRejected),
                    indices: if matches!(exit, DialogExit::Cancel) {
                        vec![-1]
                    } else {
                        vec![0]
                    },
                    save_dir: None,
                    custom_name: None,
                    seen_save_dir: Mutex::new(String::new()),
                    answer_delay: Duration::ZERO,
                    web_seed_db: None,
                    observed_handle: Mutex::new(None),
                });
                let (params, _progress_rx) = inner_params(
                    &shared_bt,
                    &db,
                    &save_dir,
                    &torrent,
                    &cancelled,
                    selector.clone(),
                );
                let result =
                    tokio::time::timeout(Duration::from_secs(10), bt_download_inner(params))
                        .await
                        .expect("selection path timed out");
                match exit {
                    DialogExit::Cancel => assert!(matches!(result, Err(DownloadError::Cancelled))),
                    DialogExit::SaveRejected | DialogExit::PausedSaveRejected => {
                        let Err(DownloadError::Db(error)) = result else {
                            panic!("selection save must preserve its database error: {result:?}");
                        };
                        assert!(
                            error.to_string().contains("selection write rejected"),
                            "{error}"
                        );
                    }
                }
                let rejected_handle = selector
                    .observed_handle
                    .lock()
                    .await
                    .clone()
                    .expect("observed handle");
                assert_eq!(
                    rejected_handle.only_files(),
                    None,
                    "choice was not applied before saving"
                );
                assert!(shared_bt.cached_handle("selection-task").await.is_none());
                assert!(shared_bt.session.get(rejected_handle.id().into()).is_none());
                assert!(
                    shared_bt
                        .task_for_torrent(rejected_handle.id())
                        .await
                        .is_none()
                );
                assert!(
                    shared_bt
                        .resume_task("selection-task")
                        .await
                        .expect("resume rejected choice")
                        .is_none()
                );
                assert!(
                    shared_bt.has_paused_incomplete().await,
                    "companion must keep the session alive"
                );
                assert!(companion.is_paused());
                assert!(shared_bt.session.get(companion.id().into()).is_some());
                assert_eq!(
                    db.load_bt_selected_files("selection-task")
                        .await
                        .expect("uncommitted choice"),
                    None
                );

                shared_bt
                    .delete_task("companion-task", false)
                    .await
                    .expect("cleanup companion");
                sqlite.close().await.expect("close trigger connection");
            });
            shared_bt.shutdown();
            drop(shared_bt);
            std::fs::remove_dir_all(root).expect("remove BT selection fixture");
        }

        #[test]
        fn bt_selection_save_failure_discards_handle_with_live_session() {
            exercise_dialog_exit(DialogExit::SaveRejected);
        }

        #[test]
        fn bt_selection_save_failure_while_paused_discards_handle_with_live_session() {
            exercise_dialog_exit(DialogExit::PausedSaveRejected);
        }

        #[test]
        fn bt_selection_user_cancel_stays_cancelled_with_live_session() {
            exercise_dialog_exit(DialogExit::Cancel);
        }

        // 暂停已落在询问之前（元数据等待循环的检查之间暂停、add 同时完成）：不得再询问，
        // 否则宿主可能为已暂停的任务一直挂着一个对话框；句柄摘掉，恢复时重新询问。
        #[test]
        fn bt_selection_is_not_requested_when_task_already_paused() {
            let root = super::unique_test_dir("selection_after_pause");
            let save_dir = root.join("save");
            std::fs::create_dir_all(&save_dir).expect("fixture save directory");
            let shared_bt = local_session(&root);
            shared_bt.runtime_handle.block_on(async {
                let db = Db::open(&root).await.expect("fixture DB");
                db.insert_task(
                    "selection-task",
                    "bt://local-fixture",
                    "selection",
                    &save_dir.to_string_lossy(),
                    STATUS_DOWNLOADING,
                    0,
                    "",
                    "",
                    "",
                    0,
                )
                .await
                .expect("insert BT task");
                let torrent = local_torrent(&root, "selection", 2, 16_384).await;
                let stage = bt_stage_dir(&save_dir.to_string_lossy(), "selection-task");
                std::fs::create_dir_all(&stage).expect("selection staging");
                let mut opts = build_add_torrent_options(
                    &BtSelectionStrategy::All,
                    stage.to_string_lossy().into_owned(),
                    0,
                );
                opts.paused = true;
                let handle = match shared_bt
                    .session
                    .add_torrent(AddTorrent::from_bytes(torrent.clone()), Some(opts))
                    .await
                    .expect("add torrent")
                {
                    AddTorrentResponse::Added(_, handle) => handle,
                    _ => panic!("torrent must be newly added"),
                };
                shared_bt
                    .store_handle("selection-task", handle.clone())
                    .await;
                shared_bt
                    .register_torrent_id(handle.id(), "selection-task")
                    .await;

                let cancelled = Arc::new(AtomicBool::new(true));
                let selector = Arc::new(DialogChoice {
                    shared_bt: shared_bt.clone(),
                    cancelled: cancelled.clone(),
                    pause_on_choice: false,
                    indices: vec![-1],
                    save_dir: None,
                    custom_name: None,
                    seen_save_dir: Mutex::new(String::new()),
                    observed_handle: Mutex::new(None),
                    answer_delay: Duration::ZERO,
                    web_seed_db: None,
                });
                let (mut params, _progress_rx) = inner_params(
                    &shared_bt,
                    &db,
                    &save_dir,
                    &torrent,
                    &cancelled,
                    selector.clone(),
                );
                // 已拿到句柄、选择尚未确认：与「add 与暂停同时完成」后的状态一致。
                params.existing_handle = Some(handle.clone());
                let result =
                    tokio::time::timeout(Duration::from_secs(10), bt_download_inner(params))
                        .await
                        .expect("paused selection path timed out");
                assert!(
                    matches!(result, Err(DownloadError::Cancelled)),
                    "{result:?}"
                );
                assert!(
                    selector.observed_handle.lock().await.is_none(),
                    "file selection must not be requested for a paused task"
                );
                assert!(shared_bt.cached_handle("selection-task").await.is_none());
                assert!(shared_bt.session.get(handle.id().into()).is_none());
                assert_eq!(
                    db.load_bt_selected_files("selection-task")
                        .await
                        .expect("selection row"),
                    None
                );
            });
            shared_bt.shutdown();
            drop(shared_bt);
            std::fs::remove_dir_all(root).expect("remove BT selection fixture");
        }

        // 新建任务的部分选择（或带 padding 文件种子上的「全选」）走 post-add 应用：
        // 对话框期间的后台暂停若落在初检里，会中止初检并让应用选择永远等不到
        // 初检结束——任务卡在「准备中」，只有手动暂停再继续才恢复。
        #[test]
        fn bt_dialog_partial_selection_reaches_downloading() {
            let root = super::unique_test_dir("dialog_partial_selection");
            let save_dir = root.join("save");
            std::fs::create_dir_all(&save_dir).expect("fixture save directory");
            let shared_bt = local_session(&root);
            shared_bt.runtime_handle.block_on(async {
                let db = Db::open(&root).await.expect("fixture DB");
                db.insert_task(
                    "selection-task",
                    "bt://local-fixture",
                    "selection",
                    &save_dir.to_string_lossy(),
                    STATUS_DOWNLOADING,
                    0,
                    "",
                    "",
                    "",
                    0,
                )
                .await
                .expect("insert BT task");
                // 初检要真实读盘哈希一段时间（staging 已有等长但不匹配的数据），
                // 对话框的后台暂停才会落在初检窗口内，与生产时序一致。
                const FILE_LEN: usize = 16 * 1024 * 1024;
                let torrent = local_torrent(&root, "selection", 2, FILE_LEN).await;
                let stage = bt_stage_dir(&save_dir.to_string_lossy(), "selection-task");
                for file in probe_torrent_meta("fixture".to_string(), torrent.to_vec()).files {
                    let staged = stage.join(&file.path);
                    std::fs::create_dir_all(staged.parent().expect("staged parent"))
                        .expect("staged directories");
                    std::fs::write(&staged, vec![0x55; FILE_LEN]).expect("stale staged data");
                }
                let cancelled = Arc::new(AtomicBool::new(false));
                let selector = Arc::new(DialogChoice {
                    shared_bt: shared_bt.clone(),
                    cancelled: cancelled.clone(),
                    pause_on_choice: false,
                    indices: vec![0],
                    save_dir: None,
                    custom_name: None,
                    seen_save_dir: Mutex::new(String::new()),
                    observed_handle: Mutex::new(None),
                    answer_delay: Duration::from_millis(300),
                    web_seed_db: None,
                });
                let (params, mut progress_rx) = inner_params(
                    &shared_bt,
                    &db,
                    &save_dir,
                    &torrent,
                    &cancelled,
                    selector.clone(),
                );
                let download = tokio::spawn(bt_download_inner(params));
                let reached = tokio::time::timeout(Duration::from_secs(10), async {
                    while let Some(update) = progress_rx.recv().await {
                        if update.status == STATUS_DOWNLOADING {
                            return true;
                        }
                    }
                    false
                })
                .await;
                cancelled.store(true, Ordering::SeqCst);
                // 继续排空进度通道，避免下载循环阻塞在已满的 channel 上。
                let drain =
                    tokio::spawn(async move { while progress_rx.recv().await.is_some() {} });
                let result = tokio::time::timeout(Duration::from_secs(10), download)
                    .await
                    .expect("download loop must exit after cancel")
                    .expect("download task panicked");
                drain.abort();
                assert_eq!(
                    reached,
                    Ok(true),
                    "partial dialog selection never reached downloading"
                );
                assert!(
                    matches!(result, Err(DownloadError::Cancelled)),
                    "{result:?}"
                );
                let handle = selector
                    .observed_handle
                    .lock()
                    .await
                    .clone()
                    .expect("observed handle");
                assert_eq!(handle.only_files(), Some(vec![0]));
                shared_bt
                    .delete_task("selection-task", false)
                    .await
                    .expect("cleanup task");
            });
            shared_bt.shutdown();
            drop(shared_bt);
            std::fs::remove_dir_all(root).expect("remove BT selection fixture");
        }
        struct DirSink(std::sync::Mutex<Vec<String>>);

        impl EventSink for DirSink {
            fn emit(&self, event: EngineEvent) {
                if let EngineEvent::TaskChanged(task) = &event {
                    self.0.lock().expect("sink").push(task.save_dir.clone());
                }
            }
        }

        #[tokio::test]
        async fn trailing_separator_is_not_a_different_save_dir() {
            let root = super::unique_test_dir("same_save_dir");
            std::fs::create_dir_all(&root).expect("dir");
            let current = root.to_string_lossy().into_owned();
            assert!(!super::super::save_dirs_differ(&current, &format!("{current}/")).await);
            assert!(!super::super::save_dirs_differ(&current, &format!("  {current}  ")).await);
            assert!(
                super::super::save_dirs_differ(&current, &root.join("other").to_string_lossy())
                    .await
            );
            std::fs::remove_dir_all(&root).expect("cleanup");
        }

        #[test]
        fn bt_dialog_relocate_updates_save_dir_and_drops_old_stage() {
            exercise_dialog_relocate(false);
        }

        // 对话框开着时用户暂停、随后改目录确认：位置与选择照样落库，任务停在取消态，
        // 恢复时在新目录走 Path A，而不是回旧目录再问一遍。
        #[test]
        fn bt_dialog_relocate_while_paused_persists_location() {
            exercise_dialog_relocate(true);
        }

        const RELOCATE_WEB_SEED: &str = "http://127.0.0.1:1/mirror/";

        fn exercise_dialog_relocate(paused: bool) {
            let root = super::unique_test_dir(if paused {
                "dialog_relocate_paused"
            } else {
                "dialog_relocate"
            });
            let save_dir = root.join("save");
            let new_dir = root.join("moved");
            std::fs::create_dir_all(&save_dir).expect("fixture save directory");
            let shared_bt = local_session(&root);
            let published = Arc::new(DirSink(std::sync::Mutex::new(Vec::new())));
            shared_bt.runtime_handle.block_on(async {
                let db = Db::open(&root).await.expect("fixture DB");
                let current = save_dir.to_string_lossy().into_owned();
                db.insert_task(
                    "selection-task",
                    "bt://local-fixture",
                    "selection",
                    &current,
                    STATUS_DOWNLOADING,
                    0,
                    "",
                    "",
                    "",
                    0,
                )
                .await
                .expect("insert BT task");
                let torrent = local_torrent(&root, "selection", 2, 16_384).await;
                let stage = bt_stage_dir(&current, "selection-task");
                std::fs::create_dir_all(&stage).expect("selection staging");
                std::fs::write(stage.join("partial.bin"), [0x55; 1024]).expect("partial data");
                let cancelled = Arc::new(AtomicBool::new(false));
                let requested = format!("  {new_dir}/  ", new_dir = new_dir.display());
                let expected = super::super::normalize_save_dir(&requested);
                let selector = Arc::new(DialogChoice {
                    shared_bt: shared_bt.clone(),
                    cancelled: cancelled.clone(),
                    pause_on_choice: paused,
                    indices: vec![0],
                    save_dir: Some(requested),
                    custom_name: Some("  我的/剧集  ".to_owned()),
                    seen_save_dir: Mutex::new(String::new()),
                    observed_handle: Mutex::new(None),
                    answer_delay: Duration::ZERO,
                    web_seed_db: Some(db.clone()),
                });
                let (mut params, _progress_rx) = inner_params(
                    &shared_bt,
                    &db,
                    &save_dir,
                    &torrent,
                    &cancelled,
                    selector.clone(),
                );
                params.sink = published.clone();
                let result =
                    tokio::time::timeout(Duration::from_secs(10), bt_download_inner(params))
                        .await
                        .expect("relocate path timed out");
                let restart = match result {
                    Err(DownloadError::Cancelled) if paused => None,
                    Ok(BtInnerExit::Relocate {
                        save_dir,
                        indices,
                        torrent_source,
                    }) if !paused => {
                        assert_eq!(save_dir, expected);
                        assert_eq!(indices, vec![0]);
                        Some((relocate_restart(save_dir, indices), torrent_source))
                    }
                    other => panic!("unexpected relocate result (paused={paused}): {other:?}"),
                };
                assert_eq!(selector.seen_save_dir.lock().await.as_str(), current);
                let task = db
                    .load_task_by_id("selection-task")
                    .await
                    .expect("load task")
                    .expect("task row");
                assert_eq!(task.save_dir, expected);
                assert_eq!(task.file_name, "selection");
                assert_eq!(
                    db.load_bt_selected_files("selection-task")
                        .await
                        .expect("load selection"),
                    Some(vec![0])
                );
                // 选择窗里改的名字清洗后落库，迁目录重跑与恢复都从库里读。
                assert_eq!(
                    db.load_bt_custom_name("selection-task")
                        .await
                        .expect("load custom name"),
                    "我的_剧集"
                );
                assert!(!stage.exists(), "old staging dir must be removed");
                assert!(
                    Path::new(&expected).is_dir(),
                    "new save dir must be created"
                );
                assert!(shared_bt.cached_handle("selection-task").await.is_none());
                let handle = selector
                    .observed_handle
                    .lock()
                    .await
                    .clone()
                    .expect("observed handle");
                assert!(shared_bt.session.get(handle.id().into()).is_none());
                if let Some((restart, source)) = restart {
                    // Reattach with the same add-option path as the next inner run,
                    // without a manager, DB reload, or restarted session.
                    let stage = bt_stage_dir(&restart.save_dir, "selection-task");
                    std::fs::create_dir_all(&stage).expect("relocated staging directory");
                    let mut opts = AddTorrentOptions {
                        output_folder: Some(stage.to_string_lossy().into_owned()),
                        paused: true,
                        ..Default::default()
                    };
                    shared_bt
                        .apply_task_options("selection-task", &mut opts)
                        .await;
                    let input = shared_bt.add_input(&source, &mut opts);
                    let response = shared_bt
                        .session
                        .add_torrent(input, Some(opts))
                        .await
                        .expect("reattach after relocation");
                    let AddTorrentResponse::Added(_, new_handle) = response else {
                        panic!("expected a new handle after relocation");
                    };
                    assert!(
                        new_handle
                            .web_seeds()
                            .iter()
                            .any(|seed| seed.url == RELOCATE_WEB_SEED)
                    );
                }
                assert_eq!(
                    published.0.lock().expect("sink").last().map(String::as_str),
                    Some(expected.as_str())
                );
            });
            shared_bt.shutdown();
            drop(shared_bt);
            std::fs::remove_dir_all(root).expect("remove BT relocate fixture");
        }

        #[test]
        fn bt_dialog_same_save_dir_keeps_location() {
            let root = super::unique_test_dir("dialog_same_dir");
            let save_dir = root.join("save");
            std::fs::create_dir_all(&save_dir).expect("fixture save directory");
            let shared_bt = local_session(&root);
            shared_bt.runtime_handle.block_on(async {
                let db = Db::open(&root).await.expect("fixture DB");
                let current = save_dir.to_string_lossy().into_owned();
                db.insert_task(
                    "selection-task",
                    "bt://local-fixture",
                    "selection",
                    &current,
                    STATUS_DOWNLOADING,
                    0,
                    "",
                    "",
                    "",
                    0,
                )
                .await
                .expect("insert BT task");
                let torrent = local_torrent(&root, "selection", 2, 16_384).await;
                let cancelled = Arc::new(AtomicBool::new(false));
                let selector = Arc::new(DialogChoice {
                    shared_bt: shared_bt.clone(),
                    cancelled: cancelled.clone(),
                    pause_on_choice: false,
                    indices: vec![0],
                    save_dir: Some(format!("{current}/")),
                    custom_name: None,
                    seen_save_dir: Mutex::new(String::new()),
                    observed_handle: Mutex::new(None),
                    answer_delay: Duration::ZERO,
                    web_seed_db: None,
                });
                let (params, mut progress_rx) = inner_params(
                    &shared_bt,
                    &db,
                    &save_dir,
                    &torrent,
                    &cancelled,
                    selector.clone(),
                );
                let download = tokio::spawn(bt_download_inner(params));
                let persisted = tokio::time::timeout(Duration::from_secs(10), async {
                    loop {
                        if db
                            .load_bt_selected_files("selection-task")
                            .await
                            .expect("load selection")
                            .is_some()
                        {
                            return true;
                        }
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                })
                .await;
                cancelled.store(true, Ordering::SeqCst);
                let drain =
                    tokio::spawn(async move { while progress_rx.recv().await.is_some() {} });
                let result = tokio::time::timeout(Duration::from_secs(10), download)
                    .await
                    .expect("download loop must exit after cancel")
                    .expect("download task panicked");
                drain.abort();
                assert_eq!(persisted, Ok(true), "selection was not persisted in place");
                assert!(
                    matches!(result, Err(DownloadError::Cancelled)),
                    "unchanged save dir must keep the current path, got {result:?}"
                );
                let task = db
                    .load_task_by_id("selection-task")
                    .await
                    .expect("load task")
                    .expect("task row");
                assert_eq!(task.save_dir, current);
                assert_eq!(
                    db.load_bt_selected_files("selection-task")
                        .await
                        .expect("load selection"),
                    Some(vec![0])
                );
                shared_bt
                    .delete_task("selection-task", true)
                    .await
                    .expect("cleanup task");
            });
            shared_bt.shutdown();
            drop(shared_bt);
            std::fs::remove_dir_all(root).expect("remove same-dir fixture");
        }
        #[test]
        fn relocate_restart_maps_all_to_path_s_and_partial_to_path_a() {
            let all = super::super::relocate_restart("/new".to_owned(), Vec::new());
            assert!(all.skip_file_selection);
            assert!(all.pre_selected_indices.is_empty());
            assert_eq!(all.save_dir, "/new");
            assert!(matches!(
                super::super::decide_bt_selection_strategy(
                    all.skip_file_selection,
                    &all.pre_selected_indices
                ),
                BtSelectionStrategy::All
            ));

            let partial = super::super::relocate_restart("/new".to_owned(), vec![0, 2]);
            assert!(!partial.skip_file_selection);
            assert_eq!(partial.pre_selected_indices, vec![0, 2]);
            assert_eq!(partial.save_dir, "/new");
            assert!(matches!(
                super::super::decide_bt_selection_strategy(
                    partial.skip_file_selection,
                    &partial.pre_selected_indices
                ),
                BtSelectionStrategy::AtAdd(files) if files == vec![0, 2]
            ));
        }

        async fn parked_stage(
            shared_bt: &Arc<SharedBtSession>,
            root: &Path,
        ) -> (Db, String, std::path::PathBuf) {
            let save_dir = root.join("save");
            std::fs::create_dir_all(&save_dir).expect("fixture save directory");
            let db = Db::open(root).await.expect("fixture DB");
            let current = save_dir.to_string_lossy().into_owned();
            db.insert_task(
                "selection-task",
                "bt://local-fixture",
                "selection",
                &current,
                STATUS_DOWNLOADING,
                0,
                "",
                "",
                "",
                0,
            )
            .await
            .expect("insert BT task");
            let stage = bt_stage_dir(&current, "selection-task");
            std::fs::create_dir_all(&stage).expect("staging");
            std::fs::write(stage.join("partial.bin"), [0x55; 64]).expect("partial data");
            let torrent = local_torrent(root, "parked", 1, 16_384).await;
            let mut opts = build_add_torrent_options(
                &BtSelectionStrategy::All,
                stage.to_string_lossy().into_owned(),
                0,
            );
            opts.paused = true;
            let response = shared_bt
                .session
                .add_torrent(AddTorrent::from_bytes(torrent), Some(opts))
                .await
                .expect("park torrent");
            let handle = match response {
                AddTorrentResponse::Added(_, handle) => handle,
                _ => panic!("parked torrent must be newly added"),
            };
            shared_bt
                .store_handle("selection-task", handle.clone())
                .await;
            shared_bt
                .register_torrent_id(handle.id(), "selection-task")
                .await;
            (db, current, stage)
        }

        async fn assert_relocate_rejected(
            shared_bt: &Arc<SharedBtSession>,
            db: &Db,
            current: &str,
            stage: &Path,
            requested: &str,
            message: &str,
        ) {
            let error = super::super::relocate_bt_save_dir(
                "selection-task",
                current,
                requested,
                &[0],
                2,
                db,
                &crate::NoopSink,
                shared_bt,
                &shared_bt.session,
                TorrentSource::TorrentFileBytes(vec![1, 2, 3]),
                &AtomicBool::new(false),
            )
            .await
            .expect_err("relocate must fail before dropping data");
            assert!(error.to_string().contains(message), "{error}");
            assert!(
                stage.join("partial.bin").is_file(),
                "old staging must remain when the new directory is rejected"
            );
            assert!(
                shared_bt.cached_handle("selection-task").await.is_some(),
                "session entry must still be registered"
            );
            let task = db
                .load_task_by_id("selection-task")
                .await
                .expect("load")
                .expect("row");
            assert_eq!(task.save_dir, current);
            assert_eq!(
                db.load_bt_selected_files("selection-task")
                    .await
                    .expect("selection"),
                None
            );
        }

        #[test]
        fn relocate_rejects_save_dir_inside_staging_without_dropping_data() {
            let root = super::unique_test_dir("relocate_inside_stage");
            let shared_bt = local_session(&root);
            shared_bt.runtime_handle.block_on(async {
                let (db, current, stage) = parked_stage(&shared_bt, &root).await;
                let nested = stage.join("nested");
                assert_relocate_rejected(
                    &shared_bt,
                    &db,
                    &current,
                    &stage,
                    &nested.to_string_lossy(),
                    "temporary staging",
                )
                .await;
                assert!(!nested.exists(), "rejected dir must not be created");
                shared_bt
                    .delete_task("selection-task", false)
                    .await
                    .expect("cleanup");
            });
            shared_bt.shutdown();
            drop(shared_bt);
            std::fs::remove_dir_all(root).expect("remove inside-stage fixture");
        }

        #[test]
        fn relocate_create_failure_keeps_old_staging() {
            let root = super::unique_test_dir("relocate_bad_dir");
            let shared_bt = local_session(&root);
            shared_bt.runtime_handle.block_on(async {
                let (db, current, stage) = parked_stage(&shared_bt, &root).await;
                let blocked = root.join("not-a-dir");
                std::fs::write(&blocked, b"file").expect("blocking file");
                assert_relocate_rejected(
                    &shared_bt,
                    &db,
                    &current,
                    &stage,
                    &blocked.to_string_lossy(),
                    "failed to create save directory",
                )
                .await;
                assert!(blocked.is_file(), "blocking file must remain");
                shared_bt
                    .delete_task("selection-task", false)
                    .await
                    .expect("cleanup");
            });
            shared_bt.shutdown();
            drop(shared_bt);
            std::fs::remove_dir_all(root).expect("remove bad-dir fixture");
        }

        /// 选片方式以宿主登记为准：入册时按登记重设句柄（盖掉 add 选项或 librqbit 自持久化
        /// 里的旧值），改选项立即作用于已入册句柄，内部删除（改保存目录重挂载）不丢登记。
        #[test]
        fn registered_piece_picking_drives_stored_and_live_handles() {
            use librqbit::PiecePicking;
            let root = super::unique_test_dir("piece_picking");
            let shared_bt = local_session(&root);
            shared_bt.runtime_handle.block_on(async {
                let sequential = PiecePicking {
                    sequential: true,
                    ..Default::default()
                };
                shared_bt
                    .set_task_piece_picking("selection-task", sequential)
                    .await;
                parked_stage(&shared_bt, &root).await;
                let handle = shared_bt
                    .cached_handle("selection-task")
                    .await
                    .expect("stored handle");
                assert_eq!(handle.piece_picking(), sequential, "applied on store");

                let first_last = PiecePicking {
                    first_last_pieces_first: true,
                    ..Default::default()
                };
                shared_bt
                    .set_task_piece_picking("selection-task", first_last)
                    .await;
                assert_eq!(handle.piece_picking(), first_last, "applied while stored");

                shared_bt
                    .set_task_piece_picking("selection-task", PiecePicking::default())
                    .await;
                // A stale value the handle came back with (librqbit's own persistence).
                handle.set_piece_picking(sequential);
                shared_bt
                    .store_handle("selection-task", handle.clone())
                    .await;
                assert_eq!(handle.piece_picking(), PiecePicking::default());

                // The internal delete of a save-directory move re-adds within the same
                // download round, without the manager registering again: the choice stays.
                shared_bt
                    .set_task_piece_picking("selection-task", sequential)
                    .await;
                shared_bt
                    .delete_task("selection-task", false)
                    .await
                    .expect("cleanup");
                assert_eq!(
                    shared_bt.task_piece_picking("selection-task").await,
                    sequential,
                    "an internal delete keeps the registered picking"
                );
            });
            shared_bt.shutdown();
            drop(shared_bt);
            std::fs::remove_dir_all(root).expect("remove piece picking fixture");
        }
    }

    // -------------------------------------------------------------------------
    // urlencoding_decode — literal multi-byte UTF-8 must not be mangled (F052).
    // -------------------------------------------------------------------------

    #[test]
    fn urlencoding_decode_literal_utf8_not_mangled() {
        // Raw (unencoded) UTF-8 in dn= is common; it must round-trip intact
        // rather than being decoded per-byte as Latin-1.
        assert_eq!(super::urlencoding_decode("中文电影"), "中文电影");
    }

    #[test]
    fn urlencoding_decode_percent_encoded_utf8() {
        // "中" = E4 B8 AD percent-encoded.
        assert_eq!(super::urlencoding_decode("%E4%B8%AD"), "中");
    }

    #[test]
    fn urlencoding_decode_mixed_literal_and_encoded() {
        // Literal "中" followed by percent-encoded "文".
        assert_eq!(super::urlencoding_decode("中%E6%96%87"), "中文");
    }

    #[test]
    fn urlencoding_decode_plus_is_space() {
        assert_eq!(super::urlencoding_decode("a+b"), "a b");
    }

    #[test]
    fn urlencoding_decode_incomplete_percent_tail_keeps_literal() {
        // A trailing incomplete `%` followed by literal multi-byte must not
        // panic and must not mangle the literal sequence.
        assert_eq!(super::urlencoding_decode("ab%中"), "ab%中");
    }

    #[test]
    fn urlencoding_decode_invalid_hex_keeps_percent() {
        // `%zz` is not a valid escape — `%` is preserved as a literal.
        assert_eq!(super::urlencoding_decode("%zz"), "%zz");
    }

    // -------------------------------------------------------------------------
    // magnet_display_name — decode + sanitize, None on empty (F049).
    // -------------------------------------------------------------------------

    #[test]
    fn magnet_display_name_sanitizes_illegal_chars() {
        // `/` in the decoded dn must be sanitized to `_`, matching meta_prober.
        let name = super::magnet_display_name("magnet:?xt=urn:btih:abc&dn=a%2Fb");
        assert_eq!(name.as_deref(), Some("a_b"));
    }

    #[test]
    fn magnet_display_name_literal_utf8() {
        let name = super::magnet_display_name("magnet:?xt=urn:btih:abc&dn=中文电影");
        assert_eq!(name.as_deref(), Some("中文电影"));
    }

    #[test]
    fn magnet_display_name_none_when_no_dn() {
        assert!(super::magnet_display_name("magnet:?xt=urn:btih:abc").is_none());
    }

    #[test]
    fn magnet_display_name_none_when_dn_empty() {
        // Empty dn value decodes to empty → None (caller falls back to a
        // generated name rather than the "download" placeholder).
        assert!(super::magnet_display_name("magnet:?xt=urn:btih:abc&dn=").is_none());
    }

    // -------------------------------------------------------------------------
    // build_multi_file_segments — subset total with full offsets (F055).
    // -------------------------------------------------------------------------

    #[test]
    fn multi_file_segments_skip_out_of_range_and_no_negative() {
        // Subset selection: total_bytes covers only the first file (100), but
        // file_offsets/file_progress carry the full torrent (3 files).  The
        // second/third files start at offset >= total and must be skipped; no
        // segment may carry a negative downloaded_bytes.
        let total_bytes = 100i64;
        let file_progress = [50u64, 0u64, 0u64];
        // file 0: [0,100), file 1: [100,300), file 2: [300,400)
        let file_offsets = [(0u64, 100u64), (100u64, 200u64), (300u64, 100u64)];
        let segs = super::build_multi_file_segments(total_bytes, &file_progress, &file_offsets);
        // Only the in-range file 0 survives.
        assert_eq!(segs.len(), 1);
        let s = &segs[0];
        assert_eq!(s.start_byte, 0);
        assert_eq!(s.end_byte, 99);
        assert_eq!(s.downloaded_bytes, 50);
        for s in &segs {
            assert!(
                s.downloaded_bytes >= 0,
                "downloaded_bytes must be non-negative"
            );
            assert!(s.end_byte >= s.start_byte, "end must not precede start");
        }
    }

    #[test]
    fn flat_retry_rechecks_the_version_before_retiring_staging() {
        let root = tempfile::tempdir().unwrap();
        let item = super::CompletionMove {
            src: root.path().join("stage"),
            dst: root.path().join("published"),
            expected_len: 4,
        };
        std::fs::write(&item.src, b"good").unwrap();
        std::fs::write(&item.dst, b"good").unwrap();
        let mut paths: super::FlatCompletionPaths =
            serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
        paths.published_files.insert(
            "published".into(),
            super::FlatFileStamp::read(&item.dst).unwrap().unwrap(),
        );
        let verified = paths.verification_stamp(&item).unwrap();
        std::fs::write(&item.dst, b"edit").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&item.dst)
            .unwrap()
            .set_modified(std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_500_000_000))
            .unwrap();
        assert!(
            super::publish_flat_completion_item(&item, &mut paths, Some(&verified), true, &|_| Ok(
                ()
            ))
            .is_err()
        );
        assert_eq!(std::fs::read(item.src).unwrap(), b"good");
    }

    #[test]
    fn flat_overwrite_preserves_another_publications_storage_anchor() {
        let root = tempfile::tempdir().unwrap();
        let save = root.path();
        let stage = save.join("stage");
        std::fs::create_dir(&stage).unwrap();
        let storage = super::FlatPublicationStorage::register(save, &stage, true).unwrap();
        let selected = completion_files(&[super::FLAT_STORAGE_ANCHOR, "other.bin"]);
        let layout = super::compute_completion_layout(super::CompletionLayoutInput {
            save_dir: save,
            stage_dir: &stage,
            selected_files: &selected,
            all_selected: false,
            is_multi_file_torrent: true,
            custom_name: "",
            torrent_root_name: "Torrent",
            reuse_top: None,
            reuse_flat: None,
            allow_overwrite: true,
            claimed: &HashSet::new(),
        })
        .unwrap()
        .unwrap();
        assert!(!layout.task_owned_container);
        for item in layout.moves {
            std::fs::write(item.dst, b"payload").unwrap();
        }
        assert!(!storage.verify(save, &stage, true).unwrap());
    }

    #[test]
    fn flat_bt_completion_retry_keeps_the_exact_prior_destination() {
        use std::path::PathBuf;

        let save = unique_test_dir("flat_retry_path");
        let stage = save.join(".stage");
        std::fs::create_dir_all(&stage).unwrap();
        std::fs::write(save.join("a.bin"), b"other download").unwrap();
        std::fs::write(stage.join("a.bin"), b"already moved").unwrap();
        std::fs::write(stage.join("b.bin"), b"still staged").unwrap();
        let selected = completion_files_with_len(&[("a.bin", 13), ("b.bin", 12)]);
        let mut paths = super::FlatCompletionPaths {
            info_hash: "fixture".into(),
            names: [
                (PathBuf::from("a.bin"), "a (3).bin".to_owned()),
                (PathBuf::from("b.bin"), "b.bin".to_owned()),
            ]
            .into(),
            published_files: Default::default(),
            publishing: std::collections::HashMap::new(),
            direct_storage: None,
            private_publications: Default::default(),
            relocation: None,
            move_batch: None,
            stage_purge: None,
            output_retirement: None,
            rejected: Default::default(),
        };
        let mut record = serde_json::to_value(&paths).unwrap();
        record["published"] = serde_json::json!(["a.bin"]);
        let legacy_paths: super::FlatCompletionPaths = serde_json::from_value(record).unwrap();
        assert_eq!(
            legacy_paths.moved_names(&save).unwrap(),
            Vec::<String>::new(),
            "legacy published basenames confer no ownership"
        );

        let published = save.join("a (3).bin");
        let item = super::CompletionMove {
            src: stage.join("a.bin"),
            dst: published.clone(),
            expected_len: 13,
        };
        paths
            .plan_publications(std::slice::from_ref(&item))
            .unwrap();
        assert_eq!(
            super::publish_flat_completion_item(&item, &mut paths, None, false, &|_| Ok(()))
                .unwrap(),
            super::CompletionMoveOutcome::Moved
        );
        paths.record_published(&item).unwrap();
        let blocked = save.join("b.bin");
        std::fs::write(&blocked, b"blocks overwrite").unwrap();
        assert!(
            super::move_completion_item(&stage.join("b.bin"), &blocked, 12, false, false, false,)
                .is_err()
        );
        // The user can rename a staged file after the publish failure. Its
        // absence must not cause Move storage to pick up the unrelated file.
        std::fs::rename(stage.join("b.bin"), stage.join("renamed.bin")).unwrap();
        let record = serde_json::to_string(&paths).unwrap();
        let paths: super::FlatCompletionPaths = serde_json::from_str(&record).unwrap();
        assert_eq!(paths.moved_names(&save).unwrap(), ["a (3).bin"]);

        std::fs::remove_file(blocked).unwrap();
        std::fs::rename(stage.join("renamed.bin"), stage.join("b.bin")).unwrap();
        let paths: super::FlatCompletionPaths = serde_json::from_str(&record).unwrap();
        let claimed = HashSet::new();
        let reuse_flat = paths.retry_paths(&selected, &save, &stage, &claimed);
        let layout = super::compute_completion_layout(super::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &selected,
            torrent_root_name: "unused",
            all_selected: false,
            is_multi_file_torrent: true,
            custom_name: "",
            reuse_top: Some("a (3).bin"),
            reuse_flat: Some(&reuse_flat),
            allow_overwrite: false,
            claimed: &claimed,
        })
        .unwrap()
        .unwrap();
        assert_eq!(layout.moves[0].dst, save.join("a (3).bin"));
        assert_eq!(layout.moves[1].dst, save.join("b.bin"));
        std::fs::remove_dir_all(save).unwrap();
    }

    #[tokio::test]
    async fn move_storage_recovers_only_proven_flat_torrent_publications() {
        use crate::download_manager::{BtMoveStart, DownloadManager, DownloadManagerConfig};
        use std::collections::HashMap;
        use std::sync::Arc;

        let root = tempfile::tempdir().unwrap();
        let old_dir = root.path().join("old");
        let new_dir = root.path().join("new");
        let old_path = old_dir.to_str().unwrap();
        let new_path = new_dir.to_str().unwrap();
        let task_id = "interrupted-flat";
        let stage = super::bt_stage_dir(old_path, task_id);
        std::fs::create_dir_all(&stage).unwrap();
        let selected = completion_files_with_len(&[
            ("a.bin", 3),
            ("b.bin", 3),
            ("c.bin", 3),
            ("d.bin", 3),
            ("e.bin", 3),
            ("f.bin", 3),
            ("g.bin", 3),
        ]);
        let moves: Vec<_> = selected
            .iter()
            .map(|file| super::CompletionMove {
                src: stage.join(&file.relative_path),
                dst: old_dir.join(&file.relative_path),
                expected_len: file.len,
            })
            .collect();
        for (item, bytes) in moves
            .iter()
            .zip([b"aaa", b"bbb", b"ccc", b"ddd", b"eee", b"fff", b"ggg"])
        {
            std::fs::write(&item.src, bytes).unwrap();
        }

        let db = super::Db::connect("sqlite::memory:").await.unwrap();
        db.seed_builtin_queues().await.unwrap();
        db.insert_task(
            task_id,
            "torrent-file://fixture.torrent",
            "c.bin",
            old_path,
            1,
            21,
            "",
            crate::model::MAIN_QUEUE_ID,
            "",
            7,
        )
        .await
        .unwrap();
        db.update_task_status(task_id, 2, "").await.unwrap();
        db.set_config(&format!("bt_completion_top_{task_id}"), "c.bin")
            .await
            .unwrap();
        let mut journal = super::FlatCompletionPaths {
            info_hash: "fixture".into(),
            names: selected
                .iter()
                .map(|file| {
                    (
                        file.relative_path.clone(),
                        file.relative_path.to_str().unwrap().to_owned(),
                    )
                })
                .collect(),
            published_files: HashMap::new(),
            publishing: HashMap::new(),
            direct_storage: None,
            private_publications: HashMap::new(),
            relocation: None,
            move_batch: None,
            stage_purge: None,
            output_retirement: None,
            rejected: HashSet::new(),
        };
        journal.plan_publications(&moves).unwrap();
        journal.save(&db, task_id).await.unwrap();
        let runtime = tokio::runtime::Handle::current();
        let writer_db = db.clone();
        let (partial_copy, parked_source) = tokio::task::spawn_blocking({
            let moves = moves.clone();
            move || {
                let save = |paths: &super::FlatCompletionPaths| {
                    runtime
                        .block_on(paths.save(&writer_db, task_id))
                        .map_err(std::io::Error::other)
                };
                assert_eq!(
                    super::publish_flat_completion_item(
                        &moves[0],
                        &mut journal,
                        None,
                        false,
                        &save
                    )
                    .unwrap(),
                    super::CompletionMoveOutcome::Moved
                );
                // Stop after the copy's atomic publication but before removing
                // the staged source or recording either as published.
                super::copy_flat_completion_item(&moves[1], &mut journal, "b.bin", false, &save)
                    .unwrap();
                // Model a filesystem that changed the file ID at publication.
                // On local NTFS only the creation time can change on rename.
                #[cfg(not(windows))]
                {
                    journal
                        .private_publications
                        .get_mut("b.bin")
                        .unwrap()
                        .ready
                        .as_mut()
                        .unwrap()
                        .identity
                        .1 ^= 1;
                }
                let partial_copy = super::prepare_private_publication(
                    &moves[3],
                    &mut journal,
                    "d.bin",
                    None,
                    &save,
                )
                .unwrap();
                std::fs::write(&partial_copy, b"d").unwrap();
                let parked_source = super::prepare_private_publication(
                    &moves[4],
                    &mut journal,
                    "e.bin",
                    Some("e.bin".into()),
                    &save,
                )
                .unwrap();
                std::fs::rename(&moves[4].src, &parked_source).unwrap();
                // An armed but unconsumed source is not proof of publication,
                // even if an unrelated destination has matching metadata.
                std::fs::write(&moves[4].dst, b"eee").unwrap();
                let mut stamp = super::FlatFileStamp::read(&moves[4].dst).unwrap().unwrap();
                stamp.identity.1 ^= 1;
                journal.private_publications.get_mut("e.bin").unwrap().ready = Some(stamp);
                for item in &moves[5..] {
                    assert_eq!(
                        super::publish_flat_completion_item(item, &mut journal, None, false, &save)
                            .unwrap(),
                        super::CompletionMoveOutcome::Moved
                    );
                    journal.record_published(item).unwrap();
                }
                save(&journal).unwrap();
                (partial_copy, parked_source)
            }
        })
        .await
        .unwrap();
        // An unrelated destination can have exactly the same contents and the
        // planned staged file can be gone without ever having been published.
        std::fs::rename(&moves[2].src, stage.join("renamed.bin")).unwrap();
        std::fs::write(&moves[2].dst, b"ccc").unwrap();
        // A real publication can also cease to belong to the task while
        // its journal entry remains, even when the replacement bytes match.
        std::fs::rename(&moves[5].dst, root.path().join("moved-f.bin")).unwrap();
        std::fs::write(&moves[5].dst, b"fff").unwrap();

        let mut manager = DownloadManager::new(
            db.clone(),
            DownloadManagerConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: old_path.to_owned(),
                app_data_dir: String::new(),
                data_dir: root.path().to_path_buf(),
                bt_config: Default::default(),
                proxy_config: Default::default(),
                user_agent: String::new(),
            },
            Arc::new(crate::NoopSink),
            Arc::new(crate::NoopSelection),
        )
        .unwrap();
        let BtMoveStart::Started(job) = manager
            .begin_bt_move(task_id, new_path, false)
            .await
            .unwrap()
        else {
            panic!("the stopped torrent should move immediately");
        };
        // The worker must also revalidate the source after planning the move.
        std::fs::rename(&moves[6].dst, root.path().join("moved-g.bin")).unwrap();
        std::fs::write(&moves[6].dst, b"ggg").unwrap();
        manager.finish_bt_move(job.await).await.unwrap();
        assert!(!moves[0].dst.exists());
        assert!(!moves[1].dst.exists());
        assert!(!moves[3].dst.exists());
        assert!(
            !partial_copy.exists(),
            "the interrupted copy leaked in the old save directory"
        );
        assert_eq!(std::fs::read(&moves[2].dst).unwrap(), b"ccc");
        assert!(!new_dir.join("c.bin").exists());
        assert_eq!(std::fs::read(&moves[4].dst).unwrap(), b"eee");
        assert!(!new_dir.join("e.bin").exists());
        assert_eq!(std::fs::read(&moves[5].dst).unwrap(), b"fff");
        assert!(!new_dir.join("f.bin").exists());
        assert_eq!(std::fs::read(&moves[6].dst).unwrap(), b"ggg");
        assert!(!new_dir.join("g.bin").exists());
        assert_eq!(std::fs::read(new_dir.join("a.bin")).unwrap(), b"aaa");
        assert_eq!(std::fs::read(new_dir.join("b.bin")).unwrap(), b"bbb");
        let new_stage = super::bt_stage_dir(new_path, task_id);
        assert_eq!(std::fs::read(new_stage.join("d.bin")).unwrap(), b"ddd");
        assert_eq!(std::fs::read(new_stage.join("b.bin")).unwrap(), b"bbb");
        assert_eq!(std::fs::read(new_stage.join("e.bin")).unwrap(), b"eee");
        assert!(!new_stage.join(parked_source.file_name().unwrap()).exists());
        let reloaded = super::FlatCompletionPaths::load(&db, task_id)
            .await
            .unwrap()
            .unwrap();
        let retry = reloaded.retry_paths(&selected, &new_dir, &new_stage, &HashSet::new());
        for name in ["a.bin", "b.bin"] {
            assert_eq!(
                retry.get(&new_stage.join(name)).map(String::as_str),
                Some(name)
            );
        }
        assert!(!retry.contains_key(&new_stage.join("c.bin")));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn direct_flat_publication_survives_offline_retry_and_device_renumbering() {
        let root = tempfile::tempdir().unwrap();
        let save_dir = root.path().join("save");
        let task_id = "offline-direct-publication";
        let stage_dir = super::bt_stage_dir(save_dir.to_str().unwrap(), task_id);
        std::fs::create_dir_all(&stage_dir).unwrap();
        let item = super::CompletionMove {
            src: stage_dir.join("file.bin"),
            dst: save_dir.join("file.bin"),
            expected_len: 7,
        };
        std::fs::write(&item.src, b"payload").unwrap();
        let mut journal: super::FlatCompletionPaths =
            serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
        journal
            .plan_publications(std::slice::from_ref(&item))
            .unwrap();
        super::publish_flat_path(&item.src, &item.dst, false).unwrap();
        // Model a reattached Unix volume with a new device number but the
        // original on-disk file inode.
        journal.publishing.get_mut("file.bin").unwrap().identity.0 ^= 1;
        let storage = journal.direct_storage.as_mut().unwrap();
        change_flat_identity(&mut storage.save.identity);
        change_flat_identity(&mut storage.stage.as_mut().unwrap().identity);
        let db = super::Db::connect("sqlite::memory:").await.unwrap();
        journal.save(&db, task_id).await.unwrap();
        let key = super::FlatCompletionPaths::config_key(task_id);
        let durable = db.get_config(&key).await.unwrap();
        let detached = root.path().join("unmounted");
        std::fs::rename(&save_dir, &detached).unwrap();
        for placeholder in [false, true] {
            if placeholder {
                std::fs::create_dir_all(&stage_dir).unwrap();
                std::fs::write(&item.dst, b"payload").unwrap();
                super::FlatPublicationStorage::register(&save_dir, &stage_dir, true).unwrap();
            }
            assert!(
                super::recover_flat_completion(&db, task_id, save_dir.to_str().unwrap())
                    .await
                    .is_err()
            );
            assert_eq!(db.get_config(&key).await.unwrap(), durable);
        }
        std::fs::remove_dir_all(&save_dir).unwrap();
        std::fs::rename(&detached, &save_dir).unwrap();
        super::recover_flat_completion(&db, task_id, save_dir.to_str().unwrap())
            .await
            .unwrap();
        assert!(
            super::FlatCompletionPaths::load(&db, task_id)
                .await
                .unwrap()
                .unwrap()
                .owns_move_source("file.bin", &item.dst)
        );
        assert_eq!(std::fs::read(&item.dst).unwrap(), b"payload");
        assert!(!item.src.exists());
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn flat_completion_windows_replays_owned_tunneled_name_not_foreign_copy() {
        for interrupted_while_parked in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let save_dir = root.path();
            let task_id = "windows-tunneled-publication";
            let stage_dir = super::bt_stage_dir(save_dir.to_str().unwrap(), task_id);
            std::fs::create_dir(&stage_dir).unwrap();
            let item = super::CompletionMove {
                src: stage_dir.join("file.bin"),
                dst: save_dir.join("file.bin"),
                expected_len: 7,
            };
            std::fs::write(&item.src, b"payload").unwrap();
            let mut journal: super::FlatCompletionPaths =
                serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
            let private = super::prepare_private_publication(
                &item,
                &mut journal,
                "file.bin",
                Some("file.bin".into()),
                &|_| Ok(()),
            )
            .unwrap();
            super::publish_flat_path(&item.src, &private, false).unwrap();
            // Reuse a recently deleted final name. The foreground path must
            // record the actual file stamp, regardless of tunneling policy.
            std::fs::write(&item.dst, b"old file").unwrap();
            std::fs::remove_file(&item.dst).unwrap();
            let armed = std::cell::RefCell::new(Vec::new());
            super::finish_private_publication(
                &item,
                &mut journal,
                "file.bin",
                &private,
                false,
                &|p| {
                    *armed.borrow_mut() = serde_json::to_vec(p).unwrap();
                    Ok(())
                },
            )
            .unwrap();
            journal.record_published(&item).unwrap();
            assert!(journal.owns_move_source("file.bin", &item.dst));

            let armed = armed.into_inner();
            let mut state: super::FlatCompletionPaths = serde_json::from_slice(&armed).unwrap();
            if !interrupted_while_parked {
                let retained = save_dir.join("retained.bin");
                std::fs::rename(&item.dst, &retained).unwrap();
                std::fs::copy(&retained, &item.dst).unwrap();
                let foreign = super::FlatFileStamp::read(&item.dst).unwrap().unwrap();
                let mut unowned: super::FlatCompletionPaths =
                    serde_json::from_slice(&armed).unwrap();
                let ready = unowned
                    .private_publications
                    .get_mut("file.bin")
                    .unwrap()
                    .ready
                    .as_mut()
                    .unwrap();
                ready.created = foreign.created;
                ready.modified = foreign.modified;
                assert!(
                    unowned
                        .replay_windows_publications(save_dir, &stage_dir)
                        .is_err()
                );
                assert!(
                    foreign.same_file(&super::FlatFileStamp::read(&item.dst).unwrap().unwrap())
                );
                std::fs::remove_file(&item.dst).unwrap();
                std::fs::rename(retained, &item.dst).unwrap();
            } else {
                super::publish_flat_path(&item.dst, &private, false).unwrap();
            }
            // Model a changed creation time independent of the Windows host's
            // tunneling cache settings. ID and content still prove the file.
            let current = super::FlatFileStamp::read(if interrupted_while_parked {
                &private
            } else {
                &item.dst
            })
            .unwrap()
            .unwrap();
            let ready = state
                .private_publications
                .get_mut("file.bin")
                .unwrap()
                .ready
                .as_mut()
                .unwrap();
            ready.created = current.created.is_none().then_some(std::time::UNIX_EPOCH);
            let partial = super::prepare_private_publication(
                &super::CompletionMove {
                    src: stage_dir.join("partial.bin"),
                    dst: save_dir.join("partial.bin"),
                    expected_len: 7,
                },
                &mut state,
                "partial.bin",
                None,
                &|_| Ok(()),
            )
            .unwrap()
            .with_extension("copying");
            std::fs::write(&partial, b"part").unwrap();
            let db = super::Db::connect("sqlite::memory:").await.unwrap();
            state.save(&db, task_id).await.unwrap();
            super::recover_flat_completion(&db, task_id, save_dir.to_str().unwrap())
                .await
                .unwrap();
            let reloaded = super::FlatCompletionPaths::load(&db, task_id)
                .await
                .unwrap()
                .unwrap();
            assert!(reloaded.owns_move_source("file.bin", &item.dst));
            assert!(reloaded.private_publications.is_empty());
            assert_eq!(std::fs::read(&item.dst).unwrap(), b"payload");
            assert!(!private.exists() && !item.src.exists());
            assert!(!partial.exists());
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn flat_completion_windows_recovers_staged_intent_without_volume_flush() {
        for (parked, ambiguous) in [(false, false), (true, false), (false, true), (true, true)] {
            let root = tempfile::tempdir().unwrap();
            let save_dir = root.path();
            let task_id = "windows-staged-intent";
            let stage_dir = super::bt_stage_dir(save_dir.to_str().unwrap(), task_id);
            std::fs::create_dir(&stage_dir).unwrap();
            crate::bt_durability::require_local_ntfs(&stage_dir).unwrap();
            let item = super::CompletionMove {
                src: stage_dir.join("file.bin"),
                dst: save_dir.join("file.bin"),
                expected_len: 7,
            };
            std::fs::write(&item.src, b"payload").unwrap();
            std::fs::write(&item.dst, b"foreign final file").unwrap();
            let mut journal: super::FlatCompletionPaths =
                serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
            let saved = std::cell::RefCell::new(Vec::new());
            let private = super::prepare_private_publication(
                &item,
                &mut journal,
                "file.bin",
                Some("file.bin".into()),
                &|journal| {
                    *saved.borrow_mut() = serde_json::to_vec(journal).unwrap();
                    Ok(())
                },
            )
            .unwrap();
            if parked {
                super::publish_flat_path(&item.src, &private, false).unwrap();
            }
            if ambiguous {
                if parked {
                    std::fs::write(&item.src, b"foreign staged file").unwrap();
                } else {
                    // Keep the original alive to prevent its ID being reused.
                    std::fs::rename(&item.src, stage_dir.join("retained.bin")).unwrap();
                    std::fs::write(&item.src, b"payload").unwrap();
                }
            }
            let db = super::Db::connect("sqlite::memory:").await.unwrap();
            let journal: super::FlatCompletionPaths =
                serde_json::from_slice(&saved.into_inner()).unwrap();
            journal.save(&db, task_id).await.unwrap();
            let key = super::FlatCompletionPaths::config_key(task_id);
            let before = db.get_config(&key).await.unwrap();
            let result =
                super::recover_flat_completion(&db, task_id, save_dir.to_str().unwrap()).await;
            assert_eq!(std::fs::read(&item.dst).unwrap(), b"foreign final file");
            if ambiguous {
                assert!(result.is_err());
                assert_eq!(db.get_config(&key).await.unwrap(), before);
                if parked {
                    assert_eq!(std::fs::read(&item.src).unwrap(), b"foreign staged file");
                    assert_eq!(std::fs::read(&private).unwrap(), b"payload");
                } else {
                    assert_eq!(std::fs::read(&item.src).unwrap(), b"payload");
                    assert_eq!(
                        std::fs::read(stage_dir.join("retained.bin")).unwrap(),
                        b"payload"
                    );
                    assert!(!private.exists());
                }
            } else {
                result.unwrap();
                let journal = super::FlatCompletionPaths::load(&db, task_id)
                    .await
                    .unwrap()
                    .unwrap();
                assert!(journal.private_publications.is_empty());
                assert!(!journal.owns_move_source("file.bin", &item.dst));
                assert_eq!(std::fs::read(&item.src).unwrap(), b"payload");
                assert!(!private.exists());
            }
        }
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn flat_completion_windows_restores_armed_cross_volume_source() {
        use std::io::{Error, ErrorKind};
        use windows_sys::Win32::Foundation::ERROR_NOT_SAME_DEVICE;

        for foreign in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let save_dir = root.path();
            let task_id = "windows-cross-volume-staged";
            let stage_dir = super::bt_stage_dir(save_dir.to_str().unwrap(), task_id);
            std::fs::create_dir(&stage_dir).unwrap();
            let item = super::CompletionMove {
                src: stage_dir.join("file.bin"),
                dst: save_dir.join("file.bin"),
                expected_len: 7,
            };
            std::fs::write(&item.src, b"payload").unwrap();
            let original = super::FlatFileStamp::read(&item.src).unwrap().unwrap();
            let mut journal: super::FlatCompletionPaths =
                serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
            let private = super::prepare_private_publication(
                &item,
                &mut journal,
                "file.bin",
                Some("file.bin".into()),
                &|_| Ok(()),
            )
            .unwrap();
            super::publish_flat_path(&item.src, &private, false).unwrap();
            journal
                .private_publications
                .get_mut("file.bin")
                .unwrap()
                .ready = super::FlatFileStamp::read(&private).unwrap();
            let db = super::Db::connect("sqlite::memory:").await.unwrap();
            journal.save(&db, task_id).await.unwrap();

            if foreign {
                std::fs::write(&item.dst, b"foreign final file").unwrap();
            } else {
                let error = journal
                    .replay_windows_publications_with_rename(save_dir, &stage_dir, |_, _, _| {
                        Err(ErrorKind::PermissionDenied.into())
                    })
                    .unwrap_err();
                assert_eq!(error.kind(), ErrorKind::PermissionDenied);
                assert_eq!(std::fs::read(&private).unwrap(), b"payload");
                assert!(!item.src.exists() && !item.dst.exists());

                // A reported cross-device error is not a decline if the
                // handle actually moved. Keep the armed record for retry.
                assert!(
                    journal
                        .replay_windows_publications_with_rename(
                            save_dir,
                            &stage_dir,
                            |file, dst, replace| {
                                crate::bt_durability::rename_open_file(file, dst, replace)?;
                                Err(Error::from_raw_os_error(ERROR_NOT_SAME_DEVICE as i32))
                            },
                        )
                        .is_err()
                );
                assert!(journal.private_publications["file.bin"].ready.is_some());
                assert_eq!(std::fs::read(&item.dst).unwrap(), b"payload");
                assert!(!private.exists() && !item.src.exists());
                super::publish_flat_path(&item.dst, &private, false).unwrap();
            }

            let attempted = std::cell::Cell::new(false);
            journal
                .replay_windows_publications_with_rename(save_dir, &stage_dir, |_, dst, replace| {
                    assert_eq!(dst, item.dst.as_path());
                    assert!(!replace);
                    attempted.set(true);
                    Err(Error::from_raw_os_error(ERROR_NOT_SAME_DEVICE as i32))
                })
                .unwrap();
            assert_eq!(attempted.get(), !foreign);
            assert!(journal.private_publications.is_empty());
            assert!(!journal.owns_move_source("file.bin", &item.dst));
            assert!(!private.exists());
            assert_eq!(std::fs::read(&item.src).unwrap(), b"payload");
            assert_eq!(
                super::FlatFileStamp::read(&item.src)
                    .unwrap()
                    .unwrap()
                    .identity,
                original.identity
            );

            // Recover the still-armed on-disk record as if the process died
            // after the write-through restore but before saving the clear.
            super::recover_flat_completion(&db, task_id, save_dir.to_str().unwrap())
                .await
                .unwrap();
            let mut reloaded = super::FlatCompletionPaths::load(&db, task_id)
                .await
                .unwrap()
                .unwrap();
            assert!(reloaded.private_publications.is_empty());
            assert!(!reloaded.owns_move_source("file.bin", &item.dst));
            if foreign {
                assert_eq!(std::fs::read(&item.dst).unwrap(), b"foreign final file");
            } else {
                assert!(!item.dst.exists());
                super::copy_flat_completion_item(&item, &mut reloaded, "file.bin", false, &|_| {
                    Ok(())
                })
                .unwrap();
                reloaded.record_published(&item).unwrap();
                assert!(reloaded.owns_move_source("file.bin", &item.dst));
                assert_eq!(std::fs::read(&item.dst).unwrap(), b"payload");
            }
        }
    }

    #[test]
    fn flat_stage_purge_retries_after_anchor_unlink_and_rejects_replacement() {
        use super::{FlatCompletionPaths, FlatDeletionDisposition, FlatFileStamp, FlatMoveDir};

        for (replace_stage, delete_files) in
            [(false, false), (true, false), (false, true), (true, true)]
        {
            let root = tempfile::tempdir().unwrap();
            let save_dir = root.path();
            let stage_dir = save_dir.join("stage");
            std::fs::create_dir_all(stage_dir.join("nested")).unwrap();
            std::fs::write(stage_dir.join("nested/torrent"), b"staged").unwrap();
            let storage =
                super::FlatPublicationStorage::register(save_dir, &stage_dir, true).unwrap();
            let (anchor, token) = storage.deletion_anchor(&stage_dir).unwrap();
            let mut paths: FlatCompletionPaths =
                serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
            paths.direct_storage = Some(storage);
            let public = save_dir.join("public.bin");
            std::fs::write(&public, b"public").unwrap();
            paths.published_files.insert(
                "public.bin".into(),
                FlatFileStamp::read(&public).unwrap().unwrap(),
            );
            let disposition = || {
                if delete_files {
                    FlatDeletionDisposition::Files(["public.bin".into()].into())
                } else {
                    FlatDeletionDisposition::KeepOutputs
                }
            };
            let mut receipt = String::new();
            let result = paths.delete_flat_files(save_dir, &stage_dir, disposition(), |paths| {
                if paths.stage_purge.is_none() {
                    return Ok(());
                }
                // Exercise the legacy no-anchor retry on both platforms.
                let mut legacy: FlatCompletionPaths =
                    serde_json::from_str(&paths.encode().unwrap()).unwrap();
                legacy.stage_purge.as_mut().unwrap().retirement = None;
                receipt = legacy.encode().unwrap();
                assert_eq!(super::read_flat_storage_anchor(&anchor)?, Some(token));
                assert!(!stage_dir.join("nested").exists());
                Err(std::io::ErrorKind::Interrupted.into())
            });
            assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::Interrupted);
            std::fs::remove_file(&anchor).unwrap();

            let mut retry: FlatCompletionPaths = serde_json::from_str(&receipt).unwrap();
            if replace_stage {
                // Keep the original object alive to force a distinct identity.
                std::fs::rename(&stage_dir, save_dir.join("detached")).unwrap();
                std::fs::create_dir(&stage_dir).unwrap();
                let foreign = stage_dir.join("foreign.bin");
                std::fs::write(&foreign, b"unrelated").unwrap();
                assert!(
                    serde_json::from_str::<FlatCompletionPaths>(&receipt)
                        .unwrap()
                        .delete_flat_files(save_dir, &stage_dir, disposition(), |_| unreachable!())
                        .is_err()
                );
                // Even an exact recycled identity cannot authorize deleting
                // any files now that the original anchor has been removed.
                retry.stage_purge.as_mut().unwrap().directory =
                    FlatMoveDir::read(&stage_dir).unwrap();
                assert!(
                    retry
                        .delete_flat_files(save_dir, &stage_dir, disposition(), |_| Ok(()))
                        .is_err()
                );
                assert_eq!(std::fs::read(&foreign).unwrap(), b"unrelated");
            } else {
                retry
                    .delete_flat_files(save_dir, &stage_dir, disposition(), |_| Ok(()))
                    .unwrap();
                assert!(!stage_dir.exists());
            }
            assert_eq!(public.exists(), !delete_files);
        }
    }

    #[test]
    fn flat_delete_purges_unarmed_stage_without_claiming_public_name() {
        use super::{FlatCompletionPaths, FlatDeletionDisposition, FlatPrivatePublication};

        for (parked, delete_files) in [(false, false), (true, false), (false, true), (true, true)] {
            let root = tempfile::tempdir().unwrap();
            let save_dir = root.path();
            let stage_dir = save_dir.join("stage");
            std::fs::create_dir(&stage_dir).unwrap();
            let storage =
                super::FlatPublicationStorage::register(save_dir, &stage_dir, true).unwrap();
            // FAT/exFAT saves this unarmed state before moving the directory
            // entry and before it can record the post-rename identity.
            let pending = FlatPrivatePublication {
                token: *uuid::Uuid::new_v4().as_bytes(),
                source: Some("staged.bin".into()),
                staged: None,
                ready: None,
                deletion_disarmed: false,
                digest: None,
                storage: Some(storage),
            };
            let staged = if parked {
                pending.path(save_dir, &stage_dir)
            } else {
                stage_dir.join("staged.bin")
            };
            std::fs::write(staged, b"payload").unwrap();
            let public = save_dir.join("public.bin");
            std::fs::write(&public, b"payload").unwrap();
            let mut paths: FlatCompletionPaths =
                serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
            paths
                .private_publications
                .insert("public.bin".into(), pending);
            let disposition = if delete_files {
                FlatDeletionDisposition::Files(["public.bin".into()].into())
            } else {
                FlatDeletionDisposition::KeepOutputs
            };
            paths
                .delete_flat_files(save_dir, &stage_dir, disposition, |_| Ok(()))
                .unwrap();
            assert!(!stage_dir.exists());
            assert_eq!(std::fs::read(&public).unwrap(), b"payload");
        }
    }

    #[cfg(unix)]
    fn delete_files_with_modeled_rename(
        paths: super::FlatCompletionPaths,
        save_dir: &std::path::Path,
        stage_dir: &std::path::Path,
        modeled_fat: bool,
        save: impl FnMut(&super::FlatCompletionPaths) -> std::io::Result<()>,
    ) -> std::io::Result<()> {
        let previous = super::MODEL_FAT_DELETION.replace(modeled_fat);
        let result = paths.delete_flat_files(
            save_dir,
            stage_dir,
            super::FlatDeletionDisposition::Files(["public.bin".into()].into()),
            save,
        );
        super::MODEL_FAT_DELETION.set(previous);
        result
    }

    #[cfg(unix)]
    #[test]
    fn flat_delete_files_proves_consumed_fat_publications_only_on_known_storage() {
        use super::{FlatCompletionPaths, FlatFileStamp, FlatPrivatePublication};

        for (staged, modeled_fat, proof) in [
            (true, true, "valid"),
            (false, true, "valid"),
            (false, false, "valid"),
            (false, true, "missing digest"),
            (false, true, "wrong digest"),
            (false, true, "changed metadata"),
            (true, true, "replaced storage"),
        ] {
            let root = tempfile::tempdir().unwrap();
            let save_dir = root.path();
            let stage_dir = save_dir.join("stage");
            std::fs::create_dir(&stage_dir).unwrap();
            let storage =
                super::FlatPublicationStorage::register(save_dir, &stage_dir, staged).unwrap();
            let public = save_dir.join("public.bin");
            std::fs::write(&public, b"payload").unwrap();
            let mut ready = FlatFileStamp::read(&public).unwrap().unwrap();
            let digest = match proof {
                "missing digest" => None,
                "wrong digest" => Some("not the recorded digest".into()),
                _ => Some(super::flat_move_digest(&public, &ready).unwrap()),
            };
            // Only the journaled, pre-rename ID differs from the real ID.
            ready.identity.1 ^= 1;
            if proof == "changed metadata" {
                ready.len += 1;
            }
            if proof == "replaced storage" {
                std::fs::remove_file(save_dir.join(super::FLAT_STORAGE_ANCHOR)).unwrap();
            }
            let mut paths: FlatCompletionPaths =
                serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
            paths.private_publications.insert(
                "public.bin".into(),
                FlatPrivatePublication {
                    token: *uuid::Uuid::new_v4().as_bytes(),
                    source: staged.then(|| "original.bin".into()),
                    staged: None,
                    ready: Some(ready),
                    deletion_disarmed: false,
                    digest,
                    storage: Some(storage),
                },
            );
            let result =
                delete_files_with_modeled_rename(paths, save_dir, &stage_dir, modeled_fat, |_| {
                    Ok(())
                });
            if modeled_fat && proof == "valid" {
                result.unwrap();
                assert!(!public.exists() && !stage_dir.exists());
            } else if !modeled_fat && proof == "valid" {
                result.unwrap();
                assert_eq!(std::fs::read(&public).unwrap(), b"payload");
                assert!(!stage_dir.exists());
            } else {
                let expected = if proof == "replaced storage" {
                    std::io::ErrorKind::NotFound
                } else {
                    std::io::ErrorKind::InvalidData
                };
                assert_eq!(
                    result.unwrap_err().kind(),
                    expected,
                    "{proof}, FAT={modeled_fat}"
                );
                assert_eq!(std::fs::read(&public).unwrap(), b"payload");
                assert!(stage_dir.is_dir());
            }
        }
    }

    #[cfg(unix)]
    #[test]
    fn flat_delete_files_preserves_foreign_output_after_disarming_live_fat_bindings() {
        use super::{FlatCompletionPaths, FlatFileStamp, FlatPrivatePublication};

        for binding in [
            "parked",
            "original",
            "ready copy",
            "copying",
            "unarmed copy",
        ] {
            let root = tempfile::tempdir().unwrap();
            let save_dir = root.path();
            let stage_dir = save_dir.join("stage");
            std::fs::create_dir(&stage_dir).unwrap();
            let storage =
                super::FlatPublicationStorage::register(save_dir, &stage_dir, true).unwrap();
            let public = save_dir.join("public.bin");
            std::fs::write(&public, b"foreign").unwrap();
            let mut pending = FlatPrivatePublication {
                token: *uuid::Uuid::new_v4().as_bytes(),
                source: matches!(binding, "parked" | "original").then(|| "original.bin".into()),
                staged: None,
                ready: None,
                deletion_disarmed: false,
                digest: None,
                storage: Some(storage),
            };
            let private = pending.path(save_dir, &stage_dir);
            let live = match binding {
                "original" => stage_dir.join("original.bin"),
                "copying" => private.with_extension("copying"),
                _ => private,
            };
            std::fs::write(&live, b"payload").unwrap();
            if binding == "copying" {
                // Model a matching foreign collision while the scratch copy
                // is still at its initial name.
                let mut ready = FlatFileStamp::read(&public).unwrap().unwrap();
                pending.digest = Some(super::flat_move_digest(&public, &ready).unwrap());
                ready.identity.1 ^= 1;
                pending.ready = Some(ready);
            } else if binding != "unarmed copy" {
                let ready = FlatFileStamp::read(&live).unwrap().unwrap();
                pending.digest = Some(super::flat_move_digest(&live, &ready).unwrap());
                pending.ready = Some(ready);
            }
            let mut paths: FlatCompletionPaths =
                serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
            paths
                .private_publications
                .insert("public.bin".into(), pending);

            let mut receipt = None;
            delete_files_with_modeled_rename(paths, save_dir, &stage_dir, true, |paths| {
                if receipt.is_none() {
                    if binding != "unarmed copy" {
                        assert!(
                            live.exists(),
                            "{binding} was retired before saving its receipt"
                        );
                    }
                    receipt = Some(paths.encode().unwrap());
                }
                Ok(())
            })
            .unwrap();
            assert_eq!(std::fs::read(&public).unwrap(), b"foreign");
            if binding == "copying" {
                // Only Windows uses and purges the initial `.copying` name.
                std::fs::remove_file(&live).unwrap();
            }
            assert!(!live.exists());
            let retry = serde_json::from_str(&receipt.unwrap()).unwrap();
            delete_files_with_modeled_rename(retry, save_dir, &stage_dir, true, |_| Ok(()))
                .unwrap();
            assert_eq!(std::fs::read(&public).unwrap(), b"foreign");
            assert!(!stage_dir.exists());
        }
    }

    #[tokio::test]
    async fn flat_stage_purge_keeps_anchor_when_durable_receipt_fails() {
        use super::{FlatCompletionPaths, FlatDeletionDisposition, FlatPublicationStorage};

        let root = tempfile::tempdir().unwrap();
        let save_dir = root.path().to_str().unwrap();
        let task_id = "purge-receipt";
        let stage = super::bt_stage_dir(save_dir, task_id);
        std::fs::create_dir(&stage).unwrap();
        std::fs::write(stage.join("partial"), b"unneeded torrent data").unwrap();
        let storage = FlatPublicationStorage::register(root.path(), &stage, true).unwrap();
        let (anchor, token) = storage.deletion_anchor(&stage).unwrap();
        let mut paths: FlatCompletionPaths =
            serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
        paths.direct_storage = Some(storage);
        let db = super::Db::connect("sqlite::memory:").await.unwrap();
        paths.save(&db, task_id).await.unwrap();
        sqlx::query(
            "CREATE TRIGGER reject_purge_receipt BEFORE UPDATE ON config \
             BEGIN SELECT RAISE(ABORT, 'purge receipt write failed'); END",
        )
        .execute(db.pool())
        .await
        .unwrap();

        let error = paths
            .cleanup_for_deletion(&db, task_id, save_dir, FlatDeletionDisposition::KeepOutputs)
            .await
            .unwrap_err();
        assert!(error.to_string().contains("purge receipt write failed"));
        assert_eq!(
            super::read_flat_storage_anchor(&anchor).unwrap(),
            Some(token)
        );
        let retry = FlatCompletionPaths::load(&db, task_id)
            .await
            .unwrap()
            .unwrap();
        assert!(retry.stage_purge.is_none());
        let synchronous: i64 = sqlx::query_scalar("PRAGMA synchronous")
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(synchronous, 1, "a failed receipt must restore NORMAL");
        sqlx::query("DROP TRIGGER reject_purge_receipt")
            .execute(db.pool())
            .await
            .unwrap();

        retry
            .cleanup_for_deletion(&db, task_id, save_dir, FlatDeletionDisposition::KeepOutputs)
            .await
            .unwrap();
        assert!(!stage.exists());
        assert!(
            FlatCompletionPaths::load(&db, task_id)
                .await
                .unwrap()
                .unwrap()
                .stage_purge
                .is_some()
        );
    }

    #[test]
    fn flat_stage_purge_refreshes_receipt_from_anchor_after_remount() {
        use super::{
            FlatCompletionPaths, FlatDeletionDisposition, FlatMoveDir, FlatPublicationStorage,
        };

        let root = tempfile::tempdir().unwrap();
        let save = root.path();
        let stage = save.join("stage");
        std::fs::create_dir(&stage).unwrap();
        let mut paths: FlatCompletionPaths =
            serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
        let storage = FlatPublicationStorage::register(save, &stage, true).unwrap();
        let (anchor, token) = storage.deletion_anchor(&stage).unwrap();
        paths.direct_storage = Some(storage);

        let mut receipt = String::new();
        let result = paths.delete_flat_files(
            save,
            &stage,
            FlatDeletionDisposition::KeepOutputs,
            |paths| {
                receipt = paths.encode().unwrap();
                Err(std::io::ErrorKind::Interrupted.into())
            },
        );
        assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::Interrupted);
        let mut retry: FlatCompletionPaths = serde_json::from_str(&receipt).unwrap();
        let storage = retry.direct_storage.as_mut().unwrap();
        storage.save.identity.0 ^= 1;
        storage.stage.as_mut().unwrap().identity.0 ^= 1;
        let previous = retry.stage_purge.as_mut().unwrap();
        // Legacy receipts can refresh from the live anchor after a remount.
        previous.retirement = None;
        previous.directory.identity.0 ^= 1;
        let directory = FlatMoveDir::read(&stage).unwrap();

        retry
            .delete_flat_files(
                save,
                &stage,
                FlatDeletionDisposition::KeepOutputs,
                |paths| {
                    let current = paths.stage_purge.as_ref().unwrap();
                    assert!(current.directory == directory);
                    if current
                        .retirement
                        .as_ref()
                        .is_some_and(|state| state.settled)
                    {
                        assert!(super::flat_path_missing(&stage)?);
                    } else {
                        assert_eq!(super::read_flat_storage_anchor(&anchor)?, Some(token));
                    }
                    Ok(())
                },
            )
            .unwrap();
        assert!(!stage.exists());
    }

    #[cfg(unix)]
    #[test]
    fn flat_stage_purge_replays_cross_volume_link_without_following_target() {
        use super::{FlatCompletionPaths, FlatDeletionDisposition, FlatPublicationStorage};

        let root = tempfile::tempdir().unwrap();
        let save = root.path();
        let stage = save.join("stage");
        let target = save.join("target");
        std::fs::create_dir(&target).unwrap();
        std::fs::write(target.join("payload"), b"keep target").unwrap();
        std::os::unix::fs::symlink(&target, &stage).unwrap();
        let mut storage = FlatPublicationStorage::register(save, &stage, true).unwrap();
        // Model a mount on another device without requiring a second disk.
        storage.stage.as_mut().unwrap().identity.0 ^= 1;
        let (anchor, token) = storage.deletion_anchor(&stage).unwrap();
        let mut paths: FlatCompletionPaths =
            serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
        paths.direct_storage = Some(storage);

        let mut receipt = String::new();
        paths
            .delete_flat_files(
                save,
                &stage,
                FlatDeletionDisposition::KeepOutputs,
                |paths| {
                    assert_eq!(super::read_flat_storage_anchor(&anchor)?, Some(token));
                    let mut simulated: FlatCompletionPaths =
                        serde_json::from_str(&paths.encode().unwrap()).unwrap();
                    simulated.stage_purge.as_mut().unwrap().same_save_volume = false;
                    receipt = simulated.encode().unwrap();
                    Ok(())
                },
            )
            .unwrap();
        assert!(!stage.exists());
        assert_eq!(
            std::fs::read(target.join("payload")).unwrap(),
            b"keep target"
        );
        let replacement = save.join("unrelated");
        std::fs::create_dir(&replacement).unwrap();
        std::os::unix::fs::symlink(&replacement, &stage).unwrap();
        let retry = || serde_json::from_str::<FlatCompletionPaths>(&receipt).unwrap();
        assert!(
            retry()
                .delete_flat_files(save, &stage, FlatDeletionDisposition::KeepOutputs, |_| {
                    unreachable!()
                })
                .is_err()
        );
        assert_eq!(std::fs::read_link(&stage).unwrap(), replacement);
        std::fs::remove_file(&stage).unwrap();
        retry()
            .delete_flat_files(
                save,
                &stage,
                FlatDeletionDisposition::KeepOutputs,
                |_| unreachable!(),
            )
            .unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn flat_stage_purge_requires_parent_barrier_after_unlink_and_on_absent_replay() {
        use super::{FlatCompletionPaths, FlatPublicationStorage, FlatStagePurge};
        use std::{fs, io::ErrorKind};

        for link in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let save_dir = root.path();
            let stage = save_dir.join("stage");
            if link {
                let target = save_dir.join("target");
                fs::create_dir(&target).unwrap();
                fs::write(target.join("unrelated"), b"keep").unwrap();
                std::os::unix::fs::symlink(&target, &stage).unwrap();
            } else {
                fs::create_dir(&stage).unwrap();
            }
            let storage = FlatPublicationStorage::register(save_dir, &stage, true).unwrap();
            let anchor = storage.deletion_anchor(&stage).unwrap();
            let mut paths: FlatCompletionPaths =
                serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
            paths.direct_storage = Some(storage);
            let mut receipt = String::new();
            let cleanup = FlatStagePurge::inspect(None, save_dir, &stage, Some(&anchor)).unwrap();
            let unlink = paths.finish_stage_unlink(
                cleanup,
                save_dir,
                &stage,
                Some(&anchor),
                |paths| {
                    assert!(!super::flat_path_missing(&stage)?);
                    receipt = paths.encode().unwrap();
                    Ok(())
                },
                || {
                    assert!(super::flat_path_missing(&stage)?);
                    Err(ErrorKind::Interrupted.into())
                },
            );
            assert_eq!(unlink.unwrap_err().kind(), ErrorKind::Interrupted);

            let mut retry: FlatCompletionPaths = serde_json::from_str(&receipt).unwrap();
            for fail in [true, false] {
                let cleanup = FlatStagePurge::inspect(
                    retry.stage_purge.as_ref(),
                    save_dir,
                    &stage,
                    Some(&anchor),
                )
                .unwrap();
                let replay = retry.finish_stage_unlink(
                    cleanup,
                    save_dir,
                    &stage,
                    Some(&anchor),
                    |_| unreachable!(),
                    || {
                        assert!(super::flat_path_missing(&stage)?);
                        if fail {
                            Err(ErrorKind::Interrupted.into())
                        } else {
                            crate::bt_durability::sync_dir(save_dir)
                        }
                    },
                );
                if fail {
                    assert_eq!(replay.unwrap_err().kind(), ErrorKind::Interrupted);
                } else {
                    replay.unwrap();
                }
            }
            if link {
                assert_eq!(
                    fs::read(save_dir.join("target/unrelated")).unwrap(),
                    b"keep"
                );
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn flat_stage_ntfs_replays_pending_rename_without_purging_tombstone_contents() {
        use super::{
            FlatCompletionPaths, FlatDeletionDisposition::KeepOutputs, FlatPublicationStorage,
        };
        use std::{fs, io::ErrorKind};

        let root = tempfile::tempdir().unwrap();
        let save_dir = root.path();
        let stage = save_dir.join("stage");
        fs::create_dir(&stage).unwrap();
        fs::write(stage.join("content"), b"discard").unwrap();
        let storage = FlatPublicationStorage::register(save_dir, &stage, true).unwrap();
        let (anchor, token) = storage.deletion_anchor(&stage).unwrap();
        let mut paths: FlatCompletionPaths =
            serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
        paths.direct_storage = Some(storage);
        let mut pending = String::new();
        let mut tomb = std::path::PathBuf::new();
        let result = paths.delete_flat_files(save_dir, &stage, KeepOutputs, |paths| {
            let purge = paths.stage_purge.as_ref().unwrap();
            if purge.retirement.as_ref().unwrap().settled {
                assert!(super::flat_path_missing(&stage)?);
                assert_eq!(
                    super::read_flat_storage_anchor(&tomb.join(anchor.file_name().unwrap()))?,
                    Some(token)
                );
                return Err(ErrorKind::Interrupted.into());
            }
            tomb = purge.tombstone(save_dir);
            assert!(super::flat_path_missing(&tomb)?);
            assert!(super::flat_path_missing(&stage.join("content"))?);
            assert_eq!(super::read_flat_storage_anchor(&anchor)?, Some(token));
            pending = paths.encode().unwrap();
            Ok(())
        });
        assert_eq!(result.unwrap_err().kind(), ErrorKind::Interrupted);

        let foreign = tomb.join("unrelated");
        fs::write(&foreign, b"keep").unwrap();
        let mut retry: FlatCompletionPaths = serde_json::from_str(&pending).unwrap();
        // Replaying the armed retirement needs neither the original spelling
        // of the anchor nor any of the publication storage records.
        retry.direct_storage = None;
        let mut settled = String::new();
        retry
            .delete_flat_files(save_dir, &stage, KeepOutputs, |paths| {
                assert!(super::flat_path_missing(&stage)?);
                assert_eq!(fs::read(&foreign)?, b"keep");
                assert!(
                    paths
                        .stage_purge
                        .as_ref()
                        .unwrap()
                        .retirement
                        .as_ref()
                        .unwrap()
                        .settled
                );
                settled = paths.encode().unwrap();
                Ok(())
            })
            .unwrap();
        assert_eq!(fs::read(&foreign).unwrap(), b"keep");

        fs::remove_file(&foreign).unwrap();
        let replay = || serde_json::from_str::<FlatCompletionPaths>(&settled).unwrap();
        replay()
            .delete_flat_files(save_dir, &stage, KeepOutputs, |_| unreachable!())
            .unwrap();
        assert!(super::flat_path_missing(&tomb).unwrap());
        replay()
            .delete_flat_files(save_dir, &stage, KeepOutputs, |_| unreachable!())
            .unwrap();
        fs::create_dir(&tomb).unwrap();
        fs::write(&foreign, b"replacement").unwrap();
        replay()
            .delete_flat_files(save_dir, &stage, KeepOutputs, |_| unreachable!())
            .unwrap();
        assert_eq!(fs::read(&foreign).unwrap(), b"replacement");
    }

    #[cfg(windows)]
    #[test]
    fn flat_stage_ntfs_keeps_original_on_tombstone_collision() {
        use super::{FlatCompletionPaths, FlatDeletionDisposition::KeepOutputs};
        use std::fs;

        let root = tempfile::tempdir().unwrap();
        let save_dir = root.path();
        let stage = save_dir.join("stage");
        fs::create_dir(&stage).unwrap();
        let paths: FlatCompletionPaths =
            serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
        let mut pending = String::new();
        let mut tomb = std::path::PathBuf::new();
        let result = paths.delete_flat_files(save_dir, &stage, KeepOutputs, |paths| {
            let purge = paths.stage_purge.as_ref().unwrap();
            assert!(!purge.retirement.as_ref().unwrap().settled);
            pending = paths.encode().unwrap();
            tomb = purge.tombstone(save_dir);
            fs::create_dir(&tomb)?;
            fs::write(tomb.join("unrelated"), b"keep")
        });
        assert!(result.is_err());
        assert!(stage.is_dir());
        assert_eq!(fs::read(tomb.join("unrelated")).unwrap(), b"keep");

        let other = save_dir.join("foreign-tombstone");
        fs::rename(&tomb, &other).unwrap();
        let saved_stage = save_dir.join("original-held");
        fs::rename(&stage, &saved_stage).unwrap();
        let retry = || serde_json::from_str::<FlatCompletionPaths>(&pending).unwrap();
        assert!(
            retry()
                .delete_flat_files(save_dir, &stage, KeepOutputs, |_| unreachable!())
                .is_err()
        );
        fs::rename(&saved_stage, &stage).unwrap();
        retry()
            .delete_flat_files(save_dir, &stage, KeepOutputs, |_| Ok(()))
            .unwrap();
        assert!(super::flat_path_missing(&stage).unwrap());
        assert!(super::flat_path_missing(&tomb).unwrap());
        assert_eq!(fs::read(other.join("unrelated")).unwrap(), b"keep");
    }

    #[cfg(windows)]
    #[test]
    fn flat_stage_ntfs_replay_binds_the_link_not_its_target() {
        use super::{
            FlatCompletionPaths, FlatDeletionDisposition::KeepOutputs, FlatPublicationStorage,
        };
        use std::{fs, io::ErrorKind, os::windows::fs::symlink_dir};
        use windows_sys::Win32::Foundation::ERROR_PRIVILEGE_NOT_HELD;

        let root = tempfile::tempdir().unwrap();
        let save_dir = root.path();
        let stage = save_dir.join("stage");
        let target = save_dir.join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join("payload"), b"keep").unwrap();
        match symlink_dir(&target, &stage) {
            Ok(()) => {}
            Err(error) if error.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD as i32) => return,
            Err(error) => panic!("creating stage link: {error}"),
        }
        let mut paths: FlatCompletionPaths =
            serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
        paths.direct_storage =
            Some(FlatPublicationStorage::register(save_dir, &stage, true).unwrap());
        let mut tomb = std::path::PathBuf::new();
        let mut pending = String::new();
        let result = paths.delete_flat_files(save_dir, &stage, KeepOutputs, |paths| {
            let purge = paths.stage_purge.as_ref().unwrap();
            if purge.retirement.as_ref().unwrap().settled {
                return Err(ErrorKind::Interrupted.into());
            }
            pending = paths.encode().unwrap();
            tomb = purge.tombstone(save_dir);
            Ok(())
        });
        assert_eq!(result.unwrap_err().kind(), ErrorKind::Interrupted);
        assert!(super::flat_path_missing(&stage).unwrap());
        assert!(fs::symlink_metadata(&tomb).unwrap().is_symlink());

        let original = save_dir.join("held-link");
        fs::rename(&tomb, &original).unwrap();
        symlink_dir(&target, &tomb).unwrap();
        let replay = || serde_json::from_str::<FlatCompletionPaths>(&pending).unwrap();
        assert!(
            replay()
                .delete_flat_files(save_dir, &stage, KeepOutputs, |_| unreachable!())
                .is_err()
        );
        assert!(fs::symlink_metadata(&tomb).unwrap().is_symlink());
        assert!(super::flat_path_missing(&stage).unwrap());
        fs::remove_dir(&tomb).unwrap();
        fs::rename(&original, &tomb).unwrap();
        replay()
            .delete_flat_files(save_dir, &stage, KeepOutputs, |_| Ok(()))
            .unwrap();
        assert!(super::flat_path_missing(&tomb).unwrap());
        assert!(super::flat_path_missing(&stage).unwrap());
        assert_eq!(fs::read(target.join("payload")).unwrap(), b"keep");
    }

    #[tokio::test]
    async fn flat_publication_waits_for_original_save_storage() {
        let root = tempfile::tempdir().unwrap();
        let save_dir = root.path().join("save");
        let task_id = "offline-flat-publication";
        let stage_dir = super::bt_stage_dir(save_dir.to_str().unwrap(), task_id);
        std::fs::create_dir_all(&stage_dir).unwrap();
        let item = |name: &str| super::CompletionMove {
            src: stage_dir.join(name),
            dst: save_dir.join(name),
            expected_len: 0,
        };
        let staged = item("staged.bin");
        let copied = item("copied.bin");
        let mut journal: super::FlatCompletionPaths =
            serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
        std::fs::write(&staged.src, b"").unwrap();
        let parked = super::prepare_private_publication(
            &staged,
            &mut journal,
            "staged.bin",
            Some("staged.bin".to_owned()),
            &|_| Ok(()),
        )
        .unwrap();
        std::fs::rename(&staged.src, &parked).unwrap();
        assert!(super::stage_dir_has_real_data(&stage_dir));
        let scratch =
            super::prepare_private_publication(&copied, &mut journal, "copied.bin", None, &|_| {
                Ok(())
            })
            .unwrap();
        std::fs::write(&scratch, b"partial").unwrap();
        journal
            .private_publications
            .get_mut("copied.bin")
            .unwrap()
            .ready = super::FlatFileStamp::read(&scratch).unwrap();
        for pending in journal.private_publications.values_mut() {
            let storage = pending.storage.as_mut().unwrap();
            change_flat_identity(&mut storage.save.identity);
            if let Some(stage) = &mut storage.stage {
                change_flat_identity(&mut stage.identity);
            }
        }
        let db = super::Db::connect("sqlite::memory:").await.unwrap();
        journal.save(&db, task_id).await.unwrap();
        let key = super::FlatCompletionPaths::config_key(task_id);
        let durable = db.get_config(&key).await.unwrap();

        let detached = root.path().join("unmounted");
        std::fs::rename(&save_dir, &detached).unwrap();
        for placeholder in [false, true] {
            if placeholder {
                std::fs::create_dir_all(&stage_dir).unwrap();
                std::fs::write(&parked, b"foreign staged file").unwrap();
                std::fs::write(&scratch, b"foreign copy").unwrap();
                super::FlatPublicationStorage::register(&save_dir, &stage_dir, true).unwrap();
            }
            assert!(
                super::recover_flat_completion(&db, task_id, save_dir.to_str().unwrap())
                    .await
                    .is_err()
            );
            assert_eq!(db.get_config(&key).await.unwrap(), durable);
            assert!(!staged.src.exists());
        }
        assert_eq!(std::fs::read(&parked).unwrap(), b"foreign staged file");
        assert_eq!(std::fs::read(&scratch).unwrap(), b"foreign copy");
        std::fs::remove_dir_all(&save_dir).unwrap();
        std::fs::rename(&detached, &save_dir).unwrap();

        super::recover_flat_completion(&db, task_id, save_dir.to_str().unwrap())
            .await
            .unwrap();
        assert_eq!(std::fs::read(&staged.src).unwrap(), b"");
        assert!(!parked.exists() && !scratch.exists());
        assert!(
            super::FlatCompletionPaths::load(&db, task_id)
                .await
                .unwrap()
                .unwrap()
                .private_publications
                .is_empty()
        );
    }

    struct FlatMoveFixture {
        _root: tempfile::TempDir,
        from: PathBuf,
        to: PathBuf,
        names: Vec<String>,
        journal: super::FlatCompletionPaths,
    }

    impl FlatMoveFixture {
        fn new(names: &[&str]) -> Self {
            let root = tempfile::tempdir().unwrap();
            let from = root.path().join("from");
            let to = root.path().join("to");
            std::fs::create_dir(&from).unwrap();
            std::fs::create_dir(&to).unwrap();
            let mut journal: super::FlatCompletionPaths =
                serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
            for name in names {
                let path = from.join(name);
                std::fs::write(&path, name.as_bytes()).unwrap();
                journal.published_files.insert(
                    (*name).to_owned(),
                    super::FlatFileStamp::read(&path).unwrap().unwrap(),
                );
            }
            Self {
                _root: root,
                from,
                to,
                names: names.iter().map(|name| (*name).to_owned()).collect(),
                journal,
            }
        }

        fn uses_local_ntfs(&self) -> bool {
            #[cfg(windows)]
            {
                crate::bt_durability::require_local_ntfs(&self.to).is_ok()
            }
            #[cfg(not(windows))]
            {
                false
            }
        }

        fn run(
            &mut self,
            resume: bool,
            save: &dyn Fn(&super::FlatCompletionPaths) -> std::io::Result<()>,
        ) -> Result<usize, crate::bt_move::MoveError> {
            crate::bt_move::move_entries_with_flat_journal(
                &self.from,
                &self.to,
                &self.names,
                resume,
                None,
                Some(crate::bt_move::FlatMove {
                    paths: &mut self.journal,
                    stage: &self.from.join(".stage"),
                    save,
                    force_copy: true,
                }),
            )
        }
    }

    fn change_flat_identity(identity: &mut (u64, u64)) {
        // exFAT can change the volume and file IDs across a remount.
        identity.0 ^= 1;
        identity.1 ^= 1;
    }

    fn change_flat_directory_identities(directories: &mut super::FlatMoveDirs) {
        change_flat_identity(&mut directories.source.identity);
        change_flat_identity(&mut directories.destination.identity);
    }

    #[cfg(windows)]
    #[test]
    fn flat_move_windows_reasserts_publication_and_retirement_before_settlement() {
        for (copied, interrupt_reassertion) in [(false, false), (false, true), (true, false)] {
            let mut fixture = FlatMoveFixture::new(&["a.bin"]);
            let from = fixture.from.as_path();
            let to = fixture.to.as_path();
            let src = from.join("a.bin");
            let dst = to.join("a.bin");
            let durable = std::cell::RefCell::new(Vec::new());
            let expected = "interrupted before saving settlement";
            let error = fixture
                .journal
                .relocate(
                    "a.bin",
                    from,
                    to,
                    false,
                    &|journal| {
                        let pending = journal.relocation.as_ref().unwrap();
                        if matches!(
                            pending.proof.as_ref().map(|proof| &proof.phase),
                            Some(super::FlatMovePhase::Settled { published: true }),
                        ) {
                            return Err(std::io::Error::other(expected));
                        }
                        *durable.borrow_mut() = serde_json::to_vec(journal).unwrap();
                        Ok(())
                    },
                    copied,
                )
                .unwrap_err();
            assert_eq!(error.to_string(), expected);
            assert!(!src.exists());
            assert_eq!(std::fs::read(&dst).unwrap(), b"a.bin");

            fixture.journal = serde_json::from_slice(&durable.into_inner()).unwrap();
            let pending = fixture.journal.relocation.as_ref().unwrap();
            let tombstone = pending.source_tombstone(from).unwrap();
            if interrupt_reassertion {
                let private = pending.private.as_ref().unwrap().path(to, from);
                super::publish_flat_path(&dst, &private, false).unwrap();
            } else if copied {
                assert_eq!(std::fs::read(&tombstone).unwrap(), b"a.bin");
            }
            assert!(
                fixture
                    .journal
                    .recover_relocation_with_sync(from, to, &|_| Ok(()), |_| {
                        panic!("ordinary local NTFS replay must not need a volume flush")
                    })
                    .unwrap()
            );
            assert_eq!(std::fs::read(&dst).unwrap(), b"a.bin");
            assert!(!src.exists() && !tombstone.exists());
        }
    }

    #[cfg(windows)]
    #[test]
    fn flat_move_windows_unpublished_scratch_does_not_require_volume_access() {
        for bytes in [None, Some(&b"a"[..]), Some(&b"a.bin"[..])] {
            let mut fixture = FlatMoveFixture::new(&["a.bin"]);
            let from = fixture.from.as_path();
            let to = fixture.to.as_path();
            let saved = std::cell::RefCell::new(None);
            let interrupted = fixture.journal.relocate(
                "a.bin",
                from,
                to,
                false,
                &|journal| {
                    if let Some(pending) = &journal.relocation
                        && pending.private.as_ref().is_some_and(|p| p.ready.is_none())
                    {
                        *saved.borrow_mut() = Some(serde_json::to_vec(journal).unwrap());
                        return Err(std::io::Error::other("before scratch copy"));
                    }
                    Ok(())
                },
                true,
            );
            assert!(interrupted.is_err());
            fixture.journal = serde_json::from_slice(&saved.into_inner().unwrap()).unwrap();
            let private = fixture
                .journal
                .relocation
                .as_ref()
                .unwrap()
                .private
                .as_ref()
                .unwrap()
                .path(to, from);
            if let Some(bytes) = bytes {
                std::fs::write(&private, bytes).unwrap();
            }
            assert!(
                !fixture
                    .journal
                    .recover_relocation_with_sync(from, to, &|_| Ok(()), |_| {
                        Err(std::io::ErrorKind::PermissionDenied.into())
                    })
                    .unwrap()
            );
            assert_eq!(std::fs::read(from.join("a.bin")).unwrap(), b"a.bin");
            assert!(!private.exists() && !to.join("a.bin").exists());
        }
    }

    #[cfg(windows)]
    #[test]
    fn flat_move_windows_write_through_copy_retires_source_without_volume_flush() {
        let mut fixture = FlatMoveFixture::new(&["a.bin"]);
        let from = fixture.from.as_path();
        let to = fixture.to.as_path();
        crate::bt_durability::require_local_ntfs(from).unwrap();
        let src = from.join("a.bin");
        let dst = to.join("a.bin");
        let durable = std::cell::RefCell::new(None);
        assert!(
            fixture
                .journal
                .relocate(
                    "a.bin",
                    from,
                    to,
                    false,
                    &|journal| {
                        let pending = journal.relocation.as_ref().unwrap();
                        if let Some(super::FlatMoveProof {
                            phase: super::FlatMovePhase::Settled { published: true },
                            ..
                        }) = &pending.proof
                        {
                            let tombstone = pending.source_tombstone(from).unwrap();
                            assert!(!src.exists());
                            assert_eq!(std::fs::read(&tombstone).unwrap(), b"a.bin");
                            *durable.borrow_mut() =
                                Some((serde_json::to_vec(journal).unwrap(), tombstone));
                            return Err(std::io::Error::other("interrupted after settling"));
                        }
                        Ok(())
                    },
                    true,
                )
                .is_err()
        );
        let (durable, tombstone) = durable.into_inner().unwrap();
        fixture.journal = serde_json::from_slice(&durable).unwrap();
        assert!(
            fixture
                .journal
                .recover_relocation_with_sync(from, to, &|_| Ok(()), |_| panic!(
                    "durable source retirement must not require a volume flush"
                ),)
                .unwrap()
        );
        assert_eq!(std::fs::read(&dst).unwrap(), b"a.bin");
        assert!(!src.exists() && !tombstone.exists());
    }

    #[cfg(unix)]
    #[test]
    fn resumed_flat_move_syncs_unlinks_before_settlement_even_on_replay() {
        let mut fixture = FlatMoveFixture::new(&["a.bin"]);
        let from = fixture.from.as_path();
        let to = fixture.to.as_path();
        let src = from.join("a.bin");
        let dst = to.join("a.bin");
        let source = super::FlatFileStamp::read(&src).unwrap().unwrap();
        let digest = super::flat_move_digest(&src, &source).unwrap();
        let mut publication = super::FlatPrivatePublication {
            token: *uuid::Uuid::new_v4().as_bytes(),
            source: None,
            staged: None,
            ready: None,
            digest: None,
            storage: None,
            deletion_disarmed: false,
        };
        let private = publication.path(to, from);
        super::copy_flat_private(&src, &private).unwrap();
        if let Err(error) = std::fs::hard_link(&private, &dst) {
            if error.kind() == std::io::ErrorKind::Unsupported {
                return;
            }
            panic!("hard link fixture: {error}");
        }
        publication.ready = super::FlatFileStamp::read(&private).unwrap();
        let pending = super::FlatRelocation {
            name: "a.bin".into(),
            reverse: false,
            source,
            directories: Some(super::FlatMoveDirs::read(from, to).unwrap()),
            rename_to_private: false,
            write_through: None,
            private: Some(publication),
            proof: Some(super::FlatMoveProof {
                digest: Some(digest),
                phase: super::FlatMovePhase::Armed,
            }),
        };
        for marker in pending.markers(from, to).unwrap() {
            std::fs::create_dir(marker).unwrap();
        }
        fixture.journal.relocation = Some(pending);
        let durable = serde_json::to_vec(&fixture.journal).unwrap();
        let denied = fixture.journal.recover_relocation_with_sync(
            from,
            to,
            &|_| panic!("must not settle when durability is unavailable"),
            |_| Err(std::io::ErrorKind::PermissionDenied.into()),
        );
        assert_eq!(
            denied.unwrap_err().kind(),
            std::io::ErrorKind::PermissionDenied
        );
        assert!(src.exists() && private.exists() && dst.exists());
        assert_eq!(serde_json::to_vec(&fixture.journal).unwrap(), durable);

        let observed = std::cell::RefCell::new(Vec::new());
        let sync = |dir: &std::path::Path| {
            observed
                .borrow_mut()
                .push((dir == from, src.exists(), private.exists()));
            super::sync_flat_move_dir(dir)
        };
        let result = fixture.journal.recover_relocation_with_sync(
            from,
            to,
            &|_| panic!("must not settle before both unlinks are synced"),
            |dir| {
                if dir == from {
                    assert!(!src.exists());
                    return Err(std::io::Error::other("interrupted before source sync"));
                }
                sync(dir)
            },
        );
        assert!(result.is_err());
        assert!(!src.exists() && !private.exists());
        assert_eq!(observed.take(), [(false, true, true), (false, true, false)]);

        fixture.journal = serde_json::from_slice(&durable).unwrap();
        assert!(
            fixture
                .journal
                .recover_relocation_with_sync(
                    from,
                    to,
                    &|_| {
                        assert_eq!(
                            *observed.borrow(),
                            [(false, false, false), (true, false, false)]
                        );
                        Ok(())
                    },
                    sync,
                )
                .unwrap()
        );
        assert_eq!(std::fs::read(&dst).unwrap(), b"a.bin");
        assert!(!fixture.journal.relocation_pending());
    }

    #[test]
    fn resumed_flat_move_verifies_remounted_hard_link_pairs() {
        for parked in [false, true] {
            let mut fixture = FlatMoveFixture::new(&["a.bin"]);
            let src = fixture.from.join("a.bin");
            let dst = fixture.to.join("a.bin");
            let source = super::FlatFileStamp::read(&src).unwrap().unwrap();
            let digest = super::flat_move_digest(&src, &source).unwrap();
            let mut pending = super::FlatRelocation {
                name: "a.bin".to_owned(),
                reverse: false,
                source,
                directories: Some(super::FlatMoveDirs::read(&fixture.from, &fixture.to).unwrap()),
                rename_to_private: true,
                write_through: None,
                private: Some(super::FlatPrivatePublication {
                    token: *uuid::Uuid::new_v4().as_bytes(),
                    source: None,
                    staged: None,
                    ready: None,
                    digest: None,
                    storage: None,
                    deletion_disarmed: false,
                }),
                proof: Some(super::FlatMoveProof {
                    digest: Some(digest.clone()),
                    phase: super::FlatMovePhase::Armed,
                }),
            };
            let private = pending
                .private
                .as_ref()
                .unwrap()
                .path(&fixture.to, &fixture.from);
            let (original, linked) = if parked {
                (&src, &private)
            } else {
                std::fs::rename(&src, &private).unwrap();
                pending.private.as_mut().unwrap().ready =
                    super::FlatFileStamp::read(&private).unwrap();
                (&private, &dst)
            };
            std::fs::copy(original, linked).unwrap();
            for marker in pending.markers(&fixture.from, &fixture.to).unwrap() {
                std::fs::create_dir(marker).unwrap();
            }
            change_flat_directory_identities(pending.directories.as_mut().unwrap());
            change_flat_identity(&mut pending.source.identity);
            if let Some(ready) = &mut pending.private.as_mut().unwrap().ready {
                change_flat_identity(&mut ready.identity);
            }
            fixture.journal.relocation = Some(pending);
            fn recorded(
                journal: &mut super::FlatCompletionPaths,
                parked: bool,
            ) -> &mut super::FlatFileStamp {
                let pending = journal.relocation.as_mut().unwrap();
                if parked {
                    &mut pending.source
                } else {
                    pending.private.as_mut().unwrap().ready.as_mut().unwrap()
                }
            }
            let stamp = recorded(&mut fixture.journal, parked);
            let original_times = (stamp.created, stamp.modified);
            let copied = super::FlatFileStamp::read(linked).unwrap().unwrap();
            // Equal metadata and digest must not substitute for a hard link.
            (stamp.created, stamp.modified) = (copied.created, copied.modified);
            let recover = |journal: &mut super::FlatCompletionPaths| {
                journal.recover_relocation(&fixture.from, &fixture.to, &|_| Ok(()))
            };
            assert!(recover(&mut fixture.journal).is_err());
            assert_eq!(std::fs::read(original).unwrap(), b"a.bin");
            assert_eq!(std::fs::read(linked).unwrap(), b"a.bin");
            let stamp = recorded(&mut fixture.journal, parked);
            (stamp.created, stamp.modified) = original_times;

            std::fs::remove_file(linked).unwrap();
            if let Err(error) = std::fs::hard_link(original, linked) {
                if error.kind() == std::io::ErrorKind::Unsupported {
                    return;
                }
                panic!("hard link fixture: {error}");
            }
            let proof = fixture
                .journal
                .relocation
                .as_mut()
                .unwrap()
                .proof
                .as_mut()
                .unwrap();
            let digest = proof.digest.replace("wrong digest".to_owned()).unwrap();
            assert!(recover(&mut fixture.journal).is_err());
            assert!(original.exists() && linked.exists());

            fixture
                .journal
                .relocation
                .as_mut()
                .unwrap()
                .proof
                .as_mut()
                .unwrap()
                .digest = Some(digest);
            assert!(recover(&mut fixture.journal).unwrap());
            assert_eq!(std::fs::read(&dst).unwrap(), b"a.bin");
            assert!(!private.exists() && !src.exists());
            assert!(fixture.journal.owns_move_source("a.bin", &dst));
        }
    }

    #[test]
    fn resumed_flat_move_revalidates_moved_unmoved_and_in_flight_siblings() {
        let mut fixture = FlatMoveFixture::new(&["moved", "in-flight", "unmoved"]);
        let simulate_transient_ids = !fixture.uses_local_ntfs();
        let durable = std::cell::RefCell::new(Vec::new());
        assert!(matches!(
            fixture.run(false, &|journal| {
                if journal.relocation.as_ref().is_some_and(|pending| {
                    pending.name == "in-flight"
                        && pending.proof.as_ref().is_some_and(|proof| {
                            proof.phase == (super::FlatMovePhase::Settled { published: true })
                        })
                }) {
                    return Err(std::io::Error::other("interrupted before settlement"));
                }
                *durable.borrow_mut() = journal.encode().unwrap().into_bytes();
                Ok(())
            }),
            Err(crate::bt_move::MoveError::Split(_))
        ));
        assert_eq!(std::fs::read(fixture.to.join("moved")).unwrap(), b"moved");
        assert_eq!(
            std::fs::read(fixture.to.join("in-flight")).unwrap(),
            b"in-flight"
        );
        assert_eq!(
            std::fs::read(fixture.from.join("unmoved")).unwrap(),
            b"unmoved"
        );
        fixture.journal = serde_json::from_slice(&durable.into_inner()).unwrap();
        if simulate_transient_ids {
            // Local NTFS preserves file IDs, including the retired source's.
            for stamp in fixture.journal.published_files.values_mut() {
                change_flat_identity(&mut stamp.identity);
            }
            let batch = fixture.journal.move_batch.as_mut().unwrap();
            change_flat_directory_identities(&mut batch.directories);
            let pending = fixture.journal.relocation.as_mut().unwrap();
            change_flat_directory_identities(pending.directories.as_mut().unwrap());
            change_flat_identity(&mut pending.source.identity);
            let ready = pending.private.as_mut().unwrap().ready.as_mut().unwrap();
            change_flat_identity(&mut ready.identity);
        }

        let occupied = fixture.to.join("unmoved");
        std::fs::write(&occupied, b"foreign").unwrap();
        assert!(matches!(
            fixture.run(true, &|_| Ok(())),
            Err(crate::bt_move::MoveError::Split(message)) if message.contains("unmoved")
        ));
        for name in ["moved", "in-flight"] {
            assert!(
                fixture
                    .journal
                    .owns_move_source(name, &fixture.to.join(name))
            );
        }
        assert!(
            fixture
                .journal
                .owns_move_source("unmoved", &fixture.from.join("unmoved"))
        );
        assert_eq!(std::fs::read(&occupied).unwrap(), b"foreign");
        std::fs::remove_file(&occupied).unwrap();
        assert_eq!(fixture.run(true, &|_| Ok(())), Ok(1));
        assert_eq!(std::fs::read(occupied).unwrap(), b"unmoved");
        assert!(!fixture.from.join("unmoved").exists());

        // The worker finished, but the outer journal can still be replayed
        // if the process stops before committing the new task location.
        if simulate_transient_ids {
            let batch = fixture.journal.move_batch.as_mut().unwrap();
            change_flat_directory_identities(&mut batch.directories);
            for stamp in fixture.journal.published_files.values_mut() {
                change_flat_identity(&mut stamp.identity);
            }
        }
        assert_eq!(fixture.run(true, &|_| Ok(())), Ok(0));
        for name in &fixture.names {
            let path = fixture.to.join(name);
            assert!(fixture.journal.owns_move_source(name, &path));
            assert_eq!(std::fs::read(path).unwrap(), name.as_bytes());
        }
    }

    #[test]
    fn settled_flat_move_keeps_markers_when_clearing_intent_fails() {
        let mut fixture = FlatMoveFixture::new(&["a.bin"]);
        let durable = std::cell::RefCell::new(Vec::new());
        let result = fixture.journal.relocate(
            "a.bin",
            &fixture.from,
            &fixture.to,
            false,
            &|journal| {
                if journal.relocation.is_none() {
                    return Err(std::io::Error::other(
                        "interrupted before clearing settlement",
                    ));
                }
                *durable.borrow_mut() = journal.encode().unwrap().into_bytes();
                Ok(())
            },
            false,
        );
        assert!(result.is_err());
        fixture.journal = serde_json::from_slice(&durable.into_inner()).unwrap();
        let pending = fixture.journal.relocation.as_mut().unwrap();
        let markers = pending.markers(&fixture.from, &fixture.to).unwrap();
        assert!(markers.iter().all(|marker| marker.is_dir()));
        change_flat_directory_identities(pending.directories.as_mut().unwrap());
        let stamp = fixture.journal.published_files.get_mut("a.bin").unwrap();
        change_flat_identity(&mut stamp.identity);
        assert_eq!(fixture.run(true, &|_| Ok(())), Ok(0));
        assert!(markers.iter().all(|marker| !marker.exists()));
        let dst = fixture.to.join("a.bin");
        assert_eq!(std::fs::read(&dst).unwrap(), b"a.bin");
        assert!(fixture.journal.owns_move_source("a.bin", &dst));
    }

    #[cfg(unix)]
    #[test]
    fn resumed_flat_move_rejects_directory_alias_without_unlinking() {
        let mut fixture = FlatMoveFixture::new(&["a.bin"]);
        let src = fixture.from.join("a.bin");
        // The older hard-link intent is also unsafe if the target directory
        // is replaced after the intent was written, but before linking.
        fixture.journal.relocation = Some(super::FlatRelocation {
            name: "a.bin".into(),
            reverse: false,
            source: super::FlatFileStamp::read(&src).unwrap().unwrap(),
            directories: None,
            rename_to_private: false,
            write_through: None,
            private: None,
            proof: None,
        });
        std::fs::remove_dir(&fixture.to).unwrap();
        std::os::unix::fs::symlink(&fixture.from, &fixture.to).unwrap();
        assert!(
            fixture
                .journal
                .recover_relocation(&fixture.from, &fixture.to, &|_| Ok(()))
                .is_err()
        );
        assert_eq!(std::fs::read(&src).unwrap(), b"a.bin");
        std::fs::remove_file(&fixture.to).unwrap();
        std::fs::create_dir(&fixture.to).unwrap();
        assert_eq!(fixture.run(true, &|_| Ok(())), Ok(1));
        assert_eq!(std::fs::read(fixture.to.join("a.bin")).unwrap(), b"a.bin");
    }

    #[test]
    fn resumed_flat_move_waits_for_the_original_destination() {
        for published in [false, true] {
            let mut fixture = FlatMoveFixture::new(&["a.bin"]);
            let src = fixture.from.join("a.bin");
            let dst = fixture.to.join("a.bin");
            let mut private = super::FlatPrivatePublication {
                token: *uuid::Uuid::new_v4().as_bytes(),
                source: None,
                staged: None,
                ready: None,
                digest: None,
                storage: None,
                deletion_disarmed: false,
            };
            let scratch = private.path(&fixture.to, &fixture.from);
            std::fs::write(&scratch, if published { b"a.bin" } else { b"short" }).unwrap();
            if published {
                private.ready = super::FlatFileStamp::read(&scratch).unwrap();
                std::fs::rename(&scratch, &dst).unwrap();
            }
            fixture.journal.relocation = Some(super::FlatRelocation {
                name: "a.bin".into(),
                reverse: false,
                source: super::FlatFileStamp::read(&src).unwrap().unwrap(),
                directories: Some(super::FlatMoveDirs::read(&fixture.from, &fixture.to).unwrap()),
                rename_to_private: false,
                write_through: None,
                private: Some(private),
                proof: None,
            });
            let saved = serde_json::to_vec(&fixture.journal).unwrap();
            let detached = fixture.to.with_file_name("detached");
            std::fs::rename(&fixture.to, &detached).unwrap();
            for replacement in [false, true] {
                if replacement {
                    // An unrelated directory can occupy the mount path while
                    // the original volume is disconnected.
                    std::fs::create_dir(&fixture.to).unwrap();
                    std::fs::write(&scratch, b"foreign").unwrap();
                }
                fixture.journal = serde_json::from_slice(&saved).unwrap();
                assert!(matches!(
                    fixture.run(true, &|_| panic!(
                        "offline recovery must preserve the journal"
                    )),
                    Err(crate::bt_move::MoveError::Split(_))
                ));
                assert_eq!(std::fs::read(&src).unwrap(), b"a.bin");
            }
            assert_eq!(std::fs::read(&scratch).unwrap(), b"foreign");
            std::fs::remove_dir_all(&fixture.to).unwrap();
            std::fs::rename(&detached, &fixture.to).unwrap();
            assert_eq!(fixture.run(true, &|_| Ok(())), Ok(usize::from(!published)));
            assert_eq!(std::fs::read(&dst).unwrap(), b"a.bin");
            assert!(!src.exists());
            assert!(!scratch.exists());
        }
    }

    #[test]
    fn flat_move_renames_without_copy_and_recovers_around_a_collision() {
        let mut fixture = FlatMoveFixture::new(&["a.bin"]);
        let src = fixture.from.join("a.bin");
        let dst = fixture.to.join("a.bin");
        let source = super::FlatFileStamp::read(&src).unwrap().unwrap();
        let saved = std::cell::RefCell::new(Vec::new());
        let result = fixture.journal.relocate(
            "a.bin",
            &fixture.from,
            &fixture.to,
            false,
            &|paths| {
                let private = paths.relocation.as_ref().unwrap().private.as_ref().unwrap();
                if let Some(ready) = &private.ready {
                    // Stop before publication is armed on disk. This is the
                    // original file under a private name, not a second copy.
                    assert!(source.same_file(ready));
                    assert!(!src.exists());
                    return Err(std::io::Error::other(
                        "interrupted after parking the source",
                    ));
                }
                *saved.borrow_mut() = serde_json::to_vec(paths).unwrap();
                Ok(())
            },
            false,
        );
        assert!(result.is_err());
        assert!(!src.exists());
        assert!(!dst.exists());
        fixture.journal = serde_json::from_slice(&saved.into_inner()).unwrap();
        std::fs::write(&dst, b"foreign").unwrap();
        assert!(matches!(
            fixture.run(true, &|_| Ok(())),
            Err(crate::bt_move::MoveError::Split(_))
        ));
        assert_eq!(std::fs::read(&dst).unwrap(), b"foreign");
        std::fs::remove_file(&dst).unwrap();
        assert_eq!(fixture.run(true, &|_| Ok(())), Ok(0));
        assert_eq!(std::fs::read(&dst).unwrap(), b"a.bin");
        assert!(!src.exists());
        // NTFS can reuse the deleted collision's creation time on rename.
        // The volume and file IDs, unlike the full stamp, still prove no copy.
        let destination = super::FlatFileStamp::read(&dst).unwrap().unwrap();
        assert_eq!(source.identity, destination.identity);
        assert!(fixture.journal.owns_move_source("a.bin", &dst));
    }

    #[test]
    fn resumed_flat_move_recovers_parked_file_after_transient_ids_change() {
        let mut fixture = FlatMoveFixture::new(&["a.bin"]);
        let src = fixture.from.join("a.bin");
        let dst = fixture.to.join("a.bin");
        let saved = std::cell::RefCell::new(Vec::new());
        let result = fixture.journal.relocate(
            "a.bin",
            &fixture.from,
            &fixture.to,
            false,
            &|paths| {
                let pending = paths.relocation.as_ref().unwrap();
                if pending.private.as_ref().unwrap().ready.is_some() {
                    return Err(std::io::Error::other("interrupted after parking"));
                }
                *saved.borrow_mut() = serde_json::to_vec(paths).unwrap();
                Ok(())
            },
            false,
        );
        assert!(result.is_err());
        assert!(!src.exists());
        assert!(!dst.exists());
        fixture.journal = serde_json::from_slice(&saved.into_inner()).unwrap();
        let pending = fixture.journal.relocation.as_mut().unwrap();
        let markers = pending.markers(&fixture.from, &fixture.to).unwrap();
        let parked = pending
            .private
            .as_ref()
            .unwrap()
            .path(&fixture.to, &fixture.from);
        let directories = pending.directories.as_mut().unwrap();
        for identity in [
            &mut directories.source.identity,
            &mut directories.destination.identity,
            &mut pending.source.identity,
        ] {
            // exFAT can assign both a new dev and a new ino on remount.
            identity.0 ^= 1;
            identity.1 ^= 1;
        }

        let detached = fixture.to.with_file_name("detached");
        std::fs::rename(&fixture.to, &detached).unwrap();
        std::fs::create_dir(&fixture.to).unwrap();
        // A matching private name and payload alone do not identify a mount.
        std::fs::write(&parked, b"a.bin").unwrap();
        assert!(matches!(
            fixture.run(true, &|_| panic!(
                "replacement must not advance the journal"
            )),
            Err(crate::bt_move::MoveError::Split(_))
        ));
        assert_eq!(std::fs::read(&parked).unwrap(), b"a.bin");
        assert!(!dst.exists());
        std::fs::remove_dir_all(&fixture.to).unwrap();
        std::fs::rename(&detached, &fixture.to).unwrap();

        // Even on the original mount, a matching filename, size and
        // timestamps cannot replace an identity check.
        std::fs::write(&parked, b"other").unwrap();
        fixture.journal.relocation.as_mut().unwrap().source.modified =
            super::FlatFileStamp::read(&parked)
                .unwrap()
                .unwrap()
                .modified;
        assert!(matches!(
            fixture.run(true, &|_| panic!(
                "different payload must not advance the journal"
            )),
            Err(crate::bt_move::MoveError::Split(_))
        ));
        assert_eq!(std::fs::read(&parked).unwrap(), b"other");
        assert!(!dst.exists());

        std::fs::write(&parked, b"a.bin").unwrap();
        fixture.journal.relocation.as_mut().unwrap().source.modified =
            super::FlatFileStamp::read(&parked)
                .unwrap()
                .unwrap()
                .modified;

        assert_eq!(fixture.run(true, &|_| Ok(())), Ok(0));
        assert_eq!(std::fs::read(&dst).unwrap(), b"a.bin");
        assert!(fixture.journal.owns_move_source("a.bin", &dst));
        assert!(!parked.exists());
        assert!(markers.iter().all(|marker| !marker.exists()));
    }

    #[test]
    fn resumed_flat_move_keeps_unverifiable_sibling_at_its_source() {
        let mut fixture = FlatMoveFixture::new(&["a.bin", "b.bin"]);
        let src = fixture.from.join("b.bin");
        let dst = fixture.to.join("b.bin");
        fixture
            .journal
            .published_files
            .get_mut("b.bin")
            .unwrap()
            .identity
            .1 ^= 1;
        assert!(matches!(
            fixture.run(true, &|_| Ok(())),
            Err(crate::bt_move::MoveError::Split(message)) if message.contains("b.bin")
        ));
        assert_eq!(std::fs::read(&src).unwrap(), b"b.bin");
        assert!(!dst.exists());
        assert_eq!(std::fs::read(fixture.from.join("a.bin")).unwrap(), b"a.bin");
        assert!(!fixture.to.join("a.bin").exists());
    }

    #[test]
    fn resumed_flat_move_preserves_unrelated_destination() {
        let mut fixture = FlatMoveFixture::new(&["a.bin"]);
        let dst = fixture.to.join("a.bin");
        std::fs::write(&dst, b"other").unwrap();
        assert!(matches!(
            fixture.run(true, &|_| Ok(())),
            Err(crate::bt_move::MoveError::Split(_))
        ));
        assert_eq!(std::fs::read(dst).unwrap(), b"other");
        assert_eq!(std::fs::read(fixture.from.join("a.bin")).unwrap(), b"a.bin");
    }

    #[test]
    fn resumed_flat_move_discards_partial_copy_without_touching_foreign_target() {
        let mut fixture = FlatMoveFixture::new(&["a.bin"]);
        let copy = super::FlatPrivatePublication {
            token: *uuid::Uuid::new_v4().as_bytes(),
            source: None,
            staged: None,
            ready: None,
            digest: None,
            storage: None,
            deletion_disarmed: false,
        };
        let scratch = copy.path(&fixture.to, &fixture.from);
        let src = fixture.from.join("a.bin");
        let dst = fixture.to.join("a.bin");
        fixture.journal.relocation = Some(super::FlatRelocation {
            name: "a.bin".into(),
            reverse: false,
            source: super::FlatFileStamp::read(&src).unwrap().unwrap(),
            directories: Some(super::FlatMoveDirs::read(&fixture.from, &fixture.to).unwrap()),
            rename_to_private: false,
            write_through: None,
            private: Some(copy),
            proof: None,
        });
        std::fs::write(&scratch, b"partial").unwrap();
        std::fs::write(&dst, b"other").unwrap();
        assert!(matches!(
            fixture.run(true, &|_| Ok(())),
            Err(crate::bt_move::MoveError::Split(_))
        ));
        assert_eq!(std::fs::read(&src).unwrap(), b"a.bin");
        assert_eq!(std::fs::read(&dst).unwrap(), b"other");
        assert!(!scratch.exists());
        std::fs::remove_file(&dst).unwrap();
        assert_eq!(fixture.run(true, &|_| Ok(())), Ok(1));
        assert_eq!(std::fs::read(dst).unwrap(), b"a.bin");
    }

    #[test]
    fn resumed_flat_move_recovers_copied_identity_after_source_removal() {
        let mut fixture = FlatMoveFixture::new(&["a.bin", "b.bin"]);
        let saved = std::cell::RefCell::new(Vec::new());
        let source_id = fixture.journal.published_files["a.bin"].identity;
        // Leave only the pre-settlement journal after the source name is gone.
        let result = fixture.run(false, &|journal| {
            if matches!(
                journal
                    .relocation
                    .as_ref()
                    .and_then(|pending| pending.proof.as_ref())
                    .map(|proof| &proof.phase),
                Some(super::FlatMovePhase::Settled { .. }),
            ) {
                return Err(std::io::Error::other("interrupted before confirmation"));
            }
            *saved.borrow_mut() = serde_json::to_vec(journal).unwrap();
            Ok(())
        });
        assert!(matches!(result, Err(crate::bt_move::MoveError::Split(_))));
        assert!(!fixture.from.join("a.bin").exists());
        assert!(fixture.from.join("b.bin").exists());
        let saved = saved.into_inner();
        fixture.journal = serde_json::from_slice(&saved).unwrap();
        // Simulate a remount that changes the destination's directory and file IDs.
        let pending = fixture.journal.relocation.as_mut().unwrap();
        pending.directories.as_mut().unwrap().destination.identity.1 ^= 1;
        pending
            .private
            .as_mut()
            .unwrap()
            .ready
            .as_mut()
            .unwrap()
            .identity
            .1 ^= 1;
        if fixture.uses_local_ntfs() {
            // NTFS retains file IDs. A different ID on the same volume is
            // not proof of publication, even with matching contents.
            assert!(matches!(
                fixture.run(true, &|_| panic!(
                    "unverified destination must not advance the journal"
                )),
                Err(crate::bt_move::MoveError::Split(_))
            ));
            assert_eq!(std::fs::read(fixture.to.join("a.bin")).unwrap(), b"a.bin");
            assert!(fixture.from.join("b.bin").exists());
            fixture.journal = serde_json::from_slice(&saved).unwrap();
        }
        assert_eq!(fixture.run(true, &|_| Ok(())), Ok(1));
        let moved = fixture.to.join("a.bin");
        assert_eq!(std::fs::read(&moved).unwrap(), b"a.bin");
        assert_ne!(fixture.journal.published_files["a.bin"].identity, source_id);
        assert!(fixture.journal.owns_move_source("a.bin", &moved));
        assert!(
            fixture
                .journal
                .owns_move_source("b.bin", &fixture.to.join("b.bin"))
        );
    }

    #[test]
    fn flat_move_rollback_persists_the_restored_copy_identity() {
        let mut fixture = FlatMoveFixture::new(&["a.bin", "b.bin"]);
        // Keep the original inode live so its ID cannot be recycled.
        std::fs::hard_link(fixture.from.join("a.bin"), fixture.from.join("original")).unwrap();
        let original = fixture.journal.published_files["a.bin"].identity;
        let foreign = fixture.to.join("b.bin");
        std::fs::write(&foreign, b"other").unwrap();
        let saved = std::cell::RefCell::new(Vec::new());
        let result = fixture.run(false, &|journal| {
            *saved.borrow_mut() = serde_json::to_vec(journal).unwrap();
            Ok(())
        });
        assert!(matches!(
            result,
            Err(crate::bt_move::MoveError::RolledBack(_))
        ));
        assert!(!fixture.to.join("a.bin").exists());
        assert_eq!(std::fs::read(foreign).unwrap(), b"other");
        let restored = fixture.from.join("a.bin");
        assert_eq!(std::fs::read(&restored).unwrap(), b"a.bin");
        let reloaded: super::FlatCompletionPaths =
            serde_json::from_slice(&saved.into_inner()).unwrap();
        assert_ne!(reloaded.published_files["a.bin"].identity, original);
        assert!(reloaded.owns_move_source("a.bin", &restored));
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn flat_delete_ntfs_keeps_each_cleanup_receipt_after_task_erasure() {
        use super::{
            FLAT_OUTPUT_CLEANUP_PREFIX, FlatCompletionPaths, FlatDeletionDisposition,
            FlatFileStamp, FlatOutputCleanup, flat_output_tombstone,
            recover_flat_output_cleanups_with,
        };

        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        crate::bt_durability::require_local_ntfs(dir).unwrap();
        let save_dir = dir.to_str().unwrap();
        let id = "multiple-output-retirements";
        let names = ["first.bin", "second.bin"];
        let mut paths: FlatCompletionPaths =
            serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
        let mut links = Vec::new();
        for name in names {
            let public = dir.join(name);
            let link = public.with_extension("keep");
            std::fs::write(&public, b"torrent payload").unwrap();
            std::fs::hard_link(&public, &link).unwrap();
            paths.published_files.insert(
                name.to_owned(),
                FlatFileStamp::read(&public).unwrap().unwrap(),
            );
            links.push(link);
        }
        let files =
            || FlatDeletionDisposition::Files(names.into_iter().map(str::to_owned).collect());
        let db = super::Db::connect("sqlite::memory:").await.unwrap();
        db.seed_builtin_queues().await.unwrap();
        db.insert_task(
            id,
            "torrent-file://fixture.torrent",
            names[0],
            save_dir,
            1,
            0,
            "",
            crate::model::MAIN_QUEUE_ID,
            "",
            0,
        )
        .await
        .unwrap();
        paths.save(&db, id).await.unwrap();
        sqlx::query(
            "CREATE TRIGGER reject_output_handoff BEFORE INSERT ON config
             WHEN NEW.key GLOB 'bt_flat_output_cleanup_*'
             BEGIN SELECT RAISE(ABORT, 'injected cleanup handoff failure'); END",
        )
        .execute(db.pool())
        .await
        .unwrap();
        let error = paths
            .cleanup_for_deletion(&db, id, save_dir, files())
            .await
            .unwrap_err();
        assert!(
            error
                .to_string()
                .contains("injected cleanup handoff failure")
        );
        let retry = FlatCompletionPaths::load(&db, id).await.unwrap().unwrap();
        let pending = retry.output_retirement.as_ref().unwrap();
        assert!(!pending.settled);
        assert_eq!(
            std::fs::read(pending.tombstone(dir)).unwrap(),
            b"torrent payload"
        );
        assert!(
            db.list_config_with_prefix(FLAT_OUTPUT_CLEANUP_PREFIX)
                .await
                .unwrap()
                .is_empty()
        );

        sqlx::query("DROP TRIGGER reject_output_handoff")
            .execute(db.pool())
            .await
            .unwrap();
        retry
            .cleanup_for_deletion(&db, id, save_dir, files())
            .await
            .unwrap();
        for name in names {
            assert!(!dir.join(name).exists());
        }
        db.delete_task(id).await.unwrap();
        assert!(FlatCompletionPaths::load(&db, id).await.unwrap().is_none());
        let receipts = db
            .list_config_with_prefix(FLAT_OUTPUT_CLEANUP_PREFIX)
            .await
            .unwrap();
        let [(owned_key, owned), (foreign_key, foreign)] = receipts.as_slice() else {
            panic!("both outputs must retain independent receipts");
        };
        let owned: FlatOutputCleanup<'_> = serde_json::from_str(owned).unwrap();
        let foreign: FlatOutputCleanup<'_> = serde_json::from_str(foreign).unwrap();
        let owned_tombstone = flat_output_tombstone(dir, owned.proof.token);
        let foreign_tombstone = flat_output_tombstone(dir, foreign.proof.token);
        let link = links
            .iter()
            .find(|link| {
                let current = FlatFileStamp::read(link).unwrap().unwrap();
                owned.proof.entry.same_owner(&current)
            })
            .unwrap();

        // Recreate the exact underlying file as if its unlink had not
        // survived, and put an unrelated object at the other recorded name.
        std::fs::hard_link(link, &owned_tombstone).unwrap();
        std::fs::write(&foreign_tombstone, b"foreign").unwrap();
        recover_flat_output_cleanups_with(
            &db,
            |_| Err(std::io::ErrorKind::PermissionDenied.into()),
        )
        .await
        .unwrap();
        assert!(!owned_tombstone.exists());
        assert_eq!(std::fs::read(link).unwrap(), b"torrent payload");
        assert_eq!(std::fs::read(&foreign_tombstone).unwrap(), b"foreign");
        assert!(db.get_config(owned_key).await.unwrap().is_some());
        assert!(db.get_config(foreign_key).await.unwrap().is_some());

        std::fs::hard_link(link, &owned_tombstone).unwrap();
        recover_flat_output_cleanups_with(&db, |_| Ok(()))
            .await
            .unwrap();
        assert!(!owned_tombstone.exists());
        assert_eq!(std::fs::read(link).unwrap(), b"torrent payload");
        assert_eq!(std::fs::read(&foreign_tombstone).unwrap(), b"foreign");
        assert!(db.get_config(owned_key).await.unwrap().is_none());
        assert!(db.get_config(foreign_key).await.unwrap().is_some());
    }

    #[cfg(windows)]
    #[test]
    fn flat_delete_ntfs_requires_armed_and_settled_output_retirement() {
        use super::{FlatCompletionPaths, FlatDeletionDisposition, FlatFileStamp};

        for fail_after_park in [false, true] {
            let root = tempfile::tempdir().unwrap();
            let dir = root.path();
            crate::bt_durability::require_local_ntfs(dir).unwrap();
            let stage = dir.join("stage");
            let public = dir.join("output.bin");
            std::fs::write(&public, b"torrent payload").unwrap();
            let mut paths: FlatCompletionPaths =
                serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
            paths.published_files.insert(
                "output.bin".into(),
                FlatFileStamp::read(&public).unwrap().unwrap(),
            );
            let files = || FlatDeletionDisposition::Files(["output.bin".into()].into());
            let mut armed = String::new();
            let mut tombstone = super::PathBuf::new();
            let result = paths.delete_flat_files(dir, &stage, files(), |paths| {
                let pending = paths.output_retirement.as_ref().unwrap();
                tombstone = pending.tombstone(dir);
                if pending.settled {
                    assert!(!public.exists());
                    assert_eq!(std::fs::read(&tombstone)?, b"torrent payload");
                } else {
                    assert_eq!(std::fs::read(&public)?, b"torrent payload");
                    assert!(!tombstone.exists());
                    if fail_after_park {
                        armed = paths.encode().unwrap();
                        return Ok(());
                    }
                }
                Err(std::io::ErrorKind::Interrupted.into())
            });
            assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::Interrupted);
            if !fail_after_park {
                assert_eq!(std::fs::read(&public).unwrap(), b"torrent payload");
                assert!(!tombstone.exists());
                continue;
            }
            assert!(!public.exists());
            assert_eq!(std::fs::read(&tombstone).unwrap(), b"torrent payload");

            // A foreign occupant cannot be displaced to reassert retirement.
            std::fs::write(&public, b"foreign").unwrap();
            let load_armed = || serde_json::from_str::<FlatCompletionPaths>(&armed).unwrap();
            assert!(
                load_armed()
                    .delete_flat_files(dir, &stage, files(), |_| unreachable!())
                    .is_err()
            );
            assert_eq!(std::fs::read(&public).unwrap(), b"foreign");
            assert_eq!(std::fs::read(&tombstone).unwrap(), b"torrent payload");
            std::fs::remove_file(&public).unwrap();

            let mut settled = String::new();
            let result = load_armed().delete_flat_files(dir, &stage, files(), |paths| {
                assert!(paths.output_retirement.as_ref().unwrap().settled);
                assert!(!public.exists());
                assert_eq!(std::fs::read(&tombstone)?, b"torrent payload");
                settled = paths.encode().unwrap();
                Err(std::io::ErrorKind::Interrupted.into())
            });
            assert_eq!(result.unwrap_err().kind(), std::io::ErrorKind::Interrupted);
            std::fs::write(&public, b"new foreign output").unwrap();
            let retry: FlatCompletionPaths = serde_json::from_str(&settled).unwrap();
            retry
                .delete_flat_files(
                    dir,
                    &stage,
                    FlatDeletionDisposition::KeepOutputs,
                    |_| Ok(()),
                )
                .unwrap();
            assert_eq!(std::fs::read(&public).unwrap(), b"new foreign output");
            assert!(!tombstone.exists());
        }
    }

    #[cfg(windows)]
    #[test]
    fn flat_completion_windows_does_not_park_or_publish_without_saved_proof() {
        use std::cell::Cell;

        for failed_save in [1, 2] {
            let root = tempfile::tempdir().unwrap();
            let stage = root.path().join("stage");
            std::fs::create_dir(&stage).unwrap();
            crate::bt_durability::require_local_ntfs(&stage).unwrap();
            let item = super::CompletionMove {
                src: stage.join("test.bin"),
                dst: root.path().join("test.bin"),
                expected_len: 7,
            };
            std::fs::write(&item.src, b"payload").unwrap();
            let mut paths: super::FlatCompletionPaths =
                serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
            paths
                .plan_publications(std::slice::from_ref(&item))
                .unwrap();
            let writes = Cell::new(0);
            let err = super::publish_flat_completion_item(&item, &mut paths, None, false, &|p| {
                writes.set(writes.get() + 1);
                let pending = &p.private_publications["test.bin"];
                assert!(!item.dst.exists());
                if writes.get() == 1 {
                    assert_eq!(std::fs::read(&item.src)?, b"payload");
                    assert!(!pending.path(root.path(), &stage).exists());
                }
                if writes.get() >= failed_save {
                    return Err(std::io::ErrorKind::PermissionDenied.into());
                }
                Ok(())
            })
            .unwrap_err();
            assert_eq!(err.kind(), std::io::ErrorKind::PermissionDenied);
            assert!(!item.dst.exists());
            let parked = paths.private_publications["test.bin"].path(root.path(), &stage);
            if failed_save == 1 {
                assert_eq!(std::fs::read(&item.src).unwrap(), b"payload");
                assert!(!parked.exists());
            } else {
                assert!(!item.src.exists());
                assert_eq!(std::fs::read(&parked).unwrap(), b"payload");
            }
        }
    }

    #[cfg(windows)]
    #[test]
    fn flat_move_windows_rebinds_preparing_and_retires_absent_marker_without_volume_flush() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path();
        crate::bt_durability::require_local_ntfs(dir).unwrap();
        let directory = super::FlatMoveDir::read(dir).unwrap();
        let token = *uuid::Uuid::new_v4().as_bytes();
        let path = super::flat_move_marker(dir, &token, "from");
        std::fs::create_dir(&path).unwrap();
        let original = super::FlatMoveDir::read(&path).unwrap().identity;

        super::create_flat_move_marker(dir, &path).unwrap();
        assert_eq!(super::FlatMoveDir::read(&path).unwrap().identity, original);
        directory.clean_marker(dir, &token, "from").unwrap();
        assert!(!path.exists());
        directory.clean_marker(dir, &token, "from").unwrap();
        assert!(!path.exists());

        std::fs::write(&path, b"foreign").unwrap();
        assert!(directory.clean_marker(dir, &token, "from").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"foreign");
    }

    #[cfg(windows)]
    #[test]
    fn flat_torrent_publication_does_not_record_identical_ntfs_replacement() {
        let root = tempfile::tempdir().unwrap();
        let stage_dir = root.path().join("stage");
        std::fs::create_dir(&stage_dir).unwrap();
        crate::bt_durability::require_local_ntfs(root.path()).unwrap();
        let item = super::CompletionMove {
            src: stage_dir.join("file.bin"),
            dst: root.path().join("file.bin"),
            expected_len: 7,
        };
        let mut paths: super::FlatCompletionPaths =
            serde_json::from_str(r#"{"info_hash":"fixture","names":{}}"#).unwrap();
        let private =
            super::prepare_private_publication(&item, &mut paths, "file.bin", None, &|_| Ok(()))
                .unwrap();
        std::fs::write(&private, b"payload").unwrap();
        super::finish_private_publication(&item, &mut paths, "file.bin", &private, false, &|_| {
            Ok(())
        })
        .unwrap();
        // Keep the original inode alive and replace the public name with a
        // different file. Model equal metadata without relying on timer precision.
        std::fs::rename(&item.dst, root.path().join("original")).unwrap();
        std::fs::write(&item.dst, b"payload").unwrap();
        let foreign = super::FlatFileStamp::read(&item.dst).unwrap().unwrap();
        let ready = paths
            .private_publications
            .get_mut("file.bin")
            .unwrap()
            .ready
            .as_mut()
            .unwrap();
        assert_ne!(ready.identity, foreign.identity);
        ready.created = foreign.created;
        ready.modified = foreign.modified;

        assert_eq!(
            paths.record_published(&item).unwrap_err().kind(),
            std::io::ErrorKind::InvalidData
        );
        assert!(!paths.owns_move_source("file.bin", &item.dst));
        assert_eq!(std::fs::read(&item.dst).unwrap(), b"payload");
    }

    #[cfg(windows)]
    #[test]
    fn flat_torrent_publication_accepts_windows_long_paths() {
        use std::collections::HashMap;
        use std::os::windows::ffi::OsStrExt;

        let root = tempfile::tempdir().unwrap();
        let segment = "long".repeat(24);
        let save = root.path().join(&segment).join(&segment).join(&segment);
        let stage = save.join(".stage");
        std::fs::create_dir_all(&stage).unwrap();
        let make_move = |name: &str| {
            let src = stage.join(name);
            let dst = save.join(name);
            assert!(dst.as_os_str().encode_wide().count() > 260);
            std::fs::write(&src, b"payload").unwrap();
            super::CompletionMove {
                src,
                dst,
                expected_len: 7,
            }
        };
        let direct = make_move("direct");
        let copied = make_move("copied");
        let mut journal = super::FlatCompletionPaths {
            info_hash: "fixture".into(),
            names: HashMap::new(),
            published_files: HashMap::new(),
            publishing: HashMap::new(),
            direct_storage: None,
            private_publications: HashMap::new(),
            relocation: None,
            move_batch: None,
            stage_purge: None,
            output_retirement: None,
            rejected: HashSet::new(),
        };
        journal
            .plan_publications(std::slice::from_ref(&direct))
            .unwrap();
        assert_eq!(
            super::publish_flat_completion_item(&direct, &mut journal, None, false, &|_| Ok(()))
                .unwrap(),
            super::CompletionMoveOutcome::Moved
        );
        super::copy_flat_completion_item(&copied, &mut journal, "copied", false, &|_| Ok(()))
            .unwrap();
        assert!(!direct.src.exists());
        assert_eq!(std::fs::read(&direct.dst).unwrap(), b"payload");
        assert_eq!(std::fs::read(&copied.dst).unwrap(), b"payload");
    }

    // -------------------------------------------------------------------------
    // compute_completion_layout — dedup must not stack underscores (F038).
    // -------------------------------------------------------------------------

    #[test]
    fn completion_layout_dedup_uses_numeric_suffix() {
        // Two top-level selected files whose basenames only differ by case
        // collide (case-insensitive filesystems / Windows) once folded to
        // lowercase, and must be deduped as "File.txt" + "file (1).txt",
        // not "_file.txt". (Previously this test used two same-basename
        // files in different sub-dirs to force the collision, but #543 made
        // a partial multi-file selection containing a sub-directory take the
        // container branch instead, where the sub-dirs no longer collide —
        // so the case-fold collision below is used to keep exercising this
        // in-batch numeric-suffix dedup path.)
        let save = unique_test_dir("dedup_numeric_suffix");
        let stage = save.join(".stage");
        std::fs::create_dir_all(&stage)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

        let selected = completion_files(&["File.txt", "file.txt"]);
        let claims = HashSet::new();
        let layout = super::compute_completion_layout(super::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &selected,
            all_selected: false,
            is_multi_file_torrent: true,
            custom_name: "",
            torrent_root_name: "Torrent",
            reuse_top: None,
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        })
        .expect("read completion destination");
        if let Err(error) = std::fs::remove_dir_all(&save)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }

        let moves = match layout {
            Some(layout) => layout.moves,
            None => panic!("layout should be Some"),
        };
        assert_eq!(moves.len(), 2);
        let dst0 = moves[0]
            .dst
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        let dst1 = moves[1]
            .dst
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        assert_eq!(dst0, "File.txt");
        assert_eq!(dst1, "file (1).txt");
        // No underscore-prefixed name should ever be produced.
        assert!(!dst1.starts_with('_'), "must not stack underscore prefixes");
    }

    /// #543: a *partial* multi-file selection that still contains a
    /// sub-directory must preserve that sub-directory under the task's
    /// container, not flatten it to a bare basename.
    #[test]
    fn completion_layout_partial_selection_with_subdir_preserves_container() {
        let save = unique_test_dir("partial_subdir_container");
        let stage = save.join(".stage");
        std::fs::create_dir_all(&stage)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        // Torrent has 3 files; user only selected 2, one of which sits under
        // "sub/dir/".
        let selected = completion_files(&["top.txt", "sub/dir/inner.bin"]);

        let claims = HashSet::new();
        let layout = super::compute_completion_layout(super::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &selected,
            all_selected: false,
            is_multi_file_torrent: true,
            custom_name: "",
            torrent_root_name: "Pack",
            reuse_top: None,
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        })
        .expect("read completion destination");
        let layout = match layout {
            Some(v) => v,
            None => panic!("layout should be Some"),
        };

        assert_eq!(layout.top_level_name, "Pack");
        assert!(
            layout.task_owned_container,
            "partial selection with a sub-dir must still own its container"
        );
        assert_eq!(layout.moves.len(), 2);
        assert_eq!(layout.moves[0].dst, save.join("Pack").join("top.txt"));
        assert_eq!(
            layout.moves[1].dst,
            save.join("Pack").join("sub").join("dir").join("inner.bin")
        );

        if let Err(error) = std::fs::remove_dir_all(&save)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    /// 多文件种子改了名：只勾了顶层文件（一个或几个）也建以新名字命名的外层目录，
    /// 名字不会被丢掉，单个文件也不会被改成没有扩展名的名字。
    #[test]
    fn completion_layout_renamed_multi_file_always_uses_the_new_container() {
        let save = unique_test_dir("renamed_multi_file_container");
        let stage = save.join(".stage");
        std::fs::create_dir_all(&stage)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let claims = HashSet::new();
        for picked in [&["a.mkv", "b.mkv"][..], &["a.mkv"][..]] {
            let selected = completion_files(picked);
            let layout = super::compute_completion_layout(super::CompletionLayoutInput {
                save_dir: &save,
                stage_dir: &stage,
                selected_files: &selected,
                all_selected: false,
                is_multi_file_torrent: true,
                custom_name: "我的剧集",
                torrent_root_name: "Pack",
                reuse_top: None,
                reuse_flat: None,
                allow_overwrite: false,
                claimed: &claims,
            })
            .expect("read completion destination");
            let Some(layout) = layout else {
                panic!("layout should be Some");
            };
            assert_eq!(layout.top_level_name, "我的剧集");
            assert!(layout.task_owned_container);
            let destinations: Vec<_> = layout.moves.iter().map(|m| m.dst.clone()).collect();
            let expected: Vec<_> = picked
                .iter()
                .map(|name| save.join("我的剧集").join(name))
                .collect();
            assert_eq!(destinations, expected);
        }

        if let Err(error) = std::fs::remove_dir_all(&save)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    #[test]
    fn completion_layout_single_file_rename_keeps_the_extension() {
        let save = unique_test_dir("single_file_rename_extension");
        let stage = save.join(".stage");
        std::fs::create_dir_all(&stage)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let claims = HashSet::new();
        let selected = completion_files(&["movie.mkv"]);
        for (typed, expected) in [
            ("My Movie", "My Movie.mkv"),
            ("My Movie.mp4", "My Movie.mp4"),
        ] {
            let layout = super::compute_completion_layout(super::CompletionLayoutInput {
                save_dir: &save,
                stage_dir: &stage,
                selected_files: &selected,
                all_selected: true,
                is_multi_file_torrent: false,
                custom_name: typed,
                torrent_root_name: "movie.mkv",
                reuse_top: None,
                reuse_flat: None,
                allow_overwrite: false,
                claimed: &claims,
            })
            .expect("read completion destination");
            let Some(layout) = layout else {
                panic!("layout should be Some");
            };
            assert_eq!(layout.top_level_name, expected, "{typed:?}");
        }

        if let Err(error) = std::fs::remove_dir_all(&save)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    #[test]
    fn accepted_custom_name_trims_sanitizes_and_ignores_blank() {
        assert_eq!(super::accepted_custom_name(None), None);
        assert_eq!(super::accepted_custom_name(Some("   ")), None);
        assert_eq!(
            super::accepted_custom_name(Some("  我的剧集  ")),
            Some("我的剧集".to_owned())
        );
        assert_eq!(
            super::accepted_custom_name(Some("a/b:c")),
            Some("a_b_c".to_owned())
        );
    }

    #[test]
    fn completion_layout_sanitizes_illegal_custom_name_and_discards_dirty_reuse_top() {
        let save = unique_test_dir("sanitize_custom_and_reuse");
        let stage = save.join(".stage");
        std::fs::create_dir_all(&stage)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let claims = HashSet::new();

        // 1. 多文件容器分支：未清洗 custom_name + 存量脏 reuse_top（模拟 0.6.10 升级重试）
        let dirty_name = "Resident Evil Requiem: Deluxe Edition (3 DLCs/Bonuses)";
        let expected_clean = crate::naming::sanitize_filename(dirty_name);
        let multi = completion_files(&["fg-01.bin", "MD5/fitgirl-bins.md5"]);
        let layout = super::compute_completion_layout(super::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &multi,
            all_selected: true,
            is_multi_file_torrent: true,
            custom_name: dirty_name,
            torrent_root_name: dirty_name,
            reuse_top: Some(dirty_name),
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        })
        .expect("compute layout")
        .expect("layout should be Some");
        assert_eq!(layout.top_level_name, expected_clean);
        assert_eq!(
            layout.moves[0].dst,
            save.join(&expected_clean).join("fg-01.bin")
        );

        // 2. 合法去重 reuse_top 仍被正常复用。
        let layout_reuse = super::compute_completion_layout(super::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &multi,
            all_selected: true,
            is_multi_file_torrent: true,
            custom_name: "",
            torrent_root_name: "Movie Pack",
            reuse_top: Some("Movie Pack (1)"),
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        })
        .expect("compute layout")
        .expect("layout should be Some");
        assert_eq!(layout_reuse.top_level_name, "Movie Pack (1)");

        // 3. 单文件分支：非法 custom_name 经清洗且保留扩展名。
        let single = completion_files(&["installer.iso"]);
        let layout_single = super::compute_completion_layout(super::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &single,
            all_selected: true,
            is_multi_file_torrent: false,
            custom_name: "Game: Edition/v2",
            torrent_root_name: "installer.iso",
            reuse_top: Some("Game: Edition/v2.iso"),
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        })
        .expect("compute layout")
        .expect("layout should be Some");
        assert_eq!(layout_single.top_level_name, "Game_ Edition_v2.iso");

        if let Err(error) = std::fs::remove_dir_all(&save)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    #[test]
    fn preflight_completion_destinations_rejects_file_collision_and_cleans_up() {
        let save = unique_test_dir("preflight_destinations");
        std::fs::create_dir_all(&save)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let blocker = save.join("occupied");
        std::fs::write(&blocker, b"file")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

        let moves = vec![
            super::CompletionMove {
                src: save.join(".stage").join("a.bin"),
                dst: save.join("new_dir").join("a.bin"),
                expected_len: 1,
            },
            super::CompletionMove {
                src: save.join(".stage").join("b.bin"),
                dst: blocker.join("b.bin"),
                expected_len: 1,
            },
        ];
        let empty_overwrites = HashSet::new();
        let err = super::preflight_completion_destinations(&moves, &empty_overwrites)
            .expect_err("file blocking parent directory must fail preflight");
        assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
        // 失败时必须回滚已新建的空目录。
        assert!(!save.join("new_dir").exists());

        // overwrite 模式下，待删旧普通文件由 move 阶段先移除，预检不误报。
        let mut overwrites = HashSet::new();
        overwrites.insert(blocker.clone());
        let created = super::preflight_completion_destinations(&moves, &overwrites)
            .expect("overwrite blocker should pass preflight");
        assert!(save.join("new_dir").is_dir());
        super::cleanup_preflight_dirs(&created);
        assert!(!save.join("new_dir").exists());

        if let Err(error) = std::fs::remove_dir_all(&save)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    #[test]
    fn staging_snapshot_and_error_formatting_behave_as_expected() {
        let save = unique_test_dir("staging_snapshot");
        std::fs::create_dir_all(&save)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let file = save.join("payload.bin");
        std::fs::write(&file, b"hello")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let moves = vec![super::CompletionMove {
            src: file.clone(),
            dst: save.join("out.bin"),
            expected_len: 5,
        }];

        let snap1 = super::capture_staging_snapshot(&moves).expect("valid snapshot");
        let snap2 = super::capture_staging_snapshot(&moves).expect("unchanged snapshot");
        assert_eq!(snap1, snap2);

        // 长度变化即判定失效。
        std::fs::write(&file, b"hello!")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        assert!(super::capture_staging_snapshot(&moves).is_none());

        let with_reason = super::format_completion_move_error(
            &save,
            Some("create output directory 'X': os error 123"),
        );
        assert!(with_reason.contains("os error 123"));
        assert!(with_reason.contains(&save.display().to_string()));

        let without_reason = super::format_completion_move_error(&save, None);
        assert!(without_reason.starts_with("已完成但部分文件移动失败;数据保留在 "));

        if let Err(error) = std::fs::remove_dir_all(&save)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    #[test]
    fn completion_layout_all_selected_flat_multi_file_uses_torrent_root() {
        let save = unique_test_dir("flat_multi_root");
        let stage = save.join(".stage");
        std::fs::create_dir_all(&stage)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let selected = completion_files(&["movie.mkv", "subs/en.srt"]);

        let claims = HashSet::new();
        let layout = super::compute_completion_layout(super::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &selected,
            all_selected: true,
            is_multi_file_torrent: true,
            custom_name: "",
            torrent_root_name: "Movie Pack",
            reuse_top: None,
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        })
        .expect("read completion destination");
        let layout = match layout {
            Some(v) => v,
            None => panic!("layout should be Some"),
        };
        let moves = layout.moves;
        let top = layout.top_level_name;

        assert_eq!(top, "Movie Pack");
        assert_eq!(moves.len(), 2);
        assert_eq!(moves[0].src, stage.join("movie.mkv"));
        assert_eq!(moves[0].dst, save.join("Movie Pack").join("movie.mkv"));
        assert_eq!(moves[1].src, stage.join("subs").join("en.srt"));
        assert_eq!(
            moves[1].dst,
            save.join("Movie Pack").join("subs").join("en.srt")
        );

        if let Err(error) = std::fs::remove_dir_all(&save)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    #[test]
    fn completion_layout_all_selected_common_subdir_stays_under_torrent_root() {
        let save = unique_test_dir("common_subdir_root");
        let stage = save.join(".stage");
        std::fs::create_dir_all(&stage)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let selected = completion_files(&["Disc 1/a.bin", "Disc 1/b.bin"]);

        let claims = HashSet::new();
        let layout = super::compute_completion_layout(super::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &selected,
            all_selected: true,
            is_multi_file_torrent: true,
            custom_name: "",
            torrent_root_name: "Movie Pack",
            reuse_top: None,
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        })
        .expect("read completion destination");
        let layout = match layout {
            Some(v) => v,
            None => panic!("layout should be Some"),
        };
        let moves = layout.moves;
        let top = layout.top_level_name;

        assert_eq!(top, "Movie Pack");
        assert_eq!(moves.len(), 2);
        assert_eq!(moves[0].src, stage.join("Disc 1").join("a.bin"));
        assert_eq!(
            moves[0].dst,
            save.join("Movie Pack").join("Disc 1").join("a.bin")
        );
        assert_eq!(
            moves[1].dst,
            save.join("Movie Pack").join("Disc 1").join("b.bin")
        );

        if let Err(error) = std::fs::remove_dir_all(&save)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    #[test]
    fn completion_layout_keeps_inner_dir_named_like_torrent_root() {
        let save = unique_test_dir("same_named_inner_root");
        let stage = save.join(".stage");
        std::fs::create_dir_all(&stage)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let selected = completion_files(&["Torrent/a.bin", "Torrent/b.bin"]);

        let claims = HashSet::new();
        let layout = super::compute_completion_layout(super::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &selected,
            all_selected: true,
            is_multi_file_torrent: true,
            custom_name: "",
            torrent_root_name: "Torrent",
            reuse_top: None,
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        })
        .expect("read completion destination");
        let layout = match layout {
            Some(v) => v,
            None => panic!("layout should be Some"),
        };
        let moves = layout.moves;
        let top = layout.top_level_name;

        assert_eq!(top, "Torrent");
        assert_eq!(
            moves[0].dst,
            save.join("Torrent").join("Torrent").join("a.bin")
        );
        assert_eq!(
            moves[1].dst,
            save.join("Torrent").join("Torrent").join("b.bin")
        );

        if let Err(error) = std::fs::remove_dir_all(&save)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    #[test]
    fn completion_layout_all_selected_flat_multi_file_sanitizes_torrent_root() {
        let save = unique_test_dir("flat_multi_root_sanitize");
        let stage = save.join(".stage");
        std::fs::create_dir_all(&stage)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let selected = completion_files(&["a.bin", "b.bin"]);

        let claims = HashSet::new();
        let layout = super::compute_completion_layout(super::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &selected,
            all_selected: true,
            is_multi_file_torrent: true,
            custom_name: "",
            torrent_root_name: "Bad/Name:01",
            reuse_top: None,
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        })
        .expect("read completion destination");
        let top = match layout {
            Some(v) => v.top_level_name,
            None => panic!("layout should be Some"),
        };

        assert_eq!(top, "Bad_Name_01");
        if let Err(error) = std::fs::remove_dir_all(&save)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    #[test]
    fn completion_layout_multi_file_metainfo_with_one_real_file_keeps_torrent_root() {
        let save = unique_test_dir("multi_meta_one_real_file");
        let stage = save.join(".stage");
        std::fs::create_dir_all(&stage)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let selected = completion_files_with_len(&[("data.bin", 42)]);

        let claims = HashSet::new();
        let layout = super::compute_completion_layout(super::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &selected,
            all_selected: true,
            is_multi_file_torrent: true,
            custom_name: "",
            torrent_root_name: "Torrent",
            reuse_top: None,
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        })
        .expect("read completion destination");
        let layout = match layout {
            Some(v) => v,
            None => panic!("layout should be Some"),
        };

        assert_eq!(layout.top_level_name, "Torrent");
        assert_eq!(layout.moves.len(), 1);
        assert_eq!(layout.moves[0].src, stage.join("data.bin"));
        assert_eq!(layout.moves[0].dst, save.join("Torrent").join("data.bin"));
        assert_eq!(layout.moves[0].expected_len, 42);
        assert!(layout.task_owned_container);

        if let Err(error) = std::fs::remove_dir_all(&save)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    #[test]
    fn display_progress_does_not_reach_total_before_finished() {
        let mut tracker = BtDisplayProgress::default();
        let progress = tracker.update(1000, 1200, 1000, 256, false);
        assert_eq!(progress, 999);
    }

    #[test]
    fn display_progress_can_reach_total_when_finished() {
        let mut tracker = BtDisplayProgress::default();
        let progress = tracker.update(900, 1000, 1000, 256, true);
        assert_eq!(progress, 1000);
    }

    #[test]
    fn display_progress_handles_unknown_total() {
        let mut tracker = BtDisplayProgress::default();
        assert_eq!(tracker.update(0, 12345, 0, 0, false), 12345);
        // Verified bytes below provisional peak stay monotonic; once verified
        // catches up, further progress tracks verified bytes directly.
        assert_eq!(tracker.update(4096, 20000, 0, 0, false), 12345);
        assert_eq!(tracker.update(16384, 50000, 0, 0, false), 16384);
    }

    #[test]
    fn slow_first_piece_never_reports_display_bytes_as_writes_or_stalls() {
        let mut tracker = BtDisplayProgress::default();
        let mut windows = crate::diagnostic_windows::DiagnosticWindows::default();
        let runtime = super::bt_runtime("slow", 8192, None);
        let start = std::time::Instant::now();
        for tick in 0..=6 {
            let now = start + std::time::Duration::from_secs(tick * 10);
            let displayed = tracker.update(0, tick as i64 * 1024, 8192, 4096, false);
            windows.observe_progress(now, &runtime, None, displayed, 1, false);
            assert!(windows.snapshot(now).is_none());
        }
    }

    #[test]
    fn display_progress_ignores_inflated_fetched_bytes_after_first_piece() {
        let mut tracker = BtDisplayProgress::default();
        let total = 74_626_587_128_i64;
        let piece_len = 33_554_432_i64;
        let checked = 70_632_079_360_i64;
        let fetched = 74_720_264_192_i64;
        let progress = tracker.update(checked, fetched, total, piece_len, false);
        assert_eq!(progress, checked);
    }

    #[test]
    fn display_progress_stays_monotonic_when_short_tail_verifies_first() {
        let mut tracker = BtDisplayProgress::default();
        let piece_len = 32 * 1024 * 1024_i64;
        let tail_len = 1024 * 1024_i64;
        let total = 2 * piece_len + tail_len; // 65 MiB: two 32 MiB pieces + 1 MiB tail

        // Provisional activity reaches one piece cap while nothing is verified yet.
        let p0 = tracker.update(0, 10 * 1024 * 1024, total, piece_len, false);
        assert_eq!(p0, 10 * 1024 * 1024);
        let p1 = tracker.update(0, piece_len, total, piece_len, false);
        assert_eq!(p1, piece_len - 1);

        // Short 1 MiB tail verifies first: progress must not jump backward to 1 MiB,
        // and inflated fetched_bytes must not push it past the provisional floor.
        let p2 = tracker.update(tail_len, piece_len + tail_len, total, piece_len, false);
        assert_eq!(p2, piece_len - 1);
        let p3 = tracker.update(tail_len, total + 10 * 1024 * 1024, total, piece_len, false);
        assert_eq!(p3, piece_len - 1);

        // Once the first full piece verifies too (33 MiB checked), tracking hands
        // off monotonically to verified bytes and ignores further fetched inflation.
        let p4 = tracker.update(piece_len + tail_len, total * 2, total, piece_len, false);
        assert_eq!(p4, piece_len + tail_len);

        // Completion reaches exact total_bytes.
        let p5 = tracker.update(total, total * 2, total, piece_len, true);
        assert_eq!(p5, total);

        assert!(p0 <= p1 && p1 <= p2 && p2 <= p3 && p3 <= p4 && p4 <= p5);
    }

    #[test]
    fn display_progress_resets_provisional_floor_when_selection_total_changes() {
        let mut tracker = BtDisplayProgress::default();
        let piece_len = 32 * 1024 * 1024_i64;
        let initial_total = 65 * 1024 * 1024_i64;
        assert_eq!(
            tracker.update(0, piece_len, initial_total, piece_len, false),
            piece_len - 1
        );

        // User narrows file selection to a 10 MiB subset with 2 MiB already verified.
        let new_total = 10 * 1024 * 1024_i64;
        let verified = 2 * 1024 * 1024_i64;
        assert_eq!(
            tracker.update(verified, piece_len * 2, new_total, piece_len, false),
            verified
        );
    }

    #[test]
    fn display_progress_caps_early_fetched_bytes_below_one_piece() {
        let mut tracker = BtDisplayProgress::default();
        let total = 74_626_587_128_i64;
        let piece_len = 33_554_432_i64;
        assert_eq!(
            tracker.update(0, 5_000_000, total, piece_len, false),
            5_000_000
        );
        assert_eq!(
            tracker.update(0, 150_000_000, total, piece_len, false),
            piece_len - 1
        );
        assert_eq!(
            tracker.update(piece_len, 150_000_000, total, piece_len, false),
            piece_len
        );
    }

    #[test]
    fn display_progress_early_fetched_never_reaches_total_on_small_or_single_piece_torrent() {
        let mut single = BtDisplayProgress::default();
        assert_eq!(single.update(0, 500_000, 500_000, 524_288, false), 499_999);

        let mut subset = BtDisplayProgress::default();
        assert_eq!(subset.update(0, 20_000, 10_000, 33_554_432, false), 9_999);

        let mut one_byte = BtDisplayProgress::default();
        assert_eq!(one_byte.update(0, 10, 1, 1, false), 0);
        assert_eq!(one_byte.update(0, 10, 1, 1, true), 1);
    }

    #[test]
    fn display_progress_handles_zero_piece_length_and_negative_inputs() {
        let mut zero_piece = BtDisplayProgress::default();
        assert_eq!(zero_piece.update(0, 1000, 1000, 0, false), 999);

        let mut negative = BtDisplayProgress::default();
        assert_eq!(negative.update(-50, -10, 1000, 256, false), 0);
        assert_eq!(negative.update(-50, 128, 1000, 256, false), 128);
    }

    // -------------------------------------------------------------------------
    // clear_stale_session_state — session.json removed, .bitv/.torrent kept
    // (BUG-BT-RESUME-FROM-ZERO regression).
    // -------------------------------------------------------------------------

    #[test]
    fn clear_stale_session_state_keeps_fastresume_files() {
        let dir = std::env::temp_dir().join(format!(
            "fluxdown_bt_session_test_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ));
        std::fs::create_dir_all(&dir)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let session_json = dir.join("session.json");
        let session_tmp = dir.join("session.json.tmp");
        let bitv = dir.join("d5146f69f1bb6b9d95c8270769ebca7f82c2936a.bitv");
        let torrent = dir.join("d5146f69f1bb6b9d95c8270769ebca7f82c2936a.torrent");
        std::fs::write(&session_json, b"{\"torrents\":{}}")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::write(&session_tmp, b"{}")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::write(&bitv, [0xFFu8; 16]).expect("write bitfield fixture");
        std::fs::write(&torrent, b"d8:announce0:e")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

        super::clear_stale_session_state(&dir);

        // session.json (+ .tmp) must be gone so librqbit does not restore
        // stale torrents; fastresume bitfields and torrent caches must stay.
        assert!(!session_json.exists(), "session.json must be removed");
        assert!(!session_tmp.exists(), "session.json.tmp must be removed");
        assert!(bitv.exists(), ".bitv fastresume bitfield must be preserved");
        assert!(
            torrent.exists(),
            ".torrent metadata cache must be preserved"
        );

        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    // -------------------------------------------------------------------------
    // stage_dir_has_real_data — recursive, fail-safe (BUG-BT-PHANTOM-PIECES).
    // -------------------------------------------------------------------------

    #[cfg(windows)]
    #[test]
    fn set_hidden_rejects_nul_without_changing_prefix() {
        use std::os::windows::fs::MetadataExt;
        let dir = unique_test_dir("hidden_nul");
        std::fs::create_dir_all(&dir).expect("create staging directory");
        let before = std::fs::symlink_metadata(&dir).unwrap().file_attributes();
        let mut invalid = dir.clone().into_os_string();
        invalid.push("\0suffix");
        super::set_hidden(std::path::Path::new(&invalid));
        assert_eq!(
            std::fs::symlink_metadata(&dir).unwrap().file_attributes(),
            before
        );
        super::set_hidden(&dir);
        assert_eq!(
            std::fs::symlink_metadata(&dir).unwrap().file_attributes(),
            before | super::FILE_ATTRIBUTE_HIDDEN
        );
        std::fs::remove_dir_all(&dir).expect("remove staging directory");
    }

    fn unique_test_dir(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!(
            "fluxdown_bt_stage_test_{tag}_{}_{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or(0)
        ))
    }

    #[test]
    fn stage_dir_has_real_data_basic_cases() {
        // Missing directory → no data (the only "safe to act" negative).
        assert!(!super::stage_dir_has_real_data(&unique_test_dir("missing")));

        // Empty directory → no data.
        let empty = unique_test_dir("empty");
        std::fs::create_dir_all(&empty)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        assert!(!super::stage_dir_has_real_data(&empty));

        // Only zero-byte files → no data.
        let zero = unique_test_dir("zero");
        std::fs::create_dir_all(&zero)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::write(zero.join("stub.bin"), b"")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        assert!(!super::stage_dir_has_real_data(&zero));
        let parked = zero.join(format!(
            "{}{}",
            super::FLAT_PRIVATE_PUBLICATION_PREFIX,
            uuid::Uuid::new_v4()
        ));
        std::fs::write(&parked, b"").unwrap();
        assert!(super::stage_dir_has_real_data(&zero));

        // Top-level non-empty file → data.
        let flat = unique_test_dir("flat");
        std::fs::create_dir_all(&flat)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::write(flat.join("file.iso"), b"x")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        assert!(super::stage_dir_has_real_data(&flat));

        for d in [empty, zero, flat] {
            if let Err(error) = std::fs::remove_dir_all(&d)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
            }
        }
    }

    /// Multi-file torrents stage their payload under `<torrent name>/…`; a
    /// top-level-only scan sees just a directory entry (len 0 on Windows) and
    /// would wrongly classify partially-downloaded data as deletable.
    #[test]
    fn stage_dir_has_real_data_finds_nested_files() {
        let dir = unique_test_dir("nested");
        let nested = dir.join("Torrent Name").join("sub");
        std::fs::create_dir_all(&nested)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::write(nested.join("part.mkv"), b"data")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        assert!(super::stage_dir_has_real_data(&dir));
        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    // -------------------------------------------------------------------------
    // verify_pieces_core — completion-time piece re-hash
    // (BUG-BT-PHANTOM-PIECES regression).
    // -------------------------------------------------------------------------

    fn sha1_of(data: &[u8]) -> [u8; 20] {
        use sha1::Digest;
        let mut h = sha1::Sha1::new();
        h.update(data);
        h.finalize().into()
    }

    /// Whole-piece SHA1 against `expected` (`None` = any bytes pass).
    struct Sha1Check {
        hasher: sha1::Sha1,
        expected: Option<[u8; 20]>,
    }

    impl super::PieceCheck for Sha1Check {
        fn update(&mut self, data: &[u8]) {
            sha1::Digest::update(&mut self.hasher, data);
        }

        fn finish(self) -> bool {
            let digest: [u8; 20] = sha1::Digest::finalize(self.hasher).into();
            self.expected.is_none_or(|expected| expected == digest)
        }
    }

    fn sha1_check(expected: Option<[u8; 20]>) -> Sha1Check {
        Sha1Check {
            hasher: sha1::Sha1::default(),
            expected,
        }
    }

    /// Checker of each piece from its SHA1 in `hashes` (missing = hash unknown).
    fn sha1_checks(
        hashes: &[[u8; 20]],
    ) -> impl FnMut(librqbit::ValidPieceIndex) -> Option<Sha1Check> + '_ {
        |piece| hashes.get(piece.get_usize()).map(|h| sha1_check(Some(*h)))
    }

    /// Geometry of a v1 torrent of `total` bytes with 4-byte pieces.
    fn contiguous(total: u64) -> librqbit::Lengths {
        librqbit::Lengths::new(total, 4).expect("lengths")
    }

    /// Layout: one selected 2.5-piece file (piece_length = 4).
    /// All pieces intact → no bad pieces.
    #[test]
    fn verify_pieces_core_accepts_valid_data() {
        let dir = unique_test_dir("verify_ok");
        std::fs::create_dir_all(&dir)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let content = b"0123456789"; // 10 bytes → pieces "0123","4567","89"
        let path = dir.join("data.bin");
        std::fs::write(&path, content)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let hashes = [sha1_of(b"0123"), sha1_of(b"4567"), sha1_of(b"89")];

        let files = [super::VerifyFileSpec {
            source: super::VerifySource::File(path),
            offset: 0,
            len: content.len() as u64,
            selected: true,
        }];
        let outcome =
            super::verify_pieces_core(&contiguous(10), &files, || false, sha1_checks(&hashes));
        assert!(outcome.bad.is_empty(), "bad: {:?}", outcome.bad);
        assert_eq!(outcome.checked, 3);
        assert_eq!(outcome.skipped, 0);

        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    #[tokio::test]
    async fn bt_completion_records_the_actual_output_kind_before_rescan() {
        let root = unique_test_dir("completion_kind");
        std::fs::create_dir_all(root.join("album")).unwrap();
        std::fs::write(root.join("track"), b"audio").unwrap();
        let db = crate::db::Db::connect("sqlite::memory:").await.unwrap();
        for (name, directory) in [("album", true), ("track", false)] {
            db.insert_task(
                name,
                "magnet:?xt=test",
                name,
                &root.to_string_lossy(),
                1,
                5,
                "",
                "",
                "",
                1,
            )
            .await
            .unwrap();
            db.update_task_directory(name, !directory).await.unwrap();
            super::record_completion_kind(&db, name, &root.join(name))
                .await
                .unwrap();
            db.update_task_status(name, 3, "").await.unwrap();
            assert_eq!(
                db.load_task_by_id(name)
                    .await
                    .unwrap()
                    .unwrap()
                    .is_directory,
                directory
            );
        }
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn bt_completion_leases_protect_claim_and_allow_unrelated_publication() {
        let root = unique_test_dir("fresh_completion_claim");
        let stage = root.join(".stage");
        let outputs = ["output.bin", "second.bin"];
        std::fs::create_dir_all(&stage).unwrap();
        for name in outputs {
            std::fs::write(stage.join(name), b"payload").unwrap();
        }
        let db = crate::db::Db::connect("sqlite::memory:").await.unwrap();
        let selected = outputs.map(|name| super::CompletionFileSpec {
            relative_path: name.into(),
            len: 7,
        });
        let plan = super::plan_completion_outputs(
            &db,
            super::CompletionLayoutInput {
                save_dir: &root,
                stage_dir: &stage,
                selected_files: &selected,
                all_selected: false,
                is_multi_file_torrent: true,
                custom_name: "",
                torrent_root_name: "output.bin",
                reuse_top: None,
                reuse_flat: None,
                allow_overwrite: false,
                claimed: &HashSet::new(),
            },
        )
        .await
        .unwrap()
        .unwrap();

        // A no-replace move briefly owns an empty claim at its final path.
        for name in outputs {
            std::fs::File::create_new(root.join(name)).unwrap();
        }
        let incoming = root.join("other.part");
        std::fs::write(&incoming, b"other download").unwrap();
        let policy = crate::file_exists::OverwritePolicy::Any;
        let avoid = HashSet::new();
        for name in outputs {
            assert!(matches!(
                crate::downloader::claim_final_name(&db, &incoming, &root, name, &policy, &avoid)
                    .await,
                Err(crate::downloader::DownloadError::Io(error))
                    if error.kind() == std::io::ErrorKind::WouldBlock
            ));
        }
        let chosen = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            crate::downloader::claim_final_name(
                &db,
                &incoming,
                &root,
                "other.bin",
                &policy,
                &avoid,
            ),
        )
        .await
        .expect("unrelated publisher must not wait for BT completion")
        .unwrap();
        assert_eq!(std::fs::read(root.join(chosen)).unwrap(), b"other download");
        for name in outputs {
            std::fs::rename(stage.join(name), root.join(name)).unwrap();
        }
        drop(plan);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn bt_flat_overwrite_chooses_another_name_for_reused_output() {
        let root = unique_test_dir("linked_flat_overwrite");
        let stage = root.join(".stage");
        std::fs::create_dir_all(&stage).unwrap();
        std::fs::write(stage.join("a.bin"), b"torrent").unwrap();
        std::fs::write(root.join("a.bin"), b"referenced").unwrap();
        std::fs::write(root.join("a (1).bin"), b"collision").unwrap();

        let db = crate::db::Db::connect("sqlite::memory:").await.unwrap();
        let dir = root.to_string_lossy();
        db.insert_task(
            "reference",
            "https://example.test/a",
            "a.bin",
            &dir,
            1,
            10,
            "",
            "",
            "",
            1,
        )
        .await
        .unwrap();
        db.set_exists_decision(
            "reference",
            crate::file_exists::ExistsDecision::Reuse.as_db(),
        )
        .await
        .unwrap();
        db.update_task_status("reference", 3, "").await.unwrap();

        let plan = super::plan_completion_outputs(
            &db,
            super::CompletionLayoutInput {
                save_dir: &root,
                stage_dir: &stage,
                selected_files: &[super::CompletionFileSpec {
                    relative_path: "a.bin".into(),
                    len: 7,
                }],
                all_selected: true,
                is_multi_file_torrent: false,
                custom_name: "",
                torrent_root_name: "a.bin",
                reuse_top: None,
                reuse_flat: None,
                allow_overwrite: true,
                claimed: &HashSet::new(),
            },
        )
        .await
        .unwrap()
        .unwrap();
        assert!(plan.overwrite_dsts.is_empty());
        assert_eq!(plan.layout.top_level_name, "a (2).bin");
        let item = &plan.layout.moves[0];
        super::move_completion_item(&item.src, &item.dst, item.expected_len, false, false, false)
            .unwrap();
        assert_eq!(std::fs::read(&item.dst).unwrap(), b"torrent");
        assert_eq!(std::fs::read(root.join("a.bin")).unwrap(), b"referenced");
        assert_eq!(std::fs::read(root.join("a (1).bin")).unwrap(), b"collision");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn completion_verify_path_falls_back_to_existing_dst_on_retry() {
        let dir = unique_test_dir("verify_retry_dst");
        let stage = dir.join(".stage");
        let save = dir.join("Torrent");
        std::fs::create_dir_all(&stage)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::create_dir_all(&save)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let src = stage.join("a.bin");
        let dst = save.join("a.bin");
        std::fs::write(&src, b"staging residue")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::write(&dst, b"already moved")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

        let completion_move = super::CompletionMove {
            src: src.clone(),
            dst: dst.clone(),
            expected_len: 13,
        };
        let resolved = super::resolve_completion_verify_path(
            src.clone(),
            std::slice::from_ref(&completion_move),
            &HashSet::new(),
        );
        assert_eq!(resolved, src);

        std::fs::remove_file(&src)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let resolved = super::resolve_completion_verify_path(
            src.clone(),
            std::slice::from_ref(&completion_move),
            &HashSet::from([dst.clone()]),
        );
        assert_eq!(resolved, dst);

        let no_retry =
            super::resolve_completion_verify_path(src.clone(), &[completion_move], &HashSet::new());
        assert_eq!(no_retry, stage.join("a.bin"));

        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    #[test]
    fn completion_move_retry_overwrites_unverified_dst_from_staged_src() {
        let dir = unique_test_dir("retry_stale_dst_from_src");
        let stage = dir.join(".stage");
        let save = dir.join("Torrent");
        std::fs::create_dir_all(&stage)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::create_dir_all(&save)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let src = stage.join("a.bin");
        let dst = save.join("a.bin");
        std::fs::write(&src, b"fresh complete payload")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::write(&dst, b"stale")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

        let outcome = super::move_completion_item(
            &src,
            &dst,
            b"fresh complete payload".len() as u64,
            true,
            true,
            false,
        );
        match outcome {
            Ok(super::CompletionMoveOutcome::Moved) => {}
            other => panic!("unexpected completion move outcome: {other:?}"),
        }
        assert_eq!(
            std::fs::read(&dst).unwrap_or_default(),
            b"fresh complete payload"
        );
        assert!(!src.exists(), "staged src should be moved out");

        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    #[test]
    fn completion_move_retry_accepts_verified_dst_when_src_residue_remains() {
        let dir = unique_test_dir("retry_src_dst_residue");
        let stage = dir.join(".stage");
        let save = dir.join("Torrent");
        std::fs::create_dir_all(&stage)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::create_dir_all(&save)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let src = stage.join("a.bin");
        let dst = save.join("a.bin");
        std::fs::write(&src, b"payload")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::write(&dst, b"payload")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

        let outcome =
            super::move_completion_item(&src, &dst, b"payload".len() as u64, true, true, true);
        match outcome {
            Ok(super::CompletionMoveOutcome::PriorSuccess) => {}
            other => panic!("unexpected completion move outcome: {other:?}"),
        }
        assert_eq!(std::fs::read(&dst).unwrap_or_default(), b"payload");
        assert!(
            !src.exists(),
            "verified prior success should clean staging residue when possible"
        );

        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    #[test]
    fn completion_move_retry_rejects_verified_dst_with_wrong_length() {
        let dir = unique_test_dir("retry_dst_wrong_len");
        let stage = dir.join(".stage");
        let save = dir.join("Torrent");
        std::fs::create_dir_all(&stage)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::create_dir_all(&save)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let src = stage.join("a.bin");
        let dst = save.join("a.bin");
        std::fs::write(&dst, b"payload plus trailing bytes")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

        let outcome =
            super::move_completion_item(&src, &dst, b"payload".len() as u64, true, true, true);
        match outcome {
            Ok(super::CompletionMoveOutcome::MissingSource) => {}
            other => panic!("oversized dst must not be accepted: {other:?}"),
        }

        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    #[test]
    fn completion_move_retry_accepts_verified_zero_length_dst() {
        let dir = unique_test_dir("retry_dst_zero_len");
        let stage = dir.join(".stage");
        let save = dir.join("Torrent");
        std::fs::create_dir_all(&stage)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::create_dir_all(&save)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let src = stage.join("empty.bin");
        let dst = save.join("empty.bin");
        std::fs::write(&dst, b"")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

        let outcome = super::move_completion_item(&src, &dst, 0, true, true, true);
        match outcome {
            Ok(super::CompletionMoveOutcome::PriorSuccess) => {}
            other => panic!("zero-length dst with exact length should be accepted: {other:?}"),
        }

        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    /// A zero-filled hole in the middle of otherwise-valid data must be
    /// reported as exactly that bad piece — the incident scenario where a
    /// stale .bitv claimed pieces whose staging data had been lost.
    #[test]
    fn verify_pieces_core_detects_zero_filled_pieces() {
        let dir = unique_test_dir("verify_zero");
        std::fs::create_dir_all(&dir)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let good = b"0123456789";
        // Piece 1 ("4567") zeroed out on disk.
        let on_disk = b"0123\0\0\0\089";
        let path = dir.join("data.bin");
        std::fs::write(&path, on_disk)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let hashes = [sha1_of(b"0123"), sha1_of(b"4567"), sha1_of(b"89")];

        let files = [super::VerifyFileSpec {
            source: super::VerifySource::File(path),
            offset: 0,
            len: good.len() as u64,
            selected: true,
        }];
        let outcome =
            super::verify_pieces_core(&contiguous(10), &files, || false, sha1_checks(&hashes));
        assert_eq!(outcome.bad, vec![1]);
        assert_eq!(outcome.checked, 2);

        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    /// A missing or truncated selected file makes its pieces provably bad
    /// (read failure), unlike librqbit's Windows pread_exact which silently
    /// succeeds past EOF.
    #[test]
    fn verify_pieces_core_flags_missing_and_truncated_files() {
        let dir = unique_test_dir("verify_missing");
        std::fs::create_dir_all(&dir)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

        // Missing file entirely.
        let files = [super::VerifyFileSpec {
            source: super::VerifySource::File(dir.join("nonexistent.bin")),
            offset: 0,
            len: 10,
            selected: true,
        }];
        let outcome = super::verify_pieces_core(
            &contiguous(10),
            &files,
            || false,
            |_| Some(sha1_check(None)),
        );
        assert_eq!(outcome.bad, vec![0, 1, 2]);

        // Truncated file: only 5 of 10 bytes on disk → pieces 1 and 2
        // unreadable; piece 0 readable (hash check decides it).
        let path = dir.join("short.bin");
        std::fs::write(&path, b"01234")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let files = [super::VerifyFileSpec {
            source: super::VerifySource::File(path),
            offset: 0,
            len: 10,
            selected: true,
        }];
        let outcome = super::verify_pieces_core(
            &contiguous(10),
            &files,
            || false,
            |piece| {
                Some(sha1_check(Some(if piece.get() == 0 {
                    sha1_of(b"0123")
                } else {
                    [0; 20]
                })))
            },
        );
        assert_eq!(outcome.bad, vec![1, 2]);
        assert_eq!(outcome.checked, 1);

        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    /// Pieces that overlap no selected file are skipped, while a piece
    /// straddling the selected/unselected boundary is still required —
    /// matching librqbit's chunk-tracker selection rule so the repair loop
    /// never demands pieces the engine does not promise.
    #[test]
    fn verify_pieces_core_skips_unselected_only_pieces() {
        let dir = unique_test_dir("verify_sel");
        std::fs::create_dir_all(&dir)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let sel = dir.join("selected.bin");
        let unsel = dir.join("unselected.bin");
        // piece_length 4: file A = 6 bytes (pieces 0, 1), file B = 6 bytes
        // (pieces 1, 2).  Piece 1 straddles both; piece 2 is B-only.
        std::fs::write(&sel, b"AAAAAA")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::write(&unsel, b"BBBBBB")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let hashes = [sha1_of(b"AAAA"), sha1_of(b"AABB"), sha1_of(b"BBBB")];

        let files = [
            super::VerifyFileSpec {
                source: super::VerifySource::File(sel),
                offset: 0,
                len: 6,
                selected: true,
            },
            super::VerifyFileSpec {
                source: super::VerifySource::File(unsel),
                offset: 6,
                len: 6,
                selected: false,
            },
        ];
        let outcome =
            super::verify_pieces_core(&contiguous(12), &files, || false, sha1_checks(&hashes));
        assert!(outcome.bad.is_empty(), "bad: {:?}", outcome.bad);
        assert_eq!(outcome.checked, 2, "pieces 0 and 1 are required");
        assert_eq!(outcome.skipped, 1, "piece 2 overlaps no selected file");

        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    /// BEP-47 padding files contribute virtual zero bytes without any disk I/O.
    #[test]
    fn verify_pieces_core_hashes_padding_as_zeros() {
        let dir = unique_test_dir("verify_pad");
        std::fs::create_dir_all(&dir)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let path = dir.join("data.bin");
        std::fs::write(&path, b"XY")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        // Layout: 2-byte real file + 2-byte padding → one piece "XY\0\0".
        let hashes = [sha1_of(b"XY\0\0")];

        let files = [
            super::VerifyFileSpec {
                source: super::VerifySource::File(path),
                offset: 0,
                len: 2,
                selected: true,
            },
            super::VerifyFileSpec {
                source: super::VerifySource::Zeros,
                offset: 2,
                len: 2,
                selected: false,
            },
        ];
        let outcome =
            super::verify_pieces_core(&contiguous(4), &files, || false, sha1_checks(&hashes));
        assert!(outcome.bad.is_empty(), "bad: {:?}", outcome.bad);
        assert_eq!(outcome.checked, 1);

        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    /// v2-only layout: every file starts on a piece boundary and its last
    /// piece is short; a damaged byte is attributed to the right piece and file.
    #[test]
    fn verify_pieces_core_follows_piece_aligned_files() {
        let dir = unique_test_dir("verify_aligned");
        std::fs::create_dir_all(&dir)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let a = dir.join("a.bin");
        let b = dir.join("b.bin");
        std::fs::write(&a, b"AAAAAA")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::write(&b, b"BBX")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        // a = pieces 0 ("AAAA") and 1 ("AA", short); b starts at offset 8 = piece 2.
        let lengths = librqbit::Lengths::new_aligned([6, 0, 3], 4).expect("lengths");
        let hashes = [sha1_of(b"AAAA"), sha1_of(b"AA"), sha1_of(b"BBB")];
        let files = [
            super::VerifyFileSpec {
                source: super::VerifySource::File(a),
                offset: 0,
                len: 6,
                selected: true,
            },
            super::VerifyFileSpec {
                source: super::VerifySource::File(dir.join("empty.bin")),
                offset: 8,
                len: 0,
                selected: true,
            },
            super::VerifyFileSpec {
                source: super::VerifySource::File(b),
                offset: 8,
                len: 3,
                selected: true,
            },
        ];
        let outcome = super::verify_pieces_core(&lengths, &files, || false, sha1_checks(&hashes));
        assert_eq!(outcome.bad, vec![2]);
        assert_eq!(outcome.checked, 2);
        assert_eq!(outcome.damaged_files, vec![2]);

        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    /// A piece whose hash is not known yet (v2 piece layer not fetched) is
    /// skipped, never reported bad: the repair path could not fix it anyway.
    #[test]
    fn verify_pieces_core_skips_pieces_without_a_known_hash() {
        let dir = unique_test_dir("verify_unknown");
        std::fs::create_dir_all(&dir)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let path = dir.join("data.bin");
        std::fs::write(&path, b"0123XXXX89")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let files = [super::VerifyFileSpec {
            source: super::VerifySource::File(path),
            offset: 0,
            len: 10,
            selected: true,
        }];
        let outcome = super::verify_pieces_core(
            &contiguous(10),
            &files,
            || false,
            |piece| match piece.get() {
                0 => Some(sha1_check(Some(sha1_of(b"0123")))),
                2 => Some(sha1_check(Some(sha1_of(b"89")))),
                _ => None,
            },
        );
        assert!(outcome.bad.is_empty(), "bad: {:?}", outcome.bad);
        assert_eq!((outcome.checked, outcome.skipped), (2, 1));

        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    /// info_hash_hex derives the hash from magnet URLs (used to address the
    /// {hash}.bitv fastresume file before add_torrent).
    #[test]
    fn torrent_source_info_hash_from_magnet() {
        let src = super::TorrentSource::Magnet(
            "magnet:?xt=urn:btih:d5146f69f1bb6b9d95c8270769ebca7f82c2936a&dn=x".to_string(),
        );
        assert_eq!(
            src.info_hash_hex().as_deref(),
            Some("d5146f69f1bb6b9d95c8270769ebca7f82c2936a")
        );
        let bad = super::TorrentSource::Magnet("magnet:?dn=nohash".to_string());
        assert_eq!(bad.info_hash_hex(), None);
        // 纯 v2 磁力：会话标识 = SHA-256 截断到 20 字节；同时带 btih（混合）时取 btih。
        let v2 = "ab".repeat(16) + &"cd".repeat(16);
        let src = super::TorrentSource::Magnet(format!("magnet:?xt=urn:btmh:1220{v2}&dn=x"));
        assert_eq!(src.info_hash_hex().as_deref(), v2.get(..40));
        let src = super::TorrentSource::Magnet(format!(
            "magnet:?xt=urn:btih:d5146f69f1bb6b9d95c8270769ebca7f82c2936a&xt=urn:btmh:1220{v2}"
        ));
        assert_eq!(
            src.info_hash_hex().as_deref(),
            Some("d5146f69f1bb6b9d95c8270769ebca7f82c2936a")
        );
    }

    /// I2P 设置 → 会话选项：关闭时不建；SAM 地址按主机 + 端口解析，混合模式透传；解析不出
    /// 地址时关闭 I2P 而不是让会话建不起来。
    #[test]
    fn i2p_settings_map_to_session_options() {
        let mut config = crate::bt_config::BtConfig::default();
        assert!(super::i2p_options(&config).is_none(), "off by default");
        config.i2p_enabled = true;
        config.i2p_sam_host = " 127.0.0.1 ".to_owned();
        config.i2p_sam_port = 7657;
        config.i2p_mixed = true;
        let options = super::i2p_options(&config).expect("enabled");
        assert_eq!(options.sam_addr, "127.0.0.1:7657".parse().expect("addr"));
        assert!(options.mixed_mode);
    }

    const NORM_HASH: &str = "d5146f69f1bb6b9d95c8270769ebca7f82c2936a";

    fn parsed_hash(url: &str) -> Option<String> {
        librqbit::Magnet::parse(&super::normalize_magnet(url))
            .ok()?
            .as_id20()
            .map(|id| id.as_string())
    }

    /// 已规范的磁力（含混合 v1/v2、tracker、大写 hex）不得被改写：逐字节原样借出。
    #[test]
    fn normalize_magnet_keeps_canonical_links_untouched() {
        for url in [
            "magnet:?xt=urn:btih:d5146f69f1bb6b9d95c8270769ebca7f82c2936a&dn=a%20b&tr=udp%3A%2F%2Ft%3A1",
            "magnet:?xt=urn:btih:D5146F69F1BB6B9D95C8270769EBCA7F82C2936A",
            "magnet:?xt=urn:btih:d5146f69f1bb6b9d95c8270769ebca7f82c2936a&xt=urn:btmh:1220aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "https://example.com/a?xt=urn:sha1:abc",
            "magnet:?dn=nohash",
        ] {
            assert!(
                matches!(super::normalize_magnet(url), std::borrow::Cow::Borrowed(same) if same == url),
                "{url}"
            );
        }
    }

    /// 没有任何 BT `xt` 的磁力原样交给 librqbit（行为与规范化前一致）。
    #[test]
    fn normalize_magnet_without_bt_hash_is_unchanged() {
        let url = "magnet:?xt=urn:ed2k:31d6cfe0d16ae931b73c59d7e0c089c0&dn=x";
        assert_eq!(super::normalize_magnet(url), url);
        assert_eq!(parsed_hash(url), None);
    }

    /// 多协议磁力（BT 与 ed2k / sha1 / aich 等并列，任意顺序）去掉非 BT `xt` 后可解析，
    /// 其余参数原样保留。
    #[test]
    fn normalize_magnet_drops_foreign_exact_topics() {
        let before = format!(
            "magnet:?xt=urn:sha1:3I42H3S6NNFQ2MSVX7XZKYAYSCX5QBYJ&xt=urn:btih:{NORM_HASH}&dn=sample&tr=udp%3A%2F%2Ft%3A1"
        );
        let after = format!(
            "magnet:?xt=urn:btih:{NORM_HASH}&xt=urn:ed2k:31d6cfe0d16ae931b73c59d7e0c089c0&xt=urn:aich:abc&xt=urn:btmh:1114abcd"
        );
        assert_eq!(
            super::normalize_magnet(&before),
            format!("magnet:?xt=urn:btih:{NORM_HASH}&dn=sample&tr=udp%3A%2F%2Ft%3A1")
        );
        for url in [&before, &after] {
            assert!(
                librqbit::Magnet::parse(url).is_err(),
                "librqbit rejects raw {url}"
            );
            assert_eq!(parsed_hash(url).as_deref(), Some(NORM_HASH), "{url}");
        }
        let parsed = librqbit::Magnet::parse(&super::normalize_magnet(&before)).expect("parse");
        assert_eq!(parsed.name.as_deref(), Some("sample"));
        assert_eq!(parsed.trackers, ["udp://t:1"]);
    }

    /// 大写前缀 / 键 / 协议头、小写 base32、百分号编码的 `xt` 都规范到 librqbit 可解析。
    #[test]
    fn normalize_magnet_fixes_case_and_encoding() {
        for url in [
            format!("magnet:?xt=urn:BTIH:{NORM_HASH}"),
            format!("magnet:?XT=URN:BTIH:{NORM_HASH}&dn=x"),
            format!("MAGNET:?xt=urn:btih:{NORM_HASH}"),
            format!("magnet:?xt=urn%3Abtih%3A{NORM_HASH}"),
            "magnet:?xt=urn:btih:2ukg62prxnvz3foie4dwt26kp6bmfe3k".to_owned(),
        ] {
            assert_eq!(parsed_hash(&url).as_deref(), Some(NORM_HASH), "{url}");
        }
        let source = super::TorrentSource::Magnet(format!(
            "magnet:?xt=urn:ed2k:31d6cfe0d16ae931b73c59d7e0c089c0&xt=urn:BTIH:{NORM_HASH}"
        ));
        assert_eq!(source.info_hash_hex().as_deref(), Some(NORM_HASH));
    }

    // -------------------------------------------------------------------------
    // move_path 三级降级链 + 完成幂等哨兵 (BUG-BT-DIR-RENAME-2X)。
    // -------------------------------------------------------------------------

    /// 核心回归守卫(Windows):目录内存在打开的子文件句柄(FULL share =
    /// Rust/librqbit 默认)时,目录 rename 失败,move_path 必须经逐文件
    /// rename 降级成功——且是 rename(零拷贝)而非 copy。
    /// 判别法:move 后经原句柄写入,dst 文件长度反映写入 ⟹ 同一底层文件。
    #[cfg(windows)]
    #[test]
    fn move_path_dir_falls_back_per_file_with_open_handle() {
        use std::io::{Seek, Write};
        let base = unique_test_dir("fallback");
        let src_top = base.join("src").join("Torrent");
        std::fs::create_dir_all(src_top.join("sub"))
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let file_path = src_top.join("sub").join("file.bin");
        std::fs::write(&file_path, vec![0x55u8; 4096]).expect("write held-file fixture");
        std::fs::write(src_top.join("a.bin"), b"aaaa")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let dst_top = base.join("dst").join("Torrent");
        std::fs::create_dir_all(base.join("dst"))
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

        // FULL-share 打开(read+write:只读句柄无法用于写入判别)。
        let mut handle = match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&file_path)
        {
            Ok(h) => h,
            Err(e) => panic!("open handle: {e}"),
        };

        let result = super::move_path(&src_top, &dst_top);
        assert!(result.is_ok(), "move_path failed: {result:?}");
        // dst 结构完整。
        assert!(dst_top.join("sub").join("file.bin").exists());
        assert!(dst_top.join("a.bin").exists());
        // src 骨架消失。
        assert!(!src_top.exists(), "src skeleton should be removed");

        // rename/copy 判别:句柄开于 pos=0,先 seek 到末尾再追加 4096 字节
        // → 若 dst 是同一底层文件(rename),其长度增长;copy 快照不受影响。
        handle
            .seek(std::io::SeekFrom::End(0))
            .expect("seek held file");
        handle.write_all(&[0xAAu8; 4096]).expect("write held file");
        handle.flush().expect("flush held file");
        drop(handle);
        let dst_len = std::fs::metadata(dst_top.join("sub").join("file.bin"))
            .map(|m| m.len())
            .unwrap_or(0);
        assert_eq!(
            dst_len, 8192,
            "dst must be the SAME underlying file (rename), not a copy snapshot"
        );

        if let Err(error) = std::fs::remove_dir_all(&base)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    /// 瞬时独占锁(share_mode(0),AV 风格)释放后,move_file 在重试预算内
    /// 以 rename 成功。判别法:share=0 与任何第二句柄互斥,不能用句柄写入
    /// 法——改用 creation time(rename 保留、copy 产生新文件不保留)。
    #[cfg(windows)]
    #[test]
    fn move_file_retries_transient_lock() {
        use std::os::windows::fs::OpenOptionsExt;
        let base = unique_test_dir("retry");
        std::fs::create_dir_all(&base)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let src = base.join("locked.bin");
        std::fs::write(&src, vec![1u8; 1024]).expect("write locked-file fixture");
        let src_created = std::fs::metadata(&src)
            .and_then(|m| m.created())
            .expect("source creation time");

        let src_clone = src.clone();
        let locker = std::thread::spawn(move || {
            // share_mode(0):完全独占——rename 期间报 ERROR_SHARING_VIOLATION。
            let f = std::fs::OpenOptions::new()
                .read(true)
                .share_mode(0)
                .open(&src_clone);
            std::thread::sleep(std::time::Duration::from_millis(300));
            drop(f);
        });
        // 让 locker 先拿到句柄。
        std::thread::sleep(std::time::Duration::from_millis(50));

        let dst = base.join("moved.bin");
        let mut budget = super::RETRY_SLEEP_BUDGET;
        // replace=true(容器 merge 子文件语义):本测试判别 rename vs copy 用
        // creation time,claim 占位(replace=false)会因 NTFS tunneling 污染
        // 判别;瞬时锁重试逻辑与占名协议正交。
        let result = super::move_file(&src, &dst, &mut budget, true);
        locker.join().expect("lock holder must not panic");

        assert!(result.is_ok(), "move_file failed: {result:?}");
        assert!(dst.exists() && !src.exists());
        // creation time 一致 ⟹ rename(同一文件);copy 会新建文件。
        let dst_created = std::fs::metadata(&dst)
            .and_then(|m| m.created())
            .expect("destination creation time");
        assert_eq!(
            src_created, dst_created,
            "creation time must survive (rename), copy would mint a new one"
        );
        if let Err(error) = std::fs::remove_dir_all(&base)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    /// copy 成功但 remove_file(src) 被第三方句柄(可读不可删)阻塞时,
    /// move_file 必须返回 Ok(dst 已是完整副本)——防"伪失败"把整次
    /// completion 标 ERROR 触发无谓重验重下。
    #[cfg(windows)]
    #[test]
    fn move_file_copy_succeeds_remove_blocked_returns_ok() {
        use std::os::windows::fs::OpenOptionsExt;
        let base = unique_test_dir("copyok");
        std::fs::create_dir_all(&base)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let src = base.join("held.bin");
        std::fs::write(&src, vec![7u8; 2048]).expect("write readable-file fixture");

        // share = READ only(无 DELETE):rename 报 32、copy 可读、remove 失败。
        let holder = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1) // FILE_SHARE_READ
            .open(&src);
        assert!(holder.is_ok());

        let dst = base.join("copied.bin");
        let mut budget = 0u32; // 预算清零:立即走 copy 兜底
        let result = super::move_file(&src, &dst, &mut budget, false);
        assert!(result.is_ok(), "copy-succeeded case must be Ok: {result:?}");
        assert_eq!(
            std::fs::metadata(&dst).map(|m| m.len()).unwrap_or(0),
            2048,
            "dst must be a complete copy"
        );
        // src 残留(由 staging 清理兜底)——行为符合设计。
        assert!(src.exists());
        drop(holder);
        if let Err(error) = std::fs::remove_dir_all(&base)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    /// dst 不可达(父目录缺失)时 move_file 干净失败:返回 Err、src 完整
    /// 可重试、无任何 dst 残留。
    ///
    /// 注:本测试中 copy 在创建目标文件之前即失败(NotFound),不产生
    /// 半成品——`move_file` 内清理行(copy 中途失败删 dst)针对的是
    /// ENOSPC/覆盖写失败等真正的中途失败,单测无法可靠构造(需磁盘满),
    /// 该防线由代码审查与 saturating 语义保证。
    #[test]
    fn move_file_fails_cleanly_when_dst_unreachable() {
        let base = unique_test_dir("cleanup");
        std::fs::create_dir_all(&base)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let src = base.join("data.bin");
        std::fs::write(&src, vec![3u8; 512]).expect("write move-failure fixture");
        // dst 指向不存在的父目录深处 → rename 与 copy 双双失败。
        let dst = base.join("no_such_parent").join("data.bin");

        let mut budget = 0u32;
        let result = super::move_file(&src, &dst, &mut budget, false);
        assert!(result.is_err(), "must fail when dst parent missing");
        assert!(!dst.exists(), "no partial dst may remain");
        assert!(src.exists(), "src must stay intact for retry");
        if let Err(error) = std::fs::remove_dir_all(&base)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    // -------------------------------------------------------------------------
    // move_file — replace=false claim semantics + replace=true merge overwrite
    // (atomic claim protocol closing the REPLACE rename TOCTOU window).
    // -------------------------------------------------------------------------

    #[test]
    fn move_file_replace_false_dst_exists_fails_preserves_both() {
        let base = unique_test_dir("claim_exists");
        std::fs::create_dir_all(&base)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let src = base.join("src.bin");
        let dst = base.join("dst.bin");
        std::fs::write(&src, b"incoming")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::write(&dst, b"original")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

        let mut budget = 0u32;
        let result = super::move_file(&src, &dst, &mut budget, false);
        match result {
            Err(e) => assert_eq!(e.kind(), std::io::ErrorKind::AlreadyExists),
            Ok(()) => panic!("replace=false must not overwrite an occupied dst"),
        }
        assert_eq!(std::fs::read(&dst).unwrap_or_default(), b"original");
        assert_eq!(std::fs::read(&src).unwrap_or_default(), b"incoming");
        if let Err(error) = std::fs::remove_dir_all(&base)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    #[test]
    fn move_file_replace_false_dst_free_succeeds() {
        let base = unique_test_dir("claim_free");
        std::fs::create_dir_all(&base)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let src = base.join("src.bin");
        let dst = base.join("dst.bin");
        std::fs::write(&src, b"payload")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

        let mut budget = 0u32;
        let result = super::move_file(&src, &dst, &mut budget, false);
        assert!(
            result.is_ok(),
            "replace=false must succeed on a free dst: {result:?}"
        );
        assert_eq!(std::fs::read(&dst).unwrap_or_default(), b"payload");
        assert!(!src.exists(), "src must be gone after a successful move");
        if let Err(error) = std::fs::remove_dir_all(&base)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    #[test]
    fn move_file_replace_true_dst_exists_overwrites() {
        let base = unique_test_dir("merge_overwrite");
        std::fs::create_dir_all(&base)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let src = base.join("src.bin");
        let dst = base.join("dst.bin");
        std::fs::write(&src, b"new-content")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::write(&dst, b"stale")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

        let mut budget = 0u32;
        let result = super::move_file(&src, &dst, &mut budget, true);
        assert!(
            result.is_ok(),
            "replace=true must overwrite dst: {result:?}"
        );
        assert_eq!(std::fs::read(&dst).unwrap_or_default(), b"new-content");
        if let Err(error) = std::fs::remove_dir_all(&base)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    /// I-5 回归:status==3 + staging 残留与 save_dir 已有完整产物同名
    /// (move 循环全部成功后,"copy 成功 remove 被阻塞"留下的副本)时,
    /// rescue 必须丢弃残留,绝不 dedup 成 `Torrent (1)` 再覆写 DB 指针
    /// (那会让真实产物变成无引用孤儿)。fast path 与 fallback 均须防御。
    #[test]
    fn rescue_drops_residue_when_product_already_in_save_dir() {
        let save = unique_test_dir("rescue_residue");
        let task_id = "residue-task-01";
        // save_dir 内已有完整产物(3 文件)。
        let product = save.join("Torrent");
        std::fs::create_dir_all(product.join("sub"))
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::write(product.join("a.bin"), b"complete-a")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::write(product.join("b.bin"), b"complete-b")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::write(product.join("sub").join("c.bin"), b"complete-c")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        // staging 内同名残留(仅含 1 个文件的副本)。
        let stage = super::bt_stage_dir(&save.to_string_lossy(), task_id);
        let residue = stage.join("Torrent");
        std::fs::create_dir_all(&residue)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::write(residue.join("a.bin"), b"complete-a")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

        let input = vec![(
            task_id.to_string(),
            save.to_string_lossy().into_owned(),
            "Torrent".to_string(),
        )];
        let updates = super::rescue_stranded_staging_files(&input, &HashMap::new());

        assert!(
            updates.is_empty(),
            "residue must not produce DB updates (would repoint file_name)"
        );
        assert!(
            !save.join("Torrent (1)").exists(),
            "residue must never be dedup-moved to 'Torrent (1)'"
        );
        // 完整产物原封不动。
        assert_eq!(
            std::fs::read(product.join("a.bin")).unwrap_or_default(),
            b"complete-a"
        );
        assert_eq!(
            std::fs::read(product.join("sub").join("c.bin")).unwrap_or_default(),
            b"complete-c"
        );
        // staging 连同残留被清理。
        assert!(!stage.exists(), "staging residue should be dropped");
        if let Err(error) = std::fs::remove_dir_all(&save)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    #[test]
    fn rescue_drops_fallback_residue_when_container_child_already_landed() {
        let save = unique_test_dir("rescue_container_child_residue");
        let task_id = "container-residue-01";
        let product = save.join("Movie Pack");
        std::fs::create_dir_all(&product)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::write(product.join("movie.mkv"), b"complete-movie")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

        let stage = super::bt_stage_dir(&save.to_string_lossy(), task_id);
        std::fs::create_dir_all(&stage)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::write(stage.join("movie.mkv"), b"complete-movie")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

        let input = vec![(
            task_id.to_string(),
            save.to_string_lossy().into_owned(),
            "Movie Pack".to_string(),
        )];
        let updates = super::rescue_stranded_staging_files(&input, &HashMap::new());

        assert!(
            updates.is_empty(),
            "container child residue must not repoint DB file_name"
        );
        assert!(
            !save.join("movie.mkv").exists(),
            "container child residue must not be moved into save_dir root"
        );
        assert_eq!(
            std::fs::read(product.join("movie.mkv")).unwrap_or_default(),
            b"complete-movie"
        );
        assert!(!stage.exists(), "staging residue should be dropped");
        if let Err(error) = std::fs::remove_dir_all(&save)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    /// 哨兵复用:reuse_top 指向 save_dir 内已存在的**目录**(上次部分移动
    /// 的自身产物)时,container 分支复用同名(merge 继续)而不 dedup 成
    /// `Torrent (1)`;被外部占用为**文件**时放弃哨兵退回 fresh dedup
    /// (防御 Windows rename(dir,file) 静默吞文件)。
    #[test]
    fn completion_layout_reuses_sentinel_top() {
        let save = unique_test_dir("sentinel");
        let stage = save.join(".stage");
        std::fs::create_dir_all(&stage)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let selected = completion_files(&["Torrent/a.bin", "Torrent/sub/b.bin"]);
        let claims = HashSet::new();

        // Case 1: dst 是目录(自身上次产物)→ 复用。
        std::fs::create_dir_all(save.join("Torrent"))
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let layout = super::compute_completion_layout(super::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &selected,
            all_selected: true,
            is_multi_file_torrent: true,
            custom_name: "",
            torrent_root_name: "Torrent",
            reuse_top: Some("Torrent"),
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        })
        .expect("read completion destination");
        let top = match layout {
            Some(v) => v.top_level_name,
            None => panic!("layout should be Some"),
        };
        assert_eq!(top, "Torrent", "existing dir must be reused, not deduped");

        // Case 2: dst 被外部占用为文件 → 放弃哨兵,fresh dedup。
        std::fs::remove_dir_all(save.join("Torrent"))
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::write(save.join("Torrent"), b"unrelated user file")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let layout = super::compute_completion_layout(super::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &selected,
            all_selected: true,
            is_multi_file_torrent: true,
            custom_name: "",
            torrent_root_name: "Torrent",
            reuse_top: Some("Torrent"),
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        })
        .expect("read completion destination");
        let top = match layout {
            Some(v) => v.top_level_name,
            None => panic!("layout should be Some"),
        };
        assert_ne!(
            top, "Torrent",
            "sentinel name occupied by a FILE must not be reused (would swallow it)"
        );

        // Case 3: 无哨兵 → 既有 dedup 行为(名字避开已存在文件)。
        let layout = super::compute_completion_layout(super::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &selected,
            all_selected: true,
            is_multi_file_torrent: true,
            custom_name: "",
            torrent_root_name: "Torrent",
            reuse_top: None,
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        })
        .expect("read completion destination");
        let top = match layout {
            Some(v) => v.top_level_name,
            None => panic!("layout should be Some"),
        };
        assert_eq!(top, "Torrent (1)");

        if let Err(error) = std::fs::remove_dir_all(&save)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    /// rescue 必须把"与 current_file_name 精确同名的空壳目录"(fast-path
    /// 命中场景,逐文件降级 move 后的残留骨架)删除而非当数据移动——
    /// 否则 dedup 会把空壳移成 `<name> (1)/` 并污染 DB file_name。
    #[test]
    fn rescue_skips_empty_shell_dirs() {
        let save = unique_test_dir("rescue_shell");
        let task_id = "shelltask-0001";
        let stage = super::bt_stage_dir(&save.to_string_lossy(), task_id);
        // 空壳:与 current_file_name 同名、只含空目录树。
        std::fs::create_dir_all(stage.join("Torrent").join("sub"))
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

        let input = vec![(
            task_id.to_string(),
            save.to_string_lossy().into_owned(),
            "Torrent".to_string(),
        )];
        let updates = super::rescue_stranded_staging_files(&input, &HashMap::new());

        assert!(
            updates.is_empty(),
            "empty shell must not produce DB updates"
        );
        assert!(
            !save.join("Torrent").exists() && !save.join("Torrent (1)").exists(),
            "empty shell must not be moved into save_dir"
        );
        assert!(!stage.exists(), "staging dir should be cleaned up");
        if let Err(error) = std::fs::remove_dir_all(&save)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    /// 大 N 降级路径正确性(500 文件 x 3 层嵌套)。打印耗时供人工确认,
    /// 不做硬性时间断言(CI 计时不稳)。
    #[test]
    fn move_dir_recursive_large_n() {
        let base = unique_test_dir("large_n");
        let src = base.join("src");
        for i in 0..5 {
            for j in 0..10 {
                let dir = src.join(format!("d{i}")).join(format!("e{j}"));
                std::fs::create_dir_all(&dir)
                    .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
                for k in 0..10 {
                    std::fs::write(dir.join(format!("f{k}.bin")), [i as u8, j as u8, k as u8])
                        .unwrap_or_else(|error| panic!("test fixture write failed: {error}"));
                }
            }
        }
        let dst = base.join("dst");
        let started = std::time::Instant::now();
        let mut budget = super::RETRY_SLEEP_BUDGET;
        let result = super::move_dir_recursive(&src, &dst, &mut budget);
        println!("move_dir_recursive 500 files took {:?}", started.elapsed());
        assert!(result.is_ok(), "{result:?}");
        // 抽查结构与内容。
        let sample = dst.join("d4").join("e9").join("f9.bin");
        assert_eq!(
            std::fs::read(&sample).expect("read migrated sample"),
            vec![4u8, 9, 9]
        );
        let mut count = 0usize;
        fn count_files(dir: &std::path::Path, count: &mut usize) {
            for entry in std::fs::read_dir(dir).expect("read migrated directory") {
                let entry = entry.expect("read migrated directory entry");
                if entry.path().is_dir() {
                    count_files(&entry.path(), count);
                } else {
                    *count += 1;
                }
            }
        }
        count_files(&dst, &mut count);
        assert_eq!(count, 500);
        if let Err(error) = std::fs::remove_dir_all(&base)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    /// 单个子项失败不得中止兄弟项:可移动的文件全部移出,函数返回首个错误。
    #[test]
    fn move_dir_recursive_continues_after_child_error() {
        let base = unique_test_dir("continue");
        let src = base.join("src");
        std::fs::create_dir_all(&src)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::write(src.join("ok1.bin"), b"1")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::write(src.join("ok2.bin"), b"2")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let dst = base.join("dst");
        std::fs::create_dir_all(&dst)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        // 预置一个与 src 子目录同名的**文件**,令该子项的 create_dir_all 失败。
        std::fs::create_dir_all(src.join("blocked"))
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::write(src.join("blocked").join("inner.bin"), b"x")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::write(dst.join("blocked"), b"i am a file")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

        let mut budget = super::RETRY_SLEEP_BUDGET;
        let result = super::move_dir_recursive(&src, &dst, &mut budget);
        assert!(result.is_err(), "blocked child must surface an error");
        // 兄弟文件仍全部移出。
        assert!(dst.join("ok1.bin").exists() && dst.join("ok2.bin").exists());
        assert!(!src.join("ok1.bin").exists());
        // 被阻塞子项的数据保留在 src,可重试。
        assert!(src.join("blocked").join("inner.bin").exists());
        if let Err(error) = std::fs::remove_dir_all(&base)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    /// merge 语义幂等:dst 已存在子文件为旧/截断版本时必须被 src 版本覆盖,
    /// 防止中断残留(截断文件)在重试合并后永久留存。
    #[test]
    fn move_dir_recursive_merge_overwrites_stale_child_file() {
        let base = unique_test_dir("merge_stale_child");
        let src = base.join("src");
        let dst = base.join("dst");
        std::fs::create_dir_all(&src)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::create_dir_all(&dst)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        // src carries the fresh, complete content.
        std::fs::write(src.join("a.bin"), b"fresh-full-content")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        // dst already has a stale/truncated same-name file from a prior
        // interrupted move — merge must overwrite it, not leave it stuck.
        std::fs::write(dst.join("a.bin"), b"old")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

        let mut budget = 0u32;
        let result = super::move_dir_recursive(&src, &dst, &mut budget);
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(
            std::fs::read(dst.join("a.bin")).unwrap_or_default(),
            b"fresh-full-content"
        );
        if let Err(error) = std::fs::remove_dir_all(&base)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    // -------------------------------------------------------------------------
    // dedup_name_in_dir — case-folded disk scan, `.fdownloading` occupancy,
    // and `avoid` set (BUG-BT-DEDUP-CASE-FOLD / cross-task claim guard).
    // -------------------------------------------------------------------------

    #[test]
    fn dedup_name_in_dir_case_folds_existing_disk_entries() {
        let dir = unique_test_dir("dedup_case_fold");
        std::fs::create_dir_all(&dir)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        // 大小写由文件系统自己裁决:大小写不敏感文件系统(APFS/NTFS)上
        // `Movie (1).mkv` 与 `MOVIE (1).mkv` 是同一条目,必须视为占用;大小写敏感
        // 文件系统上二者是不同文件,rename 不会互相覆盖。
        std::fs::write(dir.join("CaseProbe"), b"x")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let case_insensitive = dir.join("caseprobe").exists();
        std::fs::write(dir.join("MOVIE.mkv"), b"x")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        // Differently-cased numbered variant.
        std::fs::write(dir.join("Movie (1).mkv"), b"x")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

        let name = super::dedup_name_in_dir(&dir, "MOVIE.mkv", &HashSet::new(), false)
            .expect("read dedup destination");
        let expected = if case_insensitive {
            "MOVIE (2).mkv"
        } else {
            "MOVIE (1).mkv"
        };
        assert_eq!(name, expected);
        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    /// 目录里有大量同名编号条目时,探测式去重与「整目录扫描」参照算法逐例一致:
    /// 编号取最小可用、不覆盖任何既有条目(含 `.fdownloading` 与 `avoid` 声明)。
    #[test]
    fn dedup_name_in_dir_matches_directory_scan_with_many_entries() {
        let dir = unique_test_dir("dedup_many_entries");
        std::fs::create_dir_all(&dir)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::write(dir.join("pack.mkv"), b"x")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        for index in 1..=800u32 {
            if index == 650 {
                continue;
            }
            std::fs::write(dir.join(format!("pack ({index}).mkv")), b"x")
                .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        }
        // 缺口 650 只被 `.fdownloading` 临时文件占用(同样算占用),所以最小可用编号是 801。
        std::fs::write(dir.join("pack (650).mkv.fdownloading"), b"x")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let avoid = HashSet::new();
        let expected = crate::downloader::dedup_reference_scan(
            &dir,
            "pack.mkv",
            &HashSet::new(),
            &avoid,
            false,
        );
        let name = super::dedup_name_in_dir(&dir, "pack.mkv", &avoid, false)
            .expect("read dedup destination");
        assert_eq!(name, expected);
        assert_eq!(name, "pack (801).mkv");

        // claim 声明占住 801 → 802。
        let claimed = HashSet::from(["pack (801).mkv".to_string()]);
        let name = super::dedup_name_in_dir(&dir, "pack.mkv", &claimed, false)
            .expect("read dedup destination");
        assert_eq!(
            name,
            crate::downloader::dedup_reference_scan(
                &dir,
                "pack.mkv",
                &HashSet::new(),
                &claimed,
                false
            )
        );
        assert_eq!(name, "pack (802).mkv");
        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    #[test]
    fn completion_layout_propagates_destination_scan_error() {
        let root = unique_test_dir("completion_scan_error");
        std::fs::create_dir_all(&root).expect("create fixture");
        let save = root.join("not-a-directory");
        std::fs::write(&save, b"existing user data").expect("write destination blocker");
        let selected = completion_files(&["movie.mkv"]);
        let claims = HashSet::from(["movie.mkv".to_string()]);
        let result = super::compute_completion_layout(super::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &root.join(".stage"),
            selected_files: &selected,
            all_selected: true,
            is_multi_file_torrent: false,
            custom_name: "",
            torrent_root_name: "movie.mkv",
            reuse_top: None,
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        });
        let error = match result {
            Err(error) => error,
            Ok(_) => panic!("destination scan failure must not produce a completion name"),
        };
        assert_eq!(error.kind(), std::io::ErrorKind::NotADirectory);
        assert_eq!(
            std::fs::read(&save).expect("read destination blocker"),
            b"existing user data"
        );
        std::fs::remove_dir_all(&root).expect("remove fixture");
    }

    #[test]
    fn dedup_name_in_dir_fdownloading_temp_file_counts_as_occupied() {
        let dir = unique_test_dir("dedup_temp_occupied");
        std::fs::create_dir_all(&dir)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        // Only the in-progress temp file exists; the final name does not.
        std::fs::write(dir.join("movie.mkv.fdownloading"), b"partial")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

        let name = super::dedup_name_in_dir(&dir, "movie.mkv", &HashSet::new(), false)
            .expect("read dedup destination");
        assert_eq!(name, "movie (1).mkv");
        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    #[test]
    fn dedup_name_in_dir_avoid_set_blocks_name() {
        let dir = unique_test_dir("dedup_avoid_set");
        std::fs::create_dir_all(&dir)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        // Nothing on disk, but another concurrent task has claimed the name.
        let mut avoid = HashSet::new();
        avoid.insert("movie.mkv".to_string());

        let name = super::dedup_name_in_dir(&dir, "Movie.mkv", &avoid, false)
            .expect("read dedup destination");
        assert_eq!(name, "Movie (1).mkv");
        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    // -------------------------------------------------------------------------
    // dedup_name_in_dir — allow_overwrite（config `file_exists_behavior` ==
    // "overwrite"）:仅磁盘普通最终文件同名时保留原名;temp / avoid /
    // 目录仍照旧编号改名。
    // -------------------------------------------------------------------------

    #[test]
    fn dedup_name_in_dir_overwrite_keeps_name_when_only_final_exists() {
        let dir = unique_test_dir("dedup_ow_final");
        std::fs::create_dir_all(&dir)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::write(dir.join("movie.mkv"), b"old")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

        let name = super::dedup_name_in_dir(&dir, "movie.mkv", &HashSet::new(), true)
            .expect("read dedup destination");
        assert_eq!(
            name, "movie.mkv",
            "overwrite 模式下仅最终文件存在必须保留原名（移动前删除旧文件）"
        );
        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    #[test]
    fn dedup_name_in_dir_overwrite_temp_and_dir_still_conflict() {
        let dir = unique_test_dir("dedup_ow_temp");
        std::fs::create_dir_all(&dir)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        // 在途下载的临时文件是硬冲突——绝不覆盖其他任务的在途产物。
        std::fs::write(dir.join("movie.mkv.fdownloading"), b"partial")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let name = super::dedup_name_in_dir(&dir, "movie.mkv", &HashSet::new(), true)
            .expect("read dedup destination");
        assert_eq!(name, "movie (1).mkv");

        // 同名目录也不覆盖(BT 内容不能盖到用户目录上)。
        std::fs::create_dir_all(dir.join("Pack"))
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let name = super::dedup_name_in_dir(&dir, "Pack", &HashSet::new(), true)
            .expect("read dedup destination");
        assert_eq!(name, "Pack (1)");
        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    #[test]
    fn dedup_name_in_dir_overwrite_avoid_set_still_conflicts() {
        let dir = unique_test_dir("dedup_ow_avoid");
        std::fs::create_dir_all(&dir)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        // 其他任务经完成哨兵声明的名字仍是硬冲突。
        let mut avoid = HashSet::new();
        avoid.insert("movie.mkv".to_string());

        let name = super::dedup_name_in_dir(&dir, "Movie.mkv", &avoid, true)
            .expect("read dedup destination");
        assert_eq!(name, "Movie (1).mkv");
        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    // -------------------------------------------------------------------------
    // compute_completion_layout — single-file branch sentinel-reuse guard
    // (BUG-BT-SENTINEL-HIJACK): an occupied dst must never be REPLACE-moved
    // into just because it matches a stale/cross-task sentinel name.
    // -------------------------------------------------------------------------

    #[test]
    fn completion_layout_single_file_sentinel_rejects_occupied_dst() {
        let save = unique_test_dir("single_sentinel_occupied");
        let stage = save.join(".stage");
        std::fs::create_dir_all(&save)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        // 模拟另一同名任务已在 save_dir 落地同名产物。
        std::fs::write(save.join("movie.mkv"), b"someone else's file")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let selected = completion_files(&["movie.mkv"]);
        let claims = HashSet::new();

        let layout = super::compute_completion_layout(super::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &selected,
            all_selected: false,
            is_multi_file_torrent: false,
            custom_name: "",
            torrent_root_name: "Torrent",
            reuse_top: Some("movie.mkv"),
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        })
        .expect("read completion destination");
        let top = match layout {
            Some(v) => v.top_level_name,
            None => panic!("layout should be Some"),
        };
        assert_ne!(
            top, "movie.mkv",
            "occupied sentinel name must not be reused (would REPLACE the other task's file)"
        );
        assert_eq!(top, "movie (1).mkv");
        if let Err(error) = std::fs::remove_dir_all(&save)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    #[test]
    fn completion_layout_single_file_sentinel_reused_when_absent() {
        let save = unique_test_dir("single_sentinel_absent");
        let stage = save.join(".stage");
        std::fs::create_dir_all(&save)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let selected = completion_files(&["movie.mkv"]);
        let claims = HashSet::new();

        let layout = super::compute_completion_layout(super::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &selected,
            all_selected: false,
            is_multi_file_torrent: false,
            custom_name: "",
            torrent_root_name: "Torrent",
            reuse_top: Some("movie.mkv"),
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claims,
        })
        .expect("read completion destination");
        let top = match layout {
            Some(v) => v.top_level_name,
            None => panic!("layout should be Some"),
        };
        assert_eq!(
            top, "movie.mkv",
            "legitimate retry with no on-disk conflict must reuse the sentinel name"
        );
        if let Err(error) = std::fs::remove_dir_all(&save)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    #[test]
    fn completion_layout_single_file_claimed_set_avoids_name() {
        let save = unique_test_dir("single_claimed");
        let stage = save.join(".stage");
        std::fs::create_dir_all(&save)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let selected = completion_files(&["movie.mkv"]);
        let mut claimed = HashSet::new();
        claimed.insert("movie.mkv".to_string());

        let layout = super::compute_completion_layout(super::CompletionLayoutInput {
            save_dir: &save,
            stage_dir: &stage,
            selected_files: &selected,
            all_selected: false,
            is_multi_file_torrent: false,
            custom_name: "",
            torrent_root_name: "Torrent",
            reuse_top: None,
            reuse_flat: None,
            allow_overwrite: false,
            claimed: &claimed,
        })
        .expect("read completion destination");
        let top = match layout {
            Some(v) => v.top_level_name,
            None => panic!("layout should be Some"),
        };
        assert_eq!(
            top, "movie (1).mkv",
            "fresh dedup must avoid a name claimed by another concurrent task"
        );
        if let Err(error) = std::fs::remove_dir_all(&save)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }

    // -------------------------------------------------------------------------
    // rescue_stranded_staging_files — claims_by_dir avoidance: the recovery
    // path is also subject to the cross-task sentinel-claim guard.
    // -------------------------------------------------------------------------

    #[test]
    fn rescue_stranded_staging_files_avoids_claimed_name() {
        let save = unique_test_dir("rescue_claimed");
        std::fs::create_dir_all(&save)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        let task_id = "claimed-task-01";
        let stage = super::bt_stage_dir(&save.to_string_lossy(), task_id);
        std::fs::create_dir_all(&stage)
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));
        std::fs::write(stage.join("data.bin"), b"payload")
            .unwrap_or_else(|error| panic!("test filesystem operation failed: {error}"));

        let save_dir_string = save.to_string_lossy().into_owned();
        let input = vec![(
            task_id.to_string(),
            save_dir_string.clone(),
            "data.bin".to_string(),
        )];
        let mut claimed = HashSet::new();
        claimed.insert("data.bin".to_string());
        let mut claims_by_dir = HashMap::new();
        claims_by_dir.insert(save_dir_string, claimed);

        let updates = super::rescue_stranded_staging_files(&input, &claims_by_dir);

        assert_eq!(updates.len(), 1);
        assert_eq!(updates[0].0, task_id);
        assert_ne!(
            updates[0].1, "data.bin",
            "claimed name must not be reused by rescue (cross-task hijack)"
        );
        assert_eq!(updates[0].1, "data (1).bin");
        assert!(save.join("data (1).bin").exists());
        assert!(
            !stage.exists(),
            "staging dir should be cleaned up after move"
        );
        if let Err(error) = std::fs::remove_dir_all(&save)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[BT tests] fixture cleanup failed: {}", error);
        }
    }
}
