//! 一个可以从其他设备读取的文件。
//!
//! 每个会话由一个任务独占：`Exchange` 借用会话，读取与「已写入」的确认都经通道往来。
//! 同一会话一次只取一段，库的回执据此判断对端有没有应答；并行度来自多个会话。

use std::collections::VecDeque;
use std::fs::{File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::pin::pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use bytes::Bytes;
use fluxdown_engine::peer_source::{PeerBlock, PeerFile, PeerReadError};
use fluxlink_path::PolicyDecision;
use fluxlink_path::community::{CommunityGuard, CommunityWatch};
use fluxlink_path::native::{NativeSession, SessionEnd};
use fluxlink_proto::AppErrorCode;
use fluxlink_proto::control::{ContentId, SessionCloseReason};
use fluxlink_proto::ticket::{ContentBinding, PeerId};
use fluxlink_xfer::range::{CHUNK_GROUP_SIZE_BYTES, MAX_RANGE_GROUPS};
use fluxlink_xfer::stream::{PeerRange, StreamError};
use fluxlink_xfer::swarm::Exchange;
use fluxlink_xfer::{FileSeed, RangeRequest, XferError};
use futures_util::StreamExt;
use futures_util::stream::FuturesUnordered;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::{CancellationToken, DropGuard};
use tokio_util::task::TaskTracker;

use crate::downloads::Downloads;
use crate::ledger::Claim;
use crate::library::Books;
use crate::reports::{Closed, Connection};
use crate::{Control, Renewal, unix_now};

#[cfg(test)]
mod tests;

/// 票据到期前多久续签。票据至多 5 分钟，留足一次重试。
const RENEW_AHEAD: Duration = Duration::from_secs(30);
/// 续签失败后再试的间隔。
const RENEW_RETRY: Duration = Duration::from_secs(5);
/// 一次读取的时限，超过就不再使用这个对端。直接断网的对端不会发关闭消息，库的时限是 30 秒，
/// 下载尾段等不起。须短于引擎的 10 秒：由引擎取消时看不出是对端的问题，它会再被选中。
const READ_LIMIT: Duration = Duration::from_secs(8);
/// 整个文件核对无误但策略已过期时，等新策略到达的时限。
const POLICY_WAIT: Duration = Duration::from_secs(5);
const POLICY_CHECK: Duration = Duration::from_millis(200);
/// 保存已传字节数的间隔，崩溃后补签时填写。
pub(crate) const CHECKPOINT: Duration = Duration::from_secs(10);
/// 文件用完后，等在途写入确认的时限。
/// 须明显短于退出时送出回执的时限。
const SETTLE_LIMIT: Duration = Duration::from_secs(2);
/// 索引超过此大小时放在磁盘上（`FileSeed::open` 的内存上限）。每个 16 KiB 块组占 64 字节。
const MAX_MEMORY_INDEX: u64 = 16 * 1024 * 1024;
const INDEX_BYTES_PER_GROUP: u64 = 64;

struct Delivered {
    data: Bytes,
    written: oneshot::Sender<()>,
}

struct Job {
    request: RangeRequest,
    reply: oneshot::Sender<Result<Delivered, String>>,
}

/// 一个会话怎样结束的。
pub(crate) struct Departure {
    pub(crate) peer: PeerId,
    /// 送来过数据。
    pub(crate) delivered: bool,
    pub(crate) lasted: Duration,
    pub(crate) at: Instant,
}

/// 会话池。`idle` 里的会话此刻可以接一个请求；`live` 含正在读取的。
#[derive(Default)]
struct Pool {
    /// 先空闲的先用，慢的对端不会总被选中。
    idle: VecDeque<mpsc::Sender<Job>>,
    live: usize,
}

/// 一个文件在本机要用到的。
#[derive(Clone)]
pub(crate) struct Local {
    pub(crate) scratch: PathBuf,
    pub(crate) books: Arc<Books>,
    pub(crate) task_id: String,
    pub(crate) downloads: Arc<Downloads>,
}

impl Local {
    /// 存下整个文件核对的结果，等待上报。会写磁盘。
    fn conclude(&self, used: &ContentBinding, root: Option<[u8; 32]>, peer_bytes: u64) {
        let downloads = &self.downloads;
        if let Some(outcome) = downloads.outcome(&self.task_id, used, root, peer_bytes) {
            self.books.outbox.download(outcome);
            // 节点可能已经关闭，不会再有别人存盘。
            if let Err(error) = self.books.outbox.write() {
                tracing::warn!(%error, "a download report was not saved");
            }
        }
    }
}

struct Shared {
    binding: ContentBinding,
    guard: Arc<CommunityGuard>,
    watch: CommunityWatch,
    pool: Mutex<Pool>,
    local: Local,
    /// 上次询问之后有对端送来过数据。
    delivered: AtomicBool,
    /// 整个文件已经核对无误，之后的结束是正常完成。
    complete: AtomicBool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Standing {
    Allowed,
    Revoked,
    /// 本机没有有效的策略，判断不了。
    Unknown,
}

impl Shared {
    fn pool(&self) -> MutexGuard<'_, Pool> {
        self.pool.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `watch` 记得期间的吊销，但策略中断一次之后不再放行；那时以最新的策略为准。
    fn standing(&self) -> Standing {
        let standing = |decision| match decision {
            PolicyDecision::Allow => Standing::Allowed,
            PolicyDecision::Deny {
                code: AppErrorCode::ContentRevoked | AppErrorCode::MappingRevoked,
                ..
            } => Standing::Revoked,
            PolicyDecision::Deny { .. } => Standing::Unknown,
        };
        let latest = self.local.books.latest_guard();
        let known = [
            standing(self.watch.check_binding(&self.binding)),
            standing(self.guard.check_binding(&self.binding)),
            // 节点重开之后，新的吊销只到达新节点。
            latest.map_or(Standing::Unknown, |guard| {
                standing(guard.check_binding(&self.binding))
            }),
        ];
        if known.contains(&Standing::Revoked) {
            Standing::Revoked
        } else if known.contains(&Standing::Allowed) {
            Standing::Allowed
        } else {
            Standing::Unknown
        }
    }

    async fn known_standing(&self) -> Standing {
        loop {
            match self.standing() {
                Standing::Unknown => tokio::time::sleep(POLICY_CHECK).await,
                known => return known,
            }
        }
    }
}

/// 丢弃即结束全部会话，并交出各自的回执。
pub(crate) struct RemoteFile {
    shared: Arc<Shared>,
    control: Arc<dyn Control>,
    tasks: TaskTracker,
    stop: CancellationToken,
    _stop_on_drop: DropGuard,
}

impl RemoteFile {
    /// 策略不允许 `binding` 时为 `None`。会话在 `tasks` 里运行，`stop` 在文件不再被使用时
    /// 取消，提前取消也结束全部会话；`local.scratch` 存放大文件校验用的临时索引。
    pub(crate) fn open(
        binding: ContentBinding,
        guard: Arc<CommunityGuard>,
        control: Arc<dyn Control>,
        local: Local,
        tasks: TaskTracker,
        stop: CancellationToken,
    ) -> Option<Self> {
        let watch = guard.watch(binding).ok()?;
        Some(Self {
            shared: Arc::new(Shared {
                binding,
                guard,
                watch,
                pool: Mutex::default(),
                local,
                delivered: AtomicBool::new(false),
                complete: AtomicBool::new(false),
            }),
            control,
            tasks,
            _stop_on_drop: stop.clone().drop_guard(),
            stop,
        })
    }

    /// 上次调用之后有没有对端送来数据。
    pub(crate) fn took_delivery(&self) -> bool {
        self.shared.delivered.swap(false, Ordering::Relaxed)
    }

    /// 加入一个已建成的会话。会话须属于本文件，否则立即结束。
    pub(crate) fn join(
        &self,
        session: NativeSession,
        claim: Claim,
        mut connection: Connection,
    ) -> JoinHandle<Departure> {
        let shared = Arc::clone(&self.shared);
        let control = Arc::clone(&self.control);
        let stop = self.stop.clone();
        let (ledger, trace) = claim.record();
        let (peer, joined) = (claim.ticket().payload.responder_pk, Instant::now());
        self.tasks.spawn(async move {
            let renewed = |until| ledger.renewed(trace, until);
            let delivered = tokio::select! {
                delivered = transfer(&shared, &session, claim, &stop) => delivered,
                () = keep_renewed(&session, control.as_ref(), renewed) => false,
            };
            connection.closed = Some(Closed::of(&session));
            shared.local.books.outbox.connection(connection);
            Departure {
                peer,
                delivered,
                lasted: joined.elapsed(),
                at: Instant::now(),
            }
        })
    }
}

#[async_trait]
impl PeerFile for RemoteFile {
    fn block_bytes(&self) -> u64 {
        CHUNK_GROUP_SIZE_BYTES
    }

    fn content(&self) -> [u8; 32] {
        self.shared.binding.content_id.blake3_root_hash
    }

    fn is_closed(&self) -> bool {
        self.stop.is_cancelled()
    }

    fn lanes(&self) -> usize {
        self.shared.pool().live
    }

    async fn read(&self, start: u64, len: u64) -> Result<PeerBlock, PeerReadError> {
        let request = request(self.shared.binding.content_id, start, len)
            .ok_or_else(|| PeerReadError(format!("invalid range {start}+{len}")))?;
        let (reply, answer) = oneshot::channel();
        let mut job = Job { request, reply };
        loop {
            let worker = self.shared.pool().idle.pop_front();
            let worker = worker.ok_or_else(|| PeerReadError("no idle peer".into()))?;
            // 刚结束的会话可能还留在池里，换下一个。
            match worker.try_send(job) {
                Ok(()) => break,
                Err(error) => job = error.into_inner(),
            }
        }
        let Delivered { data, written } = answer
            .await
            .map_err(|_| PeerReadError("session ended".into()))?
            .map_err(PeerReadError)?;
        if data.len() as u64 != len {
            return Err(PeerReadError("short range".into()));
        }
        Ok(PeerBlock::new(data, move || {
            // 会话已结束时不再计入回执，数据本身已经校验并写入。
            if written.send(()).is_err() {
                tracing::debug!("peer session ended before the write was counted");
            }
        }))
    }

    async fn verify(&self, path: &Path, peer_bytes: u64) -> io::Result<bool> {
        // 内容在下载途中被撤销：来自对端的部分一律改由源站提供。
        if self.shared.standing() == Standing::Revoked {
            return Ok(false);
        }
        let (path, binding) = (path.to_owned(), self.shared.binding);
        let local = self.shared.local.clone();
        // 引擎暂停时会丢弃这个 future，但这里照样做完。
        let same = tokio::task::spawn_blocking(move || {
            let same = matches_root(&path, binding.content_id, &local.scratch, MAX_MEMORY_INDEX)?;
            if !same {
                // 先存结果：记下不一致之后不会再核对，也就没有机会再上报。
                local.conclude(&binding, None, peer_bytes);
                // 先存盘：引擎得到结果后就会改写这些字节。
                if let Err(error) = local.books.rejected.add(&binding) {
                    tracing::warn!(%error, "a mismatched root was not saved");
                }
            }
            io::Result::Ok(same)
        })
        .await
        .map_err(io::Error::other)??;
        if !same {
            return Ok(false);
        }
        // 字节已经与查询到的一致。策略服务暂时中断不是丢弃它们的理由，只有吊销才是。
        let known = tokio::time::timeout(POLICY_WAIT, self.shared.known_standing()).await;
        let accepted = known != Ok(Standing::Revoked);
        self.shared.complete.store(accepted, Ordering::Relaxed);
        if accepted && peer_bytes > 0 {
            let local = self.shared.local.clone();
            let root = binding.content_id.blake3_root_hash;
            let conclude = move || local.conclude(&binding, Some(root), peer_bytes);
            tokio::task::spawn_blocking(conclude)
                .await
                .map_err(io::Error::other)?;
        }
        Ok(accepted)
    }
}

/// 起点须对齐块组，长度须为整数个块组或直达文件末尾。
fn request(content: ContentId, start: u64, len: u64) -> Option<RangeRequest> {
    let end = start.checked_add(len)?;
    let aligned = start.is_multiple_of(CHUNK_GROUP_SIZE_BYTES)
        && (end.is_multiple_of(CHUNK_GROUP_SIZE_BYTES) || end == content.total_bytes);
    if len == 0 || end > content.total_bytes || !aligned {
        return None;
    }
    let group_count = u32::try_from(len.div_ceil(CHUNK_GROUP_SIZE_BYTES)).ok()?;
    (group_count <= MAX_RANGE_GROUPS).then_some(RangeRequest {
        content_id: content,
        start_group: start / CHUNK_GROUP_SIZE_BYTES,
        group_count,
        omit_proof: false,
    })
}

// ── 会话 ──

/// 向一个会话取数，直到文件用完、对端不可用或会话结束。返回它有没有送来过数据。
async fn transfer(
    shared: &Shared,
    session: &NativeSession,
    mut claim: Claim,
    stop: &CancellationToken,
) -> bool {
    let exchange = match Exchange::new(session) {
        Ok(exchange) => exchange,
        Err(error) => {
            tracing::debug!(%error, "peer session is unusable");
            claim.unreachable();
            return false;
        }
    };
    // 从这里起回执由 `exchange` 产生。
    claim.started();
    if exchange.binding() != shared.binding {
        tracing::warn!("peer session is bound to another file");
        return false;
    }
    let (worker, mut jobs) = mpsc::channel::<Job>(1);
    let seat = Seat::take(shared, worker);
    let mut unwritten = FuturesUnordered::new();
    let delivered = AtomicBool::new(false);
    let serve = async {
        loop {
            let Job { request, mut reply } = tokio::select! {
                Some(()) = unwritten.next() => continue,
                Some(job) = jobs.recv() => job,
                else => return,
            };
            let mut read = pin!(exchange.read(request));
            // 读取期间也要处理写入确认：未确认的数据占着库的接收预算。
            let mut deadline = pin!(tokio::time::sleep(READ_LIMIT));
            let read = loop {
                tokio::select! {
                    biased;
                    () = reply.closed() => break None,
                    result = &mut read => break Some(result),
                    () = &mut deadline => break Some(Err(StreamError::Timeout)),
                    Some(()) = unwritten.next() => {}
                }
            };
            match read.map(|read| read.and_then(PeerRange::verify)) {
                // 引擎不再需要这一段。
                None => {}
                Some(Ok(range)) => {
                    let (written, confirmed) = oneshot::channel();
                    let data = range.data().clone();
                    delivered.store(true, Ordering::Relaxed);
                    shared.delivered.store(true, Ordering::Relaxed);
                    unwritten.push(async move {
                        if confirmed.await.is_ok()
                            && let Err(error) = range.written()
                        {
                            tracing::debug!(%error, "peer range was not counted");
                        }
                    });
                    answer(reply, Ok(Delivered { data, written }));
                }
                // 本端内存预算暂时用完，与对端无关。
                Some(Err(error @ StreamError::Busy)) => answer(reply, Err(error.to_string())),
                Some(Err(error)) => {
                    seat.leave();
                    answer(reply, Err(error.to_string()));
                    return;
                }
            }
            seat.ready();
        }
    };
    let checkpoint = async {
        loop {
            tokio::time::sleep(CHECKPOINT).await;
            claim.note(exchange.totals());
        }
    };
    let finished = tokio::select! {
        biased;
        () = stop.cancelled() => true,
        // 本端只下载；对方反过来要数据时须给出答复。会话结束时返回。
        () = refuse(&exchange) => false,
        () = serve => false,
        () = checkpoint => false,
    };
    drop(seat);
    let settle = async { while unwritten.next().await.is_some() {} };
    if tokio::time::timeout(SETTLE_LIMIT, settle).await.is_err() {
        tracing::debug!("some peer writes were not confirmed in time");
    }
    drop(unwritten);
    if finished && shared.complete.load(Ordering::Relaxed) {
        exchange.finish(None);
    } else if let Some(code) = denied(session) {
        // 本端因到期或吊销而结束，与对端无关。
        exchange.finish(Some(code));
    }
    // 其余情况（包括暂停与取消）丢弃 `exchange`：回执写明中断；对端有过错时，库写的是它的过错。
    delivered.into_inner()
}

/// 会话由本端的策略或票据到期结束时的原因。
pub(crate) fn denied(session: &NativeSession) -> Option<AppErrorCode> {
    match session.end_reason()? {
        SessionEnd {
            reason: SessionCloseReason::Denied(code),
            error: None,
        } => Some(code),
        _ => None,
    }
}

/// 接收方已取消时，结果直接作废。
fn answer(reply: oneshot::Sender<Result<Delivered, String>>, result: Result<Delivered, String>) {
    if reply.send(result).is_err() {
        tracing::trace!("peer range was cancelled");
    }
}

async fn refuse(exchange: &Exchange<'_>) {
    while exchange.decline().await.is_ok() {}
}

/// 会话在池中的位置，丢弃即退出。
struct Seat<'a> {
    shared: &'a Shared,
    worker: mpsc::Sender<Job>,
    left: AtomicBool,
}

impl<'a> Seat<'a> {
    fn take(shared: &'a Shared, worker: mpsc::Sender<Job>) -> Self {
        let mut pool = shared.pool();
        pool.live += 1;
        pool.idle.push_back(worker.clone());
        drop(pool);
        Self {
            shared,
            worker,
            left: AtomicBool::new(false),
        }
    }

    fn ready(&self) {
        self.shared.pool().idle.push_back(self.worker.clone());
    }

    /// 先于失败应答退出，引擎看到失败时并行数已经是新的。
    fn leave(&self) {
        if self.left.swap(true, Ordering::Relaxed) {
            return;
        }
        let mut pool = self.shared.pool();
        pool.live = pool.live.saturating_sub(1);
        pool.idle.retain(|idle| !idle.same_channel(&self.worker));
    }
}

impl Drop for Seat<'_> {
    fn drop(&mut self) {
        self.leave();
    }
}

/// 在每张票据到期前续签，`renewed` 得到新的到期时间。不再续签时一直等待，由会话到期结束传输。
async fn keep_renewed(session: &NativeSession, control: &dyn Control, renewed: impl Fn(i64)) {
    // 续签失败时对端可能已经换上新票据，因此用同一张重试。
    let mut fresh = None;
    let mut retry = false;
    while let Ok(current) = session.ticket() {
        let left = u64::try_from(current.payload.expires_at.saturating_sub(unix_now()));
        let left = Duration::from_secs(left.unwrap_or(0));
        let wait = if retry {
            RENEW_RETRY
        } else {
            // 有效期过半之前控制面不受理。
            left.saturating_sub(RENEW_AHEAD).max(left / 2)
        };
        tokio::time::sleep(wait).await;
        let ticket = match fresh.take() {
            Some(ticket) => ticket,
            None => match control.renew(current.payload.ticket_id).await {
                Renewal::Fresh(ticket) => *ticket,
                Renewal::Refused => break,
                Renewal::Failed => {
                    retry = true;
                    continue;
                }
            },
        };
        // 对端可能已经换上它，因此不论下面是否成功都算。
        renewed(ticket.payload.expires_at);
        retry = false;
        if let Err(error) = session.renew(ticket.clone()).await {
            tracing::debug!(%error, "peer session was not renewed");
            fresh = Some(ticket);
            retry = true;
        } else if ticket.payload.expires_at <= current.payload.expires_at {
            break;
        }
    }
    std::future::pending().await
}

// ── 整文件校验 ──

fn matches_root(path: &Path, content: ContentId, scratch: &Path, limit: u64) -> io::Result<bool> {
    let file = File::open(path)?;
    if file.metadata()?.len() != content.total_bytes {
        return Ok(false);
    }
    let groups = content.total_bytes.div_ceil(CHUNK_GROUP_SIZE_BYTES);
    let opened = if groups.saturating_mul(INDEX_BYTES_PER_GROUP) <= limit {
        FileSeed::open(file, content).map(drop)
    } else {
        let index = ScratchFile::create(scratch)?;
        let handle = index.file.try_clone()?;
        FileSeed::open_with_outboard(file, content, handle).map(drop)
    };
    match opened {
        Ok(()) => Ok(true),
        Err(XferError::LocalDataChanged) => Ok(false),
        Err(error) => Err(io::Error::other(error)),
    }
}

/// 丢弃时删除的临时文件。
struct ScratchFile {
    file: File,
    path: PathBuf,
}

impl ScratchFile {
    fn create(dir: &Path) -> io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        // 上级目录不在 = 账号已经从本机删除，不得重建。
        match std::fs::create_dir(dir) {
            Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error),
            _ => {}
        }
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        let path = dir.join(format!("verify-{}-{id}.idx", std::process::id()));
        // 同名文件只可能是上次异常退出留下的。
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(true)
            .open(&path)?;
        Ok(Self { file, path })
    }
}

impl Drop for ScratchFile {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_file(&self.path) {
            tracing::warn!(%error, "failed to remove the temporary peer index");
        }
    }
}
