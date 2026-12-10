//! 节点磁盘账本：本进程内所有任务共享的「本地盘还能放多少字节」。
//!
//! 容量 = `tasks_dir` 所在盘的可用空间 − [`crate::fetch::DISK_RESERVE`]：启动时量一次，之后账本空闲（没有预留、
//! 没有等待者）时由 worker 重新量并用 [`DiskLedger::set_capacity`] 校正。HTTP 中转的每个在途分片
//! 在发出请求之前先预留它的长度，分片传完且暂存文件删除后归还；BT（引擎整文件落盘）在登记文件时按
//! 待取大小整任务预留。预留是 RAII：[`Reservation`] 一 drop 就归还，任务失败 / 取消 / 被中止都不会漏账。
//!
//! 等待式预留（[`DiskLedger::reserve`]、[`Reservation::grow`]）严格先来先服务：队首放不下时，后面更小的请求
//! 也不插队，大分片不会被源源不断的小预留饿死；[`DiskLedger::try_reserve`] 与 [`Reservation::try_grow`]
//! 同样遵守队列，队列里有人在等就报 [`ReserveError::Busy`]。

use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ReserveError {
    /// 请求的字节数大于账本总容量：等多久都不会有。
    #[error("需要 {requested} 字节，超过节点磁盘账本总量 {capacity} 字节")]
    ExceedsCapacity { requested: u64, capacity: u64 },
    /// 总容量够，但此刻被别的任务占着（或队列里有人先来）。
    #[error("需要 {requested} 字节，节点磁盘账本当前仅剩 {available} 字节")]
    Busy { requested: u64, available: u64 },
    /// 等待期间任务被取消。
    #[error("等待磁盘账本时任务被取消")]
    Canceled,
}

struct Waiter {
    ticket: u64,
    bytes: u64,
    /// 授予时发 `Ok(())`（预留已经记账）；容量缩小到放不下时发 `Err(ExceedsCapacity)`。
    grant: oneshot::Sender<Result<(), ReserveError>>,
}

struct State {
    capacity: u64,
    reserved: u64,
    next_ticket: u64,
    waiters: VecDeque<Waiter>,
}

struct Shared {
    state: Mutex<State>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 队首能放下就依次授予；授予时直接记账，等待方醒来时预留已经生效。
    fn grant_waiters(state: &mut State) {
        while let Some(front) = state.waiters.front() {
            if front.bytes > state.capacity.saturating_sub(state.reserved) {
                break;
            }
            let Some(waiter) = state.waiters.pop_front() else {
                break;
            };
            state.reserved = state.reserved.saturating_add(waiter.bytes);
            if waiter.grant.send(Ok(())).is_err() {
                // 等待方已经走了（取消 / future 被丢弃）：它的 `PendingGuard` 发现自己不在队列里，会把这笔归还。
                tracing::trace!(
                    bytes = waiter.bytes,
                    "ledger grant raced with a dropped waiter"
                );
            }
        }
    }

    fn release(&self, bytes: u64) {
        if bytes == 0 {
            return;
        }
        let mut state = self.lock();
        state.reserved = state.reserved.saturating_sub(bytes);
        Self::grant_waiters(&mut state);
    }

    /// 排队等 `bytes` 字节：返回时这笔已经记进 `reserved`。可以放心在 `select!` 里被丢弃：排队位置与已授予
    /// 但未取走的预留都会随 future 一起归还。`total` 是这次预留完成后调用方持有的总量（`bytes` 加上它已有的部分），
    /// 超过账本总容量就立即报 `ExceedsCapacity`，等多久都不会有。
    async fn acquire(
        self: &Arc<Self>,
        bytes: u64,
        total: u64,
        cancel: &CancellationToken,
    ) -> Result<(), ReserveError> {
        let (grant, granted) = oneshot::channel();
        let ticket = {
            let mut state = self.lock();
            if total > state.capacity {
                return Err(ReserveError::ExceedsCapacity {
                    requested: total,
                    capacity: state.capacity,
                });
            }
            if state.waiters.is_empty() && bytes <= state.capacity.saturating_sub(state.reserved) {
                state.reserved = state.reserved.saturating_add(bytes);
                return Ok(());
            }
            let ticket = state.next_ticket;
            state.next_ticket = state.next_ticket.wrapping_add(1);
            state.waiters.push_back(Waiter {
                ticket,
                bytes,
                grant,
            });
            ticket
        };
        let mut pending = PendingGuard {
            shared: Arc::clone(self),
            ticket,
            bytes,
            granted,
            armed: true,
        };
        let outcome = tokio::select! {
            outcome = &mut pending.granted => Some(outcome),
            () = cancel.cancelled() => None,
        };
        // 不论哪种结果，这里往后 `pending` 都不再有事可做：授予已经交给调用方，其余情形没有占用。
        match outcome {
            Some(Ok(Ok(()))) => {
                pending.armed = false;
                Ok(())
            }
            // 容量被调小、这笔再也放不下：排队位置已经被取走，没有占用。
            Some(Ok(Err(error))) => {
                pending.armed = false;
                Err(error)
            }
            // 发送端只会在授予 / 容量调小时消费；走到这里说明账本被整体销毁，等待没有意义。
            Some(Err(_)) => {
                pending.armed = false;
                Err(ReserveError::Canceled)
            }
            None => Err(ReserveError::Canceled),
        }
    }
}

/// 进程内共享的磁盘账本（克隆共享同一份账）。
#[derive(Clone)]
pub struct DiskLedger {
    shared: Arc<Shared>,
}

impl DiskLedger {
    #[must_use]
    pub fn new(capacity: u64) -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(State {
                    capacity,
                    reserved: 0,
                    next_ticket: 0,
                    waiters: VecDeque::new(),
                }),
            }),
        }
    }

    /// 总容量。
    #[must_use]
    pub fn capacity(&self) -> u64 {
        self.shared.lock().capacity
    }

    /// 校正总容量（磁盘可用空间的重新测量值）。已生效的预留不受影响；变大时队首可能放得下了，立即授予；
    /// 变小到某个等待者再也放不下时，该等待者以 [`ReserveError::ExceedsCapacity`] 结束。
    pub fn set_capacity(&self, capacity: u64) {
        let mut state = self.shared.lock();
        state.capacity = capacity;
        let (fits, oversize): (VecDeque<Waiter>, VecDeque<Waiter>) =
            std::mem::take(&mut state.waiters)
                .into_iter()
                .partition(|waiter| waiter.bytes <= capacity);
        state.waiters = fits;
        for waiter in oversize {
            let error = ReserveError::ExceedsCapacity {
                requested: waiter.bytes,
                capacity,
            };
            if waiter.grant.send(Err(error)).is_err() {
                tracing::trace!(
                    bytes = waiter.bytes,
                    "ledger oversize notice raced with a dropped waiter"
                );
            }
        }
        Shared::grant_waiters(&mut state);
    }

    /// 已被预留的字节数。
    #[must_use]
    pub fn reserved(&self) -> u64 {
        self.shared.lock().reserved
    }

    /// 当前还能预留的字节数。
    #[must_use]
    pub fn available(&self) -> u64 {
        let state = self.shared.lock();
        state.capacity.saturating_sub(state.reserved)
    }

    /// 正在排队等待的请求数。
    #[must_use]
    pub fn waiters(&self) -> usize {
        self.shared.lock().waiters.len()
    }

    /// 账本空闲：没有任何预留，也没有等待者。
    #[must_use]
    pub fn is_idle(&self) -> bool {
        let state = self.shared.lock();
        state.reserved == 0 && state.waiters.is_empty()
    }

    /// 立即预留；放不下不等待。队列里有人在等时也算放不下（不插队）。
    ///
    /// # Errors
    /// [`ReserveError::ExceedsCapacity`] / [`ReserveError::Busy`]。
    pub fn try_reserve(&self, bytes: u64) -> Result<Reservation, ReserveError> {
        let mut state = self.shared.lock();
        if bytes > state.capacity {
            return Err(ReserveError::ExceedsCapacity {
                requested: bytes,
                capacity: state.capacity,
            });
        }
        let available = state.capacity.saturating_sub(state.reserved);
        if bytes > available || !state.waiters.is_empty() {
            return Err(ReserveError::Busy {
                requested: bytes,
                available,
            });
        }
        state.reserved = state.reserved.saturating_add(bytes);
        drop(state);
        Ok(Reservation {
            shared: Arc::clone(&self.shared),
            bytes,
        })
    }

    /// 预留；暂时放不下就排队等待，`cancel` 触发时放弃。可以放心在 `select!` 里被丢弃：排队位置与已授予
    /// 但未取走的预留都会随 future 一起归还。
    ///
    /// # Errors
    /// [`ReserveError::ExceedsCapacity`]（立即返回，等待没有意义）/ [`ReserveError::Canceled`]。
    pub async fn reserve(
        &self,
        bytes: u64,
        cancel: &CancellationToken,
    ) -> Result<Reservation, ReserveError> {
        self.shared.acquire(bytes, bytes, cancel).await?;
        Ok(Reservation {
            shared: Arc::clone(&self.shared),
            bytes,
        })
    }
}

/// 排队中的等待方：future 被丢弃时离队；若此前已被授予却没来得及取走，把预留还回去。
struct PendingGuard {
    shared: Arc<Shared>,
    ticket: u64,
    bytes: u64,
    granted: oneshot::Receiver<Result<(), ReserveError>>,
    armed: bool,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        // 持锁读结果：授予 / 离队都在同一把锁下发生，这里看到的状态是一致的。
        let mut state = self.shared.lock();
        match self.granted.try_recv() {
            // 已经授予并记过账，却没来得及取走：还回去。
            Ok(Ok(())) => {
                state.reserved = state.reserved.saturating_sub(self.bytes);
                Shared::grant_waiters(&mut state);
            }
            // 容量调小时被请出了队列，没有记账。
            Ok(Err(_)) | Err(oneshot::error::TryRecvError::Closed) => {}
            // 还在排队：离队，后面的请求可能放得下了。
            Err(oneshot::error::TryRecvError::Empty) => {
                if let Some(position) = state
                    .waiters
                    .iter()
                    .position(|waiter| waiter.ticket == self.ticket)
                {
                    state.waiters.remove(position);
                }
                Shared::grant_waiters(&mut state);
            }
        }
    }
}

/// 一笔已生效的预留；drop 即归还。
pub struct Reservation {
    shared: Arc<Shared>,
    bytes: u64,
}

impl Reservation {
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// 在已有预留上再追加 `extra` 字节（长度未知的来源边收边涨）。不等待，也不插队。
    ///
    /// # Errors
    /// 追加后总量超过账本容量 / 当前放不下。
    pub fn try_grow(&mut self, extra: u64) -> Result<(), ReserveError> {
        let total = self.bytes.saturating_add(extra);
        let mut state = self.shared.lock();
        if total > state.capacity {
            return Err(ReserveError::ExceedsCapacity {
                requested: total,
                capacity: state.capacity,
            });
        }
        let available = state.capacity.saturating_sub(state.reserved);
        if extra > available || !state.waiters.is_empty() {
            return Err(ReserveError::Busy {
                requested: extra,
                available,
            });
        }
        state.reserved = state.reserved.saturating_add(extra);
        self.bytes = total;
        Ok(())
    }

    /// 在已有预留上再追加 `extra` 字节；暂时放不下就排队等待（与 [`DiskLedger::reserve`] 同一个先来先服务的
    /// 队列），`cancel` 触发时放弃，已有的预留不变。可以放心在 `select!` 里被丢弃。
    ///
    /// 等待期间已有的预留一直占着，调用方不能无限等：两个都握着一半容量、都在等对方让出的任务只能靠调用方的
    /// 等待上限解开。
    ///
    /// # Errors
    /// 追加后总量超过账本容量（立即返回）/ [`ReserveError::Canceled`]。
    pub async fn grow(
        &mut self,
        extra: u64,
        cancel: &CancellationToken,
    ) -> Result<(), ReserveError> {
        let total = self.bytes.saturating_add(extra);
        self.shared.acquire(extra, total, cancel).await?;
        // `acquire` 返回时这笔已经记账，且这里到 `bytes` 更新之间没有 await 点：不会被丢弃在半途。
        self.bytes = total;
        Ok(())
    }

    /// 把预留缩到 `bytes`（已经不会再用到的部分立刻归还）；不会放大。
    pub fn shrink_to(&mut self, bytes: u64) {
        if bytes >= self.bytes {
            return;
        }
        let surplus = self.bytes - bytes;
        self.bytes = bytes;
        self.shared.release(surplus);
    }
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.shared.release(self.bytes);
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn reservations_are_returned_on_drop() {
        let ledger = DiskLedger::new(100);
        let first = ledger.try_reserve(60).unwrap();
        assert_eq!((ledger.reserved(), ledger.available()), (60, 40));
        let second = ledger.try_reserve(40).unwrap();
        assert_eq!(ledger.available(), 0);
        drop(first);
        assert_eq!(ledger.available(), 60);
        drop(second);
        assert_eq!(ledger.reserved(), 0);
    }

    #[test]
    fn oversize_is_distinguished_from_temporarily_busy() {
        let ledger = DiskLedger::new(100);
        let _held = ledger.try_reserve(70).unwrap();
        assert_eq!(
            ledger.try_reserve(101).err(),
            Some(ReserveError::ExceedsCapacity {
                requested: 101,
                capacity: 100
            })
        );
        assert_eq!(
            ledger.try_reserve(40).err(),
            Some(ReserveError::Busy {
                requested: 40,
                available: 30
            })
        );
        assert!(ledger.try_reserve(30).is_ok());
    }

    #[test]
    fn grow_and_shrink_adjust_one_reservation() {
        let ledger = DiskLedger::new(100);
        let mut held = ledger.try_reserve(10).unwrap();
        held.try_grow(50).unwrap();
        assert_eq!((held.bytes(), ledger.reserved()), (60, 60));
        assert!(matches!(
            held.try_grow(41),
            Err(ReserveError::ExceedsCapacity { .. })
        ));
        let other = ledger.try_reserve(30).unwrap();
        assert!(matches!(held.try_grow(20), Err(ReserveError::Busy { .. })));
        drop(other);
        held.shrink_to(25);
        assert_eq!((held.bytes(), ledger.available()), (25, 75));
        held.shrink_to(90);
        assert_eq!(held.bytes(), 25, "shrink_to 不会放大");
        drop(held);
        assert_eq!(ledger.reserved(), 0);
    }

    #[tokio::test]
    async fn waiters_are_served_in_arrival_order_without_overtaking() {
        let ledger = DiskLedger::new(100);
        let cancel = CancellationToken::new();
        let held = ledger.try_reserve(100).unwrap();

        let big = {
            let ledger = ledger.clone();
            let cancel = cancel.clone();
            tokio::spawn(async move { ledger.reserve(80, &cancel).await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        // 队首（80）放不下时，后来的小请求也不能插队，try_reserve 同样让路。
        assert!(matches!(
            ledger.try_reserve(1),
            Err(ReserveError::Busy { .. })
        ));
        let small = {
            let ledger = ledger.clone();
            let cancel = cancel.clone();
            tokio::spawn(async move { ledger.reserve(10, &cancel).await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!big.is_finished() && !small.is_finished());

        drop(held);
        let big = big.await.unwrap().unwrap();
        let small = small.await.unwrap().unwrap();
        assert_eq!((big.bytes(), small.bytes()), (80, 10));
        assert_eq!(ledger.reserved(), 90);
    }

    #[tokio::test]
    async fn cancelling_a_wait_leaves_the_queue_and_unblocks_followers() {
        let ledger = DiskLedger::new(100);
        let held = ledger.try_reserve(90).unwrap();

        let cancel_first = CancellationToken::new();
        let first = {
            let ledger = ledger.clone();
            let cancel = cancel_first.clone();
            tokio::spawn(async move { ledger.reserve(50, &cancel).await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        let never = CancellationToken::new();
        let second = {
            let ledger = ledger.clone();
            let cancel = never.clone();
            tokio::spawn(async move { ledger.reserve(5, &cancel).await })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!second.is_finished(), "队首在等时后来的不插队");

        cancel_first.cancel();
        assert_eq!(first.await.unwrap().err(), Some(ReserveError::Canceled));
        // 队首离队后，放得下的后继立刻获批；被取消的等待没有留下任何占用。
        let second = second.await.unwrap().unwrap();
        assert_eq!(ledger.reserved(), 95);
        drop((held, second));
        assert_eq!(ledger.reserved(), 0);
    }

    #[tokio::test]
    async fn dropping_a_wait_future_never_leaks_bytes() {
        let ledger = DiskLedger::new(100);
        let cancel = CancellationToken::new();
        let held = ledger.try_reserve(100).unwrap();
        for _ in 0..20 {
            let wait = ledger.reserve(60, &cancel);
            // 排队后立刻被丢弃（select! 里别的分支先完成的情形）。
            assert!(
                tokio::time::timeout(Duration::from_millis(1), wait)
                    .await
                    .is_err()
            );
        }
        drop(held);
        assert_eq!(ledger.reserved(), 0);
        assert_eq!(ledger.available(), 100);
        assert!(ledger.try_reserve(100).is_ok());
    }

    #[tokio::test]
    async fn oversize_wait_fails_immediately() {
        let ledger = DiskLedger::new(100);
        let cancel = CancellationToken::new();
        assert_eq!(
            ledger.reserve(101, &cancel).await.err(),
            Some(ReserveError::ExceedsCapacity {
                requested: 101,
                capacity: 100
            })
        );
    }

    #[tokio::test]
    async fn growing_waits_in_the_same_queue_and_keeps_the_existing_reservation() {
        let ledger = DiskLedger::new(100);
        let cancel = CancellationToken::new();
        let mut mine = ledger.try_reserve(40).unwrap();
        let other = ledger.try_reserve(55).unwrap();
        // 放不下：try_grow 立即 Busy，grow 排队等。
        assert!(matches!(mine.try_grow(20), Err(ReserveError::Busy { .. })));
        let waiting = tokio::spawn({
            let cancel = cancel.clone();
            async move {
                let outcome = mine.grow(20, &cancel).await;
                (outcome, mine)
            }
        });
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!waiting.is_finished());
        assert_eq!(ledger.waiters(), 1);
        drop(other);
        let (outcome, mine) = waiting.await.unwrap();
        outcome.unwrap();
        assert_eq!((mine.bytes(), ledger.reserved()), (60, 60));
        assert_eq!(ledger.waiters(), 0);
    }

    #[tokio::test]
    async fn a_cancelled_grow_changes_nothing() {
        let ledger = DiskLedger::new(100);
        let cancel = CancellationToken::new();
        let mut mine = ledger.try_reserve(40).unwrap();
        let _other = ledger.try_reserve(55).unwrap();
        {
            let wait = mine.grow(20, &cancel);
            tokio::pin!(wait);
            assert!(
                tokio::time::timeout(Duration::from_millis(20), &mut wait)
                    .await
                    .is_err()
            );
            cancel.cancel();
            assert_eq!(wait.await.err(), Some(ReserveError::Canceled));
        }
        assert_eq!(
            (mine.bytes(), ledger.reserved(), ledger.waiters()),
            (40, 95, 0)
        );
    }

    #[tokio::test]
    async fn growing_past_the_total_capacity_fails_immediately() {
        let ledger = DiskLedger::new(100);
        let cancel = CancellationToken::new();
        let mut mine = ledger.try_reserve(40).unwrap();
        assert_eq!(
            mine.grow(61, &cancel).await.err(),
            Some(ReserveError::ExceedsCapacity {
                requested: 101,
                capacity: 100
            })
        );
        assert_eq!(mine.bytes(), 40);
    }

    #[tokio::test]
    async fn raising_the_capacity_grants_the_queue_and_lowering_it_evicts_what_no_longer_fits() {
        let ledger = DiskLedger::new(0);
        let cancel = CancellationToken::new();
        assert!(ledger.is_idle());
        let first = tokio::spawn({
            let (ledger, cancel) = (ledger.clone(), cancel.clone());
            async move { ledger.reserve(30, &cancel).await }
        });
        // 容量 0：30 字节永远放不下，立即报 ExceedsCapacity。
        assert_eq!(
            first.await.unwrap().err(),
            Some(ReserveError::ExceedsCapacity {
                requested: 30,
                capacity: 0
            })
        );

        ledger.set_capacity(50);
        let held = ledger.try_reserve(50).unwrap();
        let queued = tokio::spawn({
            let (ledger, cancel) = (ledger.clone(), cancel.clone());
            async move { ledger.reserve(30, &cancel).await }
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!ledger.is_idle());
        // 容量缩到 20：排队的 30 再也放不下，以 ExceedsCapacity 结束，不占账。
        ledger.set_capacity(20);
        assert_eq!(
            queued.await.unwrap().err(),
            Some(ReserveError::ExceedsCapacity {
                requested: 30,
                capacity: 20
            })
        );
        assert_eq!(ledger.waiters(), 0);
        assert_eq!(ledger.reserved(), 50, "已生效的预留不受容量下调影响");

        // 容量放大：队首立刻获批（先放到 40：30 字节放得进总量、但被已有的 50 占着，只能排队）。
        ledger.set_capacity(40);
        let again = tokio::spawn({
            let (ledger, cancel) = (ledger.clone(), cancel.clone());
            async move { ledger.reserve(30, &cancel).await }
        });
        tokio::time::sleep(Duration::from_millis(30)).await;
        assert!(!again.is_finished());
        ledger.set_capacity(100);
        let again = again.await.unwrap().unwrap();
        assert_eq!(ledger.reserved(), 80);
        drop((held, again));
        assert!(ledger.is_idle());
    }
}
