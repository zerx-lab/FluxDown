//! 命名队列的内存状态：等待起跑的任务、队列设置缓存、已发布的排队顺序和占用边沿。
//!
//! 谁在运行由运行登记表回答，占用集合由调用方算好传入。

use std::collections::{HashMap, HashSet, VecDeque};

use super::{QueuedTask, is_bt_url};
use crate::model::QueueInfo;
use crate::queue_order::{QueueOrderDelta, QueueOrderPublisher};

#[derive(Default)]
pub(super) struct QueueState {
    /// 等待空槽的任务（FIFO）。
    pub(super) pending: PendingQueue,
    /// 队列设置（queue_id → 设置），每次增删改队列都与库同步。
    pub(super) settings: HashMap<String, QueueInfo>,
    /// 高频创建 / 完成只标脏；宿主节拍合并发布顺序差异。
    reordered: bool,
    /// 上次已发布的排队顺序。
    published: QueueOrderPublisher,
    /// 上次判定时有活跃或待启动任务的队列（`queue.started` / `queue.drained` 边沿）。
    occupied: HashSet<String>,
    /// 正在成批停下又起跑任务：暂缓重算占用，中间的空档不是队列清空。
    pub(super) occupancy_held: bool,
}

impl QueueState {
    /// 队列自身的下载限速（KB/s）；未设限速或未知队列为 0。
    pub(super) fn speed_limit_kbps(&self, queue_id: &str) -> i64 {
        self.settings
            .get(queue_id)
            .map_or(0, |queue| queue.speed_limit_kbps.max(0))
    }

    pub(super) fn mark_reordered(&mut self) {
        self.reordered = true;
    }

    pub(super) const fn is_reordered(&self) -> bool {
        self.reordered
    }

    /// 取相对上次发布的顺序差异，并把它记为已发布。
    pub(super) fn publish_order(&mut self) -> QueueOrderDelta {
        self.reordered = false;
        self.published
            .diff(self.pending.iter().map(|queued| queued.task_id.as_str()))
    }

    /// 登记占用；此前空闲时返回 `true`。
    pub(super) fn occupy(&mut self, queue_id: &str) -> bool {
        !self.occupied.contains(queue_id) && self.occupied.insert(queue_id.to_owned())
    }

    /// 换成最新的占用集合，返回（清空的队列，新占用的队列）。
    pub(super) fn set_occupied(&mut self, occupied: HashSet<String>) -> (Vec<String>, Vec<String>) {
        let drained = self.occupied.difference(&occupied).cloned().collect();
        let started = occupied.difference(&self.occupied).cloned().collect();
        self.occupied = occupied;
        (drained, started)
    }

    #[cfg(test)]
    pub(super) const fn occupied(&self) -> &HashSet<String> {
        &self.occupied
    }
}

/// [`PendingQueue`] 的增量聚合计数。
#[derive(Default)]
struct PendingCounts {
    /// 队列 ID → 排队项数（计数为 0 的队列不留键）。
    per_queue: HashMap<String, usize>,
    /// BT 项数（`is_bt_url` 或携带 .torrent 字节）。
    bt_items: usize,
    /// 仅按 URL 判定的 BT 项数（磁力 / .torrent 链接）。
    bt_url_items: usize,
}

impl PendingCounts {
    fn add(&mut self, queued: &QueuedTask) {
        match self.per_queue.get_mut(queued.queue_id.as_str()) {
            Some(count) => *count += 1,
            None => {
                self.per_queue.insert(queued.queue_id.clone(), 1);
            }
        }
        let url_bt = is_bt_url(&queued.url);
        self.bt_url_items += usize::from(url_bt);
        self.bt_items += usize::from(url_bt || !queued.torrent_file_bytes.is_empty());
    }

    fn sub(&mut self, queued: &QueuedTask) {
        match self.per_queue.get_mut(queued.queue_id.as_str()) {
            Some(count) if *count > 1 => *count -= 1,
            Some(_) => {
                self.per_queue.remove(queued.queue_id.as_str());
            }
            None => debug_assert!(false, "pending queue count underflow"),
        }
        let url_bt = is_bt_url(&queued.url);
        self.bt_url_items = self.bt_url_items.saturating_sub(usize::from(url_bt));
        self.bt_items = self
            .bt_items
            .saturating_sub(usize::from(url_bt || !queued.torrent_file_bytes.is_empty()));
    }
}

/// 排队等待启动的任务（FIFO）及增量维护的聚合计数。
///
/// 所有变更都经本类型的方法，入队 / 出队 / 删除 / 清空 / 队列迁移同步更新计数，
/// 因此「队列是否占用」「是否含 BT 项」「某队列排队项数」都是 O(队列数) 或 O(1)，
/// 不再随排队任务数（可达数十万）线性扫描。
#[derive(Default)]
pub(super) struct PendingQueue {
    items: VecDeque<QueuedTask>,
    counts: PendingCounts,
}

impl PendingQueue {
    pub(super) fn len(&self) -> usize {
        self.items.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub(super) fn iter(&self) -> std::collections::vec_deque::Iter<'_, QueuedTask> {
        self.items.iter()
    }

    pub(super) fn get(&self, index: usize) -> Option<&QueuedTask> {
        self.items.get(index)
    }

    /// 改排队项的请求字段。队列归属与 BT 判定字段参与聚合计数，不得经此修改。
    pub(super) fn get_mut(&mut self, task_id: &str) -> Option<&mut QueuedTask> {
        self.items.iter_mut().find(|q| q.task_id == task_id)
    }

    pub(super) fn reload_on_start(&mut self, task_id: &str) {
        if let Some(queued) = self.get_mut(task_id) {
            queued.is_resume = true;
        }
    }

    pub(super) fn push_back(&mut self, queued: QueuedTask) {
        self.counts.add(&queued);
        self.items.push_back(queued);
    }

    pub(super) fn push_front(&mut self, queued: QueuedTask) {
        self.counts.add(&queued);
        self.items.push_front(queued);
    }

    /// 队首（仅测试：断言 FIFO 头部）。
    #[cfg(test)]
    pub(super) fn front(&self) -> Option<&QueuedTask> {
        self.items.front()
    }

    /// 底层缓冲区切片（仅测试：断言满额 drain 不重建缓冲区）。
    #[cfg(test)]
    pub(super) fn as_slices(&self) -> (&[QueuedTask], &[QueuedTask]) {
        self.items.as_slices()
    }

    /// 弹出队首（仅测试：模拟队列项被取走）。
    #[cfg(test)]
    pub(super) fn pop_front(&mut self) -> Option<QueuedTask> {
        let queued = self.items.pop_front()?;
        self.counts.sub(&queued);
        Some(queued)
    }

    pub(super) fn remove(&mut self, index: usize) -> Option<QueuedTask> {
        let queued = self.items.remove(index)?;
        self.counts.sub(&queued);
        Some(queued)
    }

    pub(super) fn retain(&mut self, mut keep: impl FnMut(&QueuedTask) -> bool) {
        let counts = &mut self.counts;
        self.items.retain(|queued| {
            let kept = keep(queued);
            if !kept {
                counts.sub(queued);
            }
            kept
        });
    }

    pub(super) fn clear(&mut self) {
        self.items.clear();
        self.counts = PendingCounts::default();
    }

    /// 有排队项的队列 ID（O(队列数)）。
    pub(super) fn queue_ids(&self) -> impl Iterator<Item = &String> {
        self.counts.per_queue.keys()
    }

    /// 队列里是否含 BT 项（磁力 / .torrent 链接或携带 .torrent 字节）。
    pub(super) fn has_bt(&self) -> bool {
        self.counts.bt_items > 0
    }

    /// 队列里是否含磁力 / .torrent 链接项（仅按 URL 判定）。
    #[cfg(any(test, feature = "bt"))]
    pub(super) fn has_bt_url(&self) -> bool {
        self.counts.bt_url_items > 0
    }

    /// 属于 `queue_id` 的排队项数。
    pub(super) fn queued_in(&self, queue_id: &str) -> usize {
        self.counts.per_queue.get(queue_id).copied().unwrap_or(0)
    }

    /// 整体摘出 BT 项（保持相对顺序），其余项保留原顺序。
    pub(super) fn drain_bt(&mut self) -> Vec<QueuedTask> {
        let mut taken = Vec::with_capacity(self.counts.bt_items);
        let mut rest = VecDeque::with_capacity(self.items.len() - self.counts.bt_items);
        for queued in std::mem::take(&mut self.items) {
            if is_bt_url(&queued.url) || !queued.torrent_file_bytes.is_empty() {
                self.counts.sub(&queued);
                taken.push(queued);
            } else {
                rest.push_back(queued);
            }
        }
        self.items = rest;
        taken
    }

    /// 把仍在排队的 `task_id` 迁到 `queue_id`；命中返回 `true`（`task_id` 在队列中唯一）。
    pub(super) fn set_task_queue(&mut self, task_id: &str, queue_id: &str) -> bool {
        let Some(index) = self.items.iter().position(|q| q.task_id == task_id) else {
            return false;
        };
        let Some(entry) = self.items.get_mut(index) else {
            return false;
        };
        if entry.queue_id != queue_id {
            self.counts.sub(entry);
            entry.queue_id = queue_id.to_owned();
            self.counts.add(entry);
        }
        true
    }

    /// 把属于 `from` 的全部排队项改归 `to`（删除队列时回落主队列）。
    pub(super) fn reassign_queue(&mut self, from: &str, to: &str) {
        if from == to || self.queued_in(from) == 0 {
            return;
        }
        for entry in &mut self.items {
            if entry.queue_id == from {
                self.counts.sub(entry);
                entry.queue_id = to.to_owned();
                self.counts.add(entry);
            }
        }
    }

    /// 全量重算计数（仅测试：与增量计数对账）。
    #[cfg(test)]
    pub(super) fn counts_match_recount(&self) -> bool {
        let mut recount = PendingCounts::default();
        for queued in &self.items {
            recount.add(queued);
        }
        recount.per_queue == self.counts.per_queue
            && recount.bt_items == self.counts.bt_items
            && recount.bt_url_items == self.counts.bt_url_items
    }
}
