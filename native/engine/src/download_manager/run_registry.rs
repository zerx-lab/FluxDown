//! 运行登记：世代、活跃、停止中、等待答复与并发占用。
//!
//! 一个任务同一时刻最多一个 writer：旧 worker 的结束回执到达前 [`RunRegistry::begin`]
//! 拒绝新一轮。这里只有内存状态，不接触数据库、事件、插件与进度。

use std::collections::HashMap;
use std::sync::Arc;

use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use super::{ActiveRequestIdentity, SiteUserAgentRules};

/// 占着登记的一轮运行。
pub(super) struct ActiveRun {
    /// Cancellation token — call `.cancel()` to request graceful shutdown.
    pub(super) token: CancellationToken,
    /// Generation-bound recording control: save, preserve or delete before cancelling reads.
    pub(super) recording: Option<crate::recording::Control>,
    /// Monotonic spawn generation — used to ignore stale `TaskDone` signals.
    pub(super) generation: u64,
    /// `None` while the run is only a placeholder: nothing has been spawned yet.
    pub(super) handle: Option<JoinHandle<()>>,
    /// BT tasks are excluded from the HTTP/FTP concurrency counters.
    pub(super) is_bt: bool,
    /// Named queue this task belongs to (empty string = default queue).
    pub(super) queue_id: String,
    /// Site UA defaults captured by this download generation.
    pub(super) site_user_agent_rules: SiteUserAgentRules,
    pub(super) active_identity: Option<Arc<ActiveRequestIdentity>>,
    /// 正等待「文件已存在」答复：仍受暂停 / 删除 / 恢复守卫约束，但不占并发槽。
    pub(super) awaiting_decision: bool,
}

/// 已要求停止、但 worker 还没写完缓冲与最终进度的一轮运行。
///
/// Resume requests are latched here so a new generation cannot open the same
/// temporary file until the cancelled generation has fully stopped.
pub(super) struct StoppingRun {
    pub(super) generation: u64,
    pub(super) handle: Option<JoinHandle<()>>,
    pub(super) recording: Option<crate::recording::Control>,
    pub(super) intent: StopIntent,
    pub(super) notify: bool,
    pub(super) resume_requested: bool,
    /// worker 句柄已交给会话重建作业：`handle` 为空不代表它已退出。
    pub(super) handed_off: bool,
    /// 挂起恢复的 HTTP / FTP 任务继续占用全局与队列并发槽位，见 [`RunRegistry::occupancy`]。
    pub(super) queue_id: String,
    pub(super) is_bt: bool,
}

impl StoppingRun {
    /// 暂停直播录制就是「停止并保存」：没保存成必须告诉用户，不能显示成普通暂停。
    pub(super) fn reports_failure(&self) -> bool {
        self.recording.is_some() && self.intent == StopIntent::Pause && !self.resume_requested
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StopIntent {
    Pause,
    /// 删除没能完成，记录转为暂停。worker 是被丢弃的，迟到的失败按暂停收尾。
    Undeleted,
}

/// 新一轮的登记信息；世代由登记表分配。
pub(super) struct NewRun {
    pub(super) token: CancellationToken,
    pub(super) is_bt: bool,
    pub(super) queue_id: String,
    pub(super) site_user_agent_rules: SiteUserAgentRules,
}

/// 上一轮的 writer 尚未退出。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum RunBusy {
    Active,
    Stopping,
    /// 引擎正在停机，不再接受新一轮。
    Closed,
}

/// [`RunRegistry::stop`] 之后是否还有 worker 要等。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Stopped {
    /// 只有占位，已经没有 writer。
    Idle,
    /// worker 仍在收尾，由它的结束回执确认暂停。
    Flushing,
}

#[derive(Default)]
pub(super) struct RunRegistry {
    closed: bool,
    generation: u64,
    active: HashMap<String, ActiveRun>,
    stopping: HashMap<String, StoppingRun>,
}

impl RunRegistry {
    /// 登记新一轮并返回其世代。没有 worker 的占位可被取代（插件解析后再入）。
    pub(super) fn begin(&mut self, task_id: &str, run: NewRun) -> Result<u64, RunBusy> {
        if self.closed {
            return Err(RunBusy::Closed);
        }
        if self.stopping.contains_key(task_id) {
            return Err(RunBusy::Stopping);
        }
        if self.active.get(task_id).is_some_and(|r| r.handle.is_some()) {
            return Err(RunBusy::Active);
        }
        self.generation += 1;
        self.active.insert(
            task_id.to_owned(),
            ActiveRun {
                token: run.token,
                recording: None,
                generation: self.generation,
                handle: None,
                is_bt: run.is_bt,
                queue_id: run.queue_id,
                site_user_agent_rules: run.site_user_agent_rules,
                active_identity: None,
                awaiting_decision: false,
            },
        );
        Ok(self.generation)
    }

    /// 登记已消失或已换代时取消并中止该 worker，不留下无主的 writer。
    pub(super) fn attach(
        &mut self,
        task_id: &str,
        generation: u64,
        handle: JoinHandle<()>,
        recording: Option<crate::recording::Control>,
    ) -> bool {
        match self.active.get_mut(task_id) {
            Some(run) if run.generation == generation => {
                run.handle = Some(handle);
                run.recording = recording;
                true
            }
            _ => {
                handle.abort();
                false
            }
        }
    }

    /// 取消并移出活跃表。仍有 worker 时转入停止中，直到同世代的结束回执到达。
    pub(super) fn stop(
        &mut self,
        task_id: &str,
        notify: bool,
        resume_requested: bool,
    ) -> Option<Stopped> {
        let run = self.active.remove(task_id)?;
        if let Some(control) = &run.recording {
            if resume_requested {
                control.preserve();
            } else {
                control.save();
            }
        }
        run.token.cancel();
        if run.handle.is_none() {
            return Some(Stopped::Idle);
        }
        self.stopping.insert(
            task_id.to_owned(),
            StoppingRun {
                generation: run.generation,
                handle: run.handle,
                recording: run.recording,
                intent: StopIntent::Pause,
                notify,
                resume_requested,
                handed_off: false,
                queue_id: run.queue_id,
                is_bt: run.is_bt,
            },
        );
        Some(Stopped::Flushing)
    }

    /// 停止中的任务挂上恢复请求；没有停止中的运行时返回 `false`。
    pub(super) fn request_resume(&mut self, task_id: &str) -> bool {
        match self.stopping.get_mut(task_id) {
            Some(run) => {
                run.resume_requested = true;
                true
            }
            None => false,
        }
    }

    /// 撤销挂起的恢复请求，返回之前是否挂着。
    pub(super) fn withdraw_resume(&mut self, task_id: &str) -> bool {
        self.stopping
            .get_mut(task_id)
            .is_some_and(|run| std::mem::replace(&mut run.resume_requested, false))
    }

    /// 删除：取消传输并丢弃未收尾的录制，撤销恢复请求。交出要等待的 worker；
    /// 等待超时须用 [`Self::restore_worker`] 放回。
    pub(super) fn discard(&mut self, task_id: &str) -> Option<JoinHandle<()>> {
        if let Some(run) = self.active.get_mut(task_id) {
            if let Some(discard) = &run.recording {
                discard.delete();
            }
            run.token.cancel();
            return run.handle.take();
        }
        let run = self.stopping.get_mut(task_id)?;
        if let Some(discard) = &run.recording {
            discard.delete();
        }
        run.resume_requested = false;
        run.handle.take()
    }

    pub(super) fn restore_worker(&mut self, task_id: &str, handle: JoinHandle<()>) {
        if let Some(run) = self.active.get_mut(task_id) {
            run.handle = Some(handle);
        } else if let Some(run) = self.stopping.get_mut(task_id) {
            run.handle = Some(handle);
            run.handed_off = false;
        }
    }

    /// 把停止中的 worker 交给会话重建作业等待；没退出的由 [`Self::restore_worker`] 放回。
    #[cfg(feature = "bt")]
    pub(super) fn hand_off(&mut self, task_id: &str) -> Option<JoinHandle<()>> {
        let run = self.stopping.get_mut(task_id)?;
        let handle = run.handle.take()?;
        run.handed_off = true;
        Some(handle)
    }

    /// 登记在册（活跃或停止中）的世代。
    pub(super) fn generation(&self, task_id: &str) -> Option<u64> {
        self.active
            .get(task_id)
            .map(|run| run.generation)
            .or_else(|| self.stopping.get(task_id).map(|run| run.generation))
    }

    /// 已开始停机，不再接受新一轮。
    pub(super) fn is_closed(&self) -> bool {
        self.closed
    }

    /// 同世代的活跃运行结束；世代不符（已换代的迟到回执）不动。
    pub(super) fn retire_active(&mut self, task_id: &str, generation: u64) -> Option<ActiveRun> {
        if !self.is_live(task_id, generation) {
            return None;
        }
        self.active.remove(task_id)
    }

    /// 同世代的停止中运行结束。
    pub(super) fn retire_stopping(
        &mut self,
        task_id: &str,
        generation: u64,
    ) -> Option<StoppingRun> {
        if self.stopping.get(task_id)?.generation != generation {
            return None;
        }
        self.stopping.remove(task_id)
    }

    /// 不论世代移除活跃项：占位作废、终态残留、任务已删除。
    pub(super) fn release(&mut self, task_id: &str) -> Option<ActiveRun> {
        self.active.remove(task_id)
    }

    pub(super) fn active(&self, task_id: &str) -> Option<&ActiveRun> {
        self.active.get(task_id)
    }

    pub(super) fn active_mut(&mut self, task_id: &str) -> Option<&mut ActiveRun> {
        self.active.get_mut(task_id)
    }

    pub(super) fn stopping(&self, task_id: &str) -> Option<&StoppingRun> {
        self.stopping.get(task_id)
    }

    pub(super) fn stopping_mut(&mut self, task_id: &str) -> Option<&mut StoppingRun> {
        self.stopping.get_mut(task_id)
    }

    pub(super) fn is_active(&self, task_id: &str) -> bool {
        self.active.contains_key(task_id)
    }

    pub(super) fn is_stopping(&self, task_id: &str) -> bool {
        self.stopping.contains_key(task_id)
    }

    /// 该世代仍是活跃运行。
    pub(super) fn is_live(&self, task_id: &str, generation: u64) -> bool {
        self.active
            .get(task_id)
            .is_some_and(|run| run.generation == generation)
    }

    pub(super) fn is_awaiting_decision(&self, task_id: &str, generation: u64) -> bool {
        self.active
            .get(task_id)
            .is_some_and(|run| run.generation == generation && run.awaiting_decision)
    }

    pub(super) fn is_resuming(&self, task_id: &str) -> bool {
        self.stopping
            .get(task_id)
            .is_some_and(|run| run.resume_requested)
    }

    /// 没有活跃运行（停止中的不算）。
    pub(super) fn is_idle(&self) -> bool {
        self.active.is_empty()
    }

    pub(super) fn iter_active(&self) -> impl Iterator<Item = (&String, &ActiveRun)> {
        self.active.iter()
    }

    pub(super) fn active_ids(&self) -> impl Iterator<Item = &String> {
        self.active.keys()
    }

    #[cfg(feature = "plugins")]
    pub(super) fn stopping_ids(&self) -> impl Iterator<Item = &String> {
        self.stopping.keys()
    }

    pub(super) fn active_runs(&self) -> impl Iterator<Item = &ActiveRun> {
        self.active.values()
    }

    /// 挂着恢复请求的停止中运行。
    pub(super) fn iter_resuming(&self) -> impl Iterator<Item = (&String, &StoppingRun)> {
        self.stopping.iter().filter(|(_, run)| run.resume_requested)
    }

    /// 活跃的 BT 运行。
    pub(super) fn active_bt(&self) -> impl Iterator<Item = &str> {
        self.active
            .iter()
            .filter(|(_, run)| run.is_bt)
            .map(|(id, _)| id.as_str())
    }

    pub(super) fn active_len(&self) -> usize {
        self.active.len()
    }

    /// 占用的 HTTP / FTP 并发槽，`queue_id` 为 `None` 时统计全部队列。
    ///
    /// 挂起恢复的停止中运行也计入：旧 writer 一收尾它就重新起飞，不计入的话同批重建里
    /// 先收尾的任务会把后者的槽位让给排队任务。
    pub(super) fn occupancy(&self, queue_id: Option<&str>) -> usize {
        let in_queue = |queue: &str| queue_id.is_none_or(|wanted| wanted == queue);
        self.active
            .values()
            .filter(|run| !run.is_bt && !run.awaiting_decision && in_queue(&run.queue_id))
            .count()
            + self
                .iter_resuming()
                .filter(|(_, run)| !run.is_bt && in_queue(&run.queue_id))
                .count()
    }

    pub(super) fn set_queue(&mut self, task_id: &str, queue_id: &str) {
        if let Some(run) = self.active.get_mut(task_id) {
            queue_id.clone_into(&mut run.queue_id);
        }
        if let Some(run) = self.stopping.get_mut(task_id) {
            queue_id.clone_into(&mut run.queue_id);
        }
    }

    pub(super) fn reassign_queue(&mut self, from: &str, to: &str) {
        let active = self.active.values_mut().map(|run| &mut run.queue_id);
        let stopping = self.stopping.values_mut().map(|run| &mut run.queue_id);
        for queue_id in active.chain(stopping) {
            if queue_id == from {
                to.clone_into(queue_id);
            }
        }
    }

    /// 取消全部运行并拒绝新一轮，交出活跃与停止中的 worker。登记项保留到 [`Self::clear`]，
    /// 使停机期间到达的结束回执仍能对上世代。
    pub(super) fn shutdown(&mut self) -> Vec<JoinHandle<()>> {
        self.closed = true;
        let active = self.active.values_mut().filter_map(|run| {
            if let Some(control) = &run.recording {
                control.preserve();
            }
            run.token.cancel();
            run.handle.take()
        });
        let stopping = self.stopping.values_mut().filter_map(|run| {
            if let Some(control) = &run.recording {
                control.preserve();
            }
            run.handle.take()
        });
        active.chain(stopping).collect()
    }

    pub(super) fn clear(&mut self) {
        self.active.clear();
        self.stopping.clear();
    }
}

#[cfg(test)]
impl RunRegistry {
    /// 以指定世代登记，供测试构造运行现场。
    pub(super) fn insert_active(&mut self, task_id: String, run: ActiveRun) {
        self.generation = self.generation.max(run.generation);
        self.active.insert(task_id, run);
    }

    pub(super) fn insert_stopping(&mut self, task_id: String, run: StoppingRun) {
        self.generation = self.generation.max(run.generation);
        self.stopping.insert(task_id, run);
    }

    pub(super) fn last_generation(&self) -> u64 {
        self.generation
    }

    pub(super) fn next_generation(&mut self) -> u64 {
        self.generation += 1;
        self.generation
    }

    pub(super) fn clear_active(&mut self) {
        self.active.clear();
    }

    pub(super) fn clear_stopping(&mut self) {
        self.stopping.clear();
    }

    pub(super) fn none_stopping(&self) -> bool {
        self.stopping.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::{NewRun, RunBusy, RunRegistry, Stopped};
    use tokio_util::sync::CancellationToken;

    fn new_run(queue_id: &str) -> NewRun {
        NewRun {
            token: CancellationToken::new(),
            is_bt: false,
            queue_id: queue_id.to_owned(),
            site_user_agent_rules: None,
        }
    }

    /// 旧 writer 的回执到达前不得登记新一轮，占位则可以被取代。
    #[tokio::test]
    async fn a_task_never_has_two_writers() -> Result<(), RunBusy> {
        let mut runs = RunRegistry::default();
        let placeholder = runs.begin("a", new_run("q"))?;
        let generation = runs.begin("a", new_run("q"))?;
        assert!(generation > placeholder);
        assert!(!runs.attach("a", placeholder, tokio::spawn(async {}), None));
        assert!(runs.attach("a", generation, tokio::spawn(async {}), None));
        assert_eq!(runs.begin("a", new_run("q")), Err(RunBusy::Active));

        assert_eq!(runs.stop("a", false, false), Some(Stopped::Flushing));
        assert_eq!(runs.begin("a", new_run("q")), Err(RunBusy::Stopping));
        assert!(runs.retire_stopping("a", placeholder).is_none());
        assert!(runs.retire_stopping("a", generation).is_some());
        runs.begin("a", new_run("q"))?;
        Ok(())
    }

    #[tokio::test]
    async fn only_a_latched_resume_keeps_the_slot_of_a_stopping_run() -> Result<(), RunBusy> {
        let mut runs = RunRegistry::default();
        let generation = runs.begin("a", new_run("q"))?;
        runs.attach("a", generation, tokio::spawn(async {}), None);
        assert_eq!(runs.occupancy(Some("q")), 1);
        runs.stop("a", false, false);
        assert_eq!(runs.occupancy(None), 0);
        assert!(runs.request_resume("a"));
        assert_eq!(runs.occupancy(Some("q")), 1);
        assert_eq!(runs.occupancy(Some("other")), 0);
        runs.reassign_queue("q", "other");
        assert_eq!(runs.occupancy(Some("other")), 1);
        assert!(runs.withdraw_resume("a"));
        assert_eq!(runs.occupancy(None), 0);
        Ok(())
    }

    #[tokio::test]
    async fn recording_stop_reasons_are_latched_before_read_cancellation() -> Result<(), RunBusy> {
        let mut runs = RunRegistry::default();
        for id in ["save", "reconnect", "delete", "shutdown"] {
            let generation = runs.begin(id, new_run("q"))?;
            let control = crate::recording::Control::new(id);
            let worker_control = control.clone();
            runs.attach(id, generation, tokio::spawn(async {}), Some(control));
            match id {
                "save" => {
                    assert_eq!(runs.stop(id, false, false), Some(Stopped::Flushing));
                    assert!(worker_control.is_saving());
                }
                "reconnect" => {
                    assert_eq!(runs.stop(id, false, true), Some(Stopped::Flushing));
                    assert!(!worker_control.is_saving());
                    assert!(worker_control.seal(true).is_err());
                }
                "delete" => {
                    assert!(runs.discard(id).is_some());
                    assert!(worker_control.is_deleted());
                }
                _ => {
                    runs.shutdown();
                    assert!(worker_control.seal(true).is_err());
                }
            }
        }
        Ok(())
    }

    /// 关停要等待刚暂停、仍在落盘的 worker。
    #[tokio::test]
    async fn shutdown_hands_over_active_and_stopping_workers() -> Result<(), RunBusy> {
        let mut runs = RunRegistry::default();
        for id in ["running", "paused"] {
            let generation = runs.begin(id, new_run(""))?;
            runs.attach(id, generation, tokio::spawn(async {}), None);
        }
        runs.stop("paused", false, false);
        assert_eq!(runs.shutdown().len(), 2);
        Ok(())
    }
}
