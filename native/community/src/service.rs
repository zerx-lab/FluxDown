//! 一个账号的社区功能：需要时联网并打开节点，空闲、断网或被停用时关闭。
//!
//! 没有打开共享、也没有可加速的下载时，不联网、不占端口，也不访问磁盘。

use std::io;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use async_trait::async_trait;
use fluxdown_engine::peer_source::{PeerFile, PeerQuery, PeerSource};
use fluxlink_proto::control::PolicyEnvelope;
use fluxlink_proto::revocation::PolicyError;
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, watch};
use tokio::task::{JoinHandle, spawn_blocking};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::cloud::{Config, ControlPlane, random};
use crate::downloads::{Download, Downloads};
use crate::ledger::Ledger;
use crate::library::{Books, Library};
use crate::network::{self, Network, Place};
use crate::node::touch_key;
use crate::retire;
use crate::{
    Account, Admission, Conditions, KeyRing, NamedKey, Node, NodeConfig, Resource, Status,
    Transport, UserLimits, load_or_create_key, private, stun, unix_now,
};

#[cfg(test)]
mod tests;

const FLOOR: &str = "policy.json";
/// 引擎等数据源 10 秒，留出查询的时间。
const OPEN_LIMIT: Duration = Duration::from_secs(8);
/// 最后一次使用之后，节点再保留多久。
const IDLE: Duration = Duration::from_secs(300);
/// 完成的下载等节点打开的最长时间。
const PUBLISH_LIMIT: Duration = Duration::from_secs(600);
const CONFIG_EVERY: Duration = Duration::from_secs(600);
const CONFIG_AGAIN: Duration = Duration::from_secs(60);
const NETWORK_EVERY: Duration = Duration::from_secs(30);
/// 家用路由器通常在 30 秒后回收没有流量的 UDP 映射。
const KEEPALIVE: Duration = Duration::from_secs(20);
/// 有效期少于这么多秒的策略不够完成一次撮合，等下一版。
const POLICY_LEFT: i64 = 5;
const BUSY_CHECK: Duration = Duration::from_secs(1);
const RETRY_MIN: Duration = Duration::from_secs(5);
const RETRY_MAX: Duration = Duration::from_secs(300);
/// 只为送出留下的记录再次联网的间隔，逐次加倍。
const OWED_MIN: Duration = Duration::from_secs(3600);
const OWED_MAX: Duration = Duration::from_secs(24 * 3600);
/// 被停用之后多久检查一次条件。
const HALTED: Duration = Duration::from_secs(600);
const POLICY_AGAIN: Duration = Duration::from_secs(15);
const POLICY_REFUSED: Duration = Duration::from_secs(600);
/// 等上一个节点结束超过这么久就记下来。
const LEASE_NOTICE: Duration = Duration::from_secs(10);
/// 退出时用来送出回执的时间。
const FAREWELL: Duration = Duration::from_secs(5);

pub struct Options {
    /// 本账号专用的目录；密钥、回执与索引都在里面。
    pub dir: PathBuf,
    /// 本机的各个账号共用同一份。
    pub library: Arc<Library>,
    pub app_id: u32,
    /// 内置在软件里的策略公钥。
    pub policy: NamedKey,
    pub account: Account,
    /// 用来得知公网地址的 STUN 服务；至少两个应答才能判断 NAT 是否稳定。
    pub stun: Vec<(String, u16)>,
    /// 固定使用这个本机地址，即使系统的默认路由走别处。`None` = 默认路由所在的物理网卡，
    /// 默认路由进了代理或 VPN 时不联网。
    pub bind: Option<Ipv4Addr>,
}

/// 随时可以改变的设置，立即生效。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Settings {
    /// 账号此刻可以使用别人的设备加速。
    pub accelerated: bool,
    /// 用户的共享设置。
    pub sharing: UserLimits,
    /// 不含 VPN：它由本模块判断。
    pub conditions: Conditions,
}

struct Shared {
    settings: watch::Sender<Settings>,
    node: watch::Sender<Option<Arc<Node>>>,
    /// 正在等节点打开、或等它取得有效策略的下载数。
    demand: watch::Sender<usize>,
    status: watch::Sender<Status>,
    /// 已应用的策略何时到期，Unix 秒；过期之后不能开始使用对端。
    policy: watch::Sender<i64>,
    downloads: Arc<Downloads>,
    stop: CancellationToken,
}

/// 丢弃即停止；要送出回执并撤回公告用 [`Community::shutdown`]。
pub struct Community {
    shared: Arc<Shared>,
    running: Option<JoinHandle<()>>,
}

impl Drop for Community {
    fn drop(&mut self) {
        self.shared.stop.cancel();
    }
}

impl Community {
    /// 须在 tokio 运行时内调用。
    pub fn start(
        options: Options,
        settings: Settings,
        transport: impl Transport + 'static,
    ) -> Self {
        let shared = Arc::new(Shared {
            settings: watch::Sender::new(settings),
            node: watch::Sender::new(None),
            demand: watch::Sender::new(0),
            status: watch::Sender::new(Status::Off),
            policy: watch::Sender::new(0),
            downloads: Arc::default(),
            stop: CancellationToken::new(),
        });
        let running = tokio::spawn(run(Arc::clone(&shared), options, Arc::new(transport)));
        Self {
            shared,
            running: Some(running),
        }
    }

    pub fn set(&self, settings: Settings) {
        let change = |known: &mut Settings| std::mem::replace(known, settings.clone()) != settings;
        self.shared.settings.send_if_modified(change);
    }

    /// 装配给引擎的数据源，在整个生命期内有效。须在 tokio 运行时内使用。
    #[must_use]
    pub fn source(&self) -> Arc<dyn PeerSource> {
        Arc::new(Source(Arc::clone(&self.shared)))
    }

    /// 共享的状态。
    #[must_use]
    pub fn status(&self) -> watch::Receiver<Status> {
        self.shared.status.subscribe()
    }

    /// 结束会话，撤回公告并送出回执，最多用几秒。退出登录时先调用它。
    pub async fn shutdown(mut self) {
        self.shared.stop.cancel();
        if let Some(running) = self.running.take()
            && let Err(error) = running.await
        {
            tracing::warn!(%error, "the community task failed");
        }
    }
}

impl Shared {
    /// 节点可能正在打开，或因为网络变化正在重开。索引没有建完节点就关闭的，交给下一个。
    async fn publish(&self, download: Download, path: PathBuf) {
        let mut node = self.node.subscribe();
        loop {
            let publishing = {
                let ready = node.wait_for(Option::is_some);
                match tokio::time::timeout(PUBLISH_LIMIT, ready).await {
                    Ok(Ok(node)) => (*node)
                        .as_ref()
                        .map(|node| node.publish(download.clone(), path.clone())),
                    _ => None,
                }
            };
            let Some(publishing) = publishing else {
                return;
            };
            if !matches!(publishing.await, Ok(false)) {
                return;
            }
        }
    }
}

struct Source(Arc<Shared>);

struct Demand<'a>(&'a Shared);

impl Drop for Demand<'_> {
    fn drop(&mut self) {
        self.0.demand.send_modify(|count| *count -= 1);
    }
}

#[async_trait]
impl PeerSource for Source {
    async fn open(&self, query: PeerQuery) -> Option<Arc<dyn PeerFile>> {
        let shared = &self.0;
        let wanted = {
            let settings = shared.settings.borrow();
            settings.accelerated || settings.sharing.enabled
        };
        // 不可能进入社区的下载不应当让本机联网。
        let resource = Resource::admit(&query).filter(|_| wanted)?;
        shared.downloads.begin(&query.task_id, &resource);
        shared.demand.send_modify(|count| *count += 1);
        let _demand = Demand(shared);
        let (mut node, mut policy) = (shared.node.subscribe(), shared.policy.subscribe());
        let ready = async {
            // 空闲时不获取策略，之前的多半已经过期。
            let current = |expires_at: &i64| *expires_at > unix_now() + POLICY_LEFT;
            policy.wait_for(current).await.ok()?;
            node.wait_for(Option::is_some).await.ok()?.clone()
        };
        let node = tokio::time::timeout(OPEN_LIMIT, ready).await.ok()??;
        // 等待期间已经从源站下完了。
        if !shared.downloads.is_running(&query.task_id) {
            return None;
        }
        node.source().open(query).await
    }

    fn completed(&self, query: PeerQuery, peer_bytes: u64) {
        self.0.downloads.complete(&query, peer_bytes);
    }

    fn finished(&self, task_id: &str, path: &Path) {
        let shared = Arc::clone(&self.0);
        let Some(download) = shared.downloads.take(task_id) else {
            return;
        };
        if !shared.settings.borrow().sharing.enabled {
            return;
        }
        let path = path.to_owned();
        tokio::spawn(async move {
            let mut settings = shared.settings.subscribe();
            tokio::select! {
                () = shared.stop.cancelled() => {}
                _ = settings.wait_for(|now| !now.sharing.enabled) => {}
                () = shared.publish(download, path) => {}
            }
        });
    }
}

/// 一次联网为什么结束。
enum End {
    Idle,
    /// 网络变了，立即重新开始。
    Moved,
    /// 条件不满足，过一段时间再看。
    Halted,
    /// 暂时不行，等待时间逐次加倍。
    Failed(Duration),
}

async fn run<T: Transport + 'static>(shared: Arc<Shared>, options: Options, transport: Arc<T>) {
    let mut left = rest(&options.dir).await;
    let mut backoff = RETRY_MIN;
    let books = loop {
        let (library, dir) = (Arc::clone(&options.library), options.dir.clone());
        match blocking(move || library.books(&dir)).await {
            Ok(books) => break books,
            Err(error) => tracing::warn!(%error, "the community records could not be read"),
        }
        let again = async {
            tokio::time::sleep(next(&mut backoff)).await;
            until_wanted(&shared).await;
        };
        if shared.stop.run_until_cancelled(again).await.is_none() {
            return;
        }
    };
    backoff = RETRY_MIN;
    let mut owed_pause = OWED_MIN;
    let mut owed = owes(&options.dir, &books).await.then(Instant::now);
    let mut reports = books.outbox.subscribe();
    while !shared.stop.is_cancelled() {
        if owed.is_none_or(|at| at > Instant::now()) {
            let expired = async {
                match left {
                    Some(left) => tokio::time::sleep(left).await,
                    None => std::future::pending().await,
                }
            };
            tokio::select! {
                biased;
                () = shared.stop.cancelled() => return,
                () = until_wanted(&shared) => {}
                () = tokio::time::sleep_until(owed.unwrap_or_else(Instant::now)), if owed.is_some() => {}
                // 节点关闭之后才下完的。
                Ok(()) = reports.changed() => {
                    if books.outbox.has_unsent() {
                        owed = Some(Instant::now());
                    }
                    continue;
                }
                () = expired => {
                    left = rest(&options.dir).await;
                    continue;
                }
            }
        }
        let ended = session(&shared, &options, &books, Arc::clone(&transport)).await;
        if shared.stop.is_cancelled() {
            return;
        }
        // 之前的都由刚才的节点送过。
        reports.borrow_and_update();
        if owes(&options.dir, &books).await {
            owed = Some(Instant::now() + owed_pause);
            owed_pause = (owed_pause * 2).min(OWED_MAX);
        } else {
            (owed, owed_pause) = (None, OWED_MIN);
        }
        left = rest(&options.dir).await;
        let pause = match ended {
            Ok(End::Idle) => {
                backoff = RETRY_MIN;
                continue;
            }
            Ok(End::Moved) => {
                backoff = RETRY_MIN;
                Duration::from_secs(1)
            }
            Ok(End::Halted) => HALTED,
            Ok(End::Failed(least)) => next(&mut backoff).max(least),
            Err(error) => {
                tracing::warn!(%error, "the community node could not start");
                next(&mut backoff)
            }
        };
        let rested = shared.stop.run_until_cancelled(tokio::time::sleep(pause));
        rested.await;
    }
}

async fn blocking<R: Send + 'static>(
    work: impl FnOnce() -> io::Result<R> + Send + 'static,
) -> io::Result<R> {
    spawn_blocking(work).await.map_err(io::Error::other)?
}

/// 还有没送出的回执或下载结果。
async fn owes(dir: &Path, books: &Books) -> bool {
    let dir = dir.to_owned();
    books.outbox.has_unsent()
        || spawn_blocking(move || Ledger::has_debts(&dir))
            .await
            .unwrap_or(false)
}

/// 节点没有打开时，还要多久删除它的私钥。
async fn rest(dir: &Path) -> Option<Duration> {
    let dir = dir.to_owned();
    match spawn_blocking(move || retire(&dir)).await {
        Ok(Ok(left)) => left,
        Ok(Err(error)) => {
            tracing::warn!(%error, "an unused node key was not removed");
            None
        }
        Err(_) => None,
    }
}

fn next(backoff: &mut Duration) -> Duration {
    let now = *backoff;
    *backoff = (now * 2).min(RETRY_MAX);
    now
}

async fn until_wanted(shared: &Shared) {
    let (mut settings, mut demand) = (shared.settings.subscribe(), shared.demand.subscribe());
    tokio::select! {
        _ = settings.wait_for(|now| now.sharing.enabled) => {}
        _ = demand.wait_for(|count| *count > 0) => {}
    }
}

/// 从本机已经验过签的策略得来的下限，控制面不能让它倒退。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Floor {
    sequence: u64,
    epoch: u64,
}

async fn find_place(bind: Option<Ipv4Addr>) -> Option<Place> {
    spawn_blocking(move || network::place(bind))
        .await
        .ok()
        .flatten()
}

/// 联网一次：打开节点并保持它可用，直到空闲或条件变化。
async fn session<T: Transport + 'static>(
    shared: &Shared,
    options: &Options,
    books: &Arc<Books>,
    transport: Arc<T>,
) -> io::Result<End> {
    let stopped = || Ok(End::Idle);
    let Some(place) = find_place(options.bind).await else {
        tracing::debug!("no direct network, so the community is not used");
        return Ok(End::Failed(NETWORK_EVERY));
    };
    let dir = options.dir.clone();
    let library = Arc::clone(&options.library);
    let (key, floor, usage) = blocking(move || {
        let fresh = random()?;
        let key = load_or_create_key(&dir, || fresh)?;
        let floor: Floor = match std::fs::read(dir.join(FLOOR)) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Floor::default(),
            Err(error) => return Err(error),
        };
        Ok((key, floor, library.usage()?))
    })
    .await?;

    let control = ControlPlane::new(transport, options.app_id, options.account.clone(), key);
    let control = Arc::new(control);
    let starting = async {
        let config = control.config().await;
        let network = match &config {
            Ok(config) if config.usable => Some(network::open_all(&place, &options.stun).await),
            _ => None,
        };
        (config, network)
    };
    let Some((config, network)) = shared.stop.run_until_cancelled(starting).await else {
        return stopped();
    };
    let config = match config {
        Ok(config) if config.usable => config,
        Ok(_) => return Ok(End::Halted),
        Err(failed) => return Ok(End::Failed(failed.retry_after)),
    };
    let Some(network) = network.transpose()? else {
        return Ok(End::Halted);
    };
    let Network {
        sockets,
        reach,
        keepalive,
        mappable,
    } = network;
    // 上一个节点可能还在记下断网期间的回执。
    let lease = async {
        let mut lease = pin!(Arc::clone(&books.lease).lock_owned());
        if let Ok(lease) = tokio::time::timeout(LEASE_NOTICE, &mut lease).await {
            return lease;
        }
        tracing::warn!("the previous community node has not finished yet");
        lease.await
    };
    let Some(lease) = shared.stop.run_until_cancelled(lease).await else {
        return stopped();
    };
    let keys = Arc::new(KeyRing::new(
        options.app_id,
        options.policy.clone(),
        (
            config.policy_sequence.max(floor.sequence),
            config.policy_epoch.max(floor.epoch),
        ),
    ));
    keys.set_issuers(&config.ticket_keys);
    let node = NodeConfig {
        key,
        dir: options.dir.clone(),
        keys: Arc::clone(&keys),
        sockets,
        downloads: Arc::clone(&shared.downloads),
        usage,
        books: Arc::clone(books),
        lease,
    };
    let node = Arc::new(Node::open(node, Arc::clone(&control) as _).map_err(io::Error::other)?);
    let session = Session {
        shared,
        control,
        node: Arc::clone(&node),
        keys,
        file_bytes: watch::Sender::new(config.file_bytes.clone()),
        refresh: Notify::new(),
        floor: watch::Sender::new(floor),
    };
    session.adopt(&config);
    session.apply_settings().await;
    node.set_reach(reach.clone());
    shared.node.send_replace(Some(Arc::clone(&node)));

    let mapping = async {
        let Some(local) = mappable else {
            return std::future::pending::<()>().await;
        };
        let from = place.clone();
        let mapped = spawn_blocking(move || network::map_port(&from, local)).await;
        if let Ok(Some((_mapper, external))) = mapped {
            let mut reach = reach.clone();
            // 路由器自己也在 NAT 之后时，它给的地址没有人能拨进来。
            if reach
                .endpoints
                .iter()
                .any(|known| known.ip() == external.ip())
            {
                reach.inbound = true;
                if !reach.endpoints.contains(&external) {
                    reach.endpoints.insert(0, external);
                }
                node.set_reach(reach);
            }
            return std::future::pending().await;
        }
        std::future::pending().await
    };
    let end = tokio::select! {
        () = shared.stop.cancelled() => End::Idle,
        code = session.control.halted() => {
            tracing::info!(code, "the community is not available to this account");
            End::Halted
        }
        end = session.policies() => end,
        end = session.configs() => end,
        end = session.idle() => end,
        end = watch_network(&node, options.bind, &place) => end,
        () = session.settings() => End::Idle,
        () = session.forward_status() => End::Idle,
        () = keep_mapping(&node, keepalive) => End::Idle,
        () = mapping => End::Idle,
    };
    shared.node.send_replace(None);
    shared.policy.send_replace(0);
    shared.status.send_replace(Status::Off);
    node.shutdown(FAREWELL).await;
    let reached = *session.floor.borrow();
    let dir = options.dir.clone();
    blocking(move || {
        touch_key(&dir)?;
        if reached != floor {
            private::store(&dir.join(FLOOR), &serde_json::to_vec(&reached)?)?;
        }
        Ok(())
    })
    .await?;
    Ok(end)
}

struct Session<'a, T> {
    shared: &'a Shared,
    control: Arc<ControlPlane<Arc<T>>>,
    node: Arc<Node>,
    keys: Arc<KeyRing>,
    file_bytes: watch::Sender<std::ops::RangeInclusive<u64>>,
    /// 有新的签票公钥，须重新取一份完整策略。
    refresh: Notify,
    floor: watch::Sender<Floor>,
}

impl<T: Transport> Session<'_, T> {
    fn adopt(&self, config: &Config) {
        self.node.set_operator_rules(&config.sharing);
        self.file_bytes.send_replace(config.file_bytes.clone());
        if self.keys.set_issuers(&config.ticket_keys) {
            self.refresh.notify_one();
        }
    }

    async fn apply_settings(&self) {
        let settings = self.shared.settings.borrow().clone();
        self.node.set_admission(Admission {
            accelerated: settings.accelerated,
            file_bytes: self.file_bytes.borrow().clone(),
        });
        self.node.set_conditions(Conditions {
            // 默认路由进了隧道时不会有节点。
            vpn: Some(false),
            ..settings.conditions
        });
        self.node.set_user_limits(settings.sharing);
        if !settings.sharing.enabled {
            // 关闭共享即撤回同意，不留下记录；重新打开后从新的下载开始。
            let node = Arc::clone(&self.node);
            let forgotten = spawn_blocking(move || node.forget_files()).await;
            if !matches!(forgotten, Ok(Ok(()))) {
                tracing::warn!("the shared files could not be forgotten");
            }
        }
    }

    async fn settings(&self) {
        let mut settings = self.shared.settings.subscribe();
        let mut file_bytes = self.file_bytes.subscribe();
        loop {
            self.apply_settings().await;
            tokio::select! {
                changed = settings.changed() => if changed.is_err() { return },
                changed = file_bytes.changed() => if changed.is_err() { return },
            }
        }
    }

    async fn forward_status(&self) {
        let mut status = self.node.status();
        loop {
            let now = *status.borrow_and_update();
            self.shared.status.send_replace(now);
            if status.changed().await.is_err() {
                return;
            }
        }
    }

    async fn idle(&self) -> End {
        let mut last = Instant::now();
        loop {
            tokio::time::sleep(IDLE / 10).await;
            let sharing = self.shared.settings.borrow().sharing.enabled;
            if sharing || self.node.is_busy() || *self.shared.demand.borrow() > 0 {
                last = Instant::now();
            } else if last.elapsed() >= IDLE {
                return End::Idle;
            }
        }
    }

    async fn configs(&self) -> End {
        loop {
            tokio::select! {
                () = tokio::time::sleep(CONFIG_EVERY) => {}
                () = self.keys.unknown_key() => {}
            }
            match self.control.config().await {
                Ok(config) if !config.usable => return End::Halted,
                Ok(config) => self.adopt(&config),
                Err(_) => tracing::debug!("the community rules could not be read again"),
            }
            tokio::time::sleep(CONFIG_AGAIN).await;
        }
    }

    /// 需要时持续获取并应用策略。策略每 20 秒一版，60 秒后过期。
    async fn policies(&self) -> End {
        let mut since = 0;
        let mut expires_at = 0;
        let mut backoff = RETRY_MIN;
        loop {
            // 刚打开时先取一版，撮合到的票据才不必等它。
            while since != 0 && !self.node.is_busy() {
                let mut demand = self.shared.demand.subscribe();
                let asked = demand.wait_for(|count| *count > 0);
                if tokio::time::timeout(BUSY_CHECK, asked).await.is_ok() {
                    break;
                }
            }
            if unix_now() >= expires_at {
                since = 0;
            }
            let answer = tokio::select! {
                answer = self.control.policy(since) => answer,
                () = self.refresh.notified() => {
                    since = 0;
                    continue;
                }
            };
            let envelope = match answer {
                Ok(Some(bytes)) => PolicyEnvelope::decode(&bytes).map_err(PolicyError::Proto),
                Ok(None) => {
                    if since == 0 {
                        tokio::time::sleep(RETRY_MIN).await;
                    }
                    continue;
                }
                Err(failed) => {
                    let wait = next(&mut backoff).min(POLICY_AGAIN).max(failed.retry_after);
                    tokio::time::sleep(wait).await;
                    continue;
                }
            };
            backoff = RETRY_MIN;
            let applied = envelope.and_then(|envelope| {
                let revision = envelope.revision;
                self.node.apply_policy(envelope).map(|()| revision)
            });
            match applied {
                Ok(revision) => {
                    (since, expires_at) = (revision.sequence, revision.expires_at);
                    self.shared.policy.send_replace(expires_at);
                    self.floor.send_modify(|floor| {
                        floor.sequence = floor.sequence.max(revision.sequence);
                        floor.epoch = floor.epoch.max(revision.min_policy_epoch);
                    });
                }
                Err(error) => {
                    let wait = match error {
                        PolicyError::Proto(_) | PolicyError::Unauthorized => POLICY_REFUSED,
                        // 断档时立即换成完整的一份；完整的也不行才等待。
                        _ if since != 0 => Duration::ZERO,
                        _ => POLICY_AGAIN,
                    };
                    tracing::warn!(%error, "a community policy was not applied");
                    since = 0;
                    tokio::time::sleep(wait).await;
                }
            }
        }
    }
}

/// 使用期间网络变了就重新开始：套接字绑在原来的地址上。
async fn watch_network(node: &Node, bind: Option<Ipv4Addr>, place: &Place) -> End {
    loop {
        tokio::time::sleep(NETWORK_EVERY).await;
        if node.is_busy() && find_place(bind).await.as_ref() != Some(place) {
            tracing::debug!("the network changed");
            return End::Moved;
        }
    }
}

async fn keep_mapping(
    node: &Node,
    keepalive: Option<(tokio::net::UdpSocket, std::net::SocketAddr)>,
) {
    let Some((socket, server)) = keepalive else {
        return std::future::pending().await;
    };
    loop {
        tokio::time::sleep(KEEPALIVE).await;
        // 应答由 QUIC 端点收走并忽略。
        if node.is_busy()
            && let Err(error) = socket.send_to(&stun::keepalive(), server).await
        {
            tracing::trace!(%error, "the NAT mapping was not refreshed");
        }
    }
}
