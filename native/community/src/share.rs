//! 向其他用户的设备提供本机的文件：公告、领取票据、应答请求。

use std::collections::HashMap;
use std::io;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use fluxlink_path::native::NativeSession;
use fluxlink_proto::control::SessionCloseReason;
use fluxlink_proto::ticket::{ContentBinding, SignedTicket, TicketId};
use fluxlink_xfer::stream::StreamError;
use fluxlink_xfer::swarm::Exchange;
use fluxlink_xfer::{FileSeed, XferError};
use futures_util::StreamExt;
use futures_util::future::join_all;
use futures_util::stream::FuturesUnordered;
use tokio::sync::{Notify, watch};

use crate::disk;
use crate::downloads::Download;
use crate::ledger::Claim;
use crate::limits::{Limits, Status};
use crate::node::{Inner, policy_applied, race};
use crate::remote::{CHECKPOINT, denied};
use crate::shelf::{IndexLost, Pending, Shelf};
use crate::{Announcement, Failed, Offer, Reach, Report, unix_now};

#[cfg(test)]
mod tests;

const REANNOUNCE: Duration = Duration::from_secs(300);
/// 网络续约不延长磁盘核验期限。外部修改没有清单通知，供给前另有实时检查。
const VERIFY_FILES: Duration = Duration::from_secs(3600);
const RETRY_MIN: Duration = Duration::from_secs(5);
const RETRY_MAX: Duration = Duration::from_secs(300);
/// 合并几乎同时发生的变化。
const SETTLE: Duration = Duration::from_millis(200);
const TICK: Duration = Duration::from_secs(30);
/// 每个端点同时等待这么多个连接，一个不响应的来源挡不住其他对端（FLH-LIMIT-07）。
const ACCEPTORS: usize = 8;
/// 一个会话同时应答的请求数。
const ANSWERS: usize = 4;
const COUNT_EVERY: Duration = Duration::from_secs(1);
/// 建立索引时这么久没有读到数据，就先轮到下一个文件。
const STALLED: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 10 });
/// 等待放行的内容多久再查询一次。
const RECHECK: Duration = Duration::from_secs(6 * 3600);
pub(crate) struct Sharing {
    pub(crate) limits: Limits,
    pub(crate) shelf: Shelf,
    pub(crate) reach: watch::Sender<Reach>,
    /// 正在使用对端的下载数。没有共享时，有它们才公告。
    pub(crate) using: watch::Sender<usize>,
    /// 当前公告的 `generation`；没有公告时为空。
    pub(crate) announced: watch::Sender<Option<String>>,
    /// 控制面可能还列着本机：公告发出过，之后没有成功撤回。
    pub(crate) exposed: AtomicBool,
    /// 公告的内容变了。
    pub(crate) stale: Notify,
    /// 有新的文件等待上报。
    review: Notify,
    /// 用户每次关闭共享或清除文件后加一；之前开始的索引随之作废。
    epoch: Arc<AtomicU64>,
    /// 已经领到、对方还没有连上的票据。
    waiting: Mutex<HashMap<TicketId, Claim>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 一个下载正在使用社区。
pub(crate) struct Using(Arc<Inner>);

impl Using {
    pub(crate) fn new(inner: &Arc<Inner>) -> Self {
        inner.sharing.using.send_modify(|count| *count += 1);
        Self(Arc::clone(inner))
    }
}

impl Drop for Using {
    fn drop(&mut self) {
        let using = &self.0.sharing.using;
        using.send_modify(|count| *count = count.saturating_sub(1));
    }
}

impl Sharing {
    pub(crate) fn new(limits: Limits, shelf: Shelf) -> Self {
        Self {
            limits,
            shelf,
            reach: watch::Sender::new(Reach::default()),
            using: watch::Sender::new(0),
            announced: watch::Sender::new(None),
            exposed: AtomicBool::new(false),
            stale: Notify::new(),
            review: Notify::new(),
            epoch: Arc::default(),
            waiting: Mutex::default(),
        }
    }

    fn is_on(&self) -> bool {
        *self.limits.subscribe().borrow() != Status::Off
    }

    /// 正在下载、已经公告，或还有对方可能凭票连上来。
    pub(crate) fn is_busy(&self) -> bool {
        *self.using.borrow() > 0
            || self.exposed.load(Ordering::Relaxed)
            || !lock(&self.waiting).is_empty()
    }

    /// 放弃正在建立的索引。
    pub(crate) fn abandon(&self) {
        self.epoch.fetch_add(1, Ordering::Relaxed);
    }
}

/// 一张已经领到、对方还没有连上的票据。丢弃时交代为没有使用，已经用上的除外。
struct Waiting {
    inner: Arc<Inner>,
    id: TicketId,
}

impl Drop for Waiting {
    fn drop(&mut self) {
        let unused = lock(&self.inner.sharing.waiting).remove(&self.id);
        drop(unused);
    }
}

/// 在阻塞线程上使用磁盘。节点关闭时为 `None`。
async fn on_disk<T: Send + 'static>(
    inner: &Arc<Inner>,
    work: impl FnOnce(&Sharing) -> io::Result<T> + Send + 'static,
) -> Option<T> {
    let own = Arc::clone(inner);
    // 计入节点的任务：关闭时等它们结束，之后不再有人写这个目录。
    let work = inner.tasks.spawn_blocking(move || work(&own.sharing));
    match work.await {
        Ok(Ok(done)) => Some(done),
        Ok(Err(error)) => {
            tracing::warn!(%error, "the shared files could not be updated");
            None
        }
        Err(error) => {
            tracing::warn!(%error, "a disk task failed");
            None
        }
    }
}

/// 共享一个刚完成的下载。只有打开了共享时才会。
pub(crate) async fn publish(inner: Arc<Inner>, download: Download, path: PathBuf) {
    let own = &inner.sharing;
    let epoch = own.epoch.load(Ordering::Relaxed);
    let Download {
        resource, known, ..
    } = download;
    let accepted = inner.admission().file_bytes;
    if !own.is_on() || !accepted.contains(&resource.total_bytes()) {
        return;
    }
    let (stop, status, now) = (
        inner.stop.clone(),
        own.limits.subscribe(),
        Arc::clone(&own.epoch),
    );
    let reads = Arc::new(AtomicU64::new(0));
    let progress = Arc::clone(&reads);
    let wanted = move || {
        progress.fetch_add(1, Ordering::Relaxed);
        !stop.is_cancelled()
            && *status.borrow() != Status::Off
            && now.load(Ordering::Relaxed) == epoch
    };
    let dir = path.parent().unwrap_or(&path).to_owned();
    // 查询时没有命中的，全部字节来自源站，可以上报。
    let draft = match own.shelf.draft(path, resource, known) {
        Ok(draft) => draft,
        Err(error) => {
            tracing::warn!(%error, "a finished file is not shared");
            return;
        }
    };
    // 先等同一目录的，等待期间不妨碍其他目录。
    let alone = disk::turn(&dir).await;
    let turn = own.shelf.turn().await;
    // 读整个文件不算节点的任务，也不持有节点：它所在的磁盘没有应答时，节点仍能关闭。
    let mut built = tokio::task::spawn_blocking(move || {
        let _alone = alone;
        draft.build(&wanted).map(|built| (built, wanted))
    });
    let mut seen = 0;
    let built = loop {
        match tokio::time::timeout(STALLED, &mut built).await {
            Ok(built) => break built,
            Err(_) if reads.load(Ordering::Relaxed) == seen => {
                // 磁盘没有应答，不让其他目录的文件等它。
                drop(turn);
                break built.await;
            }
            Err(_) => seen = reads.load(Ordering::Relaxed),
        }
    };
    let (built, wanted) = match built {
        Ok(Ok(built)) => built,
        Ok(Err(error)) => {
            tracing::warn!(%error, "a finished file is not shared");
            return;
        }
        Err(error) => {
            tracing::warn!(%error, "a disk task failed");
            return;
        }
    };
    let added = on_disk(&inner, move |own| own.shelf.add(built, &wanted));
    if added.await.is_some() {
        own.stale.notify_one();
        own.review.notify_one();
    }
}

/// 节点打开期间一直运行。
pub(crate) async fn run(inner: Arc<Inner>) {
    tokio::join!(
        announce(&inner),
        receive(&inner),
        accept(&inner),
        tick(&inner),
        review(&inner),
    );
}

/// 等到用户打开共享。
async fn until_on(status: &mut watch::Receiver<Status>) {
    if status.wait_for(|now| *now != Status::Off).await.is_err() {
        std::future::pending::<()>().await;
    }
}

async fn until_off(status: &mut watch::Receiver<Status>) {
    if status.wait_for(|now| *now == Status::Off).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// 时段、自然日与磁盘上的计量。没有共享时不唤醒。
async fn tick(inner: &Arc<Inner>) {
    let mut status = inner.sharing.limits.subscribe();
    loop {
        until_on(&mut status).await;
        tokio::time::sleep(TICK).await;
        inner.sharing.limits.refresh();
        on_disk(inner, |own| {
            if let Err(error) = own.shelf.flush_removals() {
                tracing::warn!(%error, "could not persist revoked shared files");
            }
            own.limits.save()
        })
        .await;
    }
}

/// 共享期间上报新的文件，并再次查询等待放行的。
async fn review(inner: &Arc<Inner>) {
    let mut status = inner.sharing.limits.subscribe();
    loop {
        until_on(&mut status).await;
        tokio::select! {
            () = until_off(&mut status) => {}
            () = review_pending(inner) => {}
        }
    }
}

async fn review_pending(inner: &Arc<Inner>) {
    let mut backoff = RETRY_MIN;
    loop {
        let pending = on_disk(inner, |own| Ok(own.shelf.pending())).await;
        let pending = pending.unwrap_or_default();
        let idle = pending.is_empty();
        let mut wait = RECHECK;
        for file in pending {
            if let Err(failed) = settle(inner, file).await {
                wait = next(&mut backoff).max(failed.retry_after);
                break;
            }
            backoff = RETRY_MIN;
        }
        tokio::select! {
            () = tokio::time::sleep(wait), if !idle => {}
            () = inner.sharing.review.notified() => {}
        }
    }
}

async fn settle(inner: &Arc<Inner>, file: Pending) -> Result<(), Failed> {
    let Pending {
        resource,
        content,
        unreported,
    } = file;
    let mapping = if unreported {
        let report = Report {
            resource,
            root: content.blake3_root_hash,
        };
        let Some(reported) = inner.control.report(report).await? else {
            on_disk(inner, move |own| own.shelf.forget(content)).await;
            return Ok(());
        };
        reported.active.then_some(reported.mapping)
    } else {
        let found = inner.control.lookup(&resource).await?;
        let found = found.filter(|found| found.content_id == content);
        let Some(found) = found else { return Ok(()) };
        Some(found.mapping_id)
    };
    on_disk(inner, move |own| own.shelf.reported(content, mapping)).await;
    if mapping.is_some() {
        inner.sharing.stale.notify_one();
    }
    Ok(())
}

struct VerifiedFiles {
    epoch: u64,
    revision: u64,
    checked: std::time::Instant,
    items: Vec<ContentBinding>,
}

impl VerifiedFiles {
    fn reusable(&self, own: &Sharing, now: std::time::Instant) -> bool {
        now.duration_since(self.checked) < VERIFY_FILES
            && own.epoch.load(Ordering::Relaxed) == self.epoch
            && own
                .shelf
                .can_renew(self.revision, own.limits.retention_secs(), self.items.len())
    }
}

/// 有共享或正在使用时保持公告，否则撤回。
async fn announce(inner: &Arc<Inner>) {
    let own = &inner.sharing;
    let mut status = own.limits.subscribe();
    let mut using = own.using.subscribe();
    let mut reach = own.reach.subscribe();
    let mut backoff = RETRY_MIN;
    let mut verified = None;
    loop {
        let state = *status.borrow_and_update();
        let busy = *using.borrow_and_update() > 0;
        let reachable = !reach.borrow_and_update().endpoints.is_empty();
        let wait = if reachable && (busy || state != Status::Off) {
            // 看磁盘可能要等一会儿；其间状态变了就重新来，不公告已经撤下的文件。
            let announcement = tokio::select! {
                biased;
                changed = status.changed() => {
                    if changed.is_err() {
                        return;
                    }
                    verified = None;
                    continue;
                }
                announcement = announcement(inner, state, &mut verified, std::time::Instant::now()) => announcement,
            };
            let Some(announcement) = announcement else {
                continue;
            };
            // 应答丢失时公告仍可能已经生效，因此先记下。
            own.exposed.store(true, Ordering::Relaxed);
            match inner.control.announce(announcement).await {
                Ok(done) => {
                    backoff = RETRY_MIN;
                    own.announced.send_replace(Some(done.generation));
                    if !done.rejected.is_empty() {
                        on_disk(inner, move |own| own.shelf.reject(&done.rejected)).await;
                    }
                    Some(REANNOUNCE)
                }
                Err(failed) => {
                    inner.resolve(&failed.cause);
                    Some(next(&mut backoff).max(failed.retry_after))
                }
            }
        } else if own.exposed.load(Ordering::Relaxed) {
            own.announced.send_replace(None);
            match inner.control.withdraw().await {
                Ok(()) => {
                    own.exposed.store(false, Ordering::Relaxed);
                    backoff = RETRY_MIN;
                    None
                }
                Err(failed) => Some(next(&mut backoff).max(failed.retry_after)),
            }
        } else {
            None
        };
        let expired = async {
            match wait {
                Some(wait) => tokio::time::sleep(wait).await,
                None => std::future::pending().await,
            }
        };
        // 使用者的多少不影响公告，只有从无到有或从有到无才算。
        let switched = async {
            if using.wait_for(|count| (*count > 0) != busy).await.is_err() {
                std::future::pending::<()>().await;
            }
        };
        tokio::select! {
            () = expired => {}
            _ = status.changed() => verified = None,
            () = switched => {}
            _ = reach.changed() => verified = None,
            () = own.stale.notified() => verified = None,
        }
        tokio::time::sleep(SETTLE).await;
    }
}

fn next(backoff: &mut Duration) -> Duration {
    let now = *backoff;
    *backoff = (now * 2).min(RETRY_MAX);
    now
}

async fn announcement(
    inner: &Arc<Inner>,
    status: Status,
    verified: &mut Option<VerifiedFiles>,
    checked: std::time::Instant,
) -> Option<Announcement> {
    let own = &inner.sharing;
    let items = if status != Status::Open {
        *verified = None;
        Vec::new()
    } else if let Some(files) = verified
        .as_ref()
        .filter(|files| files.reusable(own, checked))
    {
        files.items.clone()
    } else {
        *verified = None;
        let epoch = own.epoch.load(Ordering::Relaxed);
        let revision = own.shelf.revision();
        let retention = own.limits.retention_secs();
        // 逐个目录看：一个没有应答的磁盘不妨碍公告其余的文件。
        let listed = own.shelf.listed(retention);
        let looked = listed
            .into_iter()
            .map(|(dir, listed)| async move { disk::access(&dir, move || listed.look()).await });
        let mut items = Vec::new();
        for (ready, gone) in join_all(looked).await.into_iter().flatten() {
            if !gone.is_empty() {
                on_disk(inner, move |own| own.shelf.discard(&gone)).await;
            }
            items.extend(ready);
        }
        if own.epoch.load(Ordering::Relaxed) != epoch
            || own.shelf.revision() != revision
            || own.limits.retention_secs() != retention
        {
            return None;
        }
        if retention != 0 {
            items.retain(|&item| own.shelf.available_for(item, retention).is_some());
        }
        *verified = Some(VerifiedFiles {
            epoch,
            revision,
            checked,
            items: items.clone(),
        });
        items
    };
    let (rate, max_sessions) = own.limits.offer();
    let reach = own.reach.borrow().clone();
    Some(Announcement {
        reach,
        sharing: status != Status::Off,
        paused_by: match status {
            Status::Paused(reason) => Some(reason),
            Status::Off | Status::Open => None,
        },
        upload_bytes_per_sec: if status == Status::Open { rate } else { 0 },
        max_sessions,
        items,
        policy: *inner.sequence.borrow(),
    })
}

/// 领取票据。先存盘，再确认，再使用。
async fn receive(inner: &Arc<Inner>) {
    let own = &inner.sharing;
    let mut status = own.limits.subscribe();
    let mut announced = own.announced.subscribe();
    let mut cursor = None;
    let mut backoff = RETRY_MIN;
    loop {
        until_on(&mut status).await;
        let Ok(Some(generation)) = announced
            .wait_for(Option::is_some)
            .await
            .map(|generation| generation.clone())
        else {
            return;
        };
        let policy = *inner.sequence.borrow();
        let inbox = match inner.control.inbox(cursor, policy).await {
            Ok(inbox) => inbox,
            Err(failed) => {
                inner.resolve(&failed.cause);
                tokio::time::sleep(next(&mut backoff).max(failed.retry_after)).await;
                continue;
            }
        };
        backoff = RETRY_MIN;
        if inbox.generation != generation {
            own.stale.notify_one();
        }
        let mut arrived = Vec::new();
        let mut last = cursor;
        for delivery in inbox.deliveries {
            last = last.max(Some(delivery.cursor));
            let Some(Offer {
                ticket,
                endpoints,
                relayed,
                ..
            }) = delivery.offer
            else {
                continue;
            };
            let id = ticket.payload.ticket_id;
            {
                // 记账与登记一起完成：对方可能此刻就直接连上来。
                let mut waiting = lock(&own.waiting);
                // 重启前后会再次送达；对方也可能已经连上来了。
                let Some(claim) = inner.ledger.owe(ticket.clone(), false) else {
                    continue;
                };
                waiting.insert(id, claim);
            }
            let waiting = Waiting {
                inner: Arc::clone(inner),
                id,
            };
            // 带中继的票据不会有直接的连接，但仍须交代。
            if !relayed {
                arrived.push((waiting, ticket, endpoints));
            }
        }
        // 没有存盘就不确认，也不使用。
        while let Err(error) = inner.ledger.save().await {
            tracing::warn!(%error, "tickets were not saved, so they are not used yet");
            tokio::time::sleep(next(&mut backoff)).await;
        }
        cursor = last;
        for (waiting, ticket, endpoints) in arrived {
            let answer = answer(waiting, ticket, endpoints, inbox.policy);
            let stop = inner.stop.clone();
            inner.tasks.spawn(async move {
                let _stopped = stop.run_until_cancelled(answer).await;
            });
        }
    }
}

/// 与对方同时打洞。没有打通时等它直接连上来，直到票据到期。
async fn answer(waiting: Waiting, ticket: SignedTicket, endpoints: Vec<SocketAddr>, policy: u64) {
    let (inner, remote) = (&waiting.inner, ticket.payload.initiator_pk);
    let left = ticket.payload.expires_at.saturating_sub(unix_now());
    let expiry =
        tokio::time::Instant::now() + Duration::from_secs(u64::try_from(left).unwrap_or(0));
    if policy_applied(inner, policy).await
        && inner.sharing.is_on()
        && let Ok((session, _)) = race(inner, &ticket, remote, endpoints).await
    {
        serve(inner, session).await;
    }
    tokio::time::sleep_until(expiry).await;
}

/// 共享期间接受连接。
async fn accept(inner: &Arc<Inner>) {
    let mut status = inner.sharing.limits.subscribe();
    loop {
        until_on(&mut status).await;
        let endpoints = [&inner.v6, &inner.v4].into_iter().flatten();
        let mut acceptors: FuturesUnordered<_> = endpoints
            .flat_map(|endpoint| std::iter::repeat_n(endpoint, ACCEPTORS))
            .map(|endpoint| async move {
                loop {
                    match endpoint.accept().await {
                        Ok(session) => {
                            let (inner, stop) = (Arc::clone(inner), inner.stop.clone());
                            inner.tasks.clone().spawn(async move {
                                let serving = serve(&inner, session);
                                let _stopped = stop.run_until_cancelled(serving).await;
                            });
                        }
                        Err(error) => {
                            tracing::debug!(%error, "an incoming peer was refused");
                            // 端点本身失效时不空转。
                            tokio::time::sleep(SETTLE).await;
                        }
                    }
                }
            })
            .collect();
        tokio::select! {
            () = until_off(&mut status) => {}
            Some(()) = acceptors.next() => {}
        }
    }
}

/// 这个会话的票据在账上的记录，已经存盘。另一条路已经在用它时为 `None`。
async fn claim(inner: &Inner, session: &NativeSession) -> Option<Claim> {
    let ticket = session.admission_ticket();
    let claim = {
        let mut waiting = lock(&inner.sharing.waiting);
        match waiting.remove(&ticket.payload.ticket_id) {
            Some(claim) => claim,
            // 对方比收件箱先到。
            None => inner.ledger.owe(ticket.clone(), true)?,
        }
    };
    claim.in_use();
    match inner.ledger.save().await {
        Ok(()) => Some(claim),
        Err(error) => {
            tracing::warn!(%error, "a ticket was not saved, so it is not used");
            None
        }
    }
}

/// 应答一个会话的全部请求，直到它结束。
async fn serve(inner: &Arc<Inner>, session: NativeSession) {
    let Some(mut claim) = claim(inner, &session).await else {
        return;
    };
    let exchange = match Exchange::new(&session) {
        Ok(exchange) => exchange,
        Err(error) => {
            tracing::debug!(%error, "an incoming peer session is unusable");
            if session.end_reason().is_some() && denied(&session).is_none() {
                claim.unreachable();
            }
            return;
        }
    };
    claim.started();
    let own = &inner.sharing;
    let seat = own.limits.enter();
    let binding = exchange.binding();
    let seed = watch::Sender::new(None);
    if seat.is_some() {
        let initial = offered(inner, binding).await;
        if initial.is_none() {
            own.stale.notify_one();
        }
        seed.send_replace(initial);
    }
    let supply = async {
        match seat {
            Some(_) => supply(inner, binding, &seed).await,
            None => std::future::pending().await,
        }
    };
    let counted = AtomicU64::new(0);
    let count = || {
        let sent = exchange.totals().sent_bytes;
        let before = counted.swap(sent, Ordering::Relaxed);
        own.limits.count(sent.saturating_sub(before));
    };
    let meter = async {
        loop {
            tokio::time::sleep(COUNT_EVERY).await;
            count();
        }
    };
    let checkpoint = async {
        loop {
            tokio::time::sleep(CHECKPOINT).await;
            claim.note(exchange.totals());
        }
    };
    let mut answers: FuturesUnordered<_> = (0..ANSWERS)
        .map(|_| respond(inner, &session, &exchange, seed.subscribe(), &count))
        .collect();
    tokio::select! {
        Some(()) = answers.next() => {}
        () = supply => {}
        () = meter => {}
        () = checkpoint => {}
    }
    drop(answers);
    count();
    drop(seat);
    if let Some(code) = denied(&session) {
        exchange.finish(Some(code));
    } else if session
        .end_reason()
        .is_some_and(|end| end.reason == SessionCloseReason::PeerClosed(None))
    {
        exchange.finish(None);
    }
}

/// 此刻可以交给对方的文件。暂停、撤回或文件变化之后为 `None`。
async fn offered(inner: &Arc<Inner>, binding: ContentBinding) -> Option<Arc<FileSeed>> {
    let own = &inner.sharing;
    let status = own.limits.subscribe();
    let epoch = own.epoch.load(Ordering::Relaxed);
    if *status.borrow() != Status::Open {
        return None;
    }
    own.shelf
        .available_for(binding, own.limits.retention_secs())?;
    let located = own.shelf.locate(binding)?;
    let dir = located.dir().to_owned();
    let opened = disk::access(&dir, move || located.open()).await?;
    if own.epoch.load(Ordering::Relaxed) != epoch || *status.borrow() != Status::Open {
        return None;
    }
    own.shelf
        .available_for(binding, own.limits.retention_secs())?;
    match opened {
        Ok(seed) => Some(own.shelf.keep(seed?)),
        Err(IndexLost) => {
            tracing::warn!("the index of a shared file is missing, so it is no longer shared");
            on_disk(inner, move |own| own.shelf.forget(binding.content_id)).await;
            inner.sharing.stale.notify_one();
            None
        }
    }
}

/// 会话期间让 `seed` 跟随状态、共享列表与磁盘上的文件。放手时文件随即关闭。
async fn supply(
    inner: &Arc<Inner>,
    binding: ContentBinding,
    seed: &watch::Sender<Option<Arc<FileSeed>>>,
) {
    let own = &inner.sharing;
    let (mut status, mut revision) = (own.limits.subscribe(), own.shelf.subscribe());
    loop {
        status.borrow_and_update();
        revision.borrow_and_update();
        let now = offered(inner, binding).await;
        let changed = seed.send_if_modified(|known| {
            let same = known.as_ref().map(Arc::as_ptr) == now.as_ref().map(Arc::as_ptr);
            *known = now;
            !same
        });
        if changed {
            own.stale.notify_one();
        }
        tokio::select! {
            _ = status.changed() => {}
            _ = revision.changed() => {}
            () = tokio::time::sleep(TICK) => {}
        }
    }
}

/// 不再提供时立即放弃正在发送的应答，之后一律拒绝。
async fn respond(
    inner: &Arc<Inner>,
    session: &NativeSession,
    exchange: &Exchange<'_>,
    mut seed: watch::Receiver<Option<Arc<FileSeed>>>,
    count: &(dyn Fn() + Sync),
) {
    let own = &inner.sharing;
    let (mut status, mut revision) = (own.limits.subscribe(), own.shelf.subscribe());
    let available = || {
        own.shelf
            .available_for(exchange.binding(), own.limits.retention_secs())
    };
    'request: while session.ticket().is_ok() {
        revision.borrow_and_update();
        let open = *status.borrow_and_update() == Status::Open;
        let now = seed.borrow_and_update().clone().filter(|_| open);
        let has_seed = now.is_some();
        let mut remaining = now.as_ref().and_then(|_| available());
        let serving = remaining.is_some();
        let mut answer = std::pin::pin!(async {
            match now.filter(|_| serving) {
                Some(seed) => exchange.serve(seed).await.map(drop),
                None => exchange.decline().await,
            }
        });
        let answered = loop {
            let ttl = remaining.unwrap_or(Duration::MAX);
            tokio::select! {
                biased;
                _ = status.changed() => continue 'request,
                _ = seed.changed() => continue 'request,
                _ = revision.changed(), if has_seed => {
                    remaining = available();
                    if remaining.is_some() != serving {
                        continue 'request;
                    }
                }
                () = tokio::time::sleep(ttl), if ttl != Duration::MAX => continue 'request,
                answered = &mut answer => break answered,
            }
        };
        count();
        if let Err(error) = answered {
            tracing::trace!(%error, "a peer request was not served");
            if matches!(error, StreamError::Xfer(XferError::LocalDataChanged)) {
                // 文件或索引与公告的内容不符，继续公告只会让对方白跑。
                // 对方随后会离开，这里可能等不到结果，因此在磁盘任务里通知。
                let content = exchange.binding().content_id;
                let forget = move |own: &Sharing| {
                    own.shelf.forget(content)?;
                    own.stale.notify_one();
                    Ok(())
                };
                on_disk(inner, forget).await;
            }
            tokio::task::yield_now().await;
        }
    }
}
