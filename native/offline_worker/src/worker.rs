//! worker 主循环：join（仅首次）-> 心跳 / lease / 抢占通知 / 自升级。
//!
//! 退出语义（systemd 单元用 `Restart=always`）：
//! - 收到停止信号：取消全部任务（租约自然过期后任务回队列），返回 [`Exit::Shutdown`]。
//! - 自升级成功：返回 [`Exit::Upgraded`]，进程以 0 退出，由 systemd 拉起新版本。
//! - 服务端判定节点无效（401）/ join 被拒 / `terminate`：停止一切请求与任务，**不退出进程**，
//!   阻塞到收到停止信号为止（[`Exit::Parked`]）——退出只会被 `Restart=always` 拉起来再被拒一次。

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use ipnet::IpNet;
use tokio::sync::Semaphore;
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

use crate::api::{ApiError, NodeClient};
use crate::config::{
    ConfigError, NodeState, StateDirs, WorkerConfig, load_node_state, load_or_create_key,
    save_node_state,
};
use crate::domain_probe;
use crate::engine_host::{EngineHost, HostError, HostOptions};
use crate::fetch::{DISK_RESERVE, TaskEnv, run_fetch};
use crate::metadata::{Metadata, MetadataError};
use crate::probe::run_probe;
use crate::sign::pubkey_b64;
use crate::socks::SocksEgress;
use crate::ssrf::{Policy, PolicyError};
use crate::sysinfo::{NetCounters, disk_free};
use crate::upgrade::{UpgradeError, file_sha256_hex, parse_release_pubkey, upgrade_to};
use crate::uploader::{MAX_CONCURRENT_PUTS, Uploader, put_client};
use crate::wire::{
    DomainProbeTask, HeartbeatRequest, HeartbeatResponse, JoinRequest, JoinResponse, LeaseRequest,
    LeaseResponse, NodeDirective, SpotNoticeRequest, TaskMode, UpgradeOffer,
};

/// 当前运行的版本，须与 `offline_worker_releases` 登记的版本一致。发布构建由 FluxCloud 的
/// `scripts/offline-worker-release.sh` 经 `FLUXDOWN_WORKER_VERSION` 注入（形如 `0.1.0.3+f<指纹>`，
/// 第四段随源码指纹变化递增），本地构建回退 crate 版本。
pub const CURRENT_VERSION: &str = match option_env!("FLUXDOWN_WORKER_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

const MAX_LEASE_FREE: u32 = 64;
const UPGRADE_RETRY: Duration = Duration::from_secs(300);
const DRAIN_GRACE: Duration = Duration::from_secs(30);

#[derive(Debug, thiserror::Error)]
pub enum WorkerError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error(transparent)]
    Policy(#[from] PolicyError),
    #[error(transparent)]
    Metadata(#[from] MetadataError),
    #[error(transparent)]
    Host(#[from] HostError),
    #[error(transparent)]
    Api(#[from] ApiError),
    #[error(transparent)]
    Upgrade(#[from] UpgradeError),
    #[error(transparent)]
    Http(#[from] reqwest::Error),
    #[error("{0}")]
    Io(#[from] std::io::Error),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exit {
    Shutdown,
    Upgraded,
    /// 被服务端拒绝 / 终止后一直停着，直到收到停止信号。
    Parked,
}

/// 运行参数。
pub struct WorkerOptions {
    pub config: WorkerConfig,
    pub dirs: StateDirs,
    /// 自升级时被替换的可执行文件。
    pub exe_path: PathBuf,
    pub version: String,
    /// 仅供测试注入：对「用户来源」例外放行的网段。二进制入口恒为空。
    pub source_allow: Vec<IpNet>,
    pub lease_poll: Duration,
    pub shutdown: CancellationToken,
}

impl WorkerOptions {
    #[must_use]
    pub fn new(
        config: WorkerConfig,
        dirs: StateDirs,
        exe_path: PathBuf,
        shutdown: CancellationToken,
    ) -> Self {
        Self {
            config,
            dirs,
            exe_path,
            version: CURRENT_VERSION.to_owned(),
            source_allow: Vec::new(),
            lease_poll: Duration::from_secs(3),
            shutdown,
        }
    }
}

/// 与 FluxCloud `Arch` 同一套名字（`x86_64` / `arm64`），用于挑选对应架构的发布包。
fn arch_name() -> &'static str {
    match std::env::consts::ARCH {
        "aarch64" => "arm64",
        other => other,
    }
}

struct ActiveGuard(Arc<AtomicU32>);

impl Drop for ActiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

enum LoopEnd {
    Shutdown,
    Parked,
    Upgraded,
}

/// join 被拒：令牌无效 / 已用过 / 过期，重试没有意义。
enum JoinOutcome {
    Joined(Box<NodeState>),
    Rejected(String),
    Shutdown,
}

/// 运行 worker 直到退出条件满足。
///
/// # Errors
/// 启动阶段失败（目录、配置、策略、引擎、元数据服务）。运行期的网络错误不会终止进程。
pub async fn run(options: WorkerOptions) -> Result<Exit, WorkerError> {
    let WorkerOptions {
        config,
        dirs,
        exe_path,
        version,
        source_allow,
        lease_poll,
        shutdown,
    } = options;
    std::fs::create_dir_all(&dirs.root)?;
    dirs.reset_work_dirs()?;
    let key = load_or_create_key(&dirs.key_path())?;
    let release_key = parse_release_pubkey(&config.release_pubkey)?;

    let node = match load_node_state(&dirs.node_path())? {
        Some(state) => state,
        None => match join_node(&config, &dirs, &key, &version, &source_allow, &shutdown).await? {
            JoinOutcome::Joined(state) => *state,
            JoinOutcome::Rejected(reason) => {
                tracing::error!(%reason, "join rejected; parking until stopped");
                shutdown.cancelled().await;
                return Ok(Exit::Parked);
            }
            JoinOutcome::Shutdown => return Ok(Exit::Shutdown),
        },
    };

    // join 响应里的 profile 为准；config.json 里的只用于 join 之前。
    let policy = Arc::new(Policy::new(
        &node.profile.deny_extra,
        &node.profile.allow_platform,
        source_allow,
    )?);
    let tasks_cancel = shutdown.child_token();
    let socks = Arc::new(SocksEgress::start(Arc::clone(&policy), shutdown.clone()).await?);
    let slots = config.slot_count().clamp(1, MAX_LEASE_FREE);
    let host = EngineHost::start(HostOptions {
        engine_dir: dirs.engine_dir(),
        tasks_dir: dirs.tasks_dir(),
        max_concurrent: usize::try_from(slots).unwrap_or(1),
        proxy_url: socks.proxy_url(),
        policy: Arc::clone(&policy),
    })
    .await?;
    let client = Arc::new(NodeClient::new(
        &node.api_hosts,
        Arc::clone(&policy),
        Some((node.node_id.clone(), key)),
    )?);
    let metadata = Metadata::new(node.profile.clone())?;
    let uploader = Uploader {
        client: Arc::clone(&client),
        http: put_client(&policy)?,
        policy: Arc::clone(&policy),
        permits: Arc::new(Semaphore::new(MAX_CONCURRENT_PUTS)),
        cancel: tasks_cancel.clone(),
    };
    let env = TaskEnv {
        client: Arc::clone(&client),
        host: Arc::clone(&host),
        uploader,
        socks,
        cancel: tasks_cancel.clone(),
    };

    let binary_sha = running_binary_sha(&exe_path).await;
    let mut state = Loop {
        env,
        client,
        metadata,
        node,
        node_path: dirs.node_path(),
        version,
        exe_path,
        binary_sha,
        release_key,
        probe_http: crate::api::control_client(&policy, domain_probe::PROBE_TIMEOUT)?,
        policy,
        slots,
        lease_poll,
        tasks_dir: dirs.tasks_dir(),
        active: Arc::new(AtomicU32::new(0)),
        tasks: JoinSet::new(),
        probe_job: None,
        draining: false,
        spot_reported: false,
        upgrade: None,
        upgrade_not_before: Instant::now(),
        net: NetCounters::start(),
    };
    let end = state.run_loop(&shutdown).await;
    if let Some(job) = state.probe_job.take() {
        job.abort();
    }

    tasks_cancel.cancel();
    if tokio::time::timeout(DRAIN_GRACE, async {
        while state.tasks.join_next().await.is_some() {}
    })
    .await
    .is_err()
    {
        tracing::warn!("tasks did not stop in time, aborting");
        state.tasks.abort_all();
    }
    host.shutdown().await;
    match end {
        LoopEnd::Shutdown => Ok(Exit::Shutdown),
        LoopEnd::Upgraded => Ok(Exit::Upgraded),
        LoopEnd::Parked => {
            shutdown.cancelled().await;
            Ok(Exit::Parked)
        }
    }
}

async fn join_node(
    config: &WorkerConfig,
    dirs: &StateDirs,
    key: &ed25519_dalek::SigningKey,
    version: &str,
    source_allow: &[IpNet],
    shutdown: &CancellationToken,
) -> Result<JoinOutcome, WorkerError> {
    let policy = Arc::new(Policy::new(
        &config.profile.deny_extra,
        &config.profile.allow_platform,
        source_allow.to_vec(),
    )?);
    let metadata = Metadata::new(config.profile.clone())?;
    let instance_id = tokio::select! {
        id = metadata.instance_id() => id?,
        () = shutdown.cancelled() => return Ok(JoinOutcome::Shutdown),
    };
    let client = NodeClient::new(&config.api_hosts, policy, None)?;
    let pubkey = pubkey_b64(key);
    let mut delay = Duration::from_secs(5);
    loop {
        let request = JoinRequest {
            token: &config.join_token,
            instance_id: &instance_id,
            pubkey: &pubkey,
            arch: arch_name(),
            worker_version: version,
        };
        match client.post::<_, JoinResponse>("join", &request).await {
            Ok(response) => {
                let api_hosts = if response.api_hosts.is_empty() {
                    config.api_hosts.clone()
                } else {
                    response.api_hosts
                };
                let state = NodeState {
                    node_id: response.node_id,
                    api_hosts,
                    heartbeat_secs: response.heartbeat_secs,
                    profile: response.profile,
                };
                save_node_state(&dirs.node_path(), &state)?;
                tracing::info!(node = %state.node_id, "joined");
                return Ok(JoinOutcome::Joined(Box::new(state)));
            }
            Err(
                error @ (ApiError::Unauthorized
                | ApiError::Validation(_)
                | ApiError::Rejected { .. }
                | ApiError::Blocked(_)
                | ApiError::Decode(_)),
            ) => return Ok(JoinOutcome::Rejected(error.to_string())),
            Err(error) => {
                tracing::warn!(%error, ?delay, "join failed, retrying");
                tokio::select! {
                    () = tokio::time::sleep(delay) => {}
                    () = shutdown.cancelled() => return Ok(JoinOutcome::Shutdown),
                }
                delay = (delay * 2).min(Duration::from_secs(60));
            }
        }
    }
}

struct Loop {
    env: TaskEnv,
    client: Arc<NodeClient>,
    metadata: Arc<Metadata>,
    node: NodeState,
    /// `node.json` 的位置：心跳带回新的 apiHosts 时整体改写。
    node_path: PathBuf,
    version: String,
    exe_path: PathBuf,
    /// 正在运行的可执行文件的 sha256（小写十六进制）；读不出来时为 `None`。
    binary_sha: Option<String>,
    release_key: ed25519_dalek::VerifyingKey,
    /// 交付域名探测用的 HTTP 客户端（与上传同一套控制流量校验）。
    probe_http: reqwest::Client,
    policy: Arc<Policy>,
    slots: u32,
    lease_poll: Duration,
    tasks_dir: PathBuf,
    active: Arc<AtomicU32>,
    tasks: JoinSet<()>,
    /// 正在跑的交付域名探测；上一轮没结束时不叠加新一轮。
    probe_job: Option<tokio::task::JoinHandle<()>>,
    /// 服务端要求排空，或抢占实例已被通知回收：不再 lease 新任务。
    draining: bool,
    spot_reported: bool,
    upgrade: Option<UpgradeOffer>,
    upgrade_not_before: Instant,
    net: NetCounters,
}

impl Loop {
    async fn run_loop(&mut self, shutdown: &CancellationToken) -> LoopEnd {
        let heartbeat_every = Duration::from_secs(u64::from(self.node.heartbeat_secs.clamp(2, 60)));
        let mut heartbeat = tokio::time::interval(heartbeat_every);
        heartbeat.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut lease = tokio::time::interval(self.lease_poll);
        lease.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut spot = self.node.profile.spot_notice.as_ref().map(|notice| {
            let mut interval =
                tokio::time::interval(Duration::from_secs(u64::from(notice.interval_secs.max(1))));
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            interval
        });
        // 先心跳一次再 lease：服务端若已要求排空 / 终止，一个任务都不该领。
        if let Some(end) = self.heartbeat().await {
            return end;
        }
        heartbeat.reset();
        loop {
            let poll_spot = !self.spot_reported;
            tokio::select! {
                () = shutdown.cancelled() => return LoopEnd::Shutdown,
                _ = heartbeat.tick() => {
                    if let Some(end) = self.heartbeat().await {
                        return end;
                    }
                }
                _ = lease.tick() => {
                    if let Some(end) = self.lease().await {
                        return end;
                    }
                }
                () = async {
                    match spot.as_mut() {
                        Some(interval) if poll_spot => { interval.tick().await; }
                        _ => std::future::pending::<()>().await,
                    }
                } => self.check_spot().await,
                Some(joined) = self.tasks.join_next(), if !self.tasks.is_empty() => {
                    if let Err(error) = joined {
                        tracing::error!(%error, "task runner panicked");
                    }
                }
            }
            if let Some(end) = self.maybe_upgrade().await {
                return end;
            }
        }
    }

    fn active_count(&self) -> u32 {
        self.active.load(Ordering::SeqCst)
    }

    async fn heartbeat(&mut self) -> Option<LoopEnd> {
        let (rx_bytes, tx_bytes) = self.net.since_start();
        let request = HeartbeatRequest {
            active_tasks: self.active_count(),
            slots: self.slots,
            rx_bytes,
            tx_bytes,
            disk_free_bytes: disk_free(&self.tasks_dir).await,
            worker_version: &self.version,
            binary_sha256: self.binary_sha.as_deref(),
        };
        let response: HeartbeatResponse = match self.client.post("heartbeat", &request).await {
            Ok(response) => response,
            Err(ApiError::Unauthorized) => {
                tracing::error!("heartbeat unauthorized; node is no longer valid");
                return Some(LoopEnd::Parked);
            }
            Err(error) => {
                tracing::warn!(%error, "heartbeat failed");
                return None;
            }
        };
        self.adopt_api_hosts(&response.api_hosts);
        match response.state {
            NodeDirective::Ready => {
                if !self.spot_reported {
                    self.draining = false;
                }
            }
            NodeDirective::Draining => self.draining = true,
            NodeDirective::Terminate => {
                tracing::warn!("terminate directive received; stopping all work");
                return Some(LoopEnd::Parked);
            }
        }
        match response.upgrade {
            // 目标发布包的 sha256 与正在运行的二进制相同：已经是它了（登记版本号与二进制内版本号
            // 不一致时服务端会反复下发），重装只会无限重启，不接受。
            Some(offer) if self.is_running_binary(&offer.sha256) => {
                tracing::warn!(version = %offer.version, "upgrade offer matches the running binary, ignoring");
                self.upgrade = None;
            }
            Some(offer) if offer.version != self.version => {
                if self.upgrade.as_ref() != Some(&offer) {
                    tracing::info!(version = %offer.version, "upgrade offered, waiting for idle");
                }
                self.upgrade = Some(offer);
            }
            _ => self.upgrade = None,
        }
        self.start_domain_probes(response.domain_probes);
        None
    }

    /// 心跳带回的 apiHosts 非空且与本地不同：内存与 `node.json` 一并整体替换。
    fn adopt_api_hosts(&mut self, hosts: &[String]) {
        if !self.client.replace_hosts(hosts) {
            return;
        }
        self.node.api_hosts = self.client.host_list();
        if let Err(error) = save_node_state(&self.node_path, &self.node) {
            tracing::warn!(%error, "persist replaced apiHosts failed; kept in memory only");
        }
    }

    fn is_running_binary(&self, sha256: &str) -> bool {
        self.binary_sha
            .as_deref()
            .is_some_and(|running| running.eq_ignore_ascii_case(sha256.trim()))
    }

    /// 服务端要这个节点代为探测交付域名：后台跑，上一轮没结束就跳过这一轮。
    fn start_domain_probes(&mut self, tasks: Vec<DomainProbeTask>) {
        if tasks.is_empty()
            || self
                .probe_job
                .as_ref()
                .is_some_and(|job| !job.is_finished())
        {
            return;
        }
        let client = Arc::clone(&self.client);
        let http = self.probe_http.clone();
        let policy = Arc::clone(&self.policy);
        let cancel = self.env.cancel.clone();
        self.probe_job = Some(tokio::spawn(async move {
            tokio::select! {
                () = domain_probe::run(&client, &http, &policy, tasks) => {}
                () = cancel.cancelled() => {}
            }
        }));
    }

    async fn lease(&mut self) -> Option<LoopEnd> {
        if self.draining || self.upgrade.is_some() {
            return None;
        }
        let free = self
            .slots
            .saturating_sub(self.active_count())
            .min(MAX_LEASE_FREE);
        if free == 0 {
            return None;
        }
        if disk_free(&self.tasks_dir).await < DISK_RESERVE {
            tracing::debug!("not enough free disk to lease new tasks");
            return None;
        }
        let response: LeaseResponse = match self.client.post("lease", &LeaseRequest { free }).await
        {
            Ok(response) => response,
            Err(ApiError::Unauthorized) => return Some(LoopEnd::Parked),
            Err(ApiError::RateLimited(wait)) => {
                tracing::debug!(?wait, "lease rate limited");
                tokio::time::sleep(wait).await;
                return None;
            }
            Err(error) => {
                tracing::warn!(%error, "lease failed");
                return None;
            }
        };
        for task in response.tasks {
            tracing::info!(task = %task.task_id, epoch = task.lease_epoch, mode = ?task.mode, "task leased");
            self.active.fetch_add(1, Ordering::SeqCst);
            let guard = ActiveGuard(Arc::clone(&self.active));
            let env = self.env.clone();
            self.tasks.spawn(async move {
                let _guard = guard;
                match task.mode {
                    TaskMode::Fetch => run_fetch(env, task).await,
                    TaskMode::Probe => run_probe(env, task).await,
                }
            });
        }
        None
    }

    async fn check_spot(&mut self) {
        let Some(notice) = self.node.profile.spot_notice.clone() else {
            return;
        };
        match self.metadata.spot_termination(&notice).await {
            Ok(Some(time)) => {
                tracing::warn!(%time, "spot termination notice");
                self.draining = true;
                let request = SpotNoticeRequest {
                    termination_time: &time,
                };
                match self
                    .client
                    .post_retry::<_, crate::wire::Empty>("spot-notice", &request, 5)
                    .await
                {
                    Ok(_) => self.spot_reported = true,
                    Err(error) => tracing::warn!(%error, "spot notice report failed, will retry"),
                }
            }
            Ok(None) => {}
            Err(error) => tracing::debug!(%error, "spot notice poll failed"),
        }
    }

    /// 空闲时执行服务端下发的升级：下载、验签、原子替换，成功后退出让 systemd 拉起新版本。
    async fn maybe_upgrade(&mut self) -> Option<LoopEnd> {
        let offer = self.upgrade.clone()?;
        if self.active_count() > 0 || Instant::now() < self.upgrade_not_before {
            return None;
        }
        tracing::info!(version = %offer.version, "upgrading");
        let client = match crate::api::control_client(&self.policy, Duration::from_secs(600)) {
            Ok(client) => client,
            Err(error) => {
                tracing::warn!(%error, "upgrade client failed");
                self.upgrade_not_before = Instant::now() + UPGRADE_RETRY;
                return None;
            }
        };
        match upgrade_to(
            &client,
            &self.policy,
            &self.release_key,
            &offer,
            &self.exe_path,
        )
        .await
        {
            Ok(()) => {
                tracing::info!(version = %offer.version, "upgrade installed, exiting for restart");
                Some(LoopEnd::Upgraded)
            }
            Err(error) => {
                tracing::error!(%error, "upgrade failed, keeping current version");
                self.upgrade_not_before = Instant::now() + UPGRADE_RETRY;
                None
            }
        }
    }
}

/// 读出正在运行的可执行文件的 sha256；读不出来（权限 / 被替换）只记日志，心跳里缺省该字段。
async fn running_binary_sha(path: &std::path::Path) -> Option<String> {
    let path = path.to_path_buf();
    match tokio::task::spawn_blocking(move || file_sha256_hex(&path)).await {
        Ok(Ok(sha)) => Some(sha),
        Ok(Err(error)) => {
            tracing::warn!(%error, "hash running binary failed");
            None
        }
        Err(error) => {
            tracing::warn!(%error, "hash running binary task failed");
            None
        }
    }
}
