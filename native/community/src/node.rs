//! 本机节点：为引擎查找同一个文件，撮合并连上持有它的设备。

use std::io;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime};

use async_trait::async_trait;
use ed25519_dalek::SigningKey;
use fluxdown_engine::peer_source::{PeerFile, PeerQuery, PeerSource};
use fluxlink_path::native::{NativeEndpoint, NativeError, NativeSession, SessionGuards};
use fluxlink_path::rpk::Identity;
use fluxlink_path::{
    CongestionControl, ObservabilitySink, PeerConnConfig, RateCap, SessionEvents, YieldingConfig,
};
use fluxlink_proto::control::{
    ObservabilityEvent, ObservabilityEventKind, PolicyEnvelope, TransferReceipt,
};
use fluxlink_proto::nat::{Candidate, CandidateKind};
use fluxlink_proto::revocation::PolicyError;
use fluxlink_proto::ticket::{ContentBinding, PeerId, SignedTicket};
use fluxlink_sock::DefaultNetworkPolicy;
use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use tokio::sync::{OwnedMutexGuard, watch};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::crew::Crew;
use crate::downloads::{Download, Downloads};
use crate::keys::KeyRing;
use crate::ledger;
use crate::ledger::{Claim, Ledger};
use crate::library::Books;
use crate::limits::Status;
use crate::limits::{Conditions, Limits, Usage, UserLimits};
use crate::remote::{Local, RemoteFile};
use crate::reports::{Connection, Nat, Route, Stage};
use crate::resource::Resource;
use crate::share::{self, Sharing, Using};
use crate::shelf::Shelf;
use crate::{Cause, Control, MatchRequest, Matched, Offer, Reach, private};

const KEY: &str = "node.key";
/// 账号多久没有在本机使用，就不再保留它的记录。
const UNUSED: Duration = Duration::from_secs(30 * 24 * 3600);
/// 一个下载同时使用的对端数。每个对端占引擎的一条通道。
const TARGET_PEERS: usize = 8;
/// 还缺对端时，多久看一次有没有空出来的位置。
const REFILL: Duration = Duration::from_secs(5);
/// 没有找到或没有连上时再撮合的间隔，逐次加倍（FLH-LIMIT-08）。
const REMATCH_MIN: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 30 });
const REMATCH_MAX: Duration = Duration::from_secs(300);
/// 等本机应用到票据要求的策略版本。
const POLICY_LIMIT: Duration = Duration::from_secs(5);
const POLICY_EPOCH_FLOOR: u64 = 0;

#[derive(Debug, thiserror::Error)]
pub enum NodeError {
    #[error("the node has no usable socket")]
    NoSocket,
    #[error("receipts could not be opened: {0}")]
    Ledger(#[from] io::Error),
    #[error("the node could not start: {0}")]
    Endpoint(#[from] NativeError),
    #[error("the node key is unusable")]
    Key,
}

/// 打开节点所需的一切。目录与密钥属于一个账号，换账号须另开一个节点。
pub struct NodeConfig {
    /// 节点私钥的 32 字节种子。
    pub key: [u8; 32],
    /// 本账号的回执与临时文件。
    pub dir: PathBuf,
    pub keys: Arc<KeyRing>,
    /// 公告里的地址须由这些套接字测得，至多各取一个 IPv4 与 IPv6。
    pub sockets: Vec<UdpSocket>,
    pub downloads: Arc<Downloads>,
    pub(crate) usage: Arc<Usage>,
    pub(crate) books: Arc<Books>,
    /// 取自 `books.lease`。
    pub(crate) lease: OwnedMutexGuard<()>,
}

/// 哪些下载可以使用社区。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Admission {
    /// 账号此刻可以使用别人的设备加速。
    pub accelerated: bool,
    /// 控制面收录的文件长度。
    pub file_bytes: RangeInclusive<u64>,
}

impl Default for Admission {
    fn default() -> Self {
        Self {
            accelerated: true,
            file_bytes: 0..=u64::MAX,
        }
    }
}

pub(crate) struct Inner {
    keys: Arc<KeyRing>,
    admission: Mutex<Admission>,
    pub(crate) sequence: watch::Sender<u64>,
    pub(crate) v4: Option<NativeEndpoint>,
    pub(crate) v6: Option<NativeEndpoint>,
    pub(crate) ledger: Arc<Ledger>,
    books: Arc<Books>,
    pub(crate) control: Arc<dyn Control>,
    pub(crate) sharing: Sharing,
    pub(crate) downloads: Arc<Downloads>,
    scratch: PathBuf,
    pub(crate) stop: CancellationToken,
    /// 撮合与全部会话；它们结束之前账本不能停。
    pub(crate) tasks: TaskTracker,
    /// 最后一个任务结束时才放开。
    _lease: OwnedMutexGuard<()>,
}

impl Inner {
    pub(crate) fn admission(&self) -> Admission {
        let admission = self.admission.lock();
        admission.unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// 做完控制面要求的事，下次请求才会成功。
    pub(crate) fn resolve(&self, cause: &Cause) {
        match cause {
            Cause::NotAnnounced => self.sharing.stale.notify_one(),
            Cause::Overdue(debts) => self.ledger.answer_for(debts),
            Cause::Other => {}
        }
    }
}

/// 把库产生的回执存进账本。
struct Receipts(Arc<Ledger>);

impl ObservabilitySink for Receipts {
    fn emit(&self, event: &ObservabilityEvent) {
        if let (ObservabilityEventKind::SessionRenewed { expires_at, .. }, Some(trace)) =
            (&event.kind, event.audit_trace_id)
        {
            self.0.renewed(trace, *expires_at);
        }
    }

    fn emit_receipt(&self, receipt: &TransferReceipt) {
        self.0.settle(receipt.clone());
    }
}

/// 丢弃即结束全部会话，回执留在磁盘上；要送出它们用 [`Node::shutdown`]。
pub struct Node {
    pub(crate) inner: Arc<Inner>,
    delivery: Mutex<Option<JoinHandle<()>>>,
}

impl Drop for Node {
    fn drop(&mut self) {
        self.close();
    }
}

impl Node {
    /// 须在 tokio 运行时内调用。会读写 `dir`。
    pub fn open(config: NodeConfig, control: Arc<dyn Control>) -> Result<Self, NodeError> {
        private::create_dir(&config.dir)?;
        // 校验用的临时索引只可能是上次异常退出留下的。
        let scratch = config.dir.join("scratch");
        match std::fs::remove_dir_all(&scratch) {
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error.into()),
            _ => {}
        }
        let ledger = Ledger::open(&config.dir, SigningKey::from_bytes(&config.key))?;
        let ledger = Arc::new(ledger);
        let events = Arc::new(SessionEvents::new(Arc::new(Receipts(Arc::clone(&ledger)))));
        events.restore_claims(ledger.spent());
        let cap = RateCap::default();
        let limits = Limits::new(config.usage, cap.clone());
        let sharing = Sharing::new(limits, Shelf::open(&config.dir)?);
        let (mut v4, mut v6) = (None, None);
        for socket in config.sockets {
            let slot = if socket.local_addr()?.is_ipv6() {
                &mut v6
            } else {
                &mut v4
            };
            let identity = Identity::from_seed(config.key).map_err(|_| NodeError::Key)?;
            *slot = Some(NativeEndpoint::from_udp(
                socket,
                identity,
                SessionGuards {
                    network: Arc::new(DefaultNetworkPolicy),
                    policy: Arc::clone(&config.keys) as _,
                    authorizer: Arc::clone(&config.keys) as _,
                    min_policy_epoch: POLICY_EPOCH_FLOOR,
                    events: Some(Arc::clone(&events)),
                },
                PeerConnConfig {
                    // 作为下载方只发请求，因此让路不影响下载速度。
                    congestion: CongestionControl::Yielding(YieldingConfig {
                        rate_cap: cap.clone(),
                        ..YieldingConfig::default()
                    }),
                    ..PeerConnConfig::default()
                },
            )?);
        }
        if v4.is_none() && v6.is_none() {
            return Err(NodeError::NoSocket);
        }
        config.books.use_keys(&config.keys);
        let (stop, tasks) = (CancellationToken::new(), TaskTracker::new());
        let inner = Arc::new(Inner {
            keys: config.keys,
            admission: Mutex::default(),
            sequence: watch::Sender::new(0),
            v4,
            v6,
            ledger,
            books: config.books,
            control,
            sharing,
            downloads: config.downloads,
            scratch,
            stop,
            tasks,
            _lease: config.lease,
        });
        let delivery = tokio::spawn(deliver(Arc::clone(&inner)));
        let sharing = share::run(Arc::clone(&inner));
        let stop = inner.stop.clone();
        inner.tasks.spawn(async move {
            let _stopped = stop.run_until_cancelled(sharing).await;
        });
        Ok(Self {
            inner,
            delivery: Mutex::new(Some(delivery)),
        })
    }

    /// 用户的共享设置，立即生效。
    pub fn set_user_limits(&self, limits: UserLimits) {
        if !limits.enabled {
            self.inner.sharing.abandon();
        }
        self.revise(|known| known.set_user(limits));
    }

    /// `/config` 的 `sharing`。取得它之前不上传。
    pub fn set_operator_rules(&self, sharing: &serde_json::Value) {
        self.revise(|known| known.set_operator(sharing));
    }

    /// 公告里的限额或文件保留期变化时立即更新。
    fn revise(&self, change: impl FnOnce(&Limits)) {
        let own = &self.inner.sharing;
        let before = (own.limits.offer(), own.limits.retention_secs());
        change(&own.limits);
        let after = (own.limits.offer(), own.limits.retention_secs());
        if before.1 != after.1 {
            own.shelf.invalidate();
        }
        if before != after {
            own.stale.notify_one();
        }
    }

    pub fn set_conditions(&self, conditions: Conditions) {
        self.inner.sharing.limits.set_conditions(conditions);
    }

    pub fn set_admission(&self, admission: Admission) {
        let known = self.inner.admission.lock();
        *known.unwrap_or_else(PoisonError::into_inner) = admission;
    }

    /// 有下载正在使用对端，或正在共享。为 `false` 时不必获取策略。
    #[must_use]
    pub fn is_busy(&self) -> bool {
        self.inner.sharing.is_busy()
    }

    /// 其他设备怎样连到打开节点时给出的套接字。没有地址时不公告。
    pub fn set_reach(&self, reach: Reach) {
        let own = &self.inner.sharing.reach;
        own.send_if_modified(|known| std::mem::replace(known, reach.clone()) != reach);
    }

    /// 共享的状态。
    #[must_use]
    pub fn status(&self) -> watch::Receiver<Status> {
        self.inner.sharing.limits.subscribe()
    }

    /// 在后台共享一个完成的下载。结果为 `false` 时，节点先关闭了，须交给下一个。
    pub(crate) fn publish(&self, download: Download, path: PathBuf) -> JoinHandle<bool> {
        publish(&self.inner, download, path)
    }

    /// 停止共享全部文件并删除它们的记录。会读写磁盘。
    pub fn forget_files(&self) -> io::Result<()> {
        let own = &self.inner.sharing;
        own.abandon();
        own.shelf.clear()?;
        own.stale.notify_one();
        Ok(())
    }

    #[must_use]
    pub fn id(&self) -> PeerId {
        self.inner.ledger.local()
    }

    /// 应用一版签名策略。被吊销的内容与对端立即停用。
    pub fn apply_policy(&self, envelope: PolicyEnvelope) -> Result<(), PolicyError> {
        let sequence = envelope.revision.sequence;
        self.inner.keys.apply(&envelope)?;
        self.inner
            .sequence
            .send_if_modified(|now| std::mem::replace(now, sequence.max(*now)) < sequence);
        Ok(())
    }

    /// 装配给引擎的数据源。
    #[must_use]
    pub fn source(&self) -> Arc<dyn PeerSource> {
        Arc::new(Source(Arc::clone(&self.inner)))
    }

    /// 结束全部会话，再送出它们的回执。退出登录时先调用它，令牌失效之后就送不出去了。
    /// 超过 `limit` 时没有送出的留在磁盘上，下次打开时继续。
    pub async fn shutdown(&self, limit: Duration) {
        self.close();
        let finish = async {
            let delivery = self
                .delivery
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            let control = self.inner.control.as_ref();
            let delivered = async {
                if let Some(delivery) = delivery
                    && let Err(error) = delivery.await
                {
                    tracing::warn!(%error, "the receipt task failed");
                }
            };
            // 不等会话结束：它们可能用完全部时间。撤回失败时公告自行到期。
            let withdrawn = async {
                let exposed = self.inner.sharing.exposed.load(Ordering::Relaxed);
                if exposed && control.withdraw().await.is_err() {
                    tracing::debug!("the announcement was not withdrawn");
                }
            };
            tokio::join!(delivered, withdrawn);
            self.inner.ledger.submit(control).await?;
            self.inner.books.outbox.submit(control).await
        };
        if tokio::time::timeout(limit, finish).await != Ok(Ok(())) {
            tracing::debug!("some receipts are left for the next start");
        }
        // 送到的从磁盘上删去，下次启动才不会再为它们联网。
        if let Err(error) = self.inner.ledger.save().await {
            tracing::warn!(%error, "the answered receipts were not removed");
        }
        self.inner.books.outbox.save().await;
        save_usage(Arc::clone(&self.inner)).await;
    }

    fn close(&self) {
        self.inner.stop.cancel();
        self.inner.tasks.close();
    }
}

/// 送出回执，直到节点关闭。会话全部结束之后还要存一次盘，因此比它们都活得久。
async fn deliver(inner: Arc<Inner>) {
    tokio::select! {
        () = Arc::clone(&inner.ledger).run(Arc::clone(&inner.control)) => {}
        () = Arc::clone(&inner.books.outbox).run(Arc::clone(&inner.control)) => {}
        () = async {
            inner.stop.cancelled().await;
            inner.tasks.wait().await;
        } => {}
    }
    if let Err(error) = inner.ledger.save().await {
        tracing::warn!(%error, "receipts were not saved on shutdown");
    }
    inner.books.outbox.save().await;
    save_usage(inner).await;
}

async fn save_usage(inner: Arc<Inner>) {
    let saved = tokio::task::spawn_blocking(move || inner.sharing.limits.save()).await;
    if !matches!(saved, Ok(Ok(()))) {
        tracing::warn!("the uploaded amount was not saved on shutdown");
    }
}

/// 在后台为一个完成的下载建立索引并公告；没有打开共享时什么也不做。
fn publish(inner: &Arc<Inner>, download: Download, path: PathBuf) -> JoinHandle<bool> {
    let publish = share::publish(Arc::clone(inner), download, path);
    let stop = inner.stop.clone();
    inner
        .tasks
        .spawn(async move { stop.run_until_cancelled(publish).await.is_some() })
}

struct Source(Arc<Inner>);

#[async_trait]
impl PeerSource for Source {
    async fn open(&self, query: PeerQuery) -> Option<Arc<dyn PeerFile>> {
        let inner = &self.0;
        if inner.stop.is_cancelled() {
            return None;
        }
        let resource = Resource::admit(&query)?;
        inner.downloads.begin(&query.task_id, &resource);
        let total = resource.total_bytes();
        let admission = inner.admission();
        if !admission.file_bytes.contains(&total) {
            return None;
        }
        // 不能加速时不查询，但完成之后仍可以共享。
        if !admission.accelerated {
            return None;
        }
        let binding = inner.control.lookup(&resource).await.ok()??;
        if !inner.downloads.recognise(&query.task_id, binding)
            || binding.content_id.total_bytes != total
            || inner.books.rejected.contains(&binding)
        {
            return None;
        }
        let stop = inner.stop.child_token();
        let file = Arc::new(RemoteFile::open(
            binding,
            inner.keys.latest()?,
            Arc::clone(&inner.control),
            Local {
                scratch: inner.scratch.clone(),
                books: Arc::clone(&inner.books),
                task_id: query.task_id,
                downloads: Arc::clone(&inner.downloads),
            },
            inner.tasks.clone(),
            stop.clone(),
        )?);
        let recruit = recruit(Arc::clone(inner), Arc::downgrade(&file), stop, binding);
        inner.tasks.spawn(recruit);
        Some(file)
    }

    fn completed(&self, query: PeerQuery, peer_bytes: u64) {
        self.0.downloads.complete(&query, peer_bytes);
    }

    fn finished(&self, task_id: &str, path: &Path) {
        if let Some(download) = self.0.downloads.take(task_id) {
            publish(&self.0, download, path.to_owned());
        }
    }
}

/// 让文件保持有足够的对端，直到它不再被使用。没有连上或离开的对端过一段时间会再试。
///
/// 撮合请求一旦发出，服务端就可能签出票据，因此取得与存盘不随文件取消，只有等待和连接会。
async fn recruit(
    inner: Arc<Inner>,
    file: Weak<RemoteFile>,
    stop: CancellationToken,
    binding: ContentBinding,
) {
    let mut crew = Crew::default();
    let mut backoff = REMATCH_MIN;
    let _using = Using::new(&inner);
    // 控制面只为公告过的节点撮合。
    let mut announced = inner.sharing.announced.subscribe();
    let ready = announced.wait_for(Option::is_some);
    if !matches!(stop.run_until_cancelled(ready).await, Some(Ok(_))) {
        return;
    }
    let pause = |time| stop.run_until_cancelled(tokio::time::sleep(time));
    while let Some(missing) = file
        .upgrade()
        .map(|file| TARGET_PEERS.saturating_sub(file.lanes()))
    {
        if missing == 0 {
            if pause(REFILL).await.is_none() {
                return;
            }
            continue;
        }
        let asked = tokio::time::Instant::now();
        let request = MatchRequest {
            binding,
            limit: missing,
            exclude: crew.excluded(asked),
        };
        let matched = match inner.control.matching(request).await {
            Ok(matched) => matched,
            Err(failed) => {
                inner.resolve(&failed.cause);
                Matched {
                    retry_after: failed.retry_after,
                    ..Matched::default()
                }
            }
        };
        let leads = accept(&inner, binding, matched.offers);
        for lead in &leads {
            crew.offered(responder(&lead.claim), asked);
        }
        let joined = match inner.ledger.save().await {
            Ok(()) => {
                let connecting = connect(&inner, &file, leads, matched.policy, &mut crew);
                stop.run_until_cancelled(connecting).await
            }
            Err(error) => {
                tracing::warn!(%error, "tickets were not saved, so they are not used");
                Some(false)
            }
        };
        let Some(joined) = joined else { return };

        let rest = REFILL.max(matched.retry_after);
        if pause(rest).await.is_none() {
            return;
        }
        // 连上却没有送来数据的对端同样算没有找到。
        let useful = file.upgrade().is_some_and(|file| file.took_delivery());
        if joined && useful {
            backoff = REMATCH_MIN;
            continue;
        }
        let waiting = async {
            tokio::select! {
                () = tokio::time::sleep(backoff.saturating_sub(rest)) => false,
                () = crew.vacancy() => true,
            }
        };
        backoff = match stop.run_until_cancelled(waiting).await {
            // 用着的对端离开了，不等完剩下的间隔。
            Some(true) => REMATCH_MIN,
            Some(false) => (backoff * 2).min(REMATCH_MAX),
            None => return,
        };
    }
}

fn responder(claim: &Claim) -> PeerId {
    claim.ticket().payload.responder_pk
}

/// 一个可以去连接的对端；`endpoints` 为空时只需交代它的票据。
struct Lead {
    claim: Claim,
    endpoints: Vec<SocketAddr>,
    nat: Option<Nat>,
}

/// 把收到的票据全部记账，不能用的也要交代。
fn accept(inner: &Inner, binding: ContentBinding, offers: Vec<Offer>) -> Vec<Lead> {
    let claims = offers.into_iter().filter_map(|offer| {
        // 只做直连：带中继的票据表示双方不能直接连上。
        let usable = !offer.relayed && offer.ticket.payload.binding == Some(binding);
        let endpoints = if usable { offer.endpoints } else { Vec::new() };
        let used = !endpoints.is_empty();
        Some(Lead {
            claim: inner.ledger.owe(offer.ticket, used)?,
            endpoints,
            nat: offer.nat,
        })
    });
    claims.collect()
}

/// 逐个连接。返回是否每个对端都连上了；没有对端时为 `false`。
async fn connect(
    inner: &Inner,
    file: &Weak<RemoteFile>,
    leads: Vec<Lead>,
    policy: u64,
    crew: &mut Crew,
) -> bool {
    if leads.is_empty() {
        return false;
    }
    if !policy_applied(inner, policy).await {
        return false;
    }
    let mut dials: FuturesUnordered<_> = leads.into_iter().map(|lead| dial(inner, lead)).collect();
    let mut all = true;
    while let Some(dialled) = dials.next().await {
        let Some((session, claim, connection)) = dialled else {
            all = false;
            continue;
        };
        let Some(file) = file.upgrade() else {
            return false;
        };
        let peer = responder(&claim);
        crew.joined(peer, file.join(session, claim, connection));
    }
    all
}

/// 等本机应用到票据要求的策略版本。
pub(crate) async fn policy_applied(inner: &Inner, policy: u64) -> bool {
    let mut sequence = inner.sequence.subscribe();
    let applied = sequence.wait_for(|now| *now >= policy);
    let applied = matches!(tokio::time::timeout(POLICY_LIMIT, applied).await, Ok(Ok(_)));
    if !applied {
        tracing::debug!("the local policy is behind the tickets");
    }
    applied
}

/// 没有连上时 `claim` 的丢弃写明结果。
async fn dial(inner: &Inner, lead: Lead) -> Option<(NativeSession, Claim, Connection)> {
    let Lead {
        mut claim,
        endpoints,
        nat,
    } = lead;
    if endpoints.is_empty() {
        return None;
    }
    let ticket = claim.ticket().clone();
    claim.unreachable();
    let started = Instant::now();
    let raced = race(inner, &ticket, ticket.payload.responder_pk, endpoints).await;
    let connection = Connection {
        ticket: ticket.payload.ticket_id,
        trace: ticket.payload.audit_trace_id,
        result: raced
            .as_ref()
            .map(|(_, route)| *route)
            .map_err(|stage| *stage),
        closed: None,
        nat: inner.sharing.reach.borrow().nat(),
        peer_nat: nat,
        took: started.elapsed(),
    };
    match raced {
        Ok((session, _)) => {
            claim.connected();
            Some((session, claim, connection))
        }
        Err(_) => {
            inner.books.outbox.connection(connection);
            None
        }
    }
}

/// 与对端同时打洞，IPv4 与 IPv6 先成功的胜出。都没有连上时给出走得最远的一步。
pub(crate) async fn race(
    inner: &Inner,
    ticket: &SignedTicket,
    remote: PeerId,
    endpoints: Vec<SocketAddr>,
) -> Result<(NativeSession, Route), Stage> {
    let (mut v6, mut v4): (Vec<_>, Vec<_>) = endpoints
        .into_iter()
        .map(candidate)
        .partition(|candidate| candidate.addr.is_ipv6());
    if inner.v6.is_none() {
        v6.clear();
    }
    if inner.v4.is_none() {
        v4.clear();
    }
    share_budget(&mut v6, &mut v4, usize::from(ticket.payload.punch_budget));
    let is_local = |candidate: &Candidate| match candidate.addr.ip() {
        IpAddr::V4(ip) => ip.is_private() || ip.is_loopback(),
        IpAddr::V6(_) => false,
    };
    let v4_route = if v4.iter().all(is_local) {
        Route::Lan
    } else {
        Route::V4
    };
    let mut races: FuturesUnordered<_> = [(&inner.v6, &v6, Route::V6), (&inner.v4, &v4, v4_route)]
        .into_iter()
        .filter_map(|(endpoint, addresses, route)| Some((endpoint.as_ref()?, addresses, route)))
        .filter(|(_, addresses, _)| !addresses.is_empty())
        .map(|(endpoint, addresses, route)| async move {
            let raced = endpoint.punch(remote, ticket.clone(), addresses).await;
            raced.map(|session| (session, route))
        })
        .collect();
    let mut reached = Stage::Punch;
    while let Some(raced) = races.next().await {
        match raced {
            Ok(joined) => return Ok(joined),
            Err(error) => {
                tracing::debug!(%error, "a peer could not be reached");
                reached = reached.max(Stage::of(&error));
            }
        }
    }
    Err(reached)
}

/// 两个端点各自按票据的全部打洞次数计数，因此由这里保证合计不超出。各留优先的地址。
fn share_budget(v6: &mut Vec<Candidate>, v4: &mut Vec<Candidate>, budget: usize) {
    for addresses in [&mut *v6, &mut *v4] {
        addresses.sort_by_key(|candidate| std::cmp::Reverse(candidate.priority));
    }
    let reserved = v4.len().min(budget / 2);
    v6.truncate(budget - reserved);
    v4.truncate(budget - v6.len());
}

/// 局域网最快，优先尝试；其次是不经 NAT 的 IPv6。
fn candidate(addr: SocketAddr) -> Candidate {
    let local = match addr.ip() {
        IpAddr::V4(ip) => ip.is_private() || ip.is_loopback(),
        IpAddr::V6(ip) => ip.is_unique_local(),
    };
    let (kind, priority) = if local {
        (CandidateKind::Host, 126)
    } else if addr.is_ipv6() {
        (CandidateKind::StaticEndpoint, 110)
    } else {
        (CandidateKind::ServerReflexive, 100)
    };
    Candidate {
        kind,
        addr,
        local_source_v6: None,
        priority,
        verified_reachable: false,
    }
}

/// 节点闲置满 7 天后删除它的私钥与票据：控制面已不再接受它们的回执。再次使用时生成新的。
///
/// 返回还要等多久；没有私钥时为 `None`。目录不得正由 [`Node`] 使用。
pub fn retire(dir: &Path) -> io::Result<Option<Duration>> {
    let key = dir.join(KEY);
    let receipts = dir.join(ledger::FILE);
    let modified = |path: &Path| match std::fs::metadata(path) {
        Ok(found) => found.modified().map(Some),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    };
    let Some(used) = modified(&key)? else {
        return Ok(None);
    };
    let used = modified(&receipts)?.map_or(used, |saved| saved.max(used));
    // 时钟倒退时按刚用过处理。
    let idle = used.elapsed().unwrap_or_default();
    if let Some(left) = ledger::KEEP
        .checked_sub(idle)
        .filter(|left| !left.is_zero())
    {
        return Ok(Some(left));
    }
    private::remove_if_exists(&receipts)?;
    private::remove_if_exists(&key)?;
    Ok(None)
}

/// 账号的目录 30 天没有动过时整个删除。目录不得正由 [`Node`] 使用。
pub fn expire(dir: &Path) -> io::Result<()> {
    let mut used = std::fs::metadata(dir)?.modified()?;
    for entry in std::fs::read_dir(dir)? {
        used = used.max(entry?.metadata()?.modified()?);
    }
    // 时钟倒退时按刚用过处理。
    if used.elapsed().unwrap_or_default() >= UNUSED {
        std::fs::remove_dir_all(dir)?;
    }
    Ok(())
}

/// 记下节点用到此刻，[`retire`] 由此起算。
pub(crate) fn touch_key(dir: &Path) -> io::Result<()> {
    let key = std::fs::OpenOptions::new()
        .write(true)
        .open(dir.join(KEY))?;
    key.set_modified(SystemTime::now())
}

/// 账号的节点密钥，没有时生成。仅当前用户可读。
pub fn load_or_create_key(dir: &Path, fresh: impl FnOnce() -> [u8; 32]) -> io::Result<[u8; 32]> {
    private::create_dir(dir)?;
    let path = dir.join(KEY);
    match std::fs::read(&path) {
        Ok(bytes) => <[u8; 32]>::try_from(bytes)
            .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "damaged node key")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let key = fresh();
            private::store(&path, &key)?;
            Ok(key)
        }
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests;
