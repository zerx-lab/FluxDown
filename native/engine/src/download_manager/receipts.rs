//! 结束回执的收取。事件循环与删除共用同一个接收端：删除先取出的回执按原顺序留给事件循环。

use std::collections::VecDeque;

use tokio::sync::mpsc::Receiver;
use tokio::time::Instant;

use super::{TaskDone, TaskDonePhase};
use crate::downloader::outcome::WorkerOutcome;

pub(crate) struct Receipts {
    pub(super) rx: Option<Receiver<TaskDone>>,
    early: VecDeque<TaskDone>,
}

impl Receipts {
    pub(super) fn new(rx: Receiver<TaskDone>) -> Self {
        Self {
            rx: Some(rx),
            early: VecDeque::new(),
        }
    }

    /// 可安全取消。发送端由 manager 持有，通道不会关闭；真关闭时挂起而不是空转。
    pub(crate) async fn next(&mut self) -> TaskDone {
        if let Some(done) = self.early.pop_front() {
            return done;
        }
        if let Some(rx) = &mut self.rx
            && let Some(done) = rx.recv().await
        {
            return done;
        }
        std::future::pending().await
    }

    /// actor 自己产生的回执：不能走通道，满了没有别人来取。
    pub(super) fn push(&mut self, done: TaskDone) {
        self.early.push_back(done);
    }

    pub(crate) fn try_next(&mut self) -> Option<TaskDone> {
        self.early
            .pop_front()
            .or_else(|| self.rx.as_mut()?.try_recv().ok())
    }

    /// 等待 worker 退出时仍须给它的终态回执腾出通道容量。
    /// 只读通道，不重放 early；原有回执与新到回执按顺序交回事件循环。
    pub(super) async fn collect_while<T>(&mut self, wait: impl Future<Output = T>) -> T {
        let Some(rx) = &mut self.rx else {
            return wait.await;
        };
        tokio::pin!(wait);
        loop {
            tokio::select! {
                biased;
                result = &mut wait => return result,
                Some(done) = rx.recv() => self.early.push_back(done),
            }
        }
    }

    /// 把已到达的回执取进内存，供按任务查询。
    pub(super) fn drain(&mut self) {
        if let Some(rx) = &mut self.rx {
            while let Ok(done) = rx.try_recv() {
                self.early.push_back(done);
            }
        }
    }

    /// 等这一轮的结束回执到达；超过 `deadline` 返回 `false`。
    pub(super) async fn wait_finished(
        &mut self,
        task_id: &str,
        generation: u64,
        deadline: Instant,
    ) -> bool {
        loop {
            self.drain();
            if self.finished_mut(task_id, generation).is_some() {
                return true;
            }
            let Some(rx) = &mut self.rx else {
                return false;
            };
            match tokio::time::timeout_at(deadline, rx.recv()).await {
                Ok(Some(done)) => self.early.push_back(done),
                Ok(None) | Err(_) => return false,
            }
        }
    }

    /// 已取进内存、尚未处理的结束结果。
    pub(super) fn finished_mut(
        &mut self,
        task_id: &str,
        generation: u64,
    ) -> Option<&mut WorkerOutcome> {
        self.early.iter_mut().find_map(|done| {
            if done.task_id != task_id || done.generation != generation {
                return None;
            }
            match &mut done.phase {
                TaskDonePhase::Finished(outcome) => Some(outcome),
                _ => None,
            }
        })
    }
}
