//! BT 来源（种子 / 磁力）的有界窗口中转：节点本地盘只是窗口，边下边传边删。
//!
//! - **元数据**：种子来源直接用租约里的字节；磁力来源经节点共享的 [`WindowSession`] 只解析元数据（不落盘），
//!   期间照常续租，10 分钟拿不到按停滞失败。
//! - **文件清单**：文件序号 = 种子内下标（含 BEP 47 padding 在内计数，padding 本身不登记、不上传）；多文件种子的
//!   路径以 `info.name` 为容器目录、保留种子里的嵌套目录层级（[`torrent_files`]，任何不安全的路径整任务拒绝）。
//!   首次租约登记清单（磁力来源附 info 字典，供跨来源秒传匹配），续租只核对清单没变。
//! - **内容匹配**：开始前按服务端指令等 `hold`、排除 `skip`（[`crate::bt_match`]）；运行中新到的 `skip` 与签分片
//!   409 `file_done` 让该文件立即停取、删掉它的暂存、归还它独占的预留。
//! - **取数**：要上传的文件按（文件序号, 分片号）排队，分片逐个进窗口：打开它覆盖的 piece，按 piece 向节点
//!   磁盘账本预留；piece 校验通过就凑分片，分片凑齐即上传，传完即删，归还不再被任何待传分片需要的 piece
//!   （账目见 [`window`]）。窗口至多 [`WINDOW_PARTS`] 个分片、字节不超过同样多个最大分片；窗口空着时才会排队等
//!   账本。会话不对外上传（`disable_upload`），删掉的数据不会再被读。
//! - **收尾**：`complete` 只列服务端没有落定的文件；种子从会话移除并删掉暂存目录，之后才归还账本预留。

mod window;

use std::collections::{BTreeSet, HashMap};
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use fluxdown_engine::bt_config::BtConfig;
use fluxdown_engine::bt_downloader::extra_trackers_for;
use fluxdown_engine::bt_window::{
    FileRoute, WindowAddSpec, WindowError, WindowSession, WindowSessionOptions, WindowTorrent,
    parse_torrent,
};
use tokio::sync::OnceCell;
use tokio::task::{JoinError, JoinSet};
use tokio::time::MissedTickBehavior;

use crate::bt_match::{self, BtFile, Registration, StartPlan};
use crate::content_match::torrent_info_b64;
use crate::fetch::{
    DISK_CHECK_EVERY_TICKS, DISK_FLOOR, LEDGER_WAIT_PACING, MAX_REGISTER_BODY_BYTES, Reporter,
    STALL_TIMEOUT, Stop, TICK, TaskEnv, api_stop, complete_body_len, json_len, lease_progress,
    reserve_stop, send_complete, wait_ledger,
};
use crate::ledger::{Reservation, ReserveError};
use crate::parts;
use crate::relay::settled_bytes;
use crate::source::{FileLayout, torrent_files};
use crate::ssrf::Policy;
use crate::sysinfo::disk_free_checked;
use crate::uploader::{PartJob, PartUploaded, UploadError};
use crate::wire::{LeasedFile, LeasedTask, PartEntry, ProgressResponse};

use window::{PartKey, UploadFile, Window};

/// 本机 BT 入站端口（TCP + 同号 UDP 的 uTP）：与 FluxCloud 建池时安全组放行的端口一致（`cloud::model::BT_PORT`）。
pub const BT_LISTEN_PORT: u16 = 51413;
/// 窗口里同时在途（等 piece 或上传中）的分片数上限。
const WINDOW_PARTS: usize = 16;

/// 种子来源的输入。
#[derive(Debug, PartialEq, Eq)]
pub enum BtInput {
    /// `.torrent` 字节（已解码、大小已校验）。
    Torrent(Vec<u8>),
    /// 磁力链接。
    Magnet(String),
}

/// 节点共享的 BT 会话：第一个 BT 任务（或探测）用到时才启动，之后所有 BT 任务共用。
///
/// tracker / 对端 / DHT 全部经本机 SOCKS5 出口（连接期按 SSRF 拒绝清单校验目的地址），入站连接在握手前按同一份
/// 策略准入；不做端口映射、局域网发现，也不请求 webseed（用户可控的 HTTP 地址）。
pub struct BtHost {
    work_dir: PathBuf,
    proxy_url: String,
    policy: Arc<Policy>,
    /// 开 DHT、给非私有种子追加公共 tracker（生产恒为 `true`）。
    public_swarm: bool,
    session: OnceCell<Arc<WindowSession>>,
}

impl BtHost {
    #[must_use]
    pub fn new(
        work_dir: PathBuf,
        proxy_url: String,
        policy: Arc<Policy>,
        public_swarm: bool,
    ) -> Self {
        Self {
            work_dir,
            proxy_url,
            policy,
            public_swarm,
            session: OnceCell::new(),
        }
    }

    /// 共享会话（第一次调用时启动）。
    ///
    /// # Errors
    /// 会话启动失败（下一次调用会重试）。
    pub async fn session(&self) -> Result<&Arc<WindowSession>, WindowError> {
        self.session
            .get_or_try_init(|| async {
                tokio::fs::create_dir_all(&self.work_dir).await?;
                let policy = Arc::clone(&self.policy);
                WindowSession::start(WindowSessionOptions {
                    work_dir: self.work_dir.clone(),
                    listen_port: BT_LISTEN_PORT,
                    proxy_url: Some(self.proxy_url.clone()),
                    admit: Arc::new(move |ip| policy.source_allows(ip)),
                    dht: self.public_swarm,
                    public_trackers: if self.public_swarm {
                        extra_trackers_for(&BtConfig::default())
                    } else {
                        Vec::new()
                    },
                })
                .await
            })
            .await
    }

    /// 停掉会话（没启动过就什么都不做）。
    pub async fn shutdown(&self) {
        if let Some(session) = self.session.get() {
            session.stop().await;
        }
    }
}

/// 取一个 BT 来源直到结束（成功或停止原因）。种子移除与暂存目录删除在返回前完成；`held` 是整任务的账本预留，
/// 由调用方在任务目录清掉之后归还。
///
/// # Errors
/// 见 [`Stop`]。引擎侧的失败统一用 `fetch_failed`，由调用方按文案归类。
pub(crate) async fn run(
    env: &TaskEnv,
    leased: &LeasedTask,
    input: BtInput,
    save_dir: &Path,
    held: &mut Option<Reservation>,
) -> Result<(), Stop> {
    let session = Arc::clone(
        env.bt
            .session()
            .await
            .map_err(|error| Stop::fail("bt_session", error.to_string(), true))?,
    );
    let mut reporter = Reporter::new(
        Arc::clone(&env.client),
        &leased.task_id,
        leased.lease_epoch,
        env.hold_budget,
    );
    let (floor, floor_total) = lease_progress(leased, env.min_part_bytes);
    let meta = metadata(env, &session, input, &mut reporter, floor, floor_total).await?;
    let parsed = parse_torrent(&meta.torrent)
        .ok_or_else(|| Stop::fail("source_invalid", "种子无法解析", false))?;
    let listed = torrent_files(&parsed)
        .map_err(|error| Stop::fail("source_invalid", error.to_string(), false))?
        .ok_or_else(|| Stop::fail("source_invalid", "种子里没有可下载的文件", false))?;

    let mut task = Task::new(env, leased, &listed.files, reporter, floor);
    if needs_registration(leased, &listed.files)? {
        let info = if meta.from_magnet {
            torrent_info_b64(&meta.torrent)
        } else {
            None
        };
        task.register(&listed.files, listed.private, info).await?;
    }
    let fetch = task.select().await?;
    let uploads = plan_uploads(&leased.files, &listed.files, &fetch, env.min_part_bytes);
    for file in &uploads {
        task.lease_parts.insert(
            file.idx,
            settled_bytes(file.size, file.part_bytes, &file.done_parts),
        );
    }
    let budget = window_budget(&uploads);
    let routes = routes(parsed.geometry.files().len(), &uploads);
    let window = Window::new(parsed.geometry, uploads);
    // 要取的文件都没有待传的分片（空文件、或服务端已有全部分片）：不加种子，直接收尾。
    if window.is_done() {
        return task.finish(0).await;
    }

    let mut relay = Relay {
        task,
        window,
        held,
        uploads: JoinSet::new(),
        budget,
        root: save_dir.to_path_buf(),
        last_activity: Instant::now(),
        fetched: 0,
        ticks: 0,
    };
    let (initial, ready) = relay.open_parts().await?;
    if initial.is_empty() {
        return Err(Stop::fail("internal", "BT 初始窗口为空", true));
    }
    let mut torrent = session
        .add(WindowAddSpec {
            torrent_bytes: meta.torrent,
            trackers: meta.trackers,
            initial_peers: meta.peers,
            root: save_dir.to_path_buf(),
            routes,
            window: initial,
        })
        .await
        .map_err(add_stop)?;
    for part in ready {
        relay.spawn_upload(&torrent, part);
    }
    let outcome = relay.drive(&mut torrent).await;
    // 失败退出前把已经传完的分片登记再报一次，下一个节点续租时不必重传。
    if matches!(outcome, Err(Stop::Fail { .. })) {
        relay.flush_before_fail().await;
    }
    if let Err(error) = torrent.remove().await {
        tracing::warn!(task = %leased.task_id, %error, "window torrent removal failed");
    }
    outcome
}

/// BT 探测：在 `deadline` 前拿到元数据（磁力）并试取种子开头至多 `want` 字节（全部写进 piece 草稿，不建上传
/// 分片），返回收到的字节数（截止时还没收到任何数据为 0）。探测目录 `root` 由调用方清理。
///
/// # Errors
/// 会话不可用、元数据解析失败、种子无效或进入错误态（文案即失败原因）。
pub(crate) async fn probe(
    env: &TaskEnv,
    input: BtInput,
    root: &Path,
    want: u64,
    deadline: tokio::time::Instant,
) -> Result<u64, String> {
    let session = env.bt.session().await.map_err(|error| error.to_string())?;
    let (torrent_bytes, trackers, peers) = match input {
        BtInput::Torrent(bytes) => (bytes, Vec::new(), Vec::new()),
        BtInput::Magnet(link) => {
            let resolved = tokio::select! {
                resolved = tokio::time::timeout_at(deadline, session.resolve_magnet(&link)) => resolved,
                () = env.cancel.cancelled() => return Err("worker 正在退出".to_owned()),
            };
            match resolved {
                Ok(Ok(resolved)) => (resolved.torrent_bytes, resolved.trackers, resolved.peers),
                Ok(Err(error)) => return Err(error.to_string()),
                Err(_) => return Ok(0),
            }
        }
    };
    let parsed = parse_torrent(&torrent_bytes).ok_or("种子无法解析")?;
    let geometry = &parsed.geometry;
    let total = geometry.total_pieces();
    let pieces = want
        .div_ceil(geometry.piece_length().max(1))
        .min(u64::from(total))
        .max(1);
    let window: Vec<u32> = (0..u32::try_from(pieces).unwrap_or(total)).collect();
    let routes = vec![FileRoute::Scratch; geometry.files().len()];
    let torrent = session
        .add(WindowAddSpec {
            torrent_bytes,
            trackers,
            initial_peers: peers,
            root: root.to_path_buf(),
            routes,
            window,
        })
        .await
        .map_err(|error| error.to_string())?;
    let outcome = watch_probe(env, &torrent, want, deadline).await;
    if let Err(error) = torrent.remove().await {
        tracing::warn!(%error, "probe torrent removal failed");
    }
    outcome
}

async fn watch_probe(
    env: &TaskEnv,
    torrent: &WindowTorrent,
    want: u64,
    deadline: tokio::time::Instant,
) -> Result<u64, String> {
    let mut ticker = tokio::time::interval(TICK);
    let mut fetched = 0;
    loop {
        tokio::select! {
            _ = ticker.tick() => {}
            () = tokio::time::sleep_until(deadline) => return Ok(fetched),
            () = env.cancel.cancelled() => return Err("worker 正在退出".to_owned()),
        }
        let status = torrent.status();
        if let Some(error) = status.error {
            return Err(error);
        }
        fetched = status.fetched_bytes;
        if fetched >= want {
            return Ok(fetched);
        }
    }
}

/// 拿到的种子与（磁力来源）解析期间顺带得到的 tracker / 对端。
struct Metadata {
    torrent: Vec<u8>,
    trackers: Vec<String>,
    peers: Vec<SocketAddr>,
    from_magnet: bool,
}

/// 磁力来源先解析元数据（不落盘、不记账）；等待期间照常续租（进度报租约基线 `done` / `total`）。
async fn metadata(
    env: &TaskEnv,
    session: &WindowSession,
    input: BtInput,
    reporter: &mut Reporter,
    done: u64,
    total: Option<u64>,
) -> Result<Metadata, Stop> {
    let link = match input {
        BtInput::Torrent(torrent) => {
            return Ok(Metadata {
                torrent,
                trackers: Vec::new(),
                peers: Vec::new(),
                from_magnet: false,
            });
        }
        BtInput::Magnet(link) => link,
    };
    let started = Instant::now();
    let resolve = session.resolve_magnet(&link);
    tokio::pin!(resolve);
    let mut ticker = tokio::time::interval_at(tokio::time::Instant::now() + TICK, TICK);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            resolved = &mut resolve => {
                let resolved = resolved.map_err(resolve_stop)?;
                return Ok(Metadata {
                    torrent: resolved.torrent_bytes,
                    trackers: resolved.trackers,
                    peers: resolved.peers,
                    from_magnet: true,
                });
            }
            _ = ticker.tick() => {}
            () = env.cancel.cancelled() => return Err(Stop::Canceled),
        }
        if started.elapsed() > STALL_TIMEOUT {
            return Err(Stop::fail(
                "stalled",
                "10 分钟内没有拿到磁力链接的元数据",
                false,
            ));
        }
        reporter.maybe_report(done, total).await?;
    }
}

fn resolve_stop(error: WindowError) -> Stop {
    match error {
        WindowError::Duplicate => Stop::fail("bt_duplicate", error.to_string(), true),
        other => Stop::fail("fetch_failed", other.to_string(), true),
    }
}

fn add_stop(error: WindowError) -> Stop {
    match error {
        WindowError::Duplicate => Stop::fail("bt_duplicate", error.to_string(), true),
        WindowError::Torrent(message) => Stop::fail("source_invalid", message, false),
        WindowError::Io(error) => local_io(&error),
        other => Stop::fail("fetch_failed", other.to_string(), true),
    }
}

fn local_io(error: &std::io::Error) -> Stop {
    Stop::fail("local_io", format!("BT 暂存文件操作失败: {error}"), true)
}

/// 本租约要不要登记文件清单：没有已登记清单（首次租约，或服务端只下发了建任务时就匹配落定的文件，
/// `partialFiles`）就登记；否则续租，种子解出的清单必须与已登记的一致（序号与大小）。
fn needs_registration(leased: &LeasedTask, listed: &[FileLayout]) -> Result<bool, Stop> {
    if leased.files.is_empty() || leased.partial_files {
        return Ok(true);
    }
    check_unchanged(&leased.files, listed).map(|()| false)
}

fn check_unchanged(leased: &[LeasedFile], listed: &[FileLayout]) -> Result<(), Stop> {
    let sizes: HashMap<u32, u64> = listed.iter().map(|file| (file.idx, file.size)).collect();
    let same = leased.len() == listed.len()
        && leased
            .iter()
            .all(|file| sizes.get(&file.idx) == Some(&file.size));
    if same {
        Ok(())
    } else {
        Err(Stop::fail(
            "source_changed",
            "来源文件与已登记的清单不一致",
            false,
        ))
    }
}

/// 本次要上传的文件：`fetch` 里的每个文件，分片大小取租约下发值（缺省按公式），服务端已有的分片不再传。
fn plan_uploads(
    leased: &[LeasedFile],
    listed: &[FileLayout],
    fetch: &[u32],
    floor: u64,
) -> Vec<UploadFile> {
    let sizes: HashMap<u32, u64> = listed.iter().map(|file| (file.idx, file.size)).collect();
    let lease: HashMap<u32, &LeasedFile> = leased.iter().map(|file| (file.idx, file)).collect();
    fetch
        .iter()
        .filter_map(|idx| {
            let size = *sizes.get(idx)?;
            let file = lease.get(idx);
            Some(UploadFile {
                idx: *idx,
                size,
                part_bytes: parts::effective_part_bytes(
                    file.and_then(|file| file.part_bytes),
                    size,
                    floor,
                ),
                done_parts: file
                    .map(|file| file.done_parts.iter().copied().collect())
                    .unwrap_or_default(),
            })
        })
        .collect()
}

/// 每个文件（按种子内序号，含 padding）的落盘路由：要上传的按分片落盘，其余只进 piece 草稿。
fn routes(file_count: usize, uploads: &[UploadFile]) -> Vec<FileRoute> {
    let mut routes = vec![FileRoute::Scratch; file_count];
    for file in uploads {
        if let Some(route) = usize::try_from(file.idx)
            .ok()
            .and_then(|index| routes.get_mut(index))
        {
            *route = FileRoute::Parts {
                part_bytes: file.part_bytes,
                skip: file.done_parts.iter().copied().collect(),
            };
        }
    }
    routes
}

/// 窗口字节上限：[`WINDOW_PARTS`] 个最大分片。窗口空着时第一个分片不受它限制（大 piece 的种子也能前进）。
fn window_budget(uploads: &[UploadFile]) -> u64 {
    let largest = uploads
        .iter()
        .map(|file| file.part_bytes)
        .max()
        .unwrap_or(0);
    largest.saturating_mul(u64::try_from(WINDOW_PARTS).unwrap_or(u64::MAX))
}

/// 文件清单、落定状态与进度回报（与取数无关的部分）。
struct Task<'a> {
    env: &'a TaskEnv,
    task_id: &'a str,
    epoch: i64,
    files: Vec<BtFile>,
    /// 服务端已落定的文件：租约 `done`、`skip` 指令、签分片 409 `file_done`。不上传、不进 `complete`。
    settled: BTreeSet<u32>,
    /// 要上传的文件里服务端已有的分片字节（之前的租约传过）。
    lease_parts: HashMap<u32, u64>,
    total: u64,
    /// 已上报的进度（租约内单调）。
    high: u64,
    reporter: Reporter,
}

impl<'a> Task<'a> {
    fn new(
        env: &'a TaskEnv,
        leased: &'a LeasedTask,
        listed: &[FileLayout],
        reporter: Reporter,
        floor: u64,
    ) -> Self {
        let total = listed
            .iter()
            .fold(0u64, |sum, file| sum.saturating_add(file.size));
        Self {
            env,
            task_id: &leased.task_id,
            epoch: leased.lease_epoch,
            files: listed.iter().map(BtFile::from).collect(),
            settled: bt_match::settled_by_lease(&leased.files),
            lease_parts: HashMap::new(),
            total,
            high: floor.min(total),
            reporter,
        }
    }

    /// 本次要上报的（已完成字节, 总字节）：落定文件 + 服务端已有的分片 + 本次已上传的分片。
    fn progress(&mut self, uploaded: u64) -> (u64, Option<u64>) {
        let mut done = uploaded;
        for file in &self.files {
            if self.settled.contains(&file.idx) {
                done = done.saturating_add(file.size);
            } else if let Some(bytes) = self.lease_parts.get(&file.idx) {
                done = done.saturating_add(*bytes);
            }
        }
        self.high = self.high.max(done.min(self.total));
        (self.high, Some(self.total))
    }

    /// 首次租约：登记文件清单。登记请求体或收尾的 `complete` 超过节点 API 请求体上限的种子无法处理，登记前就
    /// 以不可重试失败，免得下完才发现。
    async fn register(
        &mut self,
        listed: &[FileLayout],
        private: bool,
        torrent_info: Option<String>,
    ) -> Result<(), Stop> {
        let registration = Registration::new(&self.files, Some(private), torrent_info);
        let request = registration.request(self.task_id, self.epoch, 0, MAX_REGISTER_BODY_BYTES);
        let encoded = json_len(&request);
        let complete_len = complete_body_len(self.task_id, self.epoch, listed);
        if encoded > MAX_REGISTER_BODY_BYTES || complete_len > MAX_REGISTER_BODY_BYTES {
            return Err(Stop::fail(
                "too_many_files",
                format!(
                    "文件清单过大（{} 个文件），登记 {encoded} 字节、收尾 {complete_len} 字节，超出节点 API 请求体上限",
                    listed.len()
                ),
                false,
            ));
        }
        let response: ProgressResponse = self
            .env
            .client
            .post_retry("progress", &request, 4)
            .await
            .map_err(|error| api_stop("登记文件清单失败", error))?;
        if response.canceled {
            return Err(Stop::Canceled);
        }
        self.reporter.directives().absorb(&response);
        self.reporter.postpone();
        Ok(())
    }

    /// 按服务端指令决定取哪些文件：有 `hold` 就按建议间隔轮询（预算用完照常取），`skip` 的记为落定。
    async fn select(&mut self) -> Result<Vec<u32>, Stop> {
        loop {
            match bt_match::plan_start(&self.files, &self.settled, self.reporter.directives()) {
                StartPlan::Start(selection) => {
                    self.settled.extend(selection.skipped.iter().copied());
                    return Ok(selection.fetch);
                }
                StartPlan::Wait { holding, poll } => {
                    tracing::debug!(task = %self.task_id, holding = holding.len(), ?poll, "waiting for content-match directives");
                    tokio::select! {
                        () = tokio::time::sleep(poll) => {}
                        () = self.env.cancel.cancelled() => return Err(Stop::Canceled),
                    }
                    let (done, total) = self.progress(0);
                    self.reporter.report_now(done, total).await?;
                }
            }
        }
    }

    /// 收尾：回报攒着的分片后发 `complete`（只列服务端没有落定的文件）。
    async fn finish(&mut self, uploaded: u64) -> Result<(), Stop> {
        let (done, total) = self.progress(uploaded);
        self.reporter.flush(done, total).await?;
        let files = bt_match::complete_files(&self.files, &self.settled);
        send_complete(&self.env.client, self.task_id, self.epoch, &files).await
    }
}

struct UploadDone {
    part: PartKey,
    size: u64,
    result: Result<PartUploaded, UploadError>,
}

enum Event {
    Piece(Option<u32>),
    Upload(Result<UploadDone, JoinError>),
    Tick,
    Canceled,
}

/// 运行中的窗口：分片排队、piece 记账、上传与账本预留。
struct Relay<'a> {
    task: Task<'a>,
    window: Window,
    /// 整任务的账本预留（跟着窗口里的 piece 涨落）；放在调用方手里，任务目录清完才归还。
    held: &'a mut Option<Reservation>,
    uploads: JoinSet<UploadDone>,
    budget: u64,
    root: PathBuf,
    last_activity: Instant,
    fetched: u64,
    ticks: u32,
}

impl Relay<'_> {
    async fn drive(&mut self, torrent: &mut WindowTorrent) -> Result<(), Stop> {
        let mut ticker = tokio::time::interval(TICK);
        ticker.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            // 窗口做完 = 每个待传分片都已上传；还在跑的上传只可能属于已被服务端落定的文件，不必等。
            if self.window.is_done() {
                return self.task.finish(self.window.uploaded_bytes()).await;
            }
            let event = tokio::select! {
                piece = torrent.next_completed() => Event::Piece(piece),
                Some(joined) = self.uploads.join_next(), if !self.uploads.is_empty() => Event::Upload(joined),
                _ = ticker.tick() => Event::Tick,
                () = self.task.env.cancel.cancelled() => Event::Canceled,
            };
            match event {
                Event::Piece(Some(piece)) => {
                    self.verified(torrent, piece).await?;
                    while let Some(piece) = torrent.try_completed() {
                        self.verified(torrent, piece).await?;
                    }
                }
                Event::Piece(None) => {
                    return Err(Stop::fail("engine_lost", "BT 会话里找不到该种子", true));
                }
                Event::Upload(joined) => self.uploaded(torrent, joined).await?,
                Event::Tick => self.tick(torrent).await?,
                Event::Canceled => return Err(Stop::Canceled),
            }
            self.fill(torrent).await?;
        }
    }

    async fn flush_before_fail(&mut self) {
        let (done, total) = self.task.progress(self.window.uploaded_bytes());
        self.task.reporter.flush_before_fail(done, total).await;
    }

    /// piece 校验通过：凑齐的分片起上传，piece 草稿（不上传的那部分字节）删掉。
    async fn verified(&mut self, torrent: &WindowTorrent, piece: u32) -> Result<(), Stop> {
        self.last_activity = Instant::now();
        for part in self.window.piece_verified(piece) {
            self.spawn_upload(torrent, part);
        }
        torrent
            .forget_scratch(piece)
            .await
            .map_err(|error| local_io(&error))
    }

    fn spawn_upload(&mut self, torrent: &WindowTorrent, part: PartKey) {
        let Some(size) = self.window.part_len(part) else {
            return;
        };
        let job = PartJob {
            task_id: self.task.task_id.to_owned(),
            lease_epoch: self.task.epoch,
            idx: part.file,
            number: part.number,
            path: torrent.part_path(part.file, part.number),
            start: 0,
            end: size,
            expect_sha256: None,
        };
        let uploader = self.task.env.uploader.clone();
        self.uploads.spawn(async move {
            let result = uploader.upload(&job).await;
            UploadDone { part, size, result }
        });
    }

    async fn uploaded(
        &mut self,
        torrent: &WindowTorrent,
        joined: Result<UploadDone, JoinError>,
    ) -> Result<(), Stop> {
        let done = joined
            .map_err(|error| Stop::fail("internal", format!("上传任务异常退出: {error}"), true))?;
        let PartKey { file, number } = done.part;
        // 文件已被服务端落定：这一片白传了（或没传成），不登记、不影响任务。
        if !self.window.contains(file) {
            return Ok(());
        }
        match done.result {
            Ok(uploaded) => {
                self.task.reporter.pending_parts.push(PartEntry {
                    idx: file,
                    number,
                    etag: uploaded.etag,
                    size: done.size,
                    elapsed_ms: Some(uploaded.elapsed_ms),
                    failures: (uploaded.failures > 0).then_some(uploaded.failures),
                });
                self.window.uploaded(done.part);
                torrent
                    .release_part(file, number)
                    .await
                    .map_err(|error| local_io(&error))?;
                self.shrink();
                self.last_activity = Instant::now();
                Ok(())
            }
            // 服务端说这个文件已经落定（内容匹配命中）：停取、删暂存、不进 `complete`。
            Err(UploadError::FileDone) => {
                tracing::debug!(task = %self.task.task_id, idx = file, part = number, "file already settled on the server; abandoning it");
                self.abandon(torrent, file).await
            }
            Err(UploadError::Gone) => Err(Stop::Gone),
            Err(UploadError::Canceled) => Err(Stop::Canceled),
            Err(UploadError::Read(message)) => Err(Stop::fail(
                "local_io",
                format!("读取分片 {number} 的暂存文件失败: {message}"),
                true,
            )),
            // BT 分片没有接收哈希，上传器不会做这项检查；万一出现就当本地数据损坏处理。
            Err(UploadError::Mismatch) => Err(Stop::fail(
                "local_corruption",
                format!("分片 {number} 的上传流哈希校验失败"),
                true,
            )),
            Err(UploadError::Rejected(message)) => {
                Err(Stop::fail("upload_rejected", message, false))
            }
            Err(UploadError::Failed(message)) => Err(Stop::fail("upload_failed", message, true)),
        }
    }

    /// 文件不再上传（`skip` 指令 / 409 `file_done`）：记为落定，删它的分片暂存，关掉只有它要的 piece。
    async fn abandon(&mut self, torrent: &WindowTorrent, idx: u32) -> Result<(), Stop> {
        if !self.task.settled.insert(idx) {
            return Ok(());
        }
        let Some(abandoned) = self.window.abandon(idx) else {
            return Ok(());
        };
        torrent
            .abandon_file(idx)
            .await
            .map_err(|error| local_io(&error))?;
        torrent
            .set_window(&[], &abandoned.off)
            .await
            .map_err(add_stop)?;
        for piece in abandoned.off {
            torrent
                .forget_scratch(piece)
                .await
                .map_err(|error| local_io(&error))?;
        }
        self.shrink();
        Ok(())
    }

    async fn tick(&mut self, torrent: &WindowTorrent) -> Result<(), Stop> {
        self.ticks = self.ticks.wrapping_add(1);
        let status = torrent.status();
        if let Some(error) = status.error {
            return Err(Stop::fail("fetch_failed", error, true));
        }
        if status.fetched_bytes > self.fetched {
            self.fetched = status.fetched_bytes;
            self.last_activity = Instant::now();
        }
        let (done, total) = self.task.progress(self.window.uploaded_bytes());
        self.task.reporter.maybe_report(done, total).await?;
        let skipped = bt_match::newly_skipped(
            &self.task.files,
            &self.task.settled,
            self.task.reporter.directives(),
        );
        for idx in skipped {
            tracing::debug!(task = %self.task.task_id, idx, "file skipped by the server; abandoning it");
            self.abandon(torrent, idx).await?;
        }
        // 上传在途（可能排着全局 PUT 并发名额、也可能在慢速 PUT 里）不算停滞：PUT 自己有超时。
        if !self.uploads.is_empty() {
            self.last_activity = Instant::now();
        }
        if self.last_activity.elapsed() > STALL_TIMEOUT {
            return Err(Stop::fail("stalled", "长时间没有任何进展", false));
        }
        if self.ticks.is_multiple_of(DISK_CHECK_EVERY_TICKS)
            && let Some(free) = disk_free_checked(&self.root).await
            && free < DISK_FLOOR
        {
            return Err(Stop::fail(
                "disk_full",
                format!("节点剩余空间仅 {free} 字节"),
                true,
            ));
        }
        Ok(())
    }

    /// 窗口有空位就补分片：打开新 piece，已经凑齐的分片直接上传。
    async fn fill(&mut self, torrent: &WindowTorrent) -> Result<(), Stop> {
        let (on, ready) = self.open_parts().await?;
        torrent.set_window(&on, &[]).await.map_err(add_stop)?;
        for part in ready {
            self.spawn_upload(torrent, part);
        }
        Ok(())
    }

    /// 预留并激活排队的分片，直到窗口满（分片数 / 字节）或账本暂时放不下；返回要打开的 piece 与已可上传的分片。
    async fn open_parts(&mut self) -> Result<(Vec<u32>, Vec<PartKey>), Stop> {
        let mut on = Vec::new();
        let mut ready = Vec::new();
        while self.window.open_parts() < WINDOW_PARTS {
            let Some(cost) = self.window.next_cost() else {
                break;
            };
            let idle = self.window.open_parts() == 0;
            let need = self.window.live_bytes().saturating_add(cost);
            if !idle && need > self.budget {
                break;
            }
            if !self.reserve(need, idle).await? {
                break;
            }
            let Some(activation) = self.window.activate() else {
                break;
            };
            on.extend(activation.on);
            if activation.ready {
                ready.push(activation.part);
            }
        }
        Ok((on, ready))
    }

    /// 让账本预留至少有 `need` 字节。暂时放不下时：`wait`（窗口空着，不等就无事可做）就在账本的先来先服务
    /// 队列里等（期间续租，等满上限以可重试的 `disk_busy` 放弃），否则返回 `false` 留到下一轮再试。
    async fn reserve(&mut self, need: u64, wait: bool) -> Result<bool, Stop> {
        let have = self.held.as_ref().map_or(0, Reservation::bytes);
        if need <= have {
            return Ok(true);
        }
        let extra = need - have;
        let env = self.task.env;
        let immediate = match self.held.as_mut() {
            Some(held) => held.try_grow(extra),
            None => match env.ledger.try_reserve(need) {
                Ok(reservation) => {
                    *self.held = Some(reservation);
                    Ok(())
                }
                Err(error) => Err(error),
            },
        };
        match immediate {
            Ok(()) => return Ok(true),
            // 窗口里已有分片时，「账本总量都放不下」只说明窗口不能再大：等前面的分片传完归还再补。窗口空着时
            // 一个分片的 piece 都放不下才是真的做不了。
            Err(ReserveError::Busy { .. } | ReserveError::ExceedsCapacity { .. }) if !wait => {
                return Ok(false);
            }
            Err(ReserveError::Busy { .. }) => {}
            Err(error) => return Err(reserve_stop(error)),
        }
        tracing::info!(task = %self.task.task_id, need, "node disk ledger busy; waiting for space");
        let (done, total) = self.task.progress(self.window.uploaded_bytes());
        match self.held.as_mut() {
            Some(held) => {
                wait_ledger(
                    held.grow(extra, &env.cancel),
                    LEDGER_WAIT_PACING,
                    &mut self.task.reporter,
                    done,
                    total,
                )
                .await?;
            }
            None => {
                let reservation = wait_ledger(
                    env.ledger.reserve(need, &env.cancel),
                    LEDGER_WAIT_PACING,
                    &mut self.task.reporter,
                    done,
                    total,
                )
                .await?;
                *self.held = Some(reservation);
            }
        }
        self.last_activity = Instant::now();
        Ok(true)
    }

    /// 预留缩到窗口里 piece 的字节上界：已上传删除、不再被需要的部分立刻还给账本。
    fn shrink(&mut self) {
        if let Some(held) = self.held.as_mut() {
            held.shrink_to(self.window.live_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn leased(idx: u32, size: u64, part_bytes: Option<u64>, done_parts: Vec<u32>) -> LeasedFile {
        LeasedFile {
            idx,
            path: format!("f{idx}"),
            size,
            upload_id: None,
            done_parts,
            done: false,
            part_bytes,
            validator: None,
        }
    }

    fn layout(idx: u32, size: u64) -> FileLayout {
        FileLayout {
            idx,
            path: format!("pack/dir/f{idx}"),
            size,
        }
    }

    #[test]
    fn uploads_keep_the_leased_part_size_and_skip_parts_the_server_has() {
        const MIB: u64 = 1024 * 1024;
        let listed = [layout(0, 40 * MIB), layout(2, 3 * MIB), layout(3, 0)];
        let lease = [leased(0, 40 * MIB, Some(8 * MIB), vec![1, 4])];
        let uploads = plan_uploads(&lease, &listed, &[0, 2, 3], 2 * MIB);
        let summary: Vec<(u32, u64, Vec<u32>)> = uploads
            .iter()
            .map(|file| {
                (
                    file.idx,
                    file.part_bytes,
                    file.done_parts.iter().copied().collect(),
                )
            })
            .collect();
        assert_eq!(
            summary,
            vec![
                (0, 8 * MIB, vec![1, 4]),
                (2, 2 * MIB, vec![]),
                (3, 2 * MIB, vec![]),
            ]
        );
        // padding（下标 1）与不上传的文件只进草稿；要上传的按分片落盘、跳过服务端已有的分片。
        assert_eq!(
            routes(4, &uploads),
            vec![
                FileRoute::Parts {
                    part_bytes: 8 * MIB,
                    skip: vec![1, 4],
                },
                FileRoute::Scratch,
                FileRoute::Parts {
                    part_bytes: 2 * MIB,
                    skip: vec![],
                },
                FileRoute::Parts {
                    part_bytes: 2 * MIB,
                    skip: vec![],
                },
            ]
        );
        assert_eq!(window_budget(&uploads), 16 * 8 * MIB);
    }

    #[test]
    fn a_relet_task_must_see_the_same_file_list() {
        let listed = [layout(0, 10), layout(2, 20)];
        assert!(
            check_unchanged(
                &[leased(0, 10, None, vec![]), leased(2, 20, None, vec![])],
                &listed
            )
            .is_ok()
        );
        for changed in [
            vec![leased(0, 10, None, vec![])],
            vec![leased(0, 10, None, vec![]), leased(2, 21, None, vec![])],
            vec![leased(0, 10, None, vec![]), leased(1, 20, None, vec![])],
        ] {
            assert!(matches!(
                check_unchanged(&changed, &listed),
                Err(Stop::Fail {
                    code: "source_changed",
                    retryable: false,
                    ..
                })
            ));
        }
    }

    /// 建任务时就部分命中：租约 `partialFiles` 只列出命中的文件。节点按未登记任务登记完整清单，命中的文件
    /// 不取、不进 `complete`；同样的文件列表若不带 `partialFiles` 就是续租，清单不符。
    #[test]
    fn a_partial_lease_registers_the_full_list_and_skips_the_matched_file() {
        use crate::content_match::Directives;
        use crate::wire::{SourceKind, TaskMode, TaskSource};

        let listed = [layout(0, 10), layout(1, 20), layout(2, 30)];
        let mut hit = leased(1, 20, None, vec![]);
        hit.done = true;
        let partial = LeasedTask {
            task_id: "t".to_owned(),
            lease_epoch: 1,
            lease_secs: 90,
            mode: TaskMode::Fetch,
            name: String::new(),
            source: TaskSource {
                kind: SourceKind::Torrent,
                url: None,
                torrent_base64: Some("AAAA".to_owned()),
                audio_url: None,
                request: None,
            },
            files: vec![hit],
            partial_files: true,
            probe: None,
        };
        assert!(matches!(needs_registration(&partial, &listed), Ok(true)));
        let relet = LeasedTask {
            partial_files: false,
            ..partial.clone()
        };
        assert!(matches!(
            needs_registration(&relet, &listed),
            Err(Stop::Fail {
                code: "source_changed",
                ..
            })
        ));

        let files: Vec<BtFile> = listed.iter().map(BtFile::from).collect();
        let registration = Registration::new(&files, Some(false), None);
        let request = registration.request("t", 1, 0, usize::MAX);
        let json = serde_json::to_value(&request).expect("registration json");
        let registered: Vec<u64> = json["files"]
            .as_array()
            .expect("files")
            .iter()
            .map(|entry| entry["idx"].as_u64().expect("idx"))
            .collect();
        assert_eq!(registered, [0, 1, 2]);

        let settled = bt_match::settled_by_lease(&partial.files);
        let StartPlan::Start(selection) =
            bt_match::plan_start(&files, &settled, &Directives::default())
        else {
            panic!("no hold: must start");
        };
        assert_eq!(selection.fetch, [0, 2]);
        let complete: Vec<u32> = bt_match::complete_files(&files, &settled)
            .iter()
            .map(|file| file.idx)
            .collect();
        assert_eq!(complete, [0, 2]);
    }
}
