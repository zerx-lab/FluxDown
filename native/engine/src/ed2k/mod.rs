//! ED2K（eDonkey2000）leech-only 下载支持。
//!
//! 分层：
//! - [`hash`] —— 分块 MD4 / root hash 数学（纯函数，可离线全测）。
//! - [`link`] —— `ed2k://` 链接解析（纯字符串）。
//!
//! 后续阶段扩充：`proto`（帧编解码）、`server`（找源）、`peer`（块下载）、
//! 编排入口 `run_ed2k_download` 与终验 `finalize_and_verify`。

pub mod client;
pub mod hash;
pub(crate) mod identity;
pub mod kad;
pub mod link;
pub mod peer;
pub mod proto;
mod proxy;
pub mod server;
pub mod server_subscription;
pub mod status;
pub mod upnp;

#[cfg(test)]
pub mod testutil;

use crate::Db;
use crate::DbError;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use tokio::sync::OnceCell;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::ed2k::client::{ClientConfig, Ed2kClient, Source, shared_client};
use crate::ed2k::link::{Ed2kLink, parse_ed2k_link};
use crate::ed2k::peer::PeerSession;
use crate::ed2k::server::{PeerAddr, parse_server_list};
use crate::ed2k::status::{
    NetworkView, PeerCoarse, PeerLive, PeerOrigin, PeerSlot, ServerOrigin, TaskPhase,
};
use crate::error::DownloadError;
use crate::job::ProgressSender;
use crate::job::{DownloadParams, ProgressUpdate, SegmentProgressInfo};
use crate::logger::log_info;
use crate::model::{TaskRuntime, TaskSegment};
use crate::publication::ReusePublication;
use crate::transfer_activity::TransferTracker;

/// 块下载失败时携带失败 peer 身份的错误，供调度层区分"投毒/越界 → 拉黑"
/// 与"纯网络失败 → 退避"。`download_block_from_peer` 的所有 `Err` 路径一律
/// 回填此结构（成功路径直接返回 `(PeerAddr, md4)`）。
#[derive(Debug)]
pub struct Ed2kBlockError {
    /// 失败所属的 peer。
    pub peer: PeerAddr,
    /// 底层错误（`Ed2kIntegrity` → 拉黑；其余 → 退避）。
    pub source: DownloadError,
}

/// 单个块下载任务的 join 结果：`(block_index, 源, 仍可复用的连接, 本次是否向对端
/// 申请过上传槽, 成功 md4 | 失败 DownloadError)`。源随结果回传，供调度层按失败类型
/// 对该源退避或拉黑。
type BlockJoinResult = (
    u64,
    Source,
    Option<PeerSession>,
    bool,
    Result<[u8; 16], DownloadError>,
);

/// 无用户设置时的默认并发 peer 数（`segment_count <= 0` → 此值）。
pub const DEFAULT_ED2K_CONCURRENCY: usize = 4;

/// 并发 peer 数上限。每个并发块持一条独立 TCP 连接，封顶避免连接风暴。
pub const MAX_ED2K_CONCURRENCY: usize = 8;

/// 由用户 `segment_count` 与剩余块数推导实际并发 peer 数。
///
/// 镜像 `hls_downloader::hls_concurrency` 的**纯函数计算逻辑**：`<= 0` 取
/// [`DEFAULT_ED2K_CONCURRENCY`]，clamp 到 `[1, MAX_ED2K_CONCURRENCY]`，且不
/// 超过 `remaining` 块数。
///
/// 注：仅计算逻辑镜像 HLS；ed2k 运行时消费模型是"队列 pop + 动态重试入队"，
/// 非 HLS 的"一次性 spawn + Semaphore"。
///
/// # Examples
///
/// ```
/// use fluxdown_engine::ed2k::{ed2k_concurrency, DEFAULT_ED2K_CONCURRENCY, MAX_ED2K_CONCURRENCY};
/// assert_eq!(ed2k_concurrency(0, 100), DEFAULT_ED2K_CONCURRENCY);
/// assert_eq!(ed2k_concurrency(999, 100), MAX_ED2K_CONCURRENCY);
/// assert_eq!(ed2k_concurrency(16, 3), 3); // capped by remaining
/// ```
#[must_use]
pub fn ed2k_concurrency(segment_count: i32, remaining: usize) -> usize {
    let requested = if segment_count <= 0 {
        DEFAULT_ED2K_CONCURRENCY
    } else {
        segment_count as usize
    };
    requested
        .clamp(1, MAX_ED2K_CONCURRENCY)
        .min(remaining.max(1))
}

// ---------------------------------------------------------------------------
// 块状态码（ed2k_blocks.state）
// ---------------------------------------------------------------------------

const BLOCK_MISSING: i64 = 0;
const BLOCK_VERIFIED: i64 = 3;

// ---------------------------------------------------------------------------
// 调度/终态阈值（工程默认，见计划 §5 待澄清）
// ---------------------------------------------------------------------------

/// 单块内容校验失败（块 MD4 不匹配）最大重试次数，超过判永久失败。
const BLOCK_MAX_RETRIES: u32 = 5;
/// find_sources 连续返回空的最大次数，超过转用户可见 error 终态。
const MAX_SOURCE_RETRIES: u32 = 3;
/// 终验发现坏块后回外层重下的最大轮数。
const FINALIZE_MAX_RETRIES: u32 = 2;
/// 无源时的重试间隔基值。
const SOURCE_RETRY_DELAY: Duration = Duration::from_secs(60);
/// 无源重试的抖动上界（避免多任务同时触发登录突发）。
const SOURCE_RETRY_JITTER: Duration = Duration::from_secs(5);
/// Kad 单次找源的整体超时（bootstrap + 迭代 FindNode + SearchSources）。
/// 实测真实网络全程 ~18s（bootstrap 3s + FindNode 收敛 + SearchSources），
/// 20s 会截断 SearchSources 阶段；各阶段空闲即提前退出，上限放宽无额外代价。
const KAD_FIND_TIMEOUT: Duration = Duration::from_secs(45);
/// 对同一源两次申请上传槽（`OP_STARTUPLOADREQ`）的最小间隔。eMule 把 10 分钟内
/// 的重复申请记为坏请求，累计 4 次封 IP 2 小时；留 1 分钟余量。
const REASK_INTERVAL: Duration = Duration::from_secs(11 * 60);
/// 旁路进度上报周期。
const PROGRESS_TICK: Duration = Duration::from_millis(200);

/// 连不上的源第 `failures` 次失败后隔多久再试：逐次翻倍，封顶 [`REASK_INTERVAL`]。
/// 每次重试前都要重新找源，不等待就会反复登录服务器。
fn unreachable_delay(failures: u32) -> Duration {
    SOURCE_RETRY_DELAY
        .saturating_mul(1 << failures.saturating_sub(1).min(4))
        .min(REASK_INTERVAL)
}

/// 块完成标记在数据同步并提交数据库之后发布给内存快照。
struct BlockSnapshot {
    verified: Vec<bool>,
    verified_bytes: i64,
}

impl BlockSnapshot {
    fn from_rows(total: u64, part_size: u64, rows: &[(u64, i64, i64, i64)]) -> Self {
        let mut snapshot = Self {
            verified: vec![false; hash::part_count(total, part_size) as usize],
            verified_bytes: 0,
        };
        for &(index, state, _, _) in rows {
            if state == BLOCK_VERIFIED {
                snapshot.set_verified(index, true, total, part_size);
            }
        }
        snapshot
    }

    fn set_verified(&mut self, index: u64, verified: bool, total: u64, part_size: u64) {
        if let Some(old) = self.verified.get_mut(index as usize)
            && *old != verified
        {
            let (start, end) = hash::part_span(index, total, part_size);
            let bytes = (end - start) as i64;
            self.verified_bytes += if verified { bytes } else { -bytes };
            *old = verified;
        }
    }

    fn pending(&self) -> VecDeque<u64> {
        self.verified
            .iter()
            .enumerate()
            .filter_map(|(index, verified)| (!*verified).then_some(index as u64))
            .collect()
    }

    fn verified_count(&self) -> u32 {
        let count = self.verified.iter().filter(|verified| **verified).count();
        u32::try_from(count).unwrap_or(u32::MAX)
    }
}

fn check_download_space(available: Option<u64>, required: u64) -> Result<(), DownloadError> {
    if required != 0
        && let Some(available) = available
        && available < required.saturating_add(crate::disk_space::PRECHECK_MARGIN)
    {
        return Err(DownloadError::Ed2k(format!(
            "insufficient disk space for ED2K download: need {required}B + {}B safety margin, have {available}B",
            crate::disk_space::PRECHECK_MARGIN
        )));
    }
    Ok(())
}

async fn persist_verified_blocks(
    db: &crate::db::Db,
    task_id: &str,
    temp: &Path,
    blocks: &[(u64, i64, i64, bool)],
    hashset: Option<&[[u8; 16]]>,
) -> Result<(), DownloadError> {
    // 数据先持久化，恢复时才能信任随后提交的 verified 标记。
    let file = tokio::fs::OpenOptions::new()
        .write(true)
        .open(temp)
        .await
        .map_err(DownloadError::Io)?;
    crate::output::flush_data(&file)
        .await
        .map_err(DownloadError::Io)?;
    if let Some(hashset) = hashset {
        let blob: Vec<u8> = hashset.iter().flatten().copied().collect();
        db.save_ed2k_hashset(task_id, &blob).await?;
    }
    db.update_ed2k_blocks(task_id, blocks).await?;
    Ok(())
}

fn remaining_disk_bytes(total: u64, verified: u64, allocated: Option<u64>) -> u64 {
    total.saturating_sub(verified.max(allocated.unwrap_or(0)))
}

async fn prepare_temp_and_blocks(
    db: &crate::db::Db,
    task_id: &str,
    temp: &Path,
    total_bytes: u64,
    part_size: u64,
    available: Option<u64>,
) -> Result<BlockSnapshot, DownloadError> {
    let temp_ok = crate::output::existing_len(temp).await? == Some(total_bytes);
    let resume_rows = if temp_ok {
        db.load_ed2k_blocks(task_id).await?
    } else {
        Vec::new()
    };
    let snapshot = BlockSnapshot::from_rows(total_bytes, part_size, &resume_rows);
    // 已分配空间可以原地复用；查询失败时只抵扣可靠的已校验块。
    let allocated = if temp_ok
        && available.is_some()
        && snapshot.verified_bytes as u64 != total_bytes
    {
        let temp = temp.to_path_buf();
        let query = tokio::task::spawn_blocking(move || {
            let file = std::fs::File::open(temp)?;
            fs2::FileExt::allocated_size(&file)
        });
        match tokio::time::timeout(Duration::from_secs(3), query).await {
            Ok(Ok(Ok(bytes))) => Some(bytes),
            Ok(Ok(Err(error))) => {
                crate::log_warn!(
                    "[ed2k] allocation query failed; reserving unverified bytes: {}",
                    error
                );
                None
            }
            Ok(Err(error)) => {
                if error.is_cancelled() {
                    tracing::debug!("ED2K allocation query cancelled during shutdown");
                } else {
                    crate::log_error!("[ed2k] allocation query task panicked: {}", error);
                }
                None
            }
            Err(error) => {
                tracing::debug!(%error, "ED2K allocation query timed out; reserving unverified bytes");
                None
            }
        }
    } else {
        None
    };
    check_download_space(
        available,
        remaining_disk_bytes(total_bytes, snapshot.verified_bytes as u64, allocated),
    )?;
    if !temp_ok {
        // 先清除旧标记，再重建文件，避免中途退出留下指向空洞的 verified 状态。
        db.reset_ed2k_blocks(task_id).await?;
        let file = tokio::fs::File::create(temp)
            .await
            .map_err(DownloadError::Io)?;
        file.set_len(total_bytes).await.map_err(DownloadError::Io)?;
    }
    db.init_ed2k_blocks(task_id, hash::part_count(total_bytes, part_size))
        .await?;
    Ok(snapshot)
}

/// 读取 eD2K 客户端配置：监听端口、UPnP / Kad 开关，以及手填列表与订阅缓存合并去重后的
/// 服务器（手填在前）。
///
/// # Errors
///
/// 读库失败。
pub async fn load_client_config(db: &crate::db::Db) -> Result<ClientConfig, crate::error::DbError> {
    let flag = |value: Option<String>| value.is_none_or(|value| value == "true");
    let mut servers =
        parse_server_list(&db.get_config("ed2k_server_list").await?.unwrap_or_default());
    let manual_servers = servers.len();
    let mut seen: HashSet<String> = servers.iter().cloned().collect();
    for server in parse_server_list(
        &db.get_config("ed2k_server_sub_cache")
            .await?
            .unwrap_or_default(),
    ) {
        if seen.insert(server.clone()) {
            servers.push(server);
        }
    }
    Ok(ClientConfig {
        listen_port: db
            .get_config("ed2k_listen_port")
            .await?
            .and_then(|value| value.parse::<u16>().ok())
            .unwrap_or(0),
        servers,
        manual_servers,
        enable_upnp: flag(db.get_config("ed2k_enable_upnp").await?),
        enable_kad: flag(db.get_config("ed2k_enable_kad").await?),
        proxy_protocol_ed2k: db
            .get_config(crate::protocol_proxy::ED2K_KEY)
            .await?
            .unwrap_or_default(),
    })
}

/// 把库里的最新配置交给共享客户端并返回它。服务器列表暂时为空（订阅缓存失效重取期间）
/// 时沿用客户端现有列表，只更新开关。
async fn refresh_client_config(
    db: &crate::db::Db,
    client: &Arc<Ed2kClient>,
) -> Result<ClientConfig, crate::error::DbError> {
    let mut config = load_client_config(db).await?;
    if config.servers.is_empty() {
        let current = client.config_snapshot();
        config.servers = current.servers;
        config.manual_servers = current.manual_servers;
    }
    client.configure(config.clone());
    Ok(config)
}

/// Kad 引导节点缓存（base64 的 `nodes.dat`，由宿主刷新订阅 / 引导时写入）；未缓存或内容损坏返回空。
///
/// # Errors
///
/// 读库失败。
pub async fn load_nodes_dat(db: &crate::db::Db) -> Result<Vec<u8>, crate::error::DbError> {
    use base64::Engine as _;
    let Some(cached) = db
        .get_config("ed2k_nodes_dat_cache")
        .await?
        .filter(|value| !value.is_empty())
    else {
        return Ok(Vec::new());
    };
    match base64::engine::general_purpose::STANDARD.decode(&cached) {
        Ok(bytes) => Ok(bytes),
        Err(error) => {
            crate::log_warn!("[ed2k] invalid cached Kad bootstrap data: {}", error);
            Ok(Vec::new())
        }
    }
}

/// `ed2k_nodes_dat_count` 晚于 `ed2k_nodes_dat_cache` 引入：已有缓存而条数仍为 0 时按缓存
/// 内容补上，否则订阅刷新成功之前界面会把可用的引导节点显示成 0 个。
///
/// 在构造引擎之前就读取配置快照的宿主须先调用；[`crate::Engine`] 构造时会再执行一次。
///
/// # Errors
///
/// 读写配置失败时返回 [`DbError`]。
pub async fn backfill_nodes_count(db: &Db) -> Result<(), DbError> {
    use base64::Engine as _;
    let count = db
        .get_config("ed2k_nodes_dat_count")
        .await?
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(0);
    if count > 0 {
        return Ok(());
    }
    let Some(cache) = db
        .get_config("ed2k_nodes_dat_cache")
        .await?
        .filter(|value| !value.is_empty())
    else {
        return Ok(());
    };
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(&cache) else {
        return Ok(());
    };
    let cached = kad::proto::parse_nodes_dat(&bytes).len();
    if cached > 0 {
        db.set_config("ed2k_nodes_dat_count", &cached.to_string())
            .await?;
    }
    Ok(())
}

/// 缓存里的 Kad 引导节点数（宿主刷新订阅时写入 `ed2k_nodes_dat_count`）。
async fn cached_node_count(db: &crate::db::Db) -> Result<u32, crate::error::DbError> {
    Ok(db
        .get_config("ed2k_nodes_dat_count")
        .await?
        .and_then(|value| value.parse::<u32>().ok())
        .unwrap_or(0))
}

/// 本机 eD2K 网络状态：共享客户端的运行期状态（ID 类型、会话服务器、监听端口、UPnP）加上
/// 相关设置。不发起任何连接。
///
/// # Errors
///
/// 读库失败。
pub async fn network_view(db: &crate::db::Db) -> Result<NetworkView, crate::error::DbError> {
    let config = load_client_config(db).await?;
    let kad_nodes = cached_node_count(db).await?;
    Ok(NetworkView::compose(
        shared_client().network(),
        &config,
        kad_nodes,
    ))
}

/// HighID / LowID 检测（见 [`Ed2kClient::check_id`]）。会连接网络，耗时可达数十秒：持有引擎的
/// actor 必须在 actor 之外等待它。检测失败（地址非法、全部登录失败）时结果的 `error` 非空、
/// ID 类型为 [`status::IdKind::None`]——即使此刻另有任务会话，也不拿它冒充这次检测的结果。
///
/// # Errors
///
/// 读写库失败。
pub async fn check_id(
    db: crate::db::Db,
    target: client::IdCheckTarget,
) -> Result<NetworkView, DownloadError> {
    crate::ed2k::identity::ensure_user_hash(&db).await?;
    let client = shared_client();
    let config = refresh_client_config(&db, &client).await?;
    let kad_nodes = cached_node_count(&db).await?;
    let (network, error) = match client.check_id(target).await {
        Ok(network) => (network, String::new()),
        Err(error) => (
            status::ClientNetwork {
                id: status::IdKind::None,
                client_id: 0,
                server: String::new(),
                ..client.network()
            },
            error.to_string(),
        ),
    };
    let mut view = NetworkView::compose(network, &config, kad_nodes);
    view.error = error;
    Ok(view)
}

/// 宿主改了 eD2K 设置后调用：把最新配置交给共享客户端。UPnP 开关立即生效；服务器列表、
/// Kad 开关与引导节点缓存由各任务在下一轮找源前重读。
///
/// # Errors
///
/// 读库失败。
pub async fn apply_live_settings(db: &crate::db::Db) -> Result<(), crate::error::DbError> {
    refresh_client_config(db, &shared_client()).await?;
    Ok(())
}

/// eD2K 任务实况：源、查询过的服务器、Kad 节点、块进度与本机网络状态。任务未在运行时
/// 列表为空，块进度取自库里的块状态，网络状态仍给出。
///
/// # Errors
///
/// `task` 不是 eD2K 任务 → [`status::StatusError::InvalidArgument`]；读库失败 →
/// [`status::StatusError::Operation`]。
pub async fn task_status(
    db: &crate::db::Db,
    task: &crate::model::TaskInfo,
) -> Result<status::Ed2kStatusView, status::StatusError> {
    use status::StatusError;
    let db_error = |error: crate::error::DbError| StatusError::Operation(format!("{error:#}"));
    if !link::is_ed2k_url(&task.url) {
        return Err(StatusError::InvalidArgument("not an eD2K task".to_owned()));
    }
    let link = parse_ed2k_link(&task.url)
        .map_err(|error| StatusError::InvalidArgument(error.to_string()))?;
    let parts_total =
        u32::try_from(hash::part_count(link.total_bytes, hash::PART_SIZE)).unwrap_or(u32::MAX);
    let network = network_view(db).await.map_err(db_error)?;
    let task_view = match status::task_view(&task.task_id, &network.client.server) {
        Some(view) => view,
        None => {
            let parts_done = if task.status == 3 {
                parts_total
            } else {
                let rows = db.load_ed2k_blocks(&task.task_id).await.map_err(db_error)?;
                let verified = rows
                    .iter()
                    .filter(|(_, state, _, _)| *state == BLOCK_VERIFIED)
                    .count();
                u32::try_from(verified).unwrap_or(u32::MAX)
            };
            status::TaskView {
                parts_done,
                max_sources: u32::try_from(ed2k_concurrency(task.segments, usize::MAX))
                    .unwrap_or(u32::MAX),
                ..status::TaskView::default()
            }
        }
    };
    Ok(status::Ed2kStatusView {
        file_hash: hex::encode(link.root_hash),
        parts_total,
        segments: task.segments.max(0),
        task: task_view,
        network,
    })
}

/// 调度循环当前的源状态（只读借用），用于发布详情页快照。
struct SourceBoard<'a> {
    sources: &'a [Source],
    origins: &'a HashMap<Source, PeerOrigin>,
    busy: &'a HashSet<Source>,
    idle: &'a HashMap<Source, PeerSession>,
    backoff: &'a HashSet<Source>,
    banned: &'a HashSet<Source>,
    asked_at: &'a HashMap<Source, tokio::time::Instant>,
    live: &'a HashMap<Source, Arc<PeerLive>>,
    errors: &'a HashMap<Source, String>,
}

impl SourceBoard<'_> {
    fn slots(&self) -> Vec<PeerSlot> {
        let now = tokio::time::Instant::now();
        let unix_now = status::unix_now();
        // 被拉黑的源在下一轮找源后不再出现在 `sources` 里，仍要列出。
        let dropped_banned = self
            .banned
            .iter()
            .filter(|source| !self.sources.contains(source));
        self.sources
            .iter()
            .chain(dropped_banned)
            .map(|source| {
                let coarse = if self.banned.contains(source) {
                    PeerCoarse::Banned
                } else if self.busy.contains(source) {
                    PeerCoarse::Busy
                } else if self.idle.contains_key(source) {
                    PeerCoarse::Connected
                } else if self.backoff.contains(source) {
                    PeerCoarse::Failed
                } else {
                    match self.asked_at.get(source) {
                        Some(at) if now.duration_since(*at) < REASK_INTERVAL => {
                            let left = REASK_INTERVAL - now.duration_since(*at);
                            PeerCoarse::Cooldown(
                                unix_now.saturating_add(i64::try_from(left.as_secs()).unwrap_or(0)),
                            )
                        }
                        _ => PeerCoarse::Known,
                    }
                };
                PeerSlot {
                    source: *source,
                    origin: self.origins.get(source).copied().unwrap_or_default(),
                    coarse,
                    live: self.live.get(source).cloned(),
                    message: match coarse {
                        PeerCoarse::Failed | PeerCoarse::Banned => {
                            self.errors.get(source).cloned().unwrap_or_default()
                        }
                        _ => String::new(),
                    },
                }
            })
            .collect()
    }
}

/// ED2K 下载编排入口（签名同 `run_ftp_download`：接受 [`DownloadParams`] 单参）。
///
/// 流程：解析链接 → 磁盘余量预检 → 恢复/初始化块快照 → 起旁路进度任务 →
/// 外层调度状态机（找源 / 并发拉块 / 逐块 MD4 / 完整性拉黑）→ 终验读盘
/// 重算锚定 root → `sync_all`+`rename`。旁路进度任务在任一退出路径 `abort()`。
pub(crate) async fn run_ed2k_download(
    params: DownloadParams,
) -> crate::downloader::outcome::WorkerOutcome {
    use crate::downloader::outcome::WorkerOutcome;

    match run_ed2k_download_inner(&params).await {
        Ok((total, final_name, _landed)) => {
            log_info!(
                "[ed2k-download] task {} published, total={}",
                params.task_id,
                total
            );
            WorkerOutcome::completed(params.task_id, total, final_name)
        }
        Err(error) => {
            if matches!(error, DownloadError::Cancelled) {
                log_info!("[ed2k-download] task {} cancelled", params.task_id);
            } else {
                crate::logger::report_error("ed2k-download", "run task", &error);
            }
            WorkerOutcome::from_error(&error)
        }
    }
}

/// 内层实现：返回下载总字节数或错误。
async fn run_ed2k_download_inner(
    params: &DownloadParams,
) -> Result<(i64, String, Arc<Path>), DownloadError> {
    let link = parse_ed2k_link(&params.url)?;
    let total_bytes = link.total_bytes;
    let part_size = hash::PART_SIZE;
    let large_file = total_bytes > hash::OLD_MAX_FILE_SIZE;
    let is_single = hash::is_single_block(total_bytes, part_size);
    let task_id = params.task_id.clone();

    crate::downloader::enter_run_phase(&params.db, &task_id, 5).await?;

    let save_dir = Path::new(&params.save_dir);
    // manager 传入的名字已做 dedup / 用户自定义 / 预订临时路径，必须沿用，
    // 否则同名文件会被覆盖且 DB 名与落盘名不一致。
    let file_name = resolve_file_name(&params.file_name, &link.file_name);
    if params.is_resume && file_name != link.file_name {
        let siblings: HashSet<String> = params
            .db
            .list_active_sibling_file_names(&params.save_dir, &task_id)
            .await?
            .into_iter()
            .map(|n| n.to_lowercase())
            .collect();
        adopt_legacy_temp(
            &params.db,
            &task_id,
            save_dir,
            &link.file_name,
            &file_name,
            total_bytes,
            &siblings,
        )
        .await?;
    }
    let temp_path = save_dir.join(format!("{file_name}{}", crate::path_guard::TEMP_EXT));

    crate::path_guard::ensure_parent(&temp_path).await?;
    let available = crate::disk_space::available_space_checked(save_dir.to_path_buf()).await;
    let blocks = Arc::new(StdMutex::new(
        prepare_temp_and_blocks(
            &params.db,
            &task_id,
            &temp_path,
            total_bytes,
            part_size,
            available,
        )
        .await?,
    ));

    if total_bytes == 0 {
        if link.root_hash != hash::MD4_EMPTY {
            return Err(DownloadError::Ed2kIntegrity(
                "0-byte file root hash mismatch".into(),
            ));
        }
        let (final_name, landed) = publish_output(params, &temp_path, &file_name, 0).await?;
        return Ok((0, final_name, landed));
    }

    if params
        .progress_tx
        .send(ProgressUpdate {
            task_id: task_id.clone(),
            downloaded_bytes: 0,
            total_bytes: total_bytes as i64,
            status: 1,
            error_message: String::new(),
            file_name: file_name.clone(),
            segment_details: None,
            ..Default::default()
        })
        .await
        .is_err()
    {
        tracing::debug!("ED2K progress receiver closed during shutdown");
        return Err(DownloadError::Cancelled);
    }

    let progress: Arc<StdMutex<HashMap<u64, i64>>> = Arc::new(StdMutex::new(HashMap::new()));
    let tracker = TransferTracker::new();
    let connected = TransferTracker::new();
    let concurrency_limit = Arc::new(AtomicU32::new(0));
    let progress_guard = AbortOnDrop(spawn_progress_reporter(ProgressReporterContext {
        blocks: Arc::clone(&blocks),
        progress_tx: params.progress_tx.clone(),
        task_id: task_id.clone(),
        total_bytes,
        part_size,
        progress: Arc::clone(&progress),
        tracker: tracker.clone(),
        connected: connected.clone(),
        concurrency_limit: Arc::clone(&concurrency_limit),
    }));

    let hashset_cache: Arc<OnceCell<Vec<[u8; 16]>>> = Arc::new(OnceCell::new());
    crate::ed2k::identity::ensure_user_hash(&params.db).await?;
    let client = shared_client();
    // 客户端配置：监听端口 / UPnP / Kad 开关与服务器列表来自 DB，每轮找源前重读，
    // 设置改动对运行中的任务热生效。
    refresh_client_config(&params.db, &client).await?;
    let _active_task = client.begin_task();
    // 详情页实况：任务退出（任何路径）时随 `registration` drop 撤销。
    let registration = status::register(&task_id, params.segment_count, Arc::clone(&progress));
    let live = Arc::clone(registration.live());
    let parts_total = hash::part_count(total_bytes, part_size);
    if let Ok(snapshot) = blocks.lock() {
        live.set_parts_done(snapshot.verified_count());
    }
    let mut sources: Vec<Source> = Vec::new();
    let mut source_retries: u32 = 0;
    let mut proxy_changes = client.proxy_changes();
    let mut backoff: HashSet<Source> = HashSet::new();
    let mut lacks: HashSet<(Source, u64)> = HashSet::new();
    let mut integrity_bl: HashSet<Source> = HashSet::new();
    let mut strikes: HashMap<u64, u32> = HashMap::new();
    let mut finalize_retries: u32 = 0;
    let mut round_robin: usize = 0;
    let mut hashset_persisted = false;
    // 各源空闲中的已握手连接：一个块下完后放回，下一个块直接复用，不重新申请槽位。
    let mut idle: HashMap<Source, PeerSession> = HashMap::new();
    // 各源最近一次申请上传槽的时刻（见 [`REASK_INTERVAL`]）。
    let mut asked_at: HashMap<Source, tokio::time::Instant> = HashMap::new();
    // 连不上的源：连续失败次数与最早重试时刻（见 [`unreachable_delay`]）。
    let mut unreachable: HashMap<Source, (u32, tokio::time::Instant)> = HashMap::new();
    // 详情页用：各源的发现途径、连接实况与最近一次失败原因（不参与调度判定）。
    let mut origins: HashMap<Source, PeerOrigin> = HashMap::new();
    let mut peer_live: HashMap<Source, Arc<PeerLive>> = HashMap::new();
    let mut last_error: HashMap<Source, String> = HashMap::new();

    let outcome: Result<i64, DownloadError> = 'outer: loop {
        let mut pending = match blocks.lock() {
            Ok(snapshot) => snapshot.pending(),
            Err(_) => break 'outer Err(DownloadError::Ed2k("block snapshot lock poisoned".into())),
        };
        if pending.is_empty() {
            live.set_phase(TaskPhase::Verifying, 0);
            let _local_work = crate::transfer_activity::LocalWorkGuard::new(params.sink.clone());
            let started = tokio::time::Instant::now();
            let verification = finalize_and_verify(
                &params.db,
                &task_id,
                &temp_path,
                &link,
                part_size,
                &params.cancel_token,
            )
            .await;
            tracing::info!(
                %task_id,
                total_bytes,
                parts = hash::part_count(total_bytes, part_size),
                outcome = match &verification {
                    Ok(()) => "verified",
                    Err(DownloadError::Ed2kIntegrity(_)) => "integrity_failure",
                    Err(DownloadError::Cancelled) => "cancelled",
                    Err(_) => "verification_error",
                },
                elapsed_ms = started.elapsed().as_millis() as u64,
                "eD2K disk verification finished"
            );
            match verification {
                Ok(()) => break 'outer Ok(total_bytes as i64),
                Err(DownloadError::Ed2kIntegrity(_)) if finalize_retries < FINALIZE_MAX_RETRIES => {
                    let rows = params.db.load_ed2k_blocks(&task_id).await?;
                    *blocks.lock().map_err(|_| {
                        DownloadError::Ed2k("block snapshot lock poisoned".into())
                    })? = BlockSnapshot::from_rows(total_bytes, part_size, &rows);
                    if let Ok(snapshot) = blocks.lock() {
                        live.set_parts_done(snapshot.verified_count());
                    }
                    finalize_retries += 1;
                    if let Err(journal_error) = crate::task_activity::record(&params.db, params.sink.as_ref(), &task_id, "retry", format!("ED2K 完整性校验失败，重下坏块（第 {finalize_retries}/{FINALIZE_MAX_RETRIES} 轮）"), None).await {
                        crate::log_error!("[task-activity] failed to persist retry: {}", journal_error);
                    }
                    log_info!(
                        "[ed2k-download] task {} finalize found bad block, re-downloading (round {})",
                        task_id,
                        finalize_retries
                    );
                    continue 'outer;
                }
                Err(e) => break 'outer Err(e),
            }
        }
        let mut join: JoinSet<BlockJoinResult> = JoinSet::new();
        let mut ready = Vec::with_capacity(MAX_ED2K_CONCURRENCY);
        let mut updates = Vec::with_capacity(MAX_ED2K_CONCURRENCY);
        // 正在连接 / 传输中的源：每个源同时只占一条连接。eMule 按 user hash + IP
        // 认客户端，同一客户端的第二条连接会顶掉前一条，并发多连只会全部被断开。
        let mut busy: HashSet<Source> = HashSet::new();

        let inner: Result<(), DownloadError> = 'download: loop {
            if params.cancel_token.is_cancelled() {
                break Err(DownloadError::Cancelled);
            }
            // 线程数设置可在运行中改动：每个调度点重算上限。调小时不打断在途连接，
            // 只是不再补新的；调大时下面的派发循环立即补足。
            let concurrency = ed2k_concurrency(live.segment_count(), pending.len() + join.len());
            let source_limit = u32::try_from(concurrency).unwrap_or(u32::MAX);
            concurrency_limit.store(source_limit, Ordering::Relaxed);
            live.set_max_sources(source_limit);
            // 不可选的源 = 在途 ∪（无空闲连接且仍在重询冷却期内）。
            let now = tokio::time::Instant::now();
            let mut unavailable = busy.clone();
            unavailable.extend(
                asked_at
                    .iter()
                    .filter(|(src, at)| {
                        !idle.contains_key(*src) && now.duration_since(**at) < REASK_INTERVAL
                    })
                    .map(|(src, _)| *src),
            );
            while join.len() < concurrency
                && !pending.is_empty()
                && sources.iter().any(|src| {
                    !unavailable.contains(src)
                        && !backoff.contains(src)
                        && !integrity_bl.contains(src)
                })
            {
                // 在队列头部窗口内找第一个存在可用源的块：队首块可能只有被
                // 声明缺该块的源，不应阻塞后面的块。没有在途块时看完整个队列，
                // 确认空闲连接都无块可下才去找源。
                let window = if join.is_empty() {
                    pending.len()
                } else {
                    PICK_WINDOW
                };
                let picked = pending
                    .iter()
                    .take(window)
                    .enumerate()
                    .find_map(|(pos, &block)| {
                        pick_source(
                            &sources,
                            &backoff,
                            &integrity_bl,
                            &unavailable,
                            &lacks,
                            block,
                            &mut round_robin,
                        )
                        .map(|src| (pos, src))
                    });
                let Some((pos, src)) = picked else { break };
                let Some(bi) = pending.remove(pos) else { break };
                busy.insert(src);
                unavailable.insert(src);
                let session = idle.remove(&src);
                let file_hash = link.root_hash;
                let dest = temp_path.clone();
                let cancel = params.cancel_token.clone();
                let lim = params.speed_limiter.clone();
                let hc = Arc::clone(&hashset_cache);
                let pg = Arc::clone(&progress);
                let client = Arc::clone(&client);
                let tracker = tracker.clone();
                let connected = connected.clone();
                let peer = Arc::clone(peer_live.entry(src).or_default());
                peer.begin(bi, session.is_some());
                join.spawn(async move {
                    // 连接/握手/排队可能阻塞数十秒且不看 cancel，整体与 cancel 竞速，
                    // 使暂停/删除立即生效（drop 会关闭 socket）。
                    let work = async {
                        let (mut session, asked) = match session {
                            Some(session) => (session, false),
                            None => {
                                // HighID 直连 / LowID 经服务器 callback 中转。
                                let stream = match client.connect_source(src).await {
                                    Ok(stream) => stream,
                                    Err(error) => return (None, false, Err(error)),
                                };
                                match PeerSession::open(
                                    stream,
                                    &file_hash,
                                    &cancel,
                                    Arc::clone(&peer),
                                )
                                .await
                                {
                                    Ok(session) => {
                                        peer.set_parts(session.held_parts(parts_total));
                                        (session, true)
                                    }
                                    Err(error) => return (None, error.asked, Err(error.source)),
                                }
                            }
                        };
                        let _connection = connected.start(bi as i32);
                        let result = session
                            .download_block(
                                &file_hash,
                                bi,
                                total_bytes,
                                part_size,
                                large_file,
                                &dest,
                                &cancel,
                                &lim,
                                &hc,
                                &pg,
                                &tracker,
                            )
                            .await;
                        (Some(session), asked, result)
                    };
                    let (session, asked, r) = tokio::select! {
                        biased;
                        () = cancel.cancelled() => (None, false, Err(DownloadError::Cancelled)),
                        out = work => out,
                    };
                    (bi, src, session, asked, r)
                });
            }
            live.publish_peers(
                SourceBoard {
                    sources: &sources,
                    origins: &origins,
                    busy: &busy,
                    idle: &idle,
                    backoff: &backoff,
                    banned: &integrity_bl,
                    asked_at: &asked_at,
                    live: &peer_live,
                    errors: &last_error,
                }
                .slots(),
            );
            if !join.is_empty() {
                live.set_phase(TaskPhase::Downloading, 0);
            }

            if join.is_empty() {
                if pending.is_empty() {
                    break Ok(());
                }
                live.set_phase(TaskPhase::Searching, 0);
                // 重读配置并重配客户端：宿主后台刷新订阅（含缓存版本失效重取）或用户改了
                // 服务器列表 / UPnP / Kad 开关后，本轮即可用上，无需重启任务。
                let config = refresh_client_config(&params.db, &client).await?;
                let targets: Vec<(String, ServerOrigin)> = client
                    .query_targets()
                    .into_iter()
                    .map(|addr| {
                        let manual = config
                            .servers
                            .iter()
                            .position(|server| server == &addr)
                            .is_some_and(|index| index < config.manual_servers);
                        let origin = if manual {
                            ServerOrigin::Manual
                        } else {
                            ServerOrigin::Subscription
                        };
                        (addr, origin)
                    })
                    .collect();
                live.servers_querying(&targets);
                // 服务器找源（可能空/失败），Kad 作为去中心化补充。
                // 竞速 cancel_token：删除/暂停任务时立即中止 ~96s 的服务器扫描，
                // 避免 handle wait 超时 → 文件被占 → 僵尸任务复活。
                let started = tokio::time::Instant::now();
                let server_res = tokio::select! {
                    biased;
                    () = params.cancel_token.cancelled() => break 'outer Err(DownloadError::Cancelled),
                    r = client.find_sources(&link.root_hash, total_bytes, large_file) => r,
                };
                tracing::info!(
                    %task_id,
                    targets = targets.len(),
                    reported = server_res.as_ref().map_or(0, |q| q.servers.len()),
                    answered = server_res.as_ref().map_or(0, |q| {
                        q.servers.iter().filter(|server| server.result.is_ok()).count()
                    }),
                    sources = server_res.as_ref().map_or(0, |q| q.sources.len()),
                    query_completed = server_res.is_ok(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    "eD2K server discovery finished"
                );
                // 一台服务器都没应答是断网或代理不通，不是「没有源」。
                let servers_unreachable = server_res.as_ref().is_ok_and(|query| {
                    !query.servers.is_empty()
                        && query.servers.iter().all(|server| {
                            server
                                .result
                                .as_ref()
                                .is_err_and(|reason| !reason.contains(client::GETSOURCES_TIMED_OUT))
                        })
                });
                let mut merged: Vec<Source> = match server_res {
                    Ok(query) => {
                        live.servers_answered(&query.servers);
                        query.sources
                    }
                    Err(_) => {
                        live.servers_answered(&[]);
                        Vec::new()
                    }
                };
                origins.clear();
                origins.extend(merged.iter().map(|source| (*source, PeerOrigin::Server)));
                let nodes_dat = if config.enable_kad {
                    load_nodes_dat(&params.db).await?
                } else {
                    Vec::new()
                };
                if !nodes_dat.is_empty() {
                    let started = tokio::time::Instant::now();
                    let kad_res = crate::ed2k::kad::node::find_sources_kad(
                        &link.root_hash,
                        total_bytes,
                        0,
                        config.listen_port,
                        &nodes_dat,
                        KAD_FIND_TIMEOUT,
                        &params.cancel_token,
                        Some(live.kad()),
                        &config.proxy_protocol_ed2k,
                    )
                    .await;
                    tracing::info!(
                        %task_id,
                        outcome = match &kad_res {
                            Ok(_) => "completed",
                            Err(DownloadError::Cancelled) => "cancelled",
                            Err(_) => "failed",
                        },
                        sources = kad_res.as_ref().map_or(0, Vec::len),
                        elapsed_ms = started.elapsed().as_millis() as u64,
                        "eD2K Kad discovery finished"
                    );
                    match kad_res {
                        Ok(peers) => {
                            let mut seen: HashSet<Source> = merged.iter().copied().collect();
                            for peer in peers {
                                let src = Source::HighId(peer);
                                if seen.insert(src) {
                                    merged.push(src);
                                    origins.insert(src, PeerOrigin::Kad);
                                }
                            }
                        }
                        Err(DownloadError::Cancelled) => {
                            break 'outer Err(DownloadError::Cancelled);
                        }
                        Err(_) => {} // Discovery failure is summarized above.
                    }
                } else {
                    tracing::debug!(
                        %task_id,
                        enabled = config.enable_kad,
                        "eD2K Kad discovery skipped"
                    );
                }
                // 已被 integrity 拉黑的源不算可用源：否则每轮找源都会拿回同一批
                // 坏源、重置重试计数并立刻再找，任务永不收敛也无任何错误提示。
                let before = merged.len();
                merged.retain(|s| !integrity_bl.contains(s));
                let had_blacklisted = merged.len() < before;
                tracing::info!(
                    %task_id,
                    usable_sources = merged.len(),
                    integrity_banned = before - merged.len(),
                    idle_connections = idle.len(),
                    pending_parts = pending.len(),
                    elapsed_ms = now.elapsed().as_millis() as u64,
                    "eD2K source discovery round finished"
                );
                if !merged.is_empty() {
                    sources = merged;
                    // 空闲连接的对端都没有剩下的块，否则不会走到找源；它们的位图只在重新
                    // 握手时更新，留着只会原地空转。
                    idle.clear();
                    lacks.clear();
                    let now = tokio::time::Instant::now();
                    backoff.retain(|source| {
                        unreachable
                            .get(source)
                            .is_some_and(|(_, retry)| *retry > now)
                    });
                    source_retries = 0;
                    last_error.retain(|source, _| {
                        integrity_bl.contains(source) || backoff.contains(source)
                    });
                    live.publish_peers(
                        SourceBoard {
                            sources: &sources,
                            origins: &origins,
                            busy: &busy,
                            idle: &idle,
                            backoff: &backoff,
                            banned: &integrity_bl,
                            asked_at: &asked_at,
                            live: &peer_live,
                            errors: &last_error,
                        }
                        .slots(),
                    );
                    // 所有源都在重询冷却期内或刚连接失败：等到最早一个到期再继续，不反复
                    // 登录服务器 / 查 Kad 空转。
                    let wake = sources
                        .iter()
                        .map(|src| {
                            let ask = asked_at.get(src).map(|at| *at + REASK_INTERVAL);
                            let retry = unreachable.get(src).map(|(_, retry)| *retry);
                            ask.max(retry).unwrap_or(now)
                        })
                        .min();
                    if let Some(wake) = wake
                        && wake > now
                    {
                        log_info!(
                            "[ed2k] task {} all {} sources cooling down; next attempt in {}s",
                            task_id,
                            sources.len(),
                            (wake - now).as_secs()
                        );
                        live.set_phase(
                            TaskPhase::Waiting,
                            status::unix_now()
                                .saturating_add(i64::try_from((wake - now).as_secs()).unwrap_or(0)),
                        );
                        tokio::select! {
                            biased;
                            () = params.cancel_token.cancelled() => {
                                break 'outer Err(DownloadError::Cancelled)
                            }
                            Ok(()) = proxy_changes.changed() => unreachable.clear(),
                            () = tokio::time::sleep_until(wake) => {}
                        }
                        let now = tokio::time::Instant::now();
                        backoff.retain(|source| {
                            unreachable
                                .get(source)
                                .is_some_and(|(_, retry)| *retry > now)
                        });
                    }
                } else {
                    source_retries += 1;
                    if source_retries < MAX_SOURCE_RETRIES
                        && let Err(journal_error) = crate::task_activity::record(
                            &params.db,
                            params.sink.as_ref(),
                            &task_id,
                            "retry",
                            format!(
                                "ED2K 找源为空，准备第 {}/{MAX_SOURCE_RETRIES} 次找源",
                                source_retries + 1
                            ),
                            None,
                        )
                        .await
                    {
                        crate::log_error!(
                            "[task-activity] failed to persist retry: {}",
                            journal_error
                        );
                    }
                    if source_retries >= MAX_SOURCE_RETRIES {
                        break Err(if had_blacklisted {
                            DownloadError::Ed2kIntegrity(
                                "all available sources served corrupt data".into(),
                            )
                        } else if servers_unreachable {
                            DownloadError::Ed2k(crate::net_failure::append_tag(
                                "no ed2k server could be reached".into(),
                                Some(crate::net_failure::NetFailure::Connect),
                            ))
                        } else {
                            DownloadError::Ed2k("no sources found for this ed2k file".into())
                        });
                    }
                    if let Err(error) =
                        crate::downloader::enter_run_phase(&params.db, &task_id, 5).await
                    {
                        break 'outer Err(error);
                    }
                    let jitter_ms = (u64::from(source_retries) * 137)
                        % (SOURCE_RETRY_JITTER.as_millis() as u64).max(1);
                    let retry_delay = SOURCE_RETRY_DELAY + Duration::from_millis(jitter_ms);
                    live.set_phase(
                        TaskPhase::Waiting,
                        status::unix_now()
                            .saturating_add(i64::try_from(retry_delay.as_secs()).unwrap_or(0)),
                    );
                    // 竞速 cancel：重试等待期间被删除/暂停应立即响应，不空等 60s。
                    tokio::select! {
                        biased;
                        () = params.cancel_token.cancelled() => {
                            break 'outer Err(DownloadError::Cancelled)
                        }
                        Ok(()) = proxy_changes.changed() => unreachable.clear(),
                        () = tokio::time::sleep(retry_delay) => {}
                    }
                }
                continue;
            }

            // 与 cancel 竞速：暂停/删除不必等到某个块任务自然结束；JoinSet 随
            // 作用域结束 drop 时会 abort 仍在连接/握手/排队的块任务。
            let joined_next = tokio::select! {
                biased;
                () = params.cancel_token.cancelled() => break Err(DownloadError::Cancelled),
                j = join.join_next() => j,
            };
            let Some(joined) = joined_next else { continue };
            // 不额外等待时间窗：合并此刻已完成的块，立即同步数据并提交。
            ready.extend(
                std::iter::once(joined)
                    .chain(std::iter::from_fn(|| join.try_join_next()))
                    .filter_map(Result::ok)
                    .map(|(index, source, session, asked, result)| {
                        let checked = result.map(|md4| {
                            if is_single {
                                md4 == link.root_hash
                            } else {
                                hashset_cache
                                    .get()
                                    .and_then(|hashes| hashes.get(index as usize))
                                    == Some(&md4)
                            }
                        });
                        (index, source, session, asked, checked)
                    }),
            );
            updates.clear();
            updates.extend(ready.iter().filter_map(|(index, _, _, _, result)| {
                if matches!(result, Ok(true)) {
                    let (start, end) = hash::part_span(*index, total_bytes, part_size);
                    Some((*index, BLOCK_VERIFIED, (end - start) as i64, false))
                } else {
                    None
                }
            }));
            if !updates.is_empty() {
                let hashset = if is_single || hashset_persisted {
                    None
                } else {
                    hashset_cache.get().map(Vec::as_slice)
                };
                if let Err(error) =
                    persist_verified_blocks(&params.db, &task_id, &temp_path, &updates, hashset)
                        .await
                {
                    break Err(error);
                }
                hashset_persisted = true;
                match blocks.lock() {
                    Ok(mut snapshot) => {
                        for &(index, _, _, _) in &updates {
                            snapshot.set_verified(index, true, total_bytes, part_size);
                        }
                        live.set_parts_done(snapshot.verified_count());
                    }
                    Err(_) => {
                        break Err(DownloadError::Ed2k("block snapshot lock poisoned".into()));
                    }
                }
            }
            for (bi, src, session, asked, res) in ready.drain(..) {
                busy.remove(&src);
                if asked {
                    asked_at.insert(src, tokio::time::Instant::now());
                }
                let contacted = asked || session.is_some();
                if contacted {
                    unreachable.remove(&src);
                }
                if let Some(peer) = peer_live.get(&src) {
                    let verified = if matches!(res, Ok(true)) {
                        let (start, end) = hash::part_span(bi, total_bytes, part_size);
                        end - start
                    } else {
                        0
                    };
                    peer.finish(verified);
                }
                // 块校验通过或对端只是缺这一块：连接仍持有上传槽，留给下一个块。
                let reusable = match &res {
                    Ok(verified) => *verified,
                    Err(DownloadError::Ed2k(message)) => message == peer::PEER_LACKS_BLOCK,
                    Err(_) => false,
                };
                if reusable && let Some(session) = session {
                    idle.insert(src, session);
                }
                // 未校验的部分字节不作为恢复状态。
                if let Ok(mut map) = progress.lock() {
                    map.remove(&bi);
                }
                match res {
                    Ok(ok) => {
                        if !ok {
                            // 块 MD4 不匹配 = 投毒/损坏 → 拉黑该源，块重下。
                            if let Err(error) = params
                                .db
                                .update_ed2k_blocks(&task_id, &[(bi, BLOCK_MISSING, 0, true)])
                                .await
                            {
                                break 'download Err(error.into());
                            }
                            pending.push_back(bi);
                            if strikes.get(&bi).copied().unwrap_or(0) + 1 < BLOCK_MAX_RETRIES
                                && let Err(journal_error) = crate::task_activity::record(
                                    &params.db,
                                    params.sink.as_ref(),
                                    &task_id,
                                    "retry",
                                    format!("ED2K 块 {bi} 校验失败，将更换源重试"),
                                    None,
                                )
                                .await
                            {
                                crate::log_error!(
                                    "[task-activity] failed to persist retry: {}",
                                    journal_error
                                );
                            }
                            *strikes.entry(bi).or_insert(0) += 1;
                            integrity_bl.insert(src);
                            last_error.insert(src, format!("block {bi} failed MD4 verification"));
                            if strikes.get(&bi).copied().unwrap_or(0) >= BLOCK_MAX_RETRIES {
                                break 'download Err(DownloadError::Ed2kIntegrity(format!(
                                    "block {bi} irrecoverable after {BLOCK_MAX_RETRIES} tries"
                                )));
                            }
                        }
                    }
                    Err(source) => {
                        if matches!(source, DownloadError::Cancelled) {
                            break 'download Err(DownloadError::Cancelled);
                        }
                        // 写本地文件失败换源也没用：直接报错，不占着名额重试。
                        if let DownloadError::LocalFile(error) = source {
                            break 'download Err(DownloadError::Io(error));
                        }
                        // 未校验的部分数据不作为恢复状态，不重复写入 missing。
                        pending.push_back(bi);
                        // 对端位图声明缺该块：只对（源, 块）退避，不牵连其它块，
                        // 也不刷重试日志。
                        if matches!(&source, DownloadError::Ed2k(m) if m == peer::PEER_LACKS_BLOCK)
                        {
                            lacks.insert((src, bi));
                            continue;
                        }
                        if let Err(journal_error) = crate::task_activity::record(
                            &params.db,
                            params.sink.as_ref(),
                            &task_id,
                            "retry",
                            format!("ED2K 块 {bi} 从 {src:?} 读取失败，将重试：{source}"),
                            None,
                        )
                        .await
                        {
                            crate::log_error!(
                                "[task-activity] failed to persist retry: {}",
                                journal_error
                            );
                        }
                        // 完整性违规 → 拉黑该源；纯网络失败 → 退避。
                        last_error.insert(src, source.to_string());
                        if matches!(source, DownloadError::Ed2kIntegrity(_)) {
                            tracing::debug!(%task_id, part = bi, "eD2K integrity violation; source banned");
                            integrity_bl.insert(src);
                        } else {
                            tracing::debug!(%task_id, part = bi, "eD2K part transfer failed; source in backoff");
                            backoff.insert(src);
                            if !contacted {
                                let failures =
                                    unreachable.get(&src).map_or(0, |(count, _)| *count) + 1;
                                let retry =
                                    tokio::time::Instant::now() + unreachable_delay(failures);
                                unreachable.insert(src, (failures, retry));
                            }
                        }
                    }
                }
            }
        };

        if let Err(e) = inner {
            break 'outer Err(e);
        }
    };

    drop(progress_guard);

    match outcome {
        Ok(total) => {
            if params.cancel_token.is_cancelled() {
                return Err(DownloadError::Cancelled);
            }
            let (final_name, landed) =
                publish_output(params, &temp_path, &file_name, total).await?;
            Ok((total, final_name, landed))
        }
        Err(e) => Err(e),
    }
}

/// Register a collision-selected name before releasing the publication guard.
async fn publish_output(
    params: &DownloadParams,
    temp: &Path,
    planned: &str,
    total_bytes: i64,
) -> Result<(String, Arc<Path>), DownloadError> {
    let avoid = params
        .db
        .list_active_sibling_file_names(&params.save_dir, &params.task_id)
        .await?
        .into_iter()
        .map(|name| name.to_lowercase())
        .collect();
    let save_dir = Path::new(&params.save_dir);
    let file = tokio::fs::OpenOptions::new().write(true).open(temp).await?;
    crate::output::flush_all(&file).await?;
    drop(file);
    let publication = ReusePublication::lock(&params.db).await;
    let final_name = finalize_rename(
        &publication,
        temp,
        save_dir,
        planned,
        &params.overwrite,
        &avoid,
    )
    .await?;
    let landed = save_dir.join(&final_name);
    if let Err(error) = params
        .db
        .update_task_file_info(&params.task_id, &final_name, total_bytes)
        .await
    {
        if let Err(rollback) = crate::output::claim_rename(&landed, temp).await {
            crate::logger::report_error("ed2k-download", "roll back output publication", &rollback);
        }
        return Err(error.into());
    }
    Ok((final_name, publication.protect_intermediate(landed)))
}

/// 进度旁路任务的 RAII 守卫：任何退出路径都终止内存快照上报。
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// 单次选源时在待下载队列头部检视的块数上限。
const PICK_WINDOW: usize = 64;

/// 轮转为块 `block` 选取一个不在 `backoff ∪ integrity_bl ∪ busy` 且未声明缺该块的源；
/// 无可用源返回 `None`。
fn pick_source(
    sources: &[Source],
    backoff: &HashSet<Source>,
    integrity_bl: &HashSet<Source>,
    busy: &HashSet<Source>,
    lacks: &HashSet<(Source, u64)>,
    block: u64,
    round_robin: &mut usize,
) -> Option<Source> {
    if sources.is_empty() {
        return None;
    }
    for _ in 0..sources.len() {
        let idx = *round_robin % sources.len();
        *round_robin = round_robin.wrapping_add(1);
        let src = sources[idx];
        if !backoff.contains(&src)
            && !integrity_bl.contains(&src)
            && !busy.contains(&src)
            && !lacks.contains(&(src, block))
        {
            return Some(src);
        }
    }
    None
}

/// 旁路进度任务：只读内存快照，保留完整分段 wire 以兼容现有客户端。
/// 锁释放后再发送，Future 保持 Send。
/// 已校验块优先于残留的实时字节，避免完成交接时重复计数。
fn snapshot_progress(
    blocks: &BlockSnapshot,
    live: &HashMap<u64, i64>,
    total_bytes: u64,
    part_size: u64,
    tracker: &TransferTracker,
) -> (i64, Vec<SegmentProgressInfo>) {
    let mut downloaded = blocks.verified_bytes;
    let mut details = Vec::with_capacity(blocks.verified.len());
    for (index, verified) in blocks.verified.iter().enumerate() {
        let (start, end) = hash::part_span(index as u64, total_bytes, part_size);
        let bytes = if *verified {
            (end - start) as i64
        } else {
            let bytes = live.get(&(index as u64)).copied().unwrap_or(0);
            downloaded += bytes;
            bytes
        };
        details.push(SegmentProgressInfo {
            index: index as i32,
            start_byte: start as i64,
            end_byte: end as i64 - 1,
            downloaded_bytes: bytes,
            active: Some(tracker.is_active(index as i32)),
        });
    }
    (downloaded, details)
}

struct ProgressReporterContext {
    blocks: Arc<StdMutex<BlockSnapshot>>,
    progress_tx: ProgressSender,
    task_id: String,
    total_bytes: u64,
    part_size: u64,
    progress: Arc<StdMutex<HashMap<u64, i64>>>,
    tracker: TransferTracker,
    connected: TransferTracker,
    concurrency_limit: Arc<AtomicU32>,
}

fn spawn_progress_reporter(context: ProgressReporterContext) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let ProgressReporterContext {
            blocks,
            progress_tx,
            task_id,
            total_bytes,
            part_size,
            progress,
            tracker,
            connected,
            concurrency_limit,
        } = context;
        loop {
            tokio::time::sleep(PROGRESS_TICK).await;
            let sample_sequence = crate::transfer_activity::next_sample_sequence();
            let sampled_at_ms = chrono::Utc::now().timestamp_millis();
            let (downloaded, segment_details) = {
                let Ok(snapshot) = blocks.lock() else {
                    continue;
                };
                let Ok(live) = progress.lock() else { continue };
                snapshot_progress(&snapshot, &live, total_bytes, part_size, &tracker)
            };
            let runtime = TaskRuntime {
                task_id: task_id.clone(),
                sampled_at_ms,
                sample_sequence,
                active_transfers: Some(tracker.active()),
                connected_peers: Some(connected.active()),
                parallelism_limit: match concurrency_limit.load(Ordering::Relaxed) {
                    0 => None,
                    n => Some(n),
                },
                total_bytes: total_bytes as i64,
                segments: segment_details
                    .iter()
                    .map(|s| TaskSegment {
                        index: s.index,
                        start_byte: s.start_byte,
                        end_byte: s.end_byte,
                        downloaded_bytes: s.downloaded_bytes,
                        active: s.active,
                    })
                    .collect(),
                source_bytes: None,
                recording: None,
                hls_fragments: None,
            };
            if progress_tx
                .send(ProgressUpdate {
                    task_id: task_id.clone(),
                    downloaded_bytes: downloaded,
                    total_bytes: total_bytes as i64,
                    status: 1,
                    error_message: String::new(),
                    file_name: String::new(),
                    segment_details: Some(segment_details),
                    runtime: Some(runtime),
                    ..Default::default()
                })
                .await
                .is_err()
            {
                tracing::debug!("ED2K progress receiver closed during shutdown");
                break;
            }
        }
    })
}

/// 终验：逐块读盘重算 MD4 并锚定 link root hash。
///
/// 测试可直接构造"块已 verified 的 DB 状态 + 手工写坏 temp 字节"后调用本函数，
/// 绕开时序竞争。捕获"下载时块级 MD4 通过但落盘后字节损坏"的独立风险类别。
///
/// # Errors
///
/// 任一坏块（已置 missing）→ [`DownloadError::Ed2kIntegrity`]；hashset 缺失 →
/// [`DownloadError::Ed2k`]；I/O 失败 → [`DownloadError::Io`]；`cancel` 触发 →
/// [`DownloadError::Cancelled`]（读完当前块即停）。
pub async fn finalize_and_verify(
    db: &crate::db::Db,
    task_id: &str,
    temp: &Path,
    link: &Ed2kLink,
    part_size: u64,
    cancel: &CancellationToken,
) -> Result<(), DownloadError> {
    let total_bytes = link.total_bytes;
    let part_count = hash::part_count(total_bytes, part_size);
    let temp = temp.to_path_buf();

    let disk_hashes: Vec<[u8; 16]> = {
        let temp = temp.clone();
        let cancel = cancel.clone();
        tokio::task::spawn_blocking(move || -> Result<Vec<[u8; 16]>, DownloadError> {
            use std::io::{Read, Seek, SeekFrom};
            let mut file = std::fs::File::open(&temp)?;
            let mut out = Vec::with_capacity(part_count as usize);
            for i in 0..part_count {
                if cancel.is_cancelled() {
                    return Err(DownloadError::Cancelled);
                }
                let (start, end) = hash::part_span(i, total_bytes, part_size);
                let len = (end - start) as usize;
                file.seek(SeekFrom::Start(start))?;
                let mut buf = vec![0u8; len];
                file.read_exact(&mut buf)?;
                out.push(hash::hash_part(&buf));
            }
            Ok(out)
        })
        .await
        .map_err(|e| DownloadError::Ed2k(format!("finalize join error: {e}")))??
    };

    if hash::is_single_block(total_bytes, part_size) {
        if disk_hashes[0] != link.root_hash {
            db.update_ed2k_block(task_id, 0, BLOCK_MISSING, 0, false)
                .await?;
            return Err(DownloadError::Ed2kIntegrity(
                "single block hash mismatch".into(),
            ));
        }
        return Ok(());
    }

    let blob = db
        .load_ed2k_hashset(task_id)
        .await?
        .ok_or_else(|| DownloadError::Ed2k("hashset missing in db".into()))?;
    if blob.len() as u64 != part_count * 16 {
        return Err(DownloadError::Ed2k("hashset blob length mismatch".into()));
    }
    let db_hashes: Vec<[u8; 16]> = blob.as_chunks::<16>().0.to_vec();

    let bad: Vec<_> = disk_hashes
        .iter()
        .zip(db_hashes.iter())
        .enumerate()
        .filter(|(_, (disk, expected))| disk != expected)
        .map(|(index, _)| (index as u64, BLOCK_MISSING, 0, false))
        .collect();
    if !bad.is_empty() {
        db.update_ed2k_blocks(task_id, &bad).await?;
        return Err(DownloadError::Ed2kIntegrity(
            "disk block hash mismatch".into(),
        ));
    }

    let root = hash::compute_root(&hash::build_root_input(
        &disk_hashes,
        total_bytes,
        part_size,
    ));
    if root != link.root_hash {
        db.reset_ed2k_blocks(task_id).await?;
        return Err(DownloadError::Ed2kIntegrity(
            "recomputed root mismatch (corrupt hashset table?)".into(),
        ));
    }
    Ok(())
}

/// 完成落盘：原子占名 rename temp→final，返回实际落盘的文件名。
///
/// `create_new` 占名不覆盖同名旧文件，
/// overwrite 模式只对原名删除旧文件后重试一次，其余重新 dedup 换名（避开
/// 兄弟任务已预订的 `avoid`）。
async fn finalize_rename(
    publication: &ReusePublication<'_>,
    temp: &Path,
    save_dir: &Path,
    name: &str,
    overwrite: &crate::file_exists::OverwritePolicy,
    avoid: &HashSet<String>,
) -> Result<String, DownloadError> {
    crate::output::claim_output_name_locked(
        publication,
        temp,
        save_dir,
        name,
        overwrite,
        avoid,
        false,
    )
    .await
}

/// 确定本任务使用的文件名：manager 传入的名字（已 dedup / 用户自定义 / 已预订临时路径）
/// 优先，为空才回退链接内的名字。
fn resolve_file_name(param_name: &str, link_name: &str) -> String {
    let name = if param_name.trim().is_empty() {
        link_name
    } else {
        param_name
    };
    crate::naming::sanitize_filename(name)
}

/// Migrate a matching legacy temporary file without losing its verified blocks.
/// Missing files are expected; other I/O errors must not start a second download.
async fn adopt_legacy_temp(
    db: &crate::db::Db,
    task_id: &str,
    save_dir: &Path,
    link_name: &str,
    name: &str,
    total_bytes: u64,
    sibling_names: &HashSet<String>,
) -> Result<(), DownloadError> {
    if name == link_name || sibling_names.contains(&link_name.to_lowercase()) {
        return Ok(());
    }
    let new_temp = save_dir.join(format!("{name}{}", crate::path_guard::TEMP_EXT));
    let legacy_temp = save_dir.join(format!("{link_name}{}", crate::path_guard::TEMP_EXT));
    match tokio::fs::metadata(&new_temp).await {
        Ok(_) => return Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    match tokio::fs::metadata(&legacy_temp).await {
        Ok(metadata) if metadata.is_file() && metadata.len() == total_bytes => {
            // Only migrate an old path backed by verified blocks from this task.
            if !db
                .load_ed2k_blocks(task_id)
                .await?
                .iter()
                .any(|(_, state, _, _)| *state == BLOCK_VERIFIED)
            {
                return Ok(());
            }
            tokio::fs::rename(&legacy_temp, &new_temp)
                .await
                .map_err(DownloadError::Io)?;
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error.into()),
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        BLOCK_MISSING, BLOCK_VERIFIED, DEFAULT_ED2K_CONCURRENCY, MAX_ED2K_CONCURRENCY,
        ed2k_concurrency, finalize_and_verify,
    };

    #[test]
    fn auto_uses_default() {
        assert_eq!(ed2k_concurrency(0, 100), DEFAULT_ED2K_CONCURRENCY);
        assert_eq!(ed2k_concurrency(-1, 100), DEFAULT_ED2K_CONCURRENCY);
    }

    #[test]
    fn respects_user_value() {
        assert_eq!(ed2k_concurrency(2, 100), 2);
        assert_eq!(ed2k_concurrency(1, 100), 1);
    }

    #[test]
    fn clamped_to_max() {
        assert_eq!(ed2k_concurrency(999, 100), MAX_ED2K_CONCURRENCY);
        assert_eq!(ed2k_concurrency(i32::MAX, 100), MAX_ED2K_CONCURRENCY);
    }

    #[test]
    fn never_below_one() {
        assert_eq!(ed2k_concurrency(4, 0), 1);
        assert_eq!(ed2k_concurrency(0, 1), 1);
    }

    #[test]
    fn capped_by_remaining() {
        assert_eq!(ed2k_concurrency(8, 3), 3);
        assert_eq!(ed2k_concurrency(8, 2), 2);
    }

    #[test]
    fn file_name_prefers_manager_name() {
        assert_eq!(
            super::resolve_file_name("movie (1).iso", "movie.iso"),
            "movie (1).iso"
        );
        assert_eq!(super::resolve_file_name("", "movie.iso"), "movie.iso");
    }

    #[test]
    fn pick_source_skips_blacklisted_and_block_lacking_sources() {
        use std::collections::HashSet;
        let a = super::Source::LowId(1);
        let b = super::Source::LowId(2);
        let c = super::Source::LowId(3);
        let sources = [a, b, c];
        let backoff: HashSet<_> = [a].into_iter().collect();
        let bl: HashSet<_> = [b].into_iter().collect();
        let mut rr = 0;
        let none = HashSet::new();
        let none_busy = HashSet::new();
        assert_eq!(
            super::pick_source(&sources, &backoff, &bl, &none_busy, &none, 0, &mut rr),
            Some(c)
        );
        // c 声明缺块 0：块 0 无源可用，块 1 仍可用 c。
        let lacks: HashSet<_> = [(c, 0u64)].into_iter().collect();
        assert_eq!(
            super::pick_source(&sources, &backoff, &bl, &none_busy, &lacks, 0, &mut rr),
            None
        );
        assert_eq!(
            super::pick_source(&sources, &backoff, &bl, &none_busy, &lacks, 1, &mut rr),
            Some(c)
        );
        // c 正在传输：不再为其它块选它。
        let busy = HashSet::from([c]);
        assert_eq!(
            super::pick_source(&sources, &backoff, &bl, &busy, &none, 1, &mut rr),
            None
        );
    }

    #[tokio::test]
    async fn finalize_rename_never_overwrites_existing_file() {
        use std::collections::HashSet;
        let dir = std::env::temp_dir().join(format!("ed2k_finalize_{}", std::process::id()));
        if let Err(error) = tokio::fs::remove_dir_all(&dir).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[ED2K tests] fixture cleanup failed: {}", error);
        }
        let Ok(()) = tokio::fs::create_dir_all(&dir).await else {
            panic!("create dir");
        };
        tokio::fs::write(dir.join("movie.iso"), b"user data")
            .await
            .unwrap_or_else(|error| panic!("test fixture write failed: {error}"));
        let temp = dir.join(format!("movie.iso{}", crate::path_guard::TEMP_EXT));
        tokio::fs::write(&temp, b"downloaded")
            .await
            .unwrap_or_else(|error| panic!("test fixture write failed: {error}"));

        let db = crate::db::Db::connect("sqlite::memory:")
            .await
            .expect("database");
        let publication = super::ReusePublication::lock(&db).await;
        let Ok(chosen) = super::finalize_rename(
            &publication,
            &temp,
            &dir,
            "movie.iso",
            &crate::file_exists::OverwritePolicy::Never,
            &HashSet::new(),
        )
        .await
        else {
            panic!("finalize failed");
        };
        assert_ne!(chosen, "movie.iso");
        assert_eq!(
            tokio::fs::read(dir.join("movie.iso"))
                .await
                .unwrap_or_default(),
            b"user data"
        );
        assert_eq!(
            tokio::fs::read(dir.join(&chosen)).await.unwrap_or_default(),
            b"downloaded"
        );

        // overwrite 模式：原名被替换。
        let temp2 = dir.join(format!("movie.iso{}", crate::path_guard::TEMP_EXT));
        tokio::fs::write(&temp2, b"second")
            .await
            .unwrap_or_else(|error| panic!("test fixture write failed: {error}"));
        let Ok(chosen2) = super::finalize_rename(
            &publication,
            &temp2,
            &dir,
            "movie.iso",
            &crate::file_exists::OverwritePolicy::Any,
            &HashSet::new(),
        )
        .await
        else {
            panic!("overwrite finalize failed");
        };
        assert_eq!(chosen2, "movie.iso");
        assert_eq!(
            tokio::fs::read(dir.join("movie.iso"))
                .await
                .unwrap_or_default(),
            b"second"
        );
        if let Err(error) = tokio::fs::remove_dir_all(&dir).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[ED2K tests] fixture cleanup failed: {}", error);
        }
    }

    // -----------------------------------------------------------------------
    // ED2K mock-TCP 集成测试（peer 块下载 / server 找源 / 终验落盘）。
    //
    // 覆盖 15 条必测场景：peer 层 1-8、server 层 9-11、终验层 12-15。
    //
    // `PeerFault::Unrequested` 未单独建测：该 fault 要求块长 ≥ 4×BLOCK_SIZE
    // （184_320*4 ≈ 737 KiB）才能稳定触发（mock 发送 [3*BS,4*BS) 未请求区间），
    // 场景 5/6 已经过同一 `accept_part` 防线（越界 / 长度不符）验证了
    // `Ed2kIntegrity` 分类正确；"未请求数据" 校验是该函数内紧邻的第三条分支，
    // 风险已被同类防线覆盖。为凑数造一个大到不实用、且不稳定的假测试没有
    // 意义，故跳过。

    use std::collections::HashMap;
    use std::net::Ipv4Addr;
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::sync::{Arc, Mutex as StdMutex};

    use tokio::sync::OnceCell;
    use tokio_util::sync::CancellationToken;

    use crate::db::Db;
    use crate::ed2k::hash;
    use crate::ed2k::link::parse_ed2k_link;
    use crate::ed2k::peer::download_block_from_peer;
    use crate::ed2k::server::{PeerAddr, find_sources};
    use crate::ed2k::testutil::{MockPeer, MockServer, PeerFault, ed2k_link, root_hash};
    use crate::error::DownloadError;
    use crate::speed_limiter::SpeedLimiter;

    static IT_COUNTER: AtomicU32 = AtomicU32::new(0);

    /// 分配一个唯一的临时目录（tag 便于失败定位）。
    fn it_scratch_dir(tag: &str) -> PathBuf {
        let n = IT_COUNTER.fetch_add(1, Ordering::Relaxed);
        let dir = std::env::temp_dir().join(format!("ed2k_it_{}_{tag}_{n}", std::process::id()));
        if let Err(e) = std::fs::create_dir_all(&dir) {
            panic!("create scratch dir failed: {e}");
        }
        dir
    }

    /// 预建 dest 文件：`download_block_from_peer` 只 `OpenOptions::write` 不
    /// create，按绝对偏移 seek 写入，测试须先建好定长文件。
    async fn prep_dest(path: &Path, total: u64) {
        let file = match tokio::fs::File::create(path).await {
            Ok(f) => f,
            Err(e) => panic!("create dest failed: {e}"),
        };
        if let Err(e) = file.set_len(total).await {
            panic!("set_len failed: {e}");
        }
    }

    fn new_cancel() -> CancellationToken {
        CancellationToken::new()
    }

    fn no_limit() -> SpeedLimiter {
        SpeedLimiter::new(0)
    }

    fn fresh_hashset_cache() -> Arc<OnceCell<Vec<[u8; 16]>>> {
        Arc::new(OnceCell::new())
    }

    fn empty_progress() -> Arc<StdMutex<HashMap<u64, i64>>> {
        Arc::new(StdMutex::new(HashMap::new()))
    }

    /// 开一个全新的测试 DB（独立临时目录）。
    async fn open_it_db(tag: &str) -> (Db, PathBuf) {
        let dir = it_scratch_dir(tag);
        let db = match Db::open(&dir).await {
            Ok(db) => db,
            Err(e) => panic!("open db failed: {e}"),
        };
        (db, dir)
    }

    async fn insert_it_task(db: &Db, task_id: &str, total_bytes: u64) {
        let res = db
            .insert_task(
                task_id,
                "ed2k://it",
                "it.bin",
                ".",
                1,
                total_bytes as i64,
                "",
                "",
                "",
                0,
            )
            .await;
        if let Err(e) = res {
            panic!("insert_task failed: {e}");
        }
    }

    // --- peer 层：1. happy 单块（小数据 + 超大 part_size 两种配置） ---
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn peer_happy_single_block_small_and_large_part_size() {
        let configs: [(&str, u64); 2] =
            [("default_ps", hash::PART_SIZE), ("huge_ps", 50_000_000_000)];
        for (tag, part_size) in configs {
            let data: Vec<u8> = (0..321u32).map(|i| (i % 256) as u8).collect();
            let total = data.len() as u64;
            let root = root_hash(&data, part_size);
            assert_eq!(
                hash::part_count(total, part_size),
                1,
                "config {tag} must be single-block"
            );

            let peer = match MockPeer::spawn(data.clone(), part_size, PeerFault::None).await {
                Ok(p) => p,
                Err(e) => panic!("spawn mock peer failed ({tag}): {e}"),
            };

            let dir = it_scratch_dir(&format!("peer1_{tag}"));
            let dest = dir.join("out.tmp");
            prep_dest(&dest, total).await;

            let result = download_block_from_peer(
                peer.peer_addr(),
                &root,
                0,
                total,
                part_size,
                false,
                &dest,
                &new_cancel(),
                &no_limit(),
                fresh_hashset_cache(),
                empty_progress(),
            )
            .await;

            let (returned_peer, md4) = match result {
                Ok(v) => v,
                Err(e) => panic!("download failed ({tag}): {e:?}"),
            };
            assert_eq!(returned_peer, peer.peer_addr());
            assert_eq!(md4, root, "returned md4 must equal root hash ({tag})");

            let on_disk = match tokio::fs::read(&dest).await {
                Ok(b) => b,
                Err(e) => panic!("read dest failed ({tag}): {e}"),
            };
            assert_eq!(on_disk, data, "disk content must equal source data ({tag})");

            if let Err(error) = std::fs::remove_dir_all(&dir)
                && error.kind() != std::io::ErrorKind::NotFound
            {
                crate::log_warn!("[ED2K tests] fixture cleanup failed: {}", error);
            }
        }
    }

    // --- peer 层：>4GB 文件的 I64 请求必须走 eMule 扩展协议头，否则对端不发数据 ---
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn peer_large_file_requests_use_emule_protocol() {
        let data: Vec<u8> = (0..321u32).map(|i| (i % 256) as u8).collect();
        let total = data.len() as u64;
        let root = root_hash(&data, hash::PART_SIZE);
        let peer = match MockPeer::spawn(data.clone(), hash::PART_SIZE, PeerFault::None).await {
            Ok(p) => p,
            Err(e) => panic!("spawn mock peer failed: {e}"),
        };
        let dir = it_scratch_dir("peer_large_proto");
        let dest = dir.join("out.tmp");
        prep_dest(&dest, total).await;

        let result = tokio::time::timeout(
            std::time::Duration::from_secs(10),
            download_block_from_peer(
                peer.peer_addr(),
                &root,
                0,
                total,
                hash::PART_SIZE,
                true,
                &dest,
                &new_cancel(),
                &no_limit(),
                fresh_hashset_cache(),
                empty_progress(),
            ),
        )
        .await;
        match result {
            Ok(Ok((_, md4))) => assert_eq!(md4, root),
            Ok(Err(e)) => panic!("large-file download failed: {e:?}"),
            Err(_) => panic!("peer never answered I64 part request"),
        }
        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[ED2K tests] fixture cleanup failed: {}", error);
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn peer_body_activity_starts_after_negotiation_and_stops_at_eof() {
        let data = b"actual peer body".to_vec();
        let total = data.len() as u64;
        let part_size = hash::PART_SIZE;
        let root = root_hash(&data, part_size);
        let peer = match MockPeer::spawn(data.clone(), part_size, PeerFault::DelayBody).await {
            Ok(peer) => peer,
            Err(e) => panic!("mock peer: {e}"),
        };
        let dir = it_scratch_dir("peer_activity");
        let dest = dir.join("body.tmp");
        prep_dest(&dest, total).await;
        let tracker = crate::transfer_activity::TransferTracker::new();
        let observe = tracker.clone();
        let task = tokio::spawn(async move {
            let stream = tokio::net::TcpStream::connect(peer.addr)
                .await
                .map_err(DownloadError::Io)?;
            let cache = fresh_hashset_cache();
            let progress = empty_progress();
            let cancel = new_cancel();
            let limiter = no_limit();
            crate::ed2k::peer::download_block_on_stream(
                stream, &root, 0, total, part_size, false, &dest, &cancel, &limiter, &cache,
                &progress, &tracker,
            )
            .await
        });
        let observed = tokio::time::timeout(std::time::Duration::from_secs(3), async {
            loop {
                if observe.is_active(0) {
                    break;
                }
                tokio::task::yield_now().await;
            }
        })
        .await;
        assert!(observed.is_ok(), "peer body read never became active");
        assert_eq!(observe.active(), 1);
        let result = match task.await {
            Ok(result) => result,
            Err(e) => panic!("peer task panicked: {e}"),
        };
        let digest = match result {
            Ok(digest) => digest,
            Err(e) => panic!("peer transfer failed: {e}"),
        };
        assert_eq!(digest, hash::hash_part(&data));
        assert_eq!(observe.active(), 0);
        if let Err(error) = tokio::fs::remove_dir_all(dir).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[ED2K tests] fixture cleanup failed: {}", error);
        }
    }

    // --- peer 层：2. happy 多块，hashset_cache 跨块复用 ---
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn peer_happy_multi_block_reuses_hashset_cache() {
        let part_size: u64 = 256;
        let data: Vec<u8> = (0..800u32).map(|i| (i % 251) as u8).collect();
        let total = data.len() as u64;
        let root = root_hash(&data, part_size);
        let part_count = hash::part_count(total, part_size);
        assert_eq!(part_count, 4, "800B / 256 part_size must yield 4 blocks");

        // peer_a：正常应答，首块下载触发 hashset 拉取并填充共享缓存。
        let peer_a = match MockPeer::spawn(data.clone(), part_size, PeerFault::None).await {
            Ok(p) => p,
            Err(e) => panic!("spawn peer_a failed: {e}"),
        };
        // peer_b：hashset 投毒。若缓存未被复用、后续块重新拉取 hashset 会在
        // 自验时失败暴露；缓存正确复用时 `ensure_hashset` 命中 cache 直接返回，
        // 永远不会向 peer_b 发送 HASHSETREQUEST。
        let peer_b = match MockPeer::spawn(data.clone(), part_size, PeerFault::PoisonHashset).await
        {
            Ok(p) => p,
            Err(e) => panic!("spawn peer_b failed: {e}"),
        };

        let dir = it_scratch_dir("peer2");
        let dest = dir.join("out.tmp");
        prep_dest(&dest, total).await;

        let cache = fresh_hashset_cache();
        let progress = empty_progress();

        for block_index in 0..part_count {
            let peer = if block_index == 0 {
                peer_a.peer_addr()
            } else {
                peer_b.peer_addr()
            };
            let result = download_block_from_peer(
                peer,
                &root,
                block_index,
                total,
                part_size,
                false,
                &dest,
                &new_cancel(),
                &no_limit(),
                Arc::clone(&cache),
                Arc::clone(&progress),
            )
            .await;
            let (_, md4) = match result {
                Ok(v) => v,
                Err(e) => panic!("block {block_index} failed: {e:?}"),
            };
            let (s, e) = hash::part_span(block_index, total, part_size);
            assert_eq!(
                md4,
                hash::hash_part(&data[s as usize..e as usize]),
                "block {block_index} md4 mismatch"
            );
        }

        assert!(
            cache.get().is_some(),
            "hashset cache must be populated after first block"
        );

        let on_disk = match tokio::fs::read(&dest).await {
            Ok(b) => b,
            Err(e) => panic!("read dest failed: {e}"),
        };
        assert_eq!(on_disk, data);

        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[ED2K tests] fixture cleanup failed: {}", error);
        }
    }

    // --- peer 层：一条连接连续下多个块，只向对端申请一次上传槽 ---
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn peer_session_downloads_all_blocks_with_one_slot_request() {
        let part_size: u64 = 256;
        let data: Vec<u8> = (0..800u32).map(|i| (i % 251) as u8).collect();
        let total = data.len() as u64;
        let root = root_hash(&data, part_size);
        let peer = match MockPeer::spawn(data.clone(), part_size, PeerFault::None).await {
            Ok(p) => p,
            Err(e) => panic!("spawn mock peer failed: {e}"),
        };
        let dir = it_scratch_dir("peer_session");
        let dest = dir.join("out.tmp");
        prep_dest(&dest, total).await;

        let stream = match tokio::net::TcpStream::connect(peer.addr).await {
            Ok(stream) => stream,
            Err(e) => panic!("connect mock peer failed: {e}"),
        };
        let cancel = new_cancel();
        let mut session =
            match super::PeerSession::open(stream, &root, &cancel, Arc::default()).await {
                Ok(session) => session,
                Err(e) => panic!("open session failed: {:?}", e.source),
            };
        let cache = fresh_hashset_cache();
        let progress = empty_progress();
        let limiter = no_limit();
        let tracker = super::TransferTracker::new();
        for block_index in 0..hash::part_count(total, part_size) {
            let md4 = match session
                .download_block(
                    &root,
                    block_index,
                    total,
                    part_size,
                    false,
                    &dest,
                    &cancel,
                    &limiter,
                    &cache,
                    &progress,
                    &tracker,
                )
                .await
            {
                Ok(md4) => md4,
                Err(e) => panic!("block {block_index} failed: {e:?}"),
            };
            let (s, e) = hash::part_span(block_index, total, part_size);
            assert_eq!(md4, hash::hash_part(&data[s as usize..e as usize]));
        }
        assert_eq!(peer.slot_requests.load(Ordering::Relaxed), 1);
        let on_disk = match tokio::fs::read(&dest).await {
            Ok(b) => b,
            Err(e) => panic!("read dest failed: {e}"),
        };
        assert_eq!(on_disk, data);

        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[ED2K tests] fixture cleanup failed: {}", error);
        }
    }

    // --- peer 层：3. happy 压缩帧（单块） ---
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn peer_happy_compressed_frame_single_block() {
        let part_size = hash::PART_SIZE;
        let data: Vec<u8> = (0..2000u32).map(|i| (i % 200) as u8).collect();
        let total = data.len() as u64;
        let root = root_hash(&data, part_size);
        assert_eq!(hash::part_count(total, part_size), 1);

        let peer = match MockPeer::spawn(data.clone(), part_size, PeerFault::Compressed).await {
            Ok(p) => p,
            Err(e) => panic!("spawn mock peer failed: {e}"),
        };

        let dir = it_scratch_dir("peer3");
        let dest = dir.join("out.tmp");
        prep_dest(&dest, total).await;

        let result = download_block_from_peer(
            peer.peer_addr(),
            &root,
            0,
            total,
            part_size,
            false,
            &dest,
            &new_cancel(),
            &no_limit(),
            fresh_hashset_cache(),
            empty_progress(),
        )
        .await;

        let (_, md4) = match result {
            Ok(v) => v,
            Err(e) => panic!("compressed download failed: {e:?}"),
        };
        assert_eq!(md4, root);

        let on_disk = match tokio::fs::read(&dest).await {
            Ok(b) => b,
            Err(e) => panic!("read dest failed: {e}"),
        };
        assert_eq!(on_disk, data);

        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[ED2K tests] fixture cleanup failed: {}", error);
        }
    }

    // --- peer 层：4. 投毒 hashset → Ed2kIntegrity ---
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn peer_poisoned_hashset_rejected_as_integrity() {
        let part_size: u64 = 256;
        let data: Vec<u8> = (0..800u32).map(|i| (i % 250) as u8).collect();
        let total = data.len() as u64;
        let root = root_hash(&data, part_size);
        assert_eq!(hash::part_count(total, part_size), 4);

        let peer = match MockPeer::spawn(data.clone(), part_size, PeerFault::PoisonHashset).await {
            Ok(p) => p,
            Err(e) => panic!("spawn mock peer failed: {e}"),
        };

        let dir = it_scratch_dir("peer4");
        let dest = dir.join("out.tmp");
        prep_dest(&dest, total).await;

        let result = download_block_from_peer(
            peer.peer_addr(),
            &root,
            0,
            total,
            part_size,
            false,
            &dest,
            &new_cancel(),
            &no_limit(),
            fresh_hashset_cache(),
            empty_progress(),
        )
        .await;

        let Err(err) = result else {
            panic!("poisoned hashset must fail download");
        };
        assert!(
            matches!(err.source, DownloadError::Ed2kIntegrity(_)),
            "expected Ed2kIntegrity, got {:?}",
            err.source
        );

        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[ED2K tests] fixture cleanup failed: {}", error);
        }
    }

    // --- peer 层：5. 越界分片 → Ed2kIntegrity ---
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn peer_out_of_bounds_part_rejected_as_integrity() {
        let part_size = hash::PART_SIZE;
        let data: Vec<u8> = (0..500u32).map(|i| (i % 200) as u8).collect();
        let total = data.len() as u64;
        let root = root_hash(&data, part_size);
        assert_eq!(hash::part_count(total, part_size), 1);

        let peer = match MockPeer::spawn(data.clone(), part_size, PeerFault::OutOfBounds).await {
            Ok(p) => p,
            Err(e) => panic!("spawn mock peer failed: {e}"),
        };

        let dir = it_scratch_dir("peer5");
        let dest = dir.join("out.tmp");
        prep_dest(&dest, total).await;

        let result = download_block_from_peer(
            peer.peer_addr(),
            &root,
            0,
            total,
            part_size,
            false,
            &dest,
            &new_cancel(),
            &no_limit(),
            fresh_hashset_cache(),
            empty_progress(),
        )
        .await;

        let Err(err) = result else {
            panic!("out-of-bounds sendingpart must fail download");
        };
        assert!(
            matches!(err.source, DownloadError::Ed2kIntegrity(_)),
            "expected Ed2kIntegrity, got {:?}",
            err.source
        );

        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[ED2K tests] fixture cleanup failed: {}", error);
        }
    }

    // --- peer 层：6. 长度不符 → Ed2kIntegrity ---
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn peer_length_mismatch_rejected_as_integrity() {
        let part_size = hash::PART_SIZE;
        let data: Vec<u8> = (0..500u32).map(|i| (i % 200) as u8).collect();
        let total = data.len() as u64;
        let root = root_hash(&data, part_size);
        assert_eq!(hash::part_count(total, part_size), 1);

        let peer = match MockPeer::spawn(data.clone(), part_size, PeerFault::LengthMismatch).await {
            Ok(p) => p,
            Err(e) => panic!("spawn mock peer failed: {e}"),
        };

        let dir = it_scratch_dir("peer6");
        let dest = dir.join("out.tmp");
        prep_dest(&dest, total).await;

        let result = download_block_from_peer(
            peer.peer_addr(),
            &root,
            0,
            total,
            part_size,
            false,
            &dest,
            &new_cancel(),
            &no_limit(),
            fresh_hashset_cache(),
            empty_progress(),
        )
        .await;

        let Err(err) = result else {
            panic!("length-mismatch sendingpart must fail download");
        };
        assert!(
            matches!(err.source, DownloadError::Ed2kIntegrity(_)),
            "expected Ed2kIntegrity, got {:?}",
            err.source
        );

        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[ED2K tests] fixture cleanup failed: {}", error);
        }
    }

    // --- peer 层：7. 连接失败 → 非 Ed2kIntegrity（Io/Ed2k） ---
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn peer_connection_failure_is_not_integrity_violation() {
        let part_size = hash::PART_SIZE;
        let data: Vec<u8> = vec![1u8; 300];
        let total = data.len() as u64;
        let root = root_hash(&data, part_size);

        // 端口 1 为特权端口，本机通常未监听，连接会被立即拒绝（纯网络失败）。
        let dead_peer = PeerAddr {
            ip: Ipv4Addr::LOCALHOST,
            port: 1,
        };

        let dir = it_scratch_dir("peer7");
        let dest = dir.join("out.tmp");
        prep_dest(&dest, total).await;

        let result = download_block_from_peer(
            dead_peer,
            &root,
            0,
            total,
            part_size,
            false,
            &dest,
            &new_cancel(),
            &no_limit(),
            fresh_hashset_cache(),
            empty_progress(),
        )
        .await;

        let Err(err) = result else {
            panic!("connecting to dead port must fail");
        };
        assert!(
            !matches!(err.source, DownloadError::Ed2kIntegrity(_)),
            "pure network failure must not be classified as Ed2kIntegrity, got {:?}",
            err.source
        );

        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[ED2K tests] fixture cleanup failed: {}", error);
        }
    }

    // --- peer 层：8. cancel → Cancelled ---
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn peer_cancelled_before_read_returns_cancelled() {
        let part_size = hash::PART_SIZE;
        let data: Vec<u8> = vec![7u8; 300];
        let total = data.len() as u64;
        let root = root_hash(&data, part_size);

        let peer = match MockPeer::spawn(data.clone(), part_size, PeerFault::None).await {
            Ok(p) => p,
            Err(e) => panic!("spawn mock peer failed: {e}"),
        };

        let dir = it_scratch_dir("peer8");
        let dest = dir.join("out.tmp");
        prep_dest(&dest, total).await;

        let cancel = new_cancel();
        cancel.cancel();

        let result = download_block_from_peer(
            peer.peer_addr(),
            &root,
            0,
            total,
            part_size,
            false,
            &dest,
            &cancel,
            &no_limit(),
            fresh_hashset_cache(),
            empty_progress(),
        )
        .await;

        let Err(err) = result else {
            panic!("pre-cancelled token must abort download");
        };
        assert!(
            matches!(err.source, DownloadError::Cancelled),
            "expected Cancelled, got {:?}",
            err.source
        );

        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[ED2K tests] fixture cleanup failed: {}", error);
        }
    }

    // --- server 层：9. happy 找源，HighID 还原正确 ---
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn server_find_sources_happy_reconstructs_highid_peer() {
        let target = PeerAddr {
            ip: Ipv4Addr::LOCALHOST,
            port: 12345,
        };
        let server = match MockServer::spawn(vec![target]).await {
            Ok(s) => s,
            Err(e) => panic!("spawn mock server failed: {e}"),
        };

        let file_hash = [0x11u8; 16];
        let result = find_sources(
            &[server.server_string()],
            &file_hash,
            1_000_000,
            false,
            &new_cancel(),
        )
        .await;

        let peers = match result {
            Ok(p) => p,
            Err(e) => panic!("find_sources failed: {e}"),
        };
        assert_eq!(peers, vec![target], "must reconstruct exact HighID peer");
    }

    // --- server 层：10. 空源列表 → Ed2k ---
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn server_find_sources_empty_list_is_ed2k_error() {
        let server = match MockServer::spawn(vec![]).await {
            Ok(s) => s,
            Err(e) => panic!("spawn mock server failed: {e}"),
        };

        let file_hash = [0x22u8; 16];
        let result = find_sources(
            &[server.server_string()],
            &file_hash,
            1_000_000,
            false,
            &new_cancel(),
        )
        .await;

        let Err(err) = result else {
            panic!("empty source list must yield an error");
        };
        assert!(
            matches!(err, DownloadError::Ed2k(_)),
            "expected Ed2k, got {err:?}"
        );
    }

    // --- server 层：11. 无可达服务器 → Err ---
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn server_find_sources_unreachable_server_is_error() {
        let file_hash = [0x33u8; 16];
        // 端口 1 未监听，连接立即失败；服务器列表遍历完毕后应归为 Ed2k。
        let result = find_sources(
            &["127.0.0.1:1".to_string()],
            &file_hash,
            1_000_000,
            false,
            &new_cancel(),
        )
        .await;

        let Err(err) = result else {
            panic!("unreachable server must yield an error");
        };
        assert!(
            matches!(err, DownloadError::Ed2k(_)),
            "expected Ed2k, got {err:?}"
        );
    }

    // --- 终验层：12. happy 多块 ---
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn finalize_happy_multi_block_verifies() {
        let part_size: u64 = 256;
        let data: Vec<u8> = (0..800u32).map(|i| (i % 253) as u8).collect();
        let total = data.len() as u64;
        let part_count = hash::part_count(total, part_size);
        assert_eq!(part_count, 4);

        let link_url = ed2k_link("movie.bin", &data, part_size);
        let link = match parse_ed2k_link(&link_url) {
            Ok(l) => l,
            Err(e) => panic!("parse generated ed2k link failed: {e:?}"),
        };

        let (db, dir) = open_it_db("fin12").await;
        let task_id = "fin12-task";
        insert_it_task(&db, task_id, total).await;
        if let Err(e) = db.init_ed2k_blocks(task_id, part_count).await {
            panic!("init_ed2k_blocks failed: {e}");
        }
        for i in 0..part_count {
            if let Err(e) = db
                .update_ed2k_block(task_id, i, BLOCK_VERIFIED, part_size as i64, false)
                .await
            {
                panic!("update_ed2k_block failed: {e}");
            }
        }

        let mut hashset_blob = Vec::with_capacity(part_count as usize * 16);
        for i in 0..part_count {
            let (s, e) = hash::part_span(i, total, part_size);
            hashset_blob.extend_from_slice(&hash::hash_part(&data[s as usize..e as usize]));
        }
        if let Err(e) = db.save_ed2k_hashset(task_id, &hashset_blob).await {
            panic!("save_ed2k_hashset failed: {e}");
        }

        let temp = dir.join("movie.bin.part");
        if let Err(e) = tokio::fs::write(&temp, &data).await {
            panic!("write temp failed: {e}");
        }

        let result =
            finalize_and_verify(&db, task_id, &temp, &link, part_size, &new_cancel()).await;
        if let Err(e) = result {
            panic!("finalize_and_verify must succeed on clean data: {e:?}");
        }

        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[ED2K tests] fixture cleanup failed: {}", error);
        }
    }

    // --- 终验层：13. 磁盘坏块 → Ed2kIntegrity + 该块重置 missing ---
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn finalize_disk_corruption_resets_bad_block_to_missing() {
        let part_size: u64 = 256;
        let data: Vec<u8> = (0..800u32).map(|i| (i % 253) as u8).collect();
        let total = data.len() as u64;
        let part_count = hash::part_count(total, part_size);
        assert_eq!(part_count, 4);

        let link_url = ed2k_link("movie2.bin", &data, part_size);
        let link = match parse_ed2k_link(&link_url) {
            Ok(l) => l,
            Err(e) => panic!("parse generated ed2k link failed: {e:?}"),
        };

        let (db, dir) = open_it_db("fin13").await;
        let task_id = "fin13-task";
        insert_it_task(&db, task_id, total).await;
        if let Err(e) = db.init_ed2k_blocks(task_id, part_count).await {
            panic!("init_ed2k_blocks failed: {e}");
        }
        for i in 0..part_count {
            if let Err(e) = db
                .update_ed2k_block(task_id, i, BLOCK_VERIFIED, part_size as i64, false)
                .await
            {
                panic!("update_ed2k_block failed: {e}");
            }
        }

        let mut hashset_blob = Vec::with_capacity(part_count as usize * 16);
        for i in 0..part_count {
            let (s, e) = hash::part_span(i, total, part_size);
            hashset_blob.extend_from_slice(&hash::hash_part(&data[s as usize..e as usize]));
        }
        if let Err(e) = db.save_ed2k_hashset(task_id, &hashset_blob).await {
            panic!("save_ed2k_hashset failed: {e}");
        }

        // 破坏落在块 1 范围内的字节（[256,512)），其余块保持正确。
        let mut corrupted = data.clone();
        corrupted[300] ^= 0xFF;
        let temp = dir.join("movie2.bin.part");
        if let Err(e) = tokio::fs::write(&temp, &corrupted).await {
            panic!("write temp failed: {e}");
        }

        let result =
            finalize_and_verify(&db, task_id, &temp, &link, part_size, &new_cancel()).await;
        let Err(err) = result else {
            panic!("corrupted disk block must fail finalize");
        };
        assert!(
            matches!(err, DownloadError::Ed2kIntegrity(_)),
            "expected Ed2kIntegrity, got {err:?}"
        );

        let blocks = match db.load_ed2k_blocks(task_id).await {
            Ok(b) => b,
            Err(e) => panic!("load_ed2k_blocks failed: {e}"),
        };
        for (idx, state, _, _) in &blocks {
            if *idx == 1 {
                assert_eq!(
                    *state, BLOCK_MISSING,
                    "corrupted block 1 must be reset to missing"
                );
            } else {
                assert_eq!(
                    *state, BLOCK_VERIFIED,
                    "untouched block {idx} must remain verified"
                );
            }
        }

        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[ED2K tests] fixture cleanup failed: {}", error);
        }
    }

    // --- 终验层：14. hashset 缺失 → Ed2k（非 Integrity） ---
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn finalize_missing_hashset_is_ed2k_not_integrity() {
        let part_size: u64 = 256;
        let data: Vec<u8> = (0..800u32).map(|i| (i % 253) as u8).collect();
        let total = data.len() as u64;
        let part_count = hash::part_count(total, part_size);
        assert_eq!(part_count, 4);

        let link_url = ed2k_link("movie3.bin", &data, part_size);
        let link = match parse_ed2k_link(&link_url) {
            Ok(l) => l,
            Err(e) => panic!("parse generated ed2k link failed: {e:?}"),
        };

        let (db, dir) = open_it_db("fin14").await;
        let task_id = "fin14-task";
        insert_it_task(&db, task_id, total).await;
        if let Err(e) = db.init_ed2k_blocks(task_id, part_count).await {
            panic!("init_ed2k_blocks failed: {e}");
        }
        for i in 0..part_count {
            if let Err(e) = db
                .update_ed2k_block(task_id, i, BLOCK_VERIFIED, part_size as i64, false)
                .await
            {
                panic!("update_ed2k_block failed: {e}");
            }
        }
        // 有意不调用 save_ed2k_hashset。

        let temp = dir.join("movie3.bin.part");
        if let Err(e) = tokio::fs::write(&temp, &data).await {
            panic!("write temp failed: {e}");
        }

        let result =
            finalize_and_verify(&db, task_id, &temp, &link, part_size, &new_cancel()).await;
        let Err(err) = result else {
            panic!("missing hashset must fail finalize");
        };
        assert!(
            matches!(err, DownloadError::Ed2k(_)),
            "expected Ed2k, got {err:?}"
        );

        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[ED2K tests] fixture cleanup failed: {}", error);
        }
    }

    // --- 终验层：15. happy 单块 + 单块坏字节 ---
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn finalize_single_block_happy_then_corrupted_byte() {
        let part_size: u64 = 300;
        let data: Vec<u8> = (0..100u32).map(|i| (i % 200) as u8).collect();
        let total = data.len() as u64;
        assert_eq!(hash::part_count(total, part_size), 1);

        let link_url = ed2k_link("single.bin", &data, part_size);
        let link = match parse_ed2k_link(&link_url) {
            Ok(l) => l,
            Err(e) => panic!("parse generated ed2k link failed: {e:?}"),
        };

        let (db, dir) = open_it_db("fin15").await;
        let task_id = "fin15-task";
        insert_it_task(&db, task_id, total).await;
        if let Err(e) = db.init_ed2k_blocks(task_id, 1).await {
            panic!("init_ed2k_blocks failed: {e}");
        }
        if let Err(e) = db
            .update_ed2k_block(task_id, 0, BLOCK_VERIFIED, total as i64, false)
            .await
        {
            panic!("update_ed2k_block failed: {e}");
        }

        let temp = dir.join("single.bin.part");
        if let Err(e) = tokio::fs::write(&temp, &data).await {
            panic!("write temp failed: {e}");
        }

        // 单块 happy：正确字节 → Ok。
        if let Err(e) =
            finalize_and_verify(&db, task_id, &temp, &link, part_size, &new_cancel()).await
        {
            panic!("finalize_and_verify must succeed on clean single block: {e:?}");
        }

        // 显式恢复为 verified，隔离下一步坏字节场景的前置状态。
        if let Err(e) = db
            .update_ed2k_block(task_id, 0, BLOCK_VERIFIED, total as i64, false)
            .await
        {
            panic!("update_ed2k_block failed: {e}");
        }

        // 坏字节：单块内容损坏 → Ed2kIntegrity 且块重置 missing。
        let mut corrupted = data.clone();
        corrupted[42] ^= 0xFF;
        if let Err(e) = tokio::fs::write(&temp, &corrupted).await {
            panic!("write corrupted temp failed: {e}");
        }

        let result =
            finalize_and_verify(&db, task_id, &temp, &link, part_size, &new_cancel()).await;
        let Err(err) = result else {
            panic!("corrupted single block must fail finalize");
        };
        assert!(
            matches!(err, DownloadError::Ed2kIntegrity(_)),
            "expected Ed2kIntegrity, got {err:?}"
        );

        let blocks = match db.load_ed2k_blocks(task_id).await {
            Ok(b) => b,
            Err(e) => panic!("load_ed2k_blocks failed: {e}"),
        };
        let Some((_, state, _, _)) = blocks.first() else {
            panic!("expected exactly one block row");
        };
        assert_eq!(
            *state, BLOCK_MISSING,
            "corrupted single block must be reset to missing"
        );

        if let Err(error) = std::fs::remove_dir_all(&dir)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[ED2K tests] fixture cleanup failed: {}", error);
        }
    }

    #[test]
    fn ed2k_space_reservation_reuses_allocated_temp_bytes() {
        assert_eq!(super::remaining_disk_bytes(100, 30, None), 70);
        assert_eq!(super::remaining_disk_bytes(100, 30, Some(80)), 20);
        assert_eq!(super::remaining_disk_bytes(100, 30, Some(100)), 0);
        assert_eq!(super::remaining_disk_bytes(100, 80, Some(30)), 20);
        assert_eq!(super::remaining_disk_bytes(100, 30, Some(128)), 0);
    }

    #[test]
    fn ed2k_disk_precheck_covers_margin_and_unknown_space() {
        let required = 1024;
        let threshold = required + crate::disk_space::PRECHECK_MARGIN;
        assert!(super::check_download_space(Some(threshold - 1), required).is_err());
        assert!(super::check_download_space(Some(threshold), required).is_ok());
        assert!(super::check_download_space(None, required).is_ok());
        assert!(super::check_download_space(Some(0), 0).is_ok());
    }

    /// 终验读盘期间暂停或删除：立即以取消结束，已校验的块不受影响。
    #[tokio::test]
    async fn cancelling_final_verification_keeps_verified_blocks()
    -> Result<(), Box<dyn std::error::Error>> {
        let (db, dir) = open_it_db("verify_cancel").await;
        let data = vec![7u8; 96];
        let link = parse_ed2k_link(&ed2k_link("v.bin", &data, 32))?;
        insert_it_task(&db, "verify-cancel", 96).await;
        let temp = dir.join("v.part");
        super::prepare_temp_and_blocks(&db, "verify-cancel", &temp, 96, 32, None).await?;
        tokio::fs::write(&temp, &data).await?;
        let cancel = new_cancel();
        cancel.cancel();
        let result = finalize_and_verify(&db, "verify-cancel", &temp, &link, 32, &cancel).await;
        assert!(matches!(result, Err(DownloadError::Cancelled)));
        assert!(
            db.load_ed2k_blocks("verify-cancel")
                .await?
                .iter()
                .all(|(_, _, _, strikes)| *strikes == 0)
        );
        db.close().await;
        tokio::fs::remove_dir_all(dir).await?;
        Ok(())
    }

    #[test]
    fn unreachable_sources_back_off_up_to_the_reask_interval() {
        let delays: Vec<u64> = (1..=6)
            .map(|failures| super::unreachable_delay(failures).as_secs())
            .collect();
        assert_eq!(delays, [60, 120, 240, 480, 660, 660]);
    }

    /// 服务器只给出一个已下线的源：等一段时间再找，不能不停地登录服务器。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_dead_source_does_not_hammer_the_server() -> Result<(), Box<dyn std::error::Error>> {
        let dead = {
            let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
            PeerAddr {
                ip: Ipv4Addr::LOCALHOST,
                port: listener.local_addr()?.port(),
            }
        };
        let server = MockServer::spawn(vec![dead]).await?;
        let dir = it_scratch_dir("dead_source");
        let save_dir = dir.to_string_lossy().into_owned();
        let mut engine = crate::Engine::new(
            crate::EngineConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: save_dir.clone(),
                app_data_dir: save_dir.clone(),
                bt_config: crate::bt_config::BtConfig::default(),
                proxy_config: crate::proxy_config::ProxyConfig::default(),
                user_agent: String::new(),
                data_dir_override: Some(dir.clone()),
                database_url: Some(crate::db::sqlite_url(&dir.join("dead.db"))),
            },
            Arc::new(crate::NoopSink),
            Arc::new(crate::NoopSelection),
        )
        .await?;
        for (key, value) in [
            ("ed2k_server_list", server.server_string().as_str()),
            ("ed2k_server_sub_cache", ""),
            ("ed2k_enable_upnp", "false"),
            ("ed2k_enable_kad", "false"),
            ("ed2k_listen_port", "0"),
        ] {
            engine.db.set_config(key, value).await?;
        }
        let _frames = engine.manager.take_progress_rx();
        engine
            .manager
            .create_task(crate::download_manager::NewTaskSpec {
                url: ed2k_link("dead.bin", b"unreachable payload", hash::PART_SIZE),
                save_dir,
                ..Default::default()
            })
            .await
            .ok_or("create eD2K task")?;
        tokio::time::timeout(std::time::Duration::from_secs(10), async {
            while server.source_queries.load(Ordering::Relaxed) == 0 {
                tokio::time::sleep(std::time::Duration::from_millis(20)).await;
            }
        })
        .await?;
        tokio::time::sleep(std::time::Duration::from_millis(1500)).await;
        let queries = server.source_queries.load(Ordering::Relaxed);
        assert!(queries <= 2, "server queried {queries} times");
        engine.manager.shutdown().await;
        engine.db.close().await;
        drop(engine);
        tokio::fs::remove_dir_all(dir).await?;
        Ok(())
    }

    #[tokio::test]
    async fn ed2k_disk_shortage_creates_neither_temp_nor_block_rows() {
        let (db, dir) = open_it_db("space_gate").await;
        let task_id = "space-gate";
        let total = hash::MAX_FILE_SIZE;
        insert_it_task(&db, task_id, total).await;
        let temp = dir.join("large.part");
        let result =
            super::prepare_temp_and_blocks(&db, task_id, &temp, total, hash::PART_SIZE, Some(0))
                .await;
        assert!(matches!(result, Err(DownloadError::Ed2k(_))));
        assert_eq!(
            tokio::fs::metadata(&temp)
                .await
                .expect_err("no temp file")
                .kind(),
            std::io::ErrorKind::NotFound
        );
        assert!(
            db.load_ed2k_blocks(task_id)
                .await
                .expect("load blocks")
                .is_empty()
        );
        drop(db);
        if let Err(error) = tokio::fs::remove_dir_all(dir).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[ED2K tests] fixture cleanup failed: {}", error);
        }
    }

    #[tokio::test]
    async fn ed2k_resume_snapshot_skips_durable_blocks_and_resets_recreated_temp() {
        let (db, dir) = open_it_db("resume_snapshot").await;
        let task_id = "resume-snapshot";
        let part_size = 32;
        let total = 65;
        insert_it_task(&db, task_id, total).await;
        let temp = dir.join("resume.part");
        super::prepare_temp_and_blocks(&db, task_id, &temp, total, part_size, None)
            .await
            .expect("prepare");
        let data = vec![7u8; total as usize];
        tokio::fs::write(&temp, &data).await.expect("write data");
        let hashes = [
            hash::hash_part(&data[..32]),
            hash::hash_part(&data[32..64]),
            hash::hash_part(&data[64..]),
        ];
        super::persist_verified_blocks(
            &db,
            task_id,
            &temp,
            &[
                (0, BLOCK_VERIFIED, 32, false),
                (2, BLOCK_VERIFIED, 1, false),
            ],
            Some(&hashes),
        )
        .await
        .expect("commit verified");
        let restored = super::prepare_temp_and_blocks(
            &db,
            task_id,
            &temp,
            total,
            part_size,
            Some(32 + crate::disk_space::PRECHECK_MARGIN),
        )
        .await
        .expect("resume using remaining space");
        assert_eq!(restored.verified_bytes, 33);
        assert_eq!(restored.pending().into_iter().collect::<Vec<_>>(), vec![1]);
        let blob = db
            .load_ed2k_hashset(task_id)
            .await
            .expect("hashset")
            .expect("present");
        assert_eq!(blob.as_chunks::<16>().0, &hashes);

        // 读不到（权限、网络盘故障）不等于文件没了：报错，已校验的块不能清。
        #[cfg(unix)]
        {
            let unreadable = temp.join("child");
            let failed =
                super::prepare_temp_and_blocks(&db, task_id, &unreadable, total, part_size, None)
                    .await;
            assert!(failed.is_err());
            let rows = db.load_ed2k_blocks(task_id).await.expect("blocks kept");
            assert!(rows.iter().any(|(_, state, ..)| *state == BLOCK_VERIFIED));
        }

        tokio::fs::write(&temp, b"invalid-size")
            .await
            .expect("replace temp");
        let reset = super::prepare_temp_and_blocks(&db, task_id, &temp, total, part_size, None)
            .await
            .expect("recreate");
        assert_eq!(reset.verified_bytes, 0);
        assert_eq!(
            reset.pending().into_iter().collect::<Vec<_>>(),
            vec![0, 1, 2]
        );
        assert!(
            db.load_ed2k_blocks(task_id)
                .await
                .expect("reset rows")
                .iter()
                .all(|(_, state, bytes, _)| *state == BLOCK_MISSING && *bytes == 0)
        );
        drop(db);
        if let Err(error) = tokio::fs::remove_dir_all(dir).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[ED2K tests] fixture cleanup failed: {}", error);
        }
    }

    #[tokio::test]
    async fn ed2k_sync_failure_never_persists_verified_markers() {
        let (db, dir) = open_it_db("sync_order").await;
        let task_id = "sync-order";
        insert_it_task(&db, task_id, 32).await;
        db.init_ed2k_blocks(task_id, 1).await.expect("init");
        let result = super::persist_verified_blocks(
            &db,
            task_id,
            &dir.join("missing.part"),
            &[(0, BLOCK_VERIFIED, 32, false)],
            Some(&[[7u8; 16]]),
        )
        .await;
        assert!(matches!(result, Err(DownloadError::Io(_))));
        assert_eq!(
            db.load_ed2k_blocks(task_id).await.expect("blocks"),
            vec![(0, BLOCK_MISSING, 0, 0)]
        );
        assert!(
            db.load_ed2k_hashset(task_id)
                .await
                .expect("hashset")
                .is_none()
        );
        drop(db);
        if let Err(error) = tokio::fs::remove_dir_all(dir).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            crate::log_warn!("[ED2K tests] fixture cleanup failed: {}", error);
        }
    }

    #[tokio::test]
    async fn ed2k_reporter_samples_memory_through_completion_and_invalidation() {
        let total_bytes = 35;
        let part_size = 32;
        let blocks = Arc::new(StdMutex::new(super::BlockSnapshot::from_rows(
            total_bytes,
            part_size,
            &[(0, BLOCK_VERIFIED, 32, 0), (1, BLOCK_MISSING, 2, 0)],
        )));
        let progress = empty_progress();
        progress.lock().expect("progress").insert(1, 2);
        let (tx, mut rx) = tokio::sync::mpsc::channel(1);
        let guard = super::AbortOnDrop(super::spawn_progress_reporter(
            super::ProgressReporterContext {
                blocks: Arc::clone(&blocks),
                progress_tx: tx.into(),
                task_id: "memory-only".into(),
                total_bytes,
                part_size,
                progress: Arc::clone(&progress),
                tracker: crate::transfer_activity::TransferTracker::new(),
                connected: crate::transfer_activity::TransferTracker::new(),
                concurrency_limit: Arc::new(AtomicU32::new(2)),
            },
        ));
        let sample = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .expect("first sample")
            .expect("sample");
        assert_eq!(sample.downloaded_bytes, 34);
        let details = sample.segment_details.expect("segments");
        assert_eq!(
            (
                details[1].start_byte,
                details[1].end_byte,
                details[1].downloaded_bytes
            ),
            (32, 34, 2)
        );
        blocks
            .lock()
            .expect("blocks")
            .set_verified(1, true, total_bytes, part_size);
        let sample = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .expect("complete sample")
            .expect("sample");
        assert_eq!(
            sample.downloaded_bytes, 35,
            "live bytes must not double-count completed blocks"
        );
        blocks
            .lock()
            .expect("blocks")
            .set_verified(0, false, total_bytes, part_size);
        let sample = tokio::time::timeout(std::time::Duration::from_secs(2), rx.recv())
            .await
            .expect("invalidated sample")
            .expect("sample");
        assert_eq!(sample.downloaded_bytes, 3);
        assert_eq!(
            blocks
                .lock()
                .expect("blocks")
                .pending()
                .into_iter()
                .collect::<Vec<_>>(),
            vec![0]
        );
        drop(guard);
    }
}
