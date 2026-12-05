//! Range 模式的分片认领与「首连接通道」。
//!
//! 一次性鉴权（只有第一个请求有效）或限连接的来源，探测请求之外的任何请求都会被拒（401 / 403 / 404 / 410，
//! 或不再遵守 Range）。所以探测响应（`bytes=0-`，通常覆盖整个文件）不能读完第 1 片就丢：它作为**首连接通道**
//! 留下来，从低端顺序读还没有人认领的分片；并发工作者从高端认领、各自发 Range 请求，两头在中间相遇。
//!
//! - [`Claims`] 是两方共用的认领表：每个分片只会被其中一方取。工作者在拿到账本预留和并发名额、马上要发请求时
//!   才认领（分片号一直留在队列里，通道随时能从低端接手）；请求得到来源认可（[`Claims::confirm`]）之前，
//!   通道不会把它当成「已经有人在取」。
//! - 并发请求被来源拒绝而通道还活着 = 来源不允许多连接：该分片退回队列、工作者不再开新连接
//!   （[`Claims::refuse`]），通道读完剩下的所有分片（此时允许读过别人已取的分片继续前进）。
//! - 通道结束（相遇 / 字节读完 / 断流）后，剩下的分片回到普通 Range 请求，按原有重试 / 失败规则；
//!   来源拒绝过并发的话，并发降到 1。

use std::collections::BTreeSet;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use reqwest::StatusCode;
use tokio::sync::Notify;

use super::{
    Body, Ctx, Initial, RangeSpec, Uploaded, corrupt_stop, on_corrupt, read_part, upload_part,
};
use crate::fetch::Stop;
use crate::fileio::Slot;
use crate::parts;

/// 来源对「并发 / 重复请求」的拒绝：一次性 / 限连接的来源常见的应答。
pub(super) fn is_refusal_status(status: StatusCode) -> bool {
    matches!(status.as_u16(), 401 | 403 | 404 | 410)
}

struct ClaimState {
    /// 还没人认领的分片号。
    free: BTreeSet<u32>,
    /// 工作者已认领、请求还没有得到来源认可的分片：通道遇到它要等结果（可能被拒后退回队列）。
    requesting: BTreeSet<u32>,
    /// 已登记、还没认领到分片（或放弃）的工作者数：避免为同一批分片起多余的工作者去占账本预留。
    idle_workers: usize,
    lane_alive: bool,
    /// 来源拒绝了并发请求（一次性 / 限连接）。
    refused: bool,
}

impl ClaimState {
    /// 通道还活着而来源已拒绝并发：不再开新连接，全部交给通道。
    fn closed_to_workers(&self) -> bool {
        self.lane_alive && self.refused
    }
}

/// 分片认领表。
pub(super) struct Claims {
    state: Mutex<ClaimState>,
    /// 认领状态变化（确认 / 退回 / 拒绝）；通道在「分片正被请求」时等它。
    changed: Notify,
}

/// 通道在当前分片上的决定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Frontier {
    /// 分片还在队列里，通道已认领，读它。
    Take,
    /// 来源已拒绝并发，这个分片归别人（或早已落定），读过去丢掉，继续往前。
    Skip,
    /// 与并发工作者相遇（前面的分片已有人在取），或后面没有可取的分片：通道结束。
    Stop,
}

impl Claims {
    /// `pending` 是还要取的分片号；有通道时第 1 片归通道（它手里的响应正好从第 1 个字节开始）。
    pub(super) fn new(pending: Vec<u32>, lane_alive: bool) -> Self {
        let mut free: BTreeSet<u32> = pending.into_iter().collect();
        if lane_alive {
            free.remove(&1);
        }
        Self {
            state: Mutex::new(ClaimState {
                free,
                requesting: BTreeSet::new(),
                idle_workers: 0,
                lane_alive,
                refused: false,
            }),
            changed: Notify::new(),
        }
    }

    fn lock(&self) -> MutexGuard<'_, ClaimState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(super) fn lane_alive(&self) -> bool {
        self.lock().lane_alive
    }

    /// 来源拒绝过并发请求。
    pub(super) fn is_refused(&self) -> bool {
        self.lock().refused
    }

    /// 队列里还有没人认领的分片。
    pub(super) fn has_free(&self) -> bool {
        !self.lock().free.is_empty()
    }

    /// 登记一个新工作者；队列里没有多余的分片、或已不许开新连接就返回 `false`。
    pub(super) fn register_worker(&self) -> bool {
        let mut state = self.lock();
        if state.closed_to_workers() || state.free.len() <= state.idle_workers {
            return false;
        }
        state.idle_workers += 1;
        true
    }

    /// 通道还活着、而来源已拒绝并发：不再开新连接，剩下的分片都交给通道。
    /// 并发工作者在重试前据此退出，免得分片一直停在「正被请求」里、挡住通道往前读。
    pub(super) fn closed_to_workers(&self) -> bool {
        self.lock().closed_to_workers()
    }

    /// 工作者此刻还有分片可认领（用于省掉没有意义的账本排队）。
    pub(super) fn workers_may_claim(&self) -> bool {
        let state = self.lock();
        !state.closed_to_workers() && !state.free.is_empty()
    }

    /// 已登记的工作者没认领就退出。
    pub(super) fn worker_left(&self) {
        let mut state = self.lock();
        state.idle_workers = state.idle_workers.saturating_sub(1);
    }

    /// 工作者认领一个分片：通道还活着就从高端取（与通道相向而行），否则从低端取（与没有通道时一致）。
    /// 没有可认领的分片、或来源已拒绝并发，返回 `None`。
    pub(super) fn claim_for_worker(&self) -> Option<u32> {
        let mut state = self.lock();
        state.idle_workers = state.idle_workers.saturating_sub(1);
        if state.closed_to_workers() {
            return None;
        }
        let number = if state.lane_alive {
            state.free.pop_last()
        } else {
            state.free.pop_first()
        }?;
        state.requesting.insert(number);
        Some(number)
    }

    /// 来源认可了这个分片的请求：真的有人在取它了。
    pub(super) fn confirm(&self, number: u32) {
        let removed = self.lock().requesting.remove(&number);
        if removed {
            self.changed.notify_waiters();
        }
    }

    /// 分片退回队列（通道断流、暂存数据损坏需要重取）。
    pub(super) fn give_back(&self, number: u32) {
        {
            let mut state = self.lock();
            state.requesting.remove(&number);
            state.free.insert(number);
        }
        self.changed.notify_waiters();
    }

    /// 并发请求被来源拒绝。通道还活着 = 来源不允许多连接：分片退回队列并记下拒绝，返回 `true`（工作者静默退出）；
    /// 通道已结束就返回 `false`，由调用方按原有规则失败。
    pub(super) fn refuse(&self, number: u32) -> bool {
        {
            let mut state = self.lock();
            if !state.lane_alive {
                return false;
            }
            state.requesting.remove(&number);
            state.free.insert(number);
            state.refused = true;
        }
        self.changed.notify_waiters();
        true
    }

    /// 并发工作者把已认领的分片交给通道：**先**删掉它的暂存文件并还预留，**再**把分片号放回队列
    /// （[`Claims::refuse`]）。顺序不能反：分片一回到队列，通道随时会认领它并在同一路径上建自己的暂存文件，
    /// 工作者的 `Slot` 若还没清理，删掉的就是通道的文件。返回 `false` = 通道已结束，分片没有退回，由调用方失败。
    pub(super) async fn hand_back(&self, slot: Slot, number: u32) -> bool {
        slot.discard().await;
        self.refuse(number)
    }

    /// 通道结束：之后工作者重新可以认领（按需降并发由调用方做）。
    pub(super) fn end_lane(&self) {
        self.lock().lane_alive = false;
    }

    /// 通道在 `number` 号分片上的决定；分片正被某个工作者请求时等它的结果。
    pub(super) async fn lane_decide(&self, number: u32) -> Frontier {
        loop {
            // 先登记等待再查状态：`notify_waiters` 对已创建的 `Notified` 保证送达，不会漏掉两步之间的变化。
            let notified = self.changed.notified();
            {
                let mut state = self.lock();
                if state.free.remove(&number) {
                    return Frontier::Take;
                }
                if !state.requesting.contains(&number) {
                    let ahead =
                        state.free.range(number..).next().is_some() || !state.requesting.is_empty();
                    return if state.refused && ahead {
                        Frontier::Skip
                    } else {
                        Frontier::Stop
                    };
                }
            }
            notified.await;
        }
    }
}

/// 通道读完、等着上传的一片。
pub(super) struct LanePart {
    number: u32,
    len: u64,
    slot: Slot,
    hash: [u8; 32],
}

pub(super) enum LaneStep {
    Part(LanePart),
    Ended,
}

/// 读响应体断流（连接中断 / 提前结束）：通道就此结束，与暂存写入失败等本地错误区分开。
fn is_stream_break(stop: &Stop) -> bool {
    matches!(
        stop,
        Stop::Fail {
            code: "fetch_failed",
            ..
        }
    )
}

/// 首连接通道：探测响应的体，从第 1 个字节起顺序读。
pub(super) struct Lane {
    body: Body,
    /// 探测响应实际给出的前缀字节数：读不到这之后的字节。
    covered: u64,
    /// 通道当前位置：下一个要读（或读过去）的分片号。
    next: u32,
    /// 第 1 片在 [`Claims::new`] 里已经归通道，不必再认领。
    holds_first: bool,
}

impl Lane {
    pub(super) fn new(initial: Initial) -> Self {
        Self {
            body: Body::new(initial.response, true),
            covered: initial.covered,
            next: 1,
            holds_first: true,
        }
    }

    /// 读下一片：先向账本预留（拿不到就不读 socket）再读，返回暂存好的分片；没有可读的了就结束。
    ///
    /// 断流只结束通道，认领着的分片退回队列；暂存写入失败等本地错误让任务失败。
    pub(super) async fn step(&mut self, ctx: &Ctx, spec: &RangeSpec) -> Result<LaneStep, Stop> {
        let count = parts::part_count(spec.size, spec.part_bytes);
        while self.next <= count {
            let number = self.next;
            let (start, end) = parts::part_range(number, spec.size, spec.part_bytes);
            if end > self.covered {
                break;
            }
            let frontier = if std::mem::take(&mut self.holds_first) {
                Frontier::Take
            } else {
                spec.claims.lane_decide(number).await
            };
            match frontier {
                Frontier::Take => return self.take(ctx, spec, number, end - start).await,
                Frontier::Skip => {
                    if let Err(stop) = self.body.skip(end - start, &ctx.shared).await {
                        tracing::warn!(task = %ctx.task_id, part = number, ?stop, "first-connection lane broke while skipping");
                        break;
                    }
                    self.next += 1;
                }
                Frontier::Stop => break,
            }
        }
        // 探测响应覆盖不到第 1 片：它没读过，退回队列。
        if std::mem::take(&mut self.holds_first) {
            spec.claims.give_back(1);
        }
        Ok(LaneStep::Ended)
    }

    async fn take(
        &mut self,
        ctx: &Ctx,
        spec: &RangeSpec,
        number: u32,
        len: u64,
    ) -> Result<LaneStep, Stop> {
        match read_part(ctx, &mut self.body, number, len).await {
            Ok((slot, hash)) => {
                self.next += 1;
                Ok(LaneStep::Part(LanePart {
                    number,
                    len,
                    slot,
                    hash,
                }))
            }
            Err(stop) if is_stream_break(&stop) => {
                tracing::warn!(task = %ctx.task_id, part = number, ?stop, "first-connection lane broke");
                spec.claims.give_back(number);
                Ok(LaneStep::Ended)
            }
            Err(stop) => Err(stop),
        }
    }
}

/// 通道读好的分片：上传、删除、还预留。暂存数据损坏时，来源还允许并发就退回队列由并发工作者重取；
/// 来源拒绝过并发就没法单片重取，失败。
pub(super) async fn upload_lane_part(
    ctx: Arc<Ctx>,
    spec: Arc<RangeSpec>,
    part: LanePart,
) -> Result<(), Stop> {
    let LanePart {
        number,
        len,
        slot,
        hash,
    } = part;
    match upload_part(&ctx, number, slot.path(), 0, len, Some(hash)).await? {
        Uploaded::Done(uploaded) => {
            ctx.record_part(number, len, uploaded);
            slot.discard().await;
            Ok(())
        }
        Uploaded::Corrupt(reason) => {
            on_corrupt(&ctx, number, len, &reason)?;
            if spec.claims.is_refused() {
                return Err(corrupt_stop(number, &reason));
            }
            slot.discard().await;
            spec.claims.give_back(number);
            ctx.shared.activity.fetch_add(1, Ordering::SeqCst);
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    fn claims(pending: &[u32], lane: bool) -> Arc<Claims> {
        Arc::new(Claims::new(pending.to_vec(), lane))
    }

    #[test]
    fn workers_claim_from_the_high_end_while_the_lane_lives_and_from_the_low_end_otherwise() {
        let with_lane = claims(&[1, 2, 3, 4], true);
        // 第 1 片归通道。
        for _ in 0..3 {
            assert!(with_lane.register_worker());
        }
        assert!(
            !with_lane.register_worker(),
            "没有多余的分片，不再登记工作者"
        );
        assert_eq!(with_lane.claim_for_worker(), Some(4));
        assert_eq!(with_lane.claim_for_worker(), Some(3));

        let without = claims(&[2, 3, 4], false);
        assert!(without.register_worker());
        assert_eq!(without.claim_for_worker(), Some(2));
    }

    #[test]
    fn a_refusal_returns_the_part_and_closes_the_pool_to_workers_while_the_lane_lives() {
        let pool = claims(&[1, 2, 3], true);
        assert!(pool.register_worker());
        assert_eq!(pool.claim_for_worker(), Some(3));
        assert!(pool.refuse(3));
        assert!(pool.is_refused());
        assert!(pool.has_free(), "被拒的分片回到队列");
        assert!(!pool.register_worker(), "来源拒绝并发后不再开新连接");
        assert!(!pool.workers_may_claim());
        // 通道结束后队列重新对工作者开放。
        pool.end_lane();
        assert!(pool.workers_may_claim());
        assert!(pool.register_worker());
        assert_eq!(pool.claim_for_worker(), Some(2), "没有通道时从低端取");
    }

    #[test]
    fn closed_to_workers_needs_both_a_live_lane_and_a_refusal() {
        let pool = claims(&[1, 2, 3], true);
        assert!(!pool.closed_to_workers(), "还没有被拒绝过");
        assert!(pool.register_worker());
        assert_eq!(pool.claim_for_worker(), Some(3));
        assert!(pool.refuse(3));
        assert!(pool.closed_to_workers());
        pool.end_lane();
        assert!(!pool.closed_to_workers(), "通道结束后工作者重新可以取");

        let no_lane = claims(&[1, 2], false);
        assert!(!no_lane.closed_to_workers(), "没有通道就谈不上交给通道");
    }

    /// 分片一回到队列，通道就能认领它并在同一路径上建自己的暂存文件：退回之前，工作者的暂存文件必须已经删掉
    /// （否则 `Slot` 的清理会删掉通道刚建的文件）。通道认领到分片的那一刻，旧文件必须已经不在。
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn hand_back_removes_the_staged_file_before_the_lane_can_take_the_part() {
        let pool = claims(&[1, 2], true);
        assert!(pool.register_worker());
        assert_eq!(pool.claim_for_worker(), Some(2));
        let ledger = crate::ledger::DiskLedger::new(64);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("2");
        tokio::fs::write(&path, b"staged by the worker")
            .await
            .unwrap();
        let slot = Slot::new(path.clone(), ledger.try_reserve(32).unwrap());
        let waiting = tokio::spawn({
            let (pool, path) = (Arc::clone(&pool), path.clone());
            async move { (pool.lane_decide(2).await, path.exists()) }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiting.is_finished(), "分片正被请求，通道在等");

        assert!(pool.hand_back(slot, 2).await);
        let (decision, staged_file_exists) = waiting.await.unwrap();
        assert_eq!(decision, Frontier::Take);
        assert!(!staged_file_exists, "通道拿到分片时，工作者的暂存文件还在");
        assert_eq!(ledger.reserved(), 0, "预留随暂存文件一起还回账本");
    }

    #[tokio::test]
    async fn hand_back_to_a_finished_lane_discards_the_slot_and_reports_failure() {
        let pool = claims(&[1, 2], true);
        assert!(pool.register_worker());
        assert_eq!(pool.claim_for_worker(), Some(2));
        pool.end_lane();
        let ledger = crate::ledger::DiskLedger::new(64);
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("2");
        tokio::fs::write(&path, b"x").await.unwrap();
        let slot = Slot::new(path.clone(), ledger.try_reserve(32).unwrap());

        assert!(!pool.hand_back(slot, 2).await, "通道已结束，分片没有退回");
        assert!(!path.exists());
        assert_eq!(ledger.reserved(), 0);
    }

    #[test]
    fn a_refusal_after_the_lane_ended_is_not_absorbed() {
        let pool = claims(&[1, 2], true);
        assert!(pool.register_worker());
        assert_eq!(pool.claim_for_worker(), Some(2));
        pool.end_lane();
        assert!(!pool.refuse(2), "通道已结束，拒绝按原有规则失败");
        assert!(!pool.is_refused());
    }

    #[tokio::test]
    async fn the_lane_meets_a_confirmed_worker_and_stops() {
        let pool = claims(&[1, 2, 3], true);
        assert!(pool.register_worker());
        assert_eq!(pool.claim_for_worker(), Some(3));
        pool.confirm(3);
        assert_eq!(pool.lane_decide(2).await, Frontier::Take);
        assert_eq!(pool.lane_decide(3).await, Frontier::Stop);
    }

    #[tokio::test]
    async fn the_lane_waits_for_an_unconfirmed_claim_and_takes_it_when_the_source_refuses() {
        let pool = claims(&[1, 2], true);
        assert!(pool.register_worker());
        assert_eq!(pool.claim_for_worker(), Some(2));
        let waiting = tokio::spawn({
            let pool = Arc::clone(&pool);
            async move { pool.lane_decide(2).await }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(
            !waiting.is_finished(),
            "请求还没有结果，通道不能当作已有人在取"
        );
        assert!(pool.refuse(2));
        assert_eq!(waiting.await.unwrap(), Frontier::Take);
    }

    #[tokio::test]
    async fn without_a_refusal_the_lane_stops_where_it_meets_a_worker() {
        let pool = claims(&[1, 2, 3, 4], true);
        assert!(pool.register_worker());
        assert_eq!(pool.claim_for_worker(), Some(4));
        pool.confirm(4);
        assert_eq!(pool.lane_decide(2).await, Frontier::Take);
        assert_eq!(pool.lane_decide(3).await, Frontier::Take);
        assert_eq!(pool.lane_decide(4).await, Frontier::Stop);
    }

    #[tokio::test]
    async fn after_a_refusal_the_lane_reads_past_parts_others_hold_while_parts_remain_ahead() {
        let pool = claims(&[1, 2, 3, 4, 5], true);
        for _ in 0..3 {
            assert!(pool.register_worker());
        }
        assert_eq!(pool.claim_for_worker(), Some(5));
        assert_eq!(pool.claim_for_worker(), Some(4));
        assert_eq!(pool.claim_for_worker(), Some(3));
        pool.confirm(4);
        pool.confirm(3);
        assert!(pool.refuse(5));
        // 第 2 片在队列里；第 3、4 片别人在取、但后面（第 5 片）还有可取的分片：读过去；第 5 片归通道。
        assert_eq!(pool.lane_decide(2).await, Frontier::Take);
        assert_eq!(pool.lane_decide(3).await, Frontier::Skip);
        assert_eq!(pool.lane_decide(4).await, Frontier::Skip);
        assert_eq!(pool.lane_decide(5).await, Frontier::Take);
        // 队列空了、也没有分片在被请求：没有什么可读的了。
        assert_eq!(pool.lane_decide(6).await, Frontier::Stop);
    }

    #[test]
    fn a_part_given_back_returns_to_the_queue_for_the_workers() {
        let pool = claims(&[1, 2], false);
        assert!(pool.register_worker());
        assert_eq!(pool.claim_for_worker(), Some(1));
        pool.give_back(1);
        assert!(pool.has_free());
        assert!(pool.register_worker());
        assert_eq!(pool.claim_for_worker(), Some(1));
    }
}
