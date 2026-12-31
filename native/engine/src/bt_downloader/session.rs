//! 共享 BT 会话：创建、任务注册、做种接回与关停。

use super::BT_MAX_BLOCKING_THREADS;
use super::BT_PEER_LIMIT;
use super::BT_RUNTIME_SHUTDOWN_TIMEOUT;
use super::BT_STAGE_PREFIX;
use super::LISTENER_RELEASE_TIMEOUT;
use super::LiveTaskFiles;
use super::PUBLIC_TRACKERS;
use super::StagedFileStamp;
use super::TorrentSource;
use super::bps_limit;
use super::build_add_torrent_options;
use super::completion::CompletionMove;
use super::completion::capture_staging_snapshot;
use super::create_dir_off_runtime;
use super::handle_file_facts;
use super::i2p_options;
use super::magnet::MAGNET_METADATA_TIMEOUT;
use super::magnet::normalize_magnet;
use super::magnet::source_with_resolved_metadata;
use super::peer_backoff;
use super::peer_connection_options;
use super::piece_layers;
use super::same_stage_path;
use super::selection::BtSelectionStrategy;
use super::selection::discard_failed_bt_selection;
use super::set_hidden;
use super::short_id;
use super::stage_dir_has_real_data;
use super::task_ratelimits;
use super::torrent_is_private;
use super::upload_slots;
use crate::bt_config::BtConfig;
use crate::bt_seeding::SeedingManager;
use crate::bt_seeding::SeedingRegistration;
use crate::bt_seeding::UnregisteredSeed;
use crate::bt_task_files::BtTaskOpError;
use crate::bt_task_files::TorrentFileFact;
use crate::bt_types::BtHandle;
use crate::db::Db;
use crate::error::DownloadError;
use crate::logger::log_info;
use crate::logger::log_warn;
use bytes::Bytes;
use librqbit::AddTorrent;
use librqbit::AddTorrentOptions;
use librqbit::AddTorrentResponse;
use librqbit::ConnectionOptions;
use librqbit::ListenerMode;
use librqbit::ListenerOptions;
use librqbit::PeerPolicy;
use librqbit::PiecePicking;
use librqbit::Session;
use librqbit::SessionOptions;
use librqbit::SessionPersistenceConfig;
use std::collections::BTreeMap;
use std::collections::HashMap;
use std::collections::HashSet;
use std::net::SocketAddr;
use std::num::NonZeroU32;
use std::path::Path;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::Duration;
use std::time::Instant;
use tokio::sync::Mutex;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

/// DHT 路由表（`dht.json`）的落盘间隔。
///
/// librqbit 默认每 60s 重写一次 `dht.json`（临时文件 + rename）。路由表只是
/// 加速下次引导的缓存，丢几十分钟的增量无关紧要；但 60s 周期写盘会让 NAS
/// 上休眠的 HDD 在会话存活期间永远无法休眠。拉长到 30 分钟，与做种时长的兜底
/// 落库周期同量级。
pub(super) const DHT_PERSIST_DUMP_INTERVAL: Duration = Duration::from_secs(30 * 60);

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

/// 任务处于完成收尾期间的标记；释放即撤销（收尾成功、失败或被取消都会走到）。
pub(super) struct FinishingGuard {
    finishing: Arc<std::sync::Mutex<HashSet<String>>>,
    task_id: String,
}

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

pub(super) fn is_retryable_listener_error(error: &anyhow::Error) -> bool {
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

async fn read_if_exists(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    match tokio::fs::read(path).await {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(super) fn probe_listener_port(port: u16) -> std::io::Result<()> {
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

/// 配置的监听端口全部不可用时，改用系统分配端口的尝试次数（探测后到绑定前可能被抢走）。
const SYSTEM_PORT_ATTEMPTS: usize = 4;

/// 同时通读落盘文件的任务数上限：librqbit 的初检与挂载前按文件算 v2 分片层各自按它限流，
/// 免得多个任务一起恢复时在机械硬盘上来回寻道。
pub(super) const DISK_CHECK_CONCURRENCY: usize = 3;

/// 在一个端口上创建会话的结果。
enum PortAttempt {
    Started(Arc<Session>),
    /// 端口不可用，可以换一个。
    Unavailable(anyhow::Error),
    /// 与端口无关的失败，换端口没有意义。
    Failed(anyhow::Error),
}

/// 系统当前可分配的空闲端口。
fn system_listener_port() -> std::io::Result<u16> {
    let any_ip: [std::net::IpAddr; 2] = [
        std::net::Ipv4Addr::UNSPECIFIED.into(),
        std::net::Ipv6Addr::UNSPECIFIED.into(),
    ];
    let addrs = any_ip.map(|ip| SocketAddr::new(ip, 0));
    Ok(std::net::TcpListener::bind(&addrs[..])?
        .local_addr()?
        .port())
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
pub(super) fn clear_stale_session_state(persistence_folder: &Path) {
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
    pub(super) runtime: Option<tokio::runtime::Runtime>,
    /// `runtime` 的 handle，与 runtime 同生命周期，供 spawn / block_on。
    pub(super) runtime_handle: tokio::runtime::Handle,
    /// 新增种子时追加的 tracker（设置里的自定义列表 / 内置列表 + 订阅列表，
    /// 已去重）。对齐 qBittorrent「自动添加到新下载」：列表改动热生效于此后
    /// 加入会话的种子，不重建会话、不打断已有任务，见 [`Self::set_extra_trackers`]。
    pub(super) extra_trackers: std::sync::Mutex<Vec<String>>,
    /// 会话进入关停（配置重建 / 禁用 / 退出）。在途的重新挂载据此放弃向本会话
    /// 登记，由调用方在新会话上统一重新挂载。
    pub(super) closing: CancellationToken,
    /// 正在从磁盘重新挂载做种（本地数据校验中）的任务。登记早于挂载、退出
    /// 晚于做种登记，会话重建据此与做种表合并，不漏掉校验中的任务。
    pub(super) reseeding: Arc<std::sync::Mutex<HashSet<String>>>,
    pub(super) session: Arc<Session>,
    pub(super) web_seeds_enabled: bool,
    /// Maps our `task_id` → librqbit `BtHandle`.
    /// Protected by an async Mutex because it's accessed from both the
    /// main actor (pause/delete) and spawned download tasks (add/finish).
    pub(super) handles: Mutex<HashMap<String, BtHandle>>,
    /// Pending delete requests for tasks whose `add_torrent` call is still
    /// in progress (handle not yet in `handles`).  Keyed by task_id, value
    /// is the `delete_files` flag.  The detached add_torrent closure checks
    /// this map on completion and calls `session.delete` accordingly,
    /// preventing orphaned files when a magnet task is deleted during DHT
    /// metadata resolution.
    pub(super) pending_deletes: Mutex<HashMap<String, bool>>,
    /// Count of detached `add_torrent` tasks currently running in the
    /// background.  Incremented just before spawning the detached task;
    /// decremented when the task completes (success, error, or pending-delete).
    ///
    /// `maybe_release_bt_session` must not tear down the session while this
    /// is non-zero: the detached task still holds an `Arc<Session>` that
    /// keeps the listening port bound.  Creating a new session while the old
    /// port is still in use causes the next BT task to fail immediately.
    pub(super) inflight_adds: AtomicUsize,
    /// Maps librqbit torrent ID → our task_id.
    /// Used to detect when the same torrent is added by multiple tasks.
    pub(super) torrent_ids: Mutex<HashMap<usize, String>>,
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
    pub(super) completion_move_lock: Mutex<()>,
    /// Tracks completed torrents that are kept alive for seeding.
    pub(super) seeding: Arc<SeedingManager>,
    /// task_id → pause 世代号。pause / resume / delete 各自增一次；句柄入册前
    /// 登记的暂停意图（`pending_pauses`）补执行前校验世代未变，防止用户已
    /// resume 后仍把 torrent 暂停回去。
    pub(super) pause_epochs: Mutex<HashMap<String, u64>>,
    /// 句柄入册前（磁力元数据解析 / add 进行中）收到的暂停意图：task_id →
    /// 登记时的 pause 世代号。add 闭包在句柄入册后校验世代并补执行暂停；
    /// resume / delete / 新一次 add 会作废它。
    pub(super) pending_pauses: Mutex<HashMap<String, u64>>,
    /// 本次 add 时存在既有 `{hash}.bitv`、或经缓存句柄跨暂停恢复过的任务。
    /// 这类任务的 have-bits 可能来自采样式 fastresume 校验（对哈希不匹配
    /// 宽容）或暂停期间磁盘被外部改动后的内存位图，完成期必须全量重哈希
    /// （BUG-BT-PHANTOM-PIECES 防线）；不在集合内的任务，其 have-bits 全部
    /// 来自「全量初检读盘」或「Live 下载的写盘后读回校验」，完成期重哈希
    /// 是纯冗余，可以跳过。
    pub(super) fastresume_tainted: Mutex<HashSet<String>>,
    /// task_id → 最近一次「全量校验通过但完成移动 0/N 失败」时的 staging 文件指纹。
    /// 同进程内用户修复外部原因（如释放文件占用/清理磁盘）后立刻点重试时，若所有
    /// staged 文件的长度与修改时间均未变化且没有任何 `dst` 产物，可跳过重复的全量
    /// SHA1 校验；任何变更、部分移出或进程重启均保守回退全量重哈希（#1349）。
    pub(super) verified_staging: Mutex<HashMap<String, Vec<StagedFileStamp>>>,
    /// task_id → 任务级选项（选片方式、限速；未登记 = 缺省）。宿主在启动 BT 任务与用户改选项
    /// 时登记；每次 [`Self::store_handle`] 都按它重设句柄（librqbit 自持久化里的旧值不作数）。
    /// 句柄的设定只在持有本锁时进行，入册与改选项交错也落最后一次的值。
    /// [`Self::delete_task`] 不清登记：改保存目录等内部重挂载也走它，随后同一轮下载不经
    /// manager 重新登记就再次入册；登记随会话释放，已删任务的残留条目只占几个字节。
    pub(super) task_options: Mutex<HashMap<String, BtTaskOptions>>,
    /// 每个任务的连接数上限（`bt_max_connections_per_torrent`）。会话缺省值在建会话时定死，
    /// 所以热改后新加入的种子由 [`Self::apply_task_options`] 逐个带上当前值。
    pub(super) peer_limit: AtomicUsize,
    /// task_id -> 高于「普通」的逐文件优先级（`tasks.bt_file_priorities` 的稀疏表）。宿主在
    /// 启动 BT 任务时登记，每次入册在句柄上重放——选择本身走 `only_files`，这里只补级别。
    pub(super) file_levels: Mutex<HashMap<String, BTreeMap<u32, u8>>>,
    /// task_id -> 文件重命名表（种子内下标 -> 任务目录内的新相对路径，`tasks.bt_file_renames`）。
    /// 宿主在启动 / 续种前登记，每次向会话加入该任务都经 [`Self::apply_task_options`] 带上，
    /// librqbit 按新路径读写；会话里的任务改名走 [`Self::rename_file`]，同时更新这里。
    pub(super) file_renames: Mutex<HashMap<String, BTreeMap<usize, PathBuf>>>,
    /// User-added BEP 19 sources loaded from the task DB, not from the session cache.
    /// Serializes additions with handle publication; internal detaches keep the registration.
    /// Only permanent task deletion clears it.
    pub(super) web_seeds: Mutex<HashMap<String, Vec<String>>>,
    /// 下一次加入会话跳过初检的任务（本机做种时用户声明数据可信，或种子刚由这份数据
    /// 生成）：librqbit 只核对文件长度。由 [`Self::apply_task_options`] 取走，只生效一次。
    pub(super) skip_check_once: Mutex<HashSet<String>>,
    /// 按落盘文件算 v2 分片层的名额，见 [`DISK_CHECK_CONCURRENCY`]。
    pub(super) piece_layer_permits: Arc<Semaphore>,
    /// 改文件优先级 / 重命名与「进入完成收尾」之间的互斥：收尾按进入那一刻的选择搬移
    /// 文件，之后再改选择会让搬移计划与实际下载的内容对不上。
    pub(super) file_ops_lock: Mutex<()>,
    /// 已进入完成收尾（数据下完，校验 / 搬移中）的任务；只在持有 `file_ops_lock` 时加入，
    /// 由 [`FinishingGuard`] 在收尾结束（无论成败）时移除。
    pub(super) finishing: Arc<std::sync::Mutex<HashSet<String>>>,
    /// Folder holding librqbit persistence files (session.json, `{hash}.bitv`,
    /// `{hash}.torrent`).  Kept so that `clear_stale_fastresume` can remove a
    /// `.bitv` whose staging data no longer exists (BUG-BT-PHANTOM-PIECES).
    pub(super) persistence_folder: PathBuf,
}

/// Decrements `SharedBtSession::inflight_adds` when dropped, guaranteeing
/// the counter is decremented even if the enclosing async task panics.
pub struct InflightGuard(Arc<SharedBtSession>);

/// 在途重新挂载的登记守卫（[`SharedBtSession::begin_reseed`]），释放即注销。
pub struct ReseedGuard {
    reseeding: Arc<std::sync::Mutex<HashSet<String>>>,
    task_id: String,
}

/// 从会话摘掉本任务的种子（含同 info-hash 的无主残留），并清句柄登记。
/// 别的任务持有同 hash 时不删对方，调用方不得改库。
pub(super) async fn drop_session_for_relocate(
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

/// 同 info-hash 的会话残留若还写着旧目录，删掉再按当前 staging 重加。
/// 目录一致时原样返回，不碰正在恢复的句柄。
#[allow(
    clippy::too_many_arguments,
    reason = "re-add must reuse the same add options as the mismatched session entry"
)]
pub(super) async fn readd_if_output_folder_mismatch(
    session: &Arc<Session>,
    shared_bt: &Arc<SharedBtSession>,
    handle: BtHandle,
    stage_dir: &Path,
    stage_dir_str: &str,
    strategy: &BtSelectionStrategy,
    upload_limit_bps: u64,
    torrent_source: &TorrentSource,
    task_id: &str,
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
            Err(DownloadError::DuplicateTorrent { owner_id: owner })
        }
        AddTorrentResponse::ListOnly(_) => Err(DownloadError::Other(
            "torrent returned list_only response".into(),
        )),
    }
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

impl Drop for FinishingGuard {
    fn drop(&mut self) {
        self.finishing
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.task_id);
    }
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
            concurrent_init_limit: Some(DISK_CHECK_CONCURRENCY),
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
        let start_on_port = |dht: bool, port: u16| -> PortAttempt {
            if let Err(error) = probe_listener_port(port) {
                tracing::debug!("[BT] listener port {port} unavailable: {error}");
                return PortAttempt::Unavailable(error.into());
            }
            let mut unavailable = None;
            for ipv4_only in [false, true] {
                match rt.block_on(Session::new_with_opts(
                    save_dir.clone().into(),
                    build_opts(dht, port, ipv4_only),
                )) {
                    Ok(session) => return PortAttempt::Started(session),
                    Err(error) if !ipv4_only || is_retryable_listener_error(&error) => {
                        let family = if ipv4_only { "IPv4" } else { "dual-stack" };
                        tracing::debug!(
                            "[BT] session candidate {family} port {port} unavailable: {error:#}"
                        );
                        unavailable = Some(error);
                    }
                    Err(error) => return PortAttempt::Failed(error),
                }
            }
            PortAttempt::Unavailable(
                unavailable.unwrap_or_else(|| anyhow::anyhow!("no BT listener candidate")),
            )
        };
        let start_session = |dht: bool| -> anyhow::Result<Arc<Session>> {
            let mut last_listener_error = None;
            for port in port_start..=port_end {
                match start_on_port(dht, port) {
                    PortAttempt::Started(session) => return Ok(session),
                    PortAttempt::Unavailable(error) => last_listener_error = Some(error),
                    PortAttempt::Failed(error) => return Err(error),
                }
            }
            let Some(error) = last_listener_error else {
                return Err(anyhow::anyhow!("BT listener port range is empty"));
            };
            if !is_retryable_listener_error(&error) {
                return Err(error);
            }
            // 默认范围只有一个端口：它被占用或被系统保留（Windows 10013）时，换系统分配的端口，
            // 否则所有 BT 任务都无法启动（#1491）。只影响本次会话，不改用户配置。
            for _ in 0..SYSTEM_PORT_ATTEMPTS {
                let Ok(port) = system_listener_port() else {
                    break;
                };
                match start_on_port(dht, port) {
                    PortAttempt::Started(session) => {
                        log_warn!(
                            "[BT] listen ports {port_start}-{port_end} unavailable ({error:#}); using port {port} for this session"
                        );
                        return Ok(session);
                    }
                    PortAttempt::Unavailable(_) => {}
                    PortAttempt::Failed(error) => return Err(error),
                }
            }
            Err(error)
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
            piece_layer_permits: Arc::new(Semaphore::new(DISK_CHECK_CONCURRENCY)),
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
    pub(super) async fn store_verified_staging(
        &self,
        task_id: &str,
        snapshot: Vec<StagedFileStamp>,
    ) {
        self.verified_staging
            .lock()
            .await
            .insert(task_id.to_string(), snapshot);
    }

    /// 清除某任务的 staging 校验指纹。
    pub(super) async fn clear_verified_staging(&self, task_id: &str) {
        self.verified_staging.lock().await.remove(task_id);
    }

    /// 检查当前 staging 文件与缓存指纹是否完全一致（路径、长度、修改时间逐项相等）。
    pub(super) async fn matches_verified_staging(
        &self,
        task_id: &str,
        moves: &[CompletionMove],
    ) -> bool {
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

    /// 有重新挂载在途（取元数据、校验本地数据）。它不计入 [`Self::has_inflight_adds`]。
    pub fn has_reseeding(&self) -> bool {
        !self
            .reseeding
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_empty()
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
                            crate::bt_config::MAX_WEB_SEEDS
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
    pub(super) async fn begin_finishing(
        &self,
        task_id: &str,
        handle: &BtHandle,
    ) -> Option<FinishingGuard> {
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
    pub(super) async fn apply_pending_pause(&self, task_id: &str) {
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
    pub(super) async fn clear_pending_intents(&self, task_id: &str) {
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
    /// 读不到种子元数据或暂停失败；此时任务仍按原样留在会话里。
    pub async fn evict(&self, task_id: &str, keep_fastresume: bool) -> Result<bool, DownloadError> {
        let Some(handle) = self.cached_handle(task_id).await else {
            return Ok(false);
        };
        let hash = handle.info_hash().as_string();
        let torrent_path = self.torrent_path(&hash);
        let bitv_path = self.bitv_path(&hash);
        // 可能失败的步骤都在暂停之前，暂停之后只降级不报错：否则做种显示照旧却已停下。
        let torrent = read_if_exists(&torrent_path)
            .await
            .map_err(DownloadError::Io)?;
        let in_error = matches!(handle.stats().state, librqbit::TorrentStatsState::Error);
        if keep_fastresume
            && !in_error
            && !handle.is_paused()
            && let Err(error) = self.session.pause(&handle).await
        {
            return Err(DownloadError::Other(format!("BT pause failed: {error:#}")));
        }
        let bitv = if keep_fastresume {
            read_if_exists(&bitv_path).await.unwrap_or_else(|error| {
                crate::logger::report_warning("BT", "read fast-resume bitmap", &error);
                None
            })
        } else {
            None
        };
        // 不删文件时，librqbit 只在种子已移出会话之后才可能报错。
        if self.session.get(handle.id().into()).is_some()
            && let Err(error) = self.session.delete(handle.id().into(), false).await
        {
            crate::logger::report_warning("BT", "remove torrent from session", error.as_ref());
        }
        self.handles.lock().await.remove(task_id);
        self.unregister_torrent_id(handle.id()).await;
        self.pause_epochs.lock().await.remove(task_id);
        self.pending_pauses.lock().await.remove(task_id);
        self.fastresume_tainted.lock().await.remove(task_id);
        self.verified_staging.lock().await.remove(task_id);
        for (path, bytes) in [(torrent_path, torrent), (bitv_path, bitv)] {
            let Some(bytes) = bytes else { continue };
            if let Err(error) = tokio::fs::write(&path, bytes).await {
                crate::logger::report_warning("BT", "keep torrent resume data", &error);
                // 半截文件比没有更糟：没有时重新取元数据或全量校验。
                if let Err(error) = tokio::fs::remove_file(&path).await
                    && error.kind() != std::io::ErrorKind::NotFound
                {
                    crate::logger::report_warning("BT", "drop torn resume data", &error);
                }
            }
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
    /// 扁平化/重命名后的布局也能通过校验。为 `None`（老任务/边车损坏）时使用种子原路径，
    /// 同样不创建文件、不改长度。
    pub async fn readd_for_seeding(
        &self,
        task_id: &str,
        source: TorrentSource,
        output_folder: String,
        only_files: Option<Vec<usize>>,
        upload_limit_bps: u64,
        parts_factory: Option<crate::bt_partfile::PartsSeedStorageFactory>,
    ) -> Result<BtHandle, String> {
        let readd = || {
            self.readd_once(
                task_id,
                &source,
                output_folder.clone(),
                only_files.clone(),
                upload_limit_bps,
                parts_factory.clone(),
            )
        };
        let uncached = source.is_magnet() && self.cached_magnet_metadata(&source).await.is_none();
        let result = readd().await;
        // 刚向节点取到的元数据没有 v2 分片层，第一次校验必然失败；它已留在缓存里，补齐后再来一次。
        if uncached
            && result.is_err()
            && let Some((bytes, _)) = self.cached_magnet_metadata(&source).await
            && piece_layers::is_missing(&bytes)
        {
            return readd().await;
        }
        result
    }

    /// 补齐种子缺少的 v2 分片层（见 [`piece_layers`]）；不缺或补不到时原样返回。
    ///
    /// 跳过初检的任务只从缓存的种子补，不读文件：用户已声明数据可信，下次正常挂载时再算。
    async fn with_piece_layers(
        &self,
        task_id: &str,
        bytes: Vec<u8>,
        opts: &AddTorrentOptions,
        parts: Option<crate::bt_partfile::PartsSeedStorageFactory>,
    ) -> Result<Vec<u8>, String> {
        if !piece_layers::is_missing(&bytes) {
            return Ok(bytes);
        }
        let Some(hash) = TorrentSource::TorrentFileBytes(bytes.clone()).info_hash_hex() else {
            return Ok(bytes);
        };
        let cached = self.torrent_path(&hash);
        let folder = PathBuf::from(opts.output_folder.clone().unwrap_or_default());
        let only_files = opts.only_files.clone();
        let renames = opts.renamed_files.clone();
        let closing = self.closing.clone();
        let trusted = opts.skip_initial_check;
        let permit = if trusted {
            None
        } else {
            let permits = self.piece_layer_permits.clone();
            Some(
                permits
                    .acquire_owned()
                    .await
                    .map_err(|error| format!("piece layer worker unavailable: {error:#}"))?,
            )
        };
        let filled = tokio::task::spawn_blocking(move || {
            // 等待方被取消时读盘还没停，名额要占到读完。
            let _permit = permit;
            let cached = std::fs::read(cached).ok();
            let path_of = |index: usize, name: PathBuf| {
                if trusted || only_files.as_ref().is_some_and(|ids| !ids.contains(&index)) {
                    return None;
                }
                if let Some(parts) = &parts {
                    return parts.selected_path(index).map(Path::to_path_buf);
                }
                let name = renames.get(&index).cloned().unwrap_or(name);
                crate::bt_types::torrent_relative_path_is_safe(&name, cfg!(windows))
                    .then(|| folder.join(name))
            };
            let filled = piece_layers::fill(&bytes, cached.as_deref(), path_of, || {
                closing.is_cancelled()
            });
            filled.map_or((bytes, false), |filled| (filled, true))
        })
        .await;
        let (bytes, filled) =
            filled.map_err(|error| format!("piece layer worker failed: {error:#}"))?;
        log_info!(
            "[BT] task={} torrent lacks v2 piece layers (restored={})",
            short_id(task_id),
            filled
        );
        Ok(bytes)
    }

    async fn readd_once(
        &self,
        task_id: &str,
        source: &TorrentSource,
        output_folder: String,
        only_files: Option<Vec<usize>>,
        upload_limit_bps: u64,
        parts_factory: Option<crate::bt_partfile::PartsSeedStorageFactory>,
    ) -> Result<BtHandle, String> {
        let parts = parts_factory.clone();
        let mut opts = AddTorrentOptions {
            overwrite: true,
            output_folder: Some(output_folder),
            storage_factory: Some(match parts_factory {
                Some(factory) => factory.into_boxed(),
                None => crate::bt_partfile::original_paths_seed_factory(only_files.clone()),
            }),
            only_files,
            paused: true,
            ratelimits: task_ratelimits(upload_limit_bps),
            ..Default::default()
        };
        self.apply_task_options(task_id, &mut opts).await;
        let add_input = match self.cached_magnet_metadata(source).await {
            Some((bytes, magnet)) => {
                let bytes = self.with_piece_layers(task_id, bytes, &opts, parts).await?;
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
            None => match source {
                TorrentSource::TorrentFileBytes(bytes) => {
                    let bytes = self
                        .with_piece_layers(task_id, bytes.clone(), &opts, parts)
                        .await?;
                    self.add_input(&TorrentSource::TorrentFileBytes(bytes), &mut opts)
                }
                TorrentSource::Magnet(_) => self.add_input(source, &mut opts),
            },
        };
        // 没有缓存元数据的磁力链接要向节点取，可能永远等不到：在途挂载会保住会话。
        let response = tokio::time::timeout(
            MAGNET_METADATA_TIMEOUT,
            self.session.add_torrent(add_input, Some(opts)),
        )
        .await
        .map_err(|_| "torrent metadata timed out".to_string())?
        .map_err(|e| format!("add torrent failed: {e:#}"))?;
        let handle = match response {
            AddTorrentResponse::Added(id, handle) => {
                // 校验可长达数分钟，期间就要让其他任务看到归属；重复添加同一种子的守卫与
                // 删除流程也靠它反查。
                self.register_torrent_id(id, task_id).await;
                handle
            }
            AddTorrentResponse::AlreadyManaged(id, handle) => {
                // 同一种子正由另一任务下载或做种：它的句柄不能拿来用，更不能在失败时摘掉。
                // 查不到归属说明对方刚加入、还没登记。
                let owner = self.task_for_torrent(id).await;
                if owner.as_deref() != Some(task_id) {
                    return Err(format!(
                        "the torrent is already managed by task {}",
                        owner.as_deref().unwrap_or("unknown")
                    ));
                }
                handle
            }
            AddTorrentResponse::ListOnly(_) => {
                return Err("unexpected list-only response".to_string());
            }
        };
        // 大种子的校验可能很久，不设时限：中途放弃会在会话里留下没有归属的条目。会话关停由
        // 调用方取消等待。
        if let Err(e) = handle.wait_until_initialized().await {
            // 留在会话里的话，用户放回文件后重试只会再拿到这个失败的句柄。
            self.discard_reseed(task_id, &handle).await;
            return Err(format!("local data check failed: {e:#}"));
        }
        let stats = handle.stats();
        if !stats.finished {
            // 数据不完整（被移动/重命名/删除）：移除会话条目、保留磁盘
            // 文件，避免任何形式的重新下载。
            self.discard_reseed(task_id, &handle).await;
            return Err(format!(
                "local data incomplete ({} / {} bytes)",
                stats.progress_bytes, stats.total_bytes
            ));
        }
        self.store_handle(task_id, handle.clone()).await;
        self.register_torrent_id(handle.id(), task_id).await;
        log_info!(
            "[BT] task={} re-added from disk for seeding",
            short_id(task_id)
        );
        Ok(handle)
    }

    /// 续种失败：移除会话条目，磁盘文件不动。种子元数据随条目一起被 librqbit 删掉，要写回：
    /// 磁力任务只有这一份，没有它就得联网重新解析。
    async fn discard_reseed(&self, task_id: &str, handle: &BtHandle) {
        let torrent = self.torrent_path(&handle.info_hash().as_string());
        let metadata = tokio::fs::read(&torrent).await;
        if let Err(e) = self.session.delete(handle.id().into(), false).await {
            log_info!(
                "[BT] task={} reseed cleanup failed: {e:#}",
                short_id(task_id)
            );
            return;
        }
        self.unregister_torrent_id(handle.id()).await;
        let kept = match metadata {
            Ok(bytes) => tokio::fs::write(&torrent, bytes).await,
            Err(error) => Err(error),
        };
        if let Err(error) = kept
            && error.kind() != std::io::ErrorKind::NotFound
        {
            log_warn!(
                "[BT] task={} could not keep torrent metadata: {error:#}",
                short_id(task_id)
            );
        }
    }

    /// 限时等端口范围内有一个空出。上一个进程停机超时后立即重启时，旧会话可能还占着端口；
    /// 只在同步线程调用。
    pub(crate) fn wait_for_listener_port(config: &BtConfig, limit: Duration) {
        let first = config.port_start.max(1024);
        let last = config.port_end.max(first);
        let occupied = |port| {
            probe_listener_port(port)
                .is_err_and(|error| error.kind() == std::io::ErrorKind::AddrInUse)
        };
        let deadline = Instant::now() + limit;
        while (first..=last).all(occupied) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(100));
        }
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

    /// [`Self::remove_torrent`]，并清掉做种用的 parts 边车。
    pub async fn delete_task(
        &self,
        task_id: &str,
        delete_files: bool,
    ) -> Result<bool, DownloadError> {
        let removed = self.remove_torrent(task_id, delete_files).await?;
        crate::bt_partfile::remove_sidecar(&self.parts_sidecar_path(task_id));
        Ok(removed)
    }

    /// Delete a torrent and clear cached ownership only after session deletion succeeds.
    /// `Ok(false)` means add_torrent has not published a handle yet; register a deferred deletion.
    /// Failed deletion retains the handle; retry reconciles prior removal from librqbit.
    pub(crate) async fn remove_torrent(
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
        if handle.is_none() {
            // 续种还在校验本地数据：句柄没登记，种子却已在会话里。留到校验结束的话，这段时间
            // 重新添加同一种子会被当成重复。等待方随即收到错误并消费待删标记。
            let id = self
                .torrent_ids
                .lock()
                .await
                .iter()
                .find_map(|(id, owner)| (owner == task_id).then_some(*id));
            if let Some(id) = id
                && self.session.get(id.into()).is_some()
            {
                self.session
                    .delete(id.into(), delete_files)
                    .await
                    .map_err(|error| {
                        DownloadError::Other(format!("BT delete failed: {error:#}"))
                    })?;
                self.unregister_torrent_id(id).await;
            }
        }
        if self.unregister_seeder(task_id).await.is_some() {
            tracing::debug!(task_id, "BT deleted seeder unregistered");
        }
        self.pause_epochs.lock().await.remove(task_id);
        self.pending_pauses.lock().await.remove(task_id);
        self.fastresume_tainted.lock().await.remove(task_id);
        self.verified_staging.lock().await.remove(task_id);
        // 选片登记保留（见 `piece_picking` 字段注释）。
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

impl Drop for ReseedGuard {
    fn drop(&mut self) {
        self.reseeding
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(&self.task_id);
    }
}
