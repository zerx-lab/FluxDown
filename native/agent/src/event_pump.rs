//! WebSocket 事件转发：广播接收与套接字写入解耦，落后的订阅者靠合并而非断线追赶。
//!
//! 连接循环里直接 `recv → socket.send` 时，套接字一慢（对端不读 / 大帧 / 网络抖动），广播
//! 接收端就停止消费，积压超过广播容量即 `Lagged` → 4009 断线重拉整份快照。这里拆成两段：
//!
//! - [`EventPump`] 起一个任务始终及时 `recv`，把帧放进 [`FrameQueue`]（同一实体「后帧完整取代
//!   前帧」的事件就地合并，积压量被实体数而非事件数封顶）。
//! - [`run_writer`] 独占套接字写端：RPC 应答 / 控制帧走有界的有序通道，事件从队列里逐帧取出
//!   序列化后写出。所有 `await` 点都在 `select!` 的分支体之外，写入不会被取消在半途。
//!
//! 合并后待发帧数超过 [`MAX_PENDING_FRAMES`]（或广播仍然 `Lagged`）才以 4009 `event-gap`
//! 断开并 warn，这时订阅者确实已无法在合理内存内追上。

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use axum::extract::ws::{CloseFrame, Message};
use fluxdown_protocol::coalesce::FrameQueue;
use fluxdown_protocol::{
    AgentEvent, EventFrame, JSONRPC_VERSION, RequestId, RpcResponse, ServiceEvent,
    TABLE_SYNC_BACKLOG_LIMIT, TablePageParams, TableSection, TaskWindowLaunch, method,
};
use futures_util::{Sink, SinkExt};
use serde::Serialize;
use tokio::sync::{Notify, broadcast, mpsc};
use tokio::task::JoinHandle;

use crate::shell::{DesktopLaunchGate, LegacyTaskReplay, PendingTaskWindows};

/// 合并后待发帧数上限。
pub(crate) const MAX_PENDING_FRAMES: usize = 16_384;
/// 连接内待写出的应答 / 控制帧上限；写端卡住时连接循环据此停止读取新请求。
pub(crate) const OUTBOX_CAPACITY: usize = 256;
/// 连接收尾时等待写端冲刷已入队消息（含关闭帧）的最长时间。
const WRITER_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
/// 接收任务每次持锁最多连续并入的帧数，之后让出给写端。
const DRAIN_BATCH: usize = 512;

/// 事件流的终止原因。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum PumpEnd {
    /// 广播接收端自己落后，丢了 `skipped` 帧。
    Lagged { skipped: u64 },
    /// 合并后待发帧数超限：对端读得太慢。
    Overflow { pending: usize },
    /// 事件源已关闭。
    Closed,
}

struct State {
    queue: FrameQueue,
    end: Option<PumpEnd>,
}

struct Shared {
    state: Mutex<State>,
    wake: Notify,
    desktop_launches: DesktopLaunchGate,
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 广播接收任务的所有者；丢弃即中止接收。
pub(crate) struct EventPump {
    shared: Arc<Shared>,
    task: Option<JoinHandle<()>>,
}

/// 写端取帧的句柄。
#[derive(Clone)]
pub(crate) struct EventReader {
    shared: Arc<Shared>,
}

impl EventPump {
    #[must_use]
    pub(crate) fn new() -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(State {
                    queue: FrameQueue::new(),
                    end: None,
                }),
                wake: Notify::new(),
                desktop_launches: DesktopLaunchGate::default(),
            }),
            task: None,
        }
    }

    #[must_use]
    pub(crate) fn reader(&self) -> EventReader {
        EventReader {
            shared: Arc::clone(&self.shared),
        }
    }

    pub(crate) fn desktop_launch_gate(&self) -> &DesktopLaunchGate {
        &self.shared.desktop_launches
    }

    /// 开始转发；已经在转发时忽略（一条连接只订阅一次）。
    pub(crate) fn attach(
        &mut self,
        receiver: broadcast::Receiver<Arc<EventFrame>>,
        limit: usize,
        batch_notices: bool,
    ) {
        if self.task.is_none() {
            self.task = Some(tokio::spawn(pump(
                Arc::clone(&self.shared),
                receiver,
                limit,
                batch_notices,
            )));
        }
    }
}

impl Drop for EventPump {
    fn drop(&mut self) {
        if let Some(task) = &self.task {
            task.abort();
        }
    }
}

impl EventReader {
    /// 下一帧待发事件。取消安全：不持有任何跨 `await` 的状态。
    pub(crate) async fn next(&self) -> Result<EventFrame, PumpEnd> {
        loop {
            {
                let mut state = lock(&self.shared.state);
                if let Some(end) = state.end {
                    return Err(end);
                }
                if let Some(frame) = state.queue.pop() {
                    return Ok(frame);
                }
            }
            self.shared.wake.notified().await;
        }
    }
}

async fn pump(
    shared: Arc<Shared>,
    mut receiver: broadcast::Receiver<Arc<EventFrame>>,
    limit: usize,
    batch_notices: bool,
) {
    use broadcast::error::{RecvError, TryRecvError};
    let mut skipped_from = None;
    loop {
        let first = receiver.recv().await;
        let end = {
            let mut state = lock(&shared.state);
            let mut incoming = first;
            let mut batched = 0;
            let end = loop {
                match incoming {
                    Ok(frame) => {
                        if !batch_notices
                            && matches!(
                                &frame.event,
                                ServiceEvent::Agent(AgentEvent::CaptureBatchTasksStarted(_))
                            )
                        {
                            skipped_from.get_or_insert(frame.covers_from());
                        } else {
                            // Preserve the cursor across notices not understood by this peer.
                            let mut frame = Arc::unwrap_or_clone(frame);
                            if let Some(from) = skipped_from.take() {
                                frame.previous = Some(from.min(frame.covers_from()));
                            }
                            state.queue.push(frame);
                            if state.queue.len() > limit {
                                break Some(PumpEnd::Overflow {
                                    pending: state.queue.len(),
                                });
                            }
                        }
                    }
                    Err(RecvError::Lagged(skipped)) => break Some(PumpEnd::Lagged { skipped }),
                    Err(RecvError::Closed) => break Some(PumpEnd::Closed),
                }
                batched += 1;
                if batched >= DRAIN_BATCH {
                    break None;
                }
                incoming = match receiver.try_recv() {
                    Ok(frame) => Ok(frame),
                    Err(TryRecvError::Empty) => break None,
                    Err(TryRecvError::Lagged(skipped)) => Err(RecvError::Lagged(skipped)),
                    Err(TryRecvError::Closed) => Err(RecvError::Closed),
                };
            };
            if let Some(end) = end {
                if matches!(end, PumpEnd::Overflow { .. }) {
                    // 连接即将以 4009 断开：积压帧不会再被使用。
                    state.queue = FrameQueue::new();
                }
                state.end = Some(end);
            }
            end
        };
        shared.wake.notify_one();
        if end.is_some() {
            return;
        }
    }
}

/// `service.event` 通知：借用帧直接序列化一遍（不经 `serde_json::Value` 中转）。
#[derive(Serialize)]
struct EventNotification<'a> {
    jsonrpc: &'static str,
    method: &'static str,
    params: &'a EventFrame,
}

fn event_text(frame: &EventFrame) -> Result<String, serde_json::Error> {
    serde_json::to_string(&EventNotification {
        jsonrpc: JSONRPC_VERSION,
        method: method::SERVICE_EVENT,
        params: frame,
    })
}

pub(crate) enum WriterMessage {
    Frame(Message),
    UiReady {
        id: RequestId,
        pending: PendingTaskWindows,
    },
    LegacyHello {
        frame: Message,
        pending: PendingTaskWindows,
    },
    LegacySnapshot {
        frame: Message,
        sequence: u64,
        tasks: bool,
        queue: bool,
        ready: tokio::sync::oneshot::Sender<()>,
    },
    LegacyPage {
        frame: Message,
        request: TablePageParams,
        sequence: u64,
        next: Option<String>,
    },
    LegacyPageRejected(Message),
    // FIFO with responses and close; admitted pages can still complete during drain.
    CapabilityDrain(Option<u64>),
    LegacyReady(Option<LegacyTaskReplay>),
}

fn ui_ready_frame(
    id: RequestId,
    pending: &PendingTaskWindows,
) -> Result<Message, serde_json::Error> {
    let ids: Vec<_> = pending.iter().map(|entry| entry.launch.task_id()).collect();
    let mut result = serde_json::json!({"ok": true, "taskWindowIds": ids});
    // Sample after all frames already written by this socket. Only frames
    // following the proof can supersede it on the desktop's event stream.
    let completed: Vec<_> = pending.completed_resumes().collect();
    if !completed.is_empty() {
        result["completedTaskWindowResumes"] = serde_json::json!(completed);
    }
    if pending
        .iter()
        .any(|entry| matches!(entry.launch, TaskWindowLaunch::Resumed(_)))
    {
        let typed: Vec<_> = pending.iter().map(|entry| &entry.launch).collect();
        result["taskWindowLaunches"] = serde_json::json!(typed);
    }
    serde_json::to_string(&RpcResponse::success(id, result)).map(|text| Message::Text(text.into()))
}

enum WriteBarrier {
    CapabilityDrain(u64),
    LegacyReplay(LegacyTaskReplay),
}

impl WriteBarrier {
    fn through(&self) -> u64 {
        match self {
            Self::CapabilityDrain(through) => *through,
            Self::LegacyReplay(replay) => replay.through,
        }
    }
}

enum PageCursor {
    Complete,
    More(Option<String>),
}

struct PagingRound {
    sequence: u64,
    tasks: PageCursor,
    queue: PageCursor,
    initial_ready: Option<tokio::sync::oneshot::Sender<()>>,
}

impl PagingRound {
    fn new(sequence: u64, tasks: bool, queue: bool) -> Self {
        let cursor = |required| {
            if required {
                PageCursor::More(None)
            } else {
                PageCursor::Complete
            }
        };
        Self {
            sequence,
            tasks: cursor(tasks),
            queue: cursor(queue),
            initial_ready: None,
        }
    }

    fn advance(&mut self, request: TablePageParams, sequence: u64, next: Option<String>) -> bool {
        let cursor = match request.section {
            TableSection::Tasks => &mut self.tasks,
            TableSection::Queue => &mut self.queue,
        };
        if sequence < self.sequence
            || !matches!(cursor, PageCursor::More(expected) if *expected == request.cursor)
            || (next.is_some() && next == request.cursor)
        {
            return false;
        }
        *cursor = match next {
            Some(next) => PageCursor::More(Some(next)),
            None => PageCursor::Complete,
        };
        matches!(self.tasks, PageCursor::Complete) && matches!(self.queue, PageCursor::Complete)
    }
}

struct LegacyDelivery {
    snapshot_sequence: Option<u64>,
    rounds: std::collections::VecDeque<PagingRound>,
    overflowed: bool,
    ready: bool,
    pending: PendingTaskWindows,
}

impl LegacyDelivery {
    fn snapshot(
        &mut self,
        sequence: u64,
        tasks: bool,
        queue: bool,
        ready: tokio::sync::oneshot::Sender<()>,
    ) {
        self.snapshot_sequence = Some(sequence);
        self.rounds
            .retain(|round| round.sequence > sequence && round.initial_ready.is_none());
        self.pending.delivered_before(sequence.saturating_add(1));
        if tasks || queue {
            let mut round = PagingRound::new(sequence, tasks, queue);
            round.initial_ready = Some(ready);
            self.rounds.push_front(round);
        } else {
            let _sent = ready.send(());
        }
    }

    fn page(&mut self, request: TablePageParams, sequence: u64, next: Option<String>) {
        if self
            .rounds
            .front_mut()
            .is_some_and(|round| round.advance(request, sequence, next))
        {
            if !self.overflowed {
                if let Some(next) = self.rounds.get(1) {
                    // A page completes only the frames before the next buffered reload.
                    self.pending.delivered_before(next.sequence);
                } else {
                    self.pending.discard();
                }
            }
            if let Some(ready) = self
                .rounds
                .pop_front()
                .and_then(|round| round.initial_ready)
            {
                let _sent = ready.send(());
            }
        }
    }

    fn observe(&mut self, frame: &EventFrame) {
        if self
            .snapshot_sequence
            .is_some_and(|sequence| frame.sequence <= sequence)
        {
            return;
        }
        if let Some((tasks, queue)) = frame.event.table_reload_totals() {
            if self.rounds.len() < TABLE_SYNC_BACKLOG_LIMIT && !self.overflowed {
                self.rounds.push_back(PagingRound::new(
                    frame.sequence,
                    tasks.is_some(),
                    queue.is_some(),
                ));
            } else {
                // A legacy client bounds its own buffered frames. If we cannot
                // follow its paging chain, keep launches recoverable on resync.
                self.overflowed = true;
            }
        } else if self.snapshot_sequence.is_some() && (!self.rounds.is_empty() || self.overflowed) {
            let (ids, resumed) = match &frame.event {
                ServiceEvent::Agent(AgentEvent::CaptureTasksStarted(ids)) => (ids, false),
                ServiceEvent::Agent(AgentEvent::CaptureTasksResumed(ids)) => (ids, true),
                _ => return,
            };
            if let [id] = ids.as_slice() {
                self.pending.remember(frame.sequence, id, resumed);
            }
        }
    }
}

impl Drop for LegacyDelivery {
    fn drop(&mut self) {
        // Pre-ready events can reach the writer just ahead of the control message.
        // Keep them only if this socket actually took launch ownership.
        if !self.ready {
            self.pending.discard();
        }
    }
}

/// 套接字写端。`outbox` 的消息（应答 / Pong / 关闭帧）优先且保持入队顺序，事件按队列顺序
/// 夹在其间；`outbox` 关闭（连接循环结束）或写失败即返回。
pub(crate) async fn run_writer(
    mut sink: impl Sink<Message> + Unpin,
    mut outbox: mpsc::Receiver<WriterMessage>,
    events: EventReader,
) {
    let mut written = 0;
    let mut barrier: Option<WriteBarrier> = None;
    let mut legacy: Option<LegacyDelivery> = None;
    let mut readiness_written = false;
    let mut deferred_live = None;
    loop {
        if barrier
            .as_ref()
            .is_some_and(|barrier| written >= barrier.through())
        {
            match barrier.take() {
                Some(WriteBarrier::LegacyReplay(replay)) => replay.written(),
                Some(WriteBarrier::CapabilityDrain(_)) | None => {}
            }
        }
        tokio::select! {
            biased;
            message = outbox.recv(), if barrier.is_none() => {
                let message = match message {
                    Some(WriterMessage::Frame(message)) => message,
                    Some(WriterMessage::UiReady { id, mut pending }) => {
                        let Ok(frame) = ui_ready_frame(id, &pending) else {
                            return;
                        };
                        if sink.send(frame).await.is_err() {
                            return;
                        }
                        pending.discard();
                        readiness_written = true;
                        continue;
                    }
                    Some(WriterMessage::LegacyHello { frame, pending }) => {
                        legacy = Some(LegacyDelivery {
                            snapshot_sequence: None,
                            rounds: std::collections::VecDeque::new(),
                            overflowed: false,
                            ready: false,
                            pending,
                        });
                        frame
                    }
                    Some(WriterMessage::LegacySnapshot { frame, sequence, tasks, queue, ready }) => {
                        if sink.send(frame).await.is_err() {
                            return;
                        }
                        if let Some(legacy) = legacy.as_mut() {
                            legacy.snapshot(sequence, tasks, queue, ready);
                        }
                        continue;
                    }
                    Some(WriterMessage::LegacyPage { frame, request, sequence, next }) => {
                        if sink.send(frame).await.is_err() {
                            return;
                        }
                        if let Some(legacy) = legacy.as_mut() {
                            legacy.page(request, sequence, next);
                        }
                        continue;
                    }
                    Some(WriterMessage::LegacyPageRejected(frame)) => {
                        // A legacy desktop can reconnect as soon as paging fails.
                        drop(legacy.take());
                        frame
                    }
                    Some(WriterMessage::CapabilityDrain(through)) => {
                        barrier = Some(WriteBarrier::CapabilityDrain(through.unwrap_or_default()));
                        continue;
                    }
                    Some(WriterMessage::LegacyReady(replay)) => {
                        if let Some(legacy) = legacy.as_mut() {
                            legacy.ready = true;
                        }
                        barrier = replay.map(WriteBarrier::LegacyReplay);
                        continue;
                    }
                    None => return,
                };
                let closing = matches!(message, Message::Close(_));
                if closing {
                    // Restore before the peer sees the close and starts its next bootstrap.
                    drop(legacy.take());
                }
                if sink.send(message).await.is_err() || closing {
                    return;
                }
            }
            event = async {
                match deferred_live.take() {
                    Some(frame) => Ok(frame),
                    None => events.next().await,
                }
            }, if deferred_live.is_none() || readiness_written => match event {
                Ok(mut frame) => {
                    if let ServiceEvent::Agent(
                        AgentEvent::CaptureTasksStarted(ids) | AgentEvent::CaptureTasksResumed(ids),
                    ) = &mut frame.event
                        && ids.len() == 1
                    {
                        let gate = &events.shared.desktop_launches;
                        if !gate.owns_live(frame.sequence) {
                            // Preserve the cursor without publishing a second launch.
                            ids.clear();
                        } else if !readiness_written && gate.negotiated() {
                            // A post-claim event may reach us before the
                            // readiness reply. Keep it ahead of later events.
                            deferred_live = Some(frame);
                            continue;
                        }
                    }
                    if let Some(legacy) = legacy.as_mut() {
                        legacy.observe(&frame);
                    }
                    let text = match event_text(&frame) {
                        Ok(text) => text,
                        Err(error) => {
                            tracing::warn!(%error, sequence = frame.sequence, "event frame is not serializable; closing connection");
                            return;
                        }
                    };
                    if sink.send(Message::Text(text.into())).await.is_err() {
                        return;
                    }
                    written = frame.sequence;
                }
                Err(PumpEnd::Closed) => return,
                Err(end) => {
                    match end {
                        PumpEnd::Lagged { skipped } => tracing::warn!(
                            skipped,
                            "event subscriber fell behind the broadcast; closing with 4009 event-gap"
                        ),
                        PumpEnd::Overflow { pending } => tracing::warn!(
                            pending,
                            limit = MAX_PENDING_FRAMES,
                            "event subscriber is too slow to drain coalesced frames; closing with 4009 event-gap"
                        ),
                        PumpEnd::Closed => {}
                    }
                    drop(legacy.take());
                    drop(barrier.take());
                    // A readiness reply queued behind a barrier must restore
                    // its launches before the peer reconnects on this close.
                    drop(outbox);
                    let close = Message::Close(Some(CloseFrame {
                        code: 4009,
                        reason: "event-gap".into(),
                    }));
                    if sink.send(close).await.is_err() {
                        // 对端可能已经断开；关闭帧 best effort。
                        tracing::debug!(close_code = 4009, "event-gap close frame was not delivered");
                    }
                    return;
                }
            },
        }
    }
}

/// 结束写端：关闭 `outbox`，让已入队消息在限时内冲刷，超时则中止。
pub(crate) async fn finish_writer(outbox: mpsc::Sender<WriterMessage>, mut writer: JoinHandle<()>) {
    drop(outbox);
    if tokio::time::timeout(WRITER_DRAIN_TIMEOUT, &mut writer)
        .await
        .is_err()
    {
        writer.abort();
        if let Err(error) = writer.await
            && !error.is_cancelled()
        {
            tracing::debug!(%error, "gateway writer failed during drain");
        }
    }
}

#[cfg(test)]
mod tests {
    use fluxdown_protocol::{
        AgentEvent, AgentSnapshot, CLOSE_REASON_CAPABILITIES_CHANGED, DaemonEvent,
        DaemonRuntimeStatsDto, FrameVerdict, ServiceEvent, WsServerMsg, judge_frame,
    };

    use super::*;
    use crate::daemon_client::DaemonClient;
    use crate::event_hub::AgentEventHub;
    use crate::shell::{ShellState, TrayAvailability};

    fn frame(sequence: u64, event: DaemonEvent) -> Arc<EventFrame> {
        Arc::new(EventFrame {
            epoch: "epoch".to_owned(),
            sequence,
            previous: None,
            event: ServiceEvent::Daemon(event),
        })
    }

    fn progress(sequence: u64, task: &str, downloaded: i64) -> Arc<EventFrame> {
        frame(
            sequence,
            DaemonEvent::Engine(WsServerMsg::TaskProgress {
                task_id: task.to_owned(),
                status: 1,
                downloaded_bytes: downloaded,
                total_bytes: 1 << 40,
                speed: 0,
                file_name: String::new(),
                save_dir: String::new(),
                upload_speed: 0,
                url: String::new(),
                error_message: String::new(),
                uploaded_bytes: 0,
                seeding_status: 0,
                seeding_message: String::new(),
                seeding_time_secs: 0,
            }),
        )
    }

    #[tokio::test]
    async fn legacy_task_replay_precedes_capability_close_or_remains_queued() {
        for fail_write in [false, true] {
            let hub = AgentEventHub::new(AgentSnapshot::default());
            let shell = ShellState::new(
                TrayAvailability::Available,
                Arc::new(DaemonClient::disconnected()),
                hub.clone(),
            );
            shell.ui_connected().await;
            shell.announce_task_window("first".to_owned(), false);
            shell.announce_task_window("second".to_owned(), false);
            let (receiver, snapshot) = hub.subscribe_and_snapshot();
            let mut pump = EventPump::new();
            let (out, outbox) = mpsc::channel(3);
            assert!(
                out.try_send(WriterMessage::Frame(Message::Text("snapshot reply".into())))
                    .is_ok(),
                "snapshot reply queued"
            );
            let (owner, replay) = shell.ui_snapshot_ready();
            assert!(
                out.try_send(WriterMessage::LegacyReady(Some(
                    replay.expect("queued replay")
                )))
                .is_ok(),
                "replay barrier queued"
            );
            drop(owner);
            assert!(
                out.try_send(WriterMessage::Frame(Message::Close(Some(CloseFrame {
                    code: 1001,
                    reason: CLOSE_REASON_CAPABILITIES_CHANGED.into(),
                }))))
                .is_ok(),
                "capability close queued before event pump runs"
            );
            pump.attach(receiver, MAX_PENDING_FRAMES, true);

            let mut frames = Vec::new();
            let sink = futures_util::sink::unfold(&mut frames, |frames, message: Message| {
                let result = if fail_write && !frames.is_empty() {
                    Err(())
                } else {
                    frames.push(message);
                    Ok(frames)
                };
                std::future::ready(result)
            });
            tokio::time::timeout(
                Duration::from_secs(2),
                run_writer(sink, outbox, pump.reader()),
            )
            .await
            .expect("writer completed the queued close or hit the write failure");
            assert!(matches!(&frames[0], Message::Text(text) if text.as_str() == "snapshot reply"));
            let (_next_owner, remaining) = shell.ui_bootstrap_ready(None);
            if fail_write {
                assert_eq!(frames.len(), 1);
                assert!(
                    remaining
                        .iter()
                        .map(|entry| entry.launch.task_id())
                        .eq(["first", "second"])
                );
            } else {
                assert_eq!(frames.len(), 4);
                for (offset, id) in ["first", "second"].into_iter().enumerate() {
                    let Message::Text(text) = &frames[offset + 1] else {
                        panic!("replay must precede capability close");
                    };
                    let event: fluxdown_protocol::RpcNotification =
                        serde_json::from_str(text).expect("event notification");
                    assert_eq!(event.method, method::SERVICE_EVENT);
                    let frame: EventFrame =
                        serde_json::from_value(event.params.expect("event params"))
                            .expect("event frame");
                    assert_eq!(frame.sequence, snapshot.sequence + offset as u64 + 1);
                    assert!(matches!(frame.event,
                        ServiceEvent::Agent(AgentEvent::CaptureTasksStarted(ids)) if ids == [id]
                    ));
                }
                assert!(matches!(&frames[3], Message::Close(Some(close))
                    if close.reason == CLOSE_REASON_CAPABILITIES_CHANGED));
                assert!(remaining.is_empty());
            }
        }
    }

    #[tokio::test]
    async fn capability_drain_flushes_live_launch_before_rejecting_requests() {
        let hub = AgentEventHub::new(AgentSnapshot::default());
        let shell = ShellState::new(
            TrayAvailability::Available,
            Arc::new(DaemonClient::disconnected()),
            hub.clone(),
        );
        shell.ui_connected().await;
        let pump = EventPump::new();
        let mut broadcast = hub.subscribe();
        let gate = pump.desktop_launch_gate();
        gate.begin_bootstrap();
        let (owner, pending) = shell.ui_bootstrap_ready(Some(gate));
        shell.announce_task_window("live".to_owned(), false);
        let live = broadcast.try_recv().expect("live event");
        lock(&pump.shared.state)
            .queue
            .push(Arc::unwrap_or_clone(live));
        let (out, outbox) = mpsc::channel(3);
        let mut written = Vec::new();
        {
            let sink = futures_util::sink::unfold(&mut written, |written, message| {
                written.push(message);
                std::future::ready(Ok::<_, ()>(written))
            });
            let mut writer = std::pin::pin!(run_writer(sink, outbox, pump.reader()));
            // Force the post-claim event to reach the writer before readiness.
            assert!(futures_util::poll!(&mut writer).is_pending());
            assert!(
                out.try_send(WriterMessage::UiReady {
                    id: fluxdown_protocol::RequestId::Integer(1),
                    pending,
                })
                .is_ok()
            );
            let through = owner.stop(Some(gate)).expect("live sequence");
            shell.announce_task_window("queued-during-drain".to_owned(), true);
            let queued = broadcast.try_recv().expect("capture during drain");
            lock(&pump.shared.state)
                .queue
                .push(Arc::unwrap_or_clone(queued));
            assert!(
                out.try_send(WriterMessage::CapabilityDrain(Some(through)))
                    .is_ok()
            );
            // The writer can still send projection frames while admitted RPCs drain.
            assert!(futures_util::poll!(&mut writer).is_pending());
            assert!(
                out.try_send(WriterMessage::Frame(Message::Text(
                    "refresh rejection".into(),
                )))
                .is_ok()
            );
            drop(out);
            tokio::time::timeout(Duration::from_secs(2), writer)
                .await
                .expect("drain flushed");
        }
        let [
            Message::Text(ready),
            Message::Text(live),
            Message::Text(queued),
            Message::Text(rejection),
        ] = written.as_slice()
        else {
            panic!("readiness, projected launches, and rejection must be written in order");
        };
        let RpcResponse::Success(ready) = serde_json::from_str(ready).expect("readiness reply")
        else {
            panic!("expected success");
        };
        assert_eq!(ready.id, fluxdown_protocol::RequestId::Integer(1));
        let decode_event = |text: &str| -> EventFrame {
            let notification: fluxdown_protocol::RpcNotification =
                serde_json::from_str(text).expect("launch notification");
            serde_json::from_value(notification.params.expect("event params")).expect("event frame")
        };
        assert!(matches!(decode_event(live).event,
            ServiceEvent::Agent(AgentEvent::CaptureTasksStarted(ids)) if ids == ["live"]
        ));
        assert!(matches!(decode_event(queued).event,
            ServiceEvent::Agent(AgentEvent::CaptureTasksResumed(ids)) if ids.is_empty()
        ));
        assert_eq!(rejection.as_str(), "refresh rejection");
        let (_owner, pending) = shell.ui_bootstrap_ready(None);
        assert!(
            pending
                .iter()
                .map(|entry| entry.launch.task_id())
                .eq(["queued-during-drain"])
        );
    }

    #[tokio::test]
    async fn legacy_drain_keeps_only_launches_from_unfinished_pages() {
        use fluxdown_protocol::TaskWindowLaunch;

        for finish_page in [false, true] {
            let hub = AgentEventHub::new(AgentSnapshot::default());
            let shell = ShellState::new(
                TrayAvailability::Available,
                Arc::new(DaemonClient::disconnected()),
                hub.clone(),
            );
            let mut pump = EventPump::new();
            pump.attach(hub.subscribe(), MAX_PENDING_FRAMES, true);
            let (owner, _) = shell.ui_bootstrap_ready(None);
            hub.apply_daemon_event(DaemonEvent::TablesReloading {
                tasks: Some(1),
                queue: None,
            });
            shell.announce_task_window("same-task".to_owned(), false);
            shell.announce_task_window("same-task".to_owned(), true);
            let through = owner.stop(None).expect("live launch sequence");
            let (ready, _ready_reply) = tokio::sync::oneshot::channel();
            let page = if finish_page {
                WriterMessage::LegacyPage {
                    frame: Message::Text("admitted final page".into()),
                    request: TablePageParams {
                        section: TableSection::Tasks,
                        cursor: None,
                        limit: None,
                    },
                    sequence: through,
                    next: None,
                }
            } else {
                WriterMessage::LegacyPageRejected(Message::Text("page rejected".into()))
            };
            let (out, outbox) = mpsc::channel(6);
            for message in [
                WriterMessage::LegacyHello {
                    frame: Message::Text("hello reply".into()),
                    pending: shell.pending_task_windows(),
                },
                WriterMessage::LegacySnapshot {
                    frame: Message::Text("snapshot reply".into()),
                    sequence: 0,
                    tasks: false,
                    queue: false,
                    ready,
                },
                WriterMessage::LegacyReady(None),
                WriterMessage::CapabilityDrain(Some(through)),
                page,
                WriterMessage::Frame(Message::Close(Some(CloseFrame {
                    code: 1001,
                    reason: CLOSE_REASON_CAPABILITIES_CHANGED.into(),
                }))),
            ] {
                assert!(out.try_send(message).is_ok());
            }
            let sink = futures_util::sink::unfold((), |(), _: Message| {
                std::future::ready(Ok::<_, ()>(()))
            });
            tokio::time::timeout(
                Duration::from_secs(2),
                run_writer(sink, outbox, pump.reader()),
            )
            .await
            .expect("legacy drain completed");
            let (_next_owner, remaining) = shell.ui_bootstrap_ready(None);
            let remaining: Vec<_> = remaining.iter().map(|entry| &entry.launch).collect();
            if finish_page {
                assert!(
                    remaining.is_empty(),
                    "admitted final page completed during drain"
                );
            } else {
                assert_eq!(
                    remaining,
                    [
                        &TaskWindowLaunch::Started("same-task".to_owned()),
                        &TaskWindowLaunch::Resumed("same-task".to_owned()),
                    ]
                );
            }
        }
    }

    /// 接收任务不被读端拖住：对端不取帧时积压被合并，之后取出的帧链按 `judge_frame` 无缺口，
    /// 且每个任务的最后一帧都在。
    #[tokio::test]
    async fn stalled_reader_gets_a_gapless_coalesced_chain() {
        let (sender, receiver) = broadcast::channel(64);
        let mut pump = EventPump::new();
        pump.attach(receiver, MAX_PENDING_FRAMES, true);
        let reader = pump.reader();

        let tasks = 8_u64;
        let total = 20_000_u64;
        for sequence in 1..=total {
            let task = format!("task-{}", sequence % tasks);
            assert!(
                sender
                    .send(progress(sequence, &task, sequence as i64))
                    .is_ok()
            );
            // 广播容量只有 64：不让出就会在测试线程里把接收任务甩下。
            if sequence % 32 == 0 {
                tokio::task::yield_now().await;
            }
        }

        let mut cursor = 0_u64;
        let mut received = 0_usize;
        let mut last_by_task = std::collections::HashMap::new();
        while cursor < total {
            let next = tokio::time::timeout(Duration::from_secs(5), reader.next())
                .await
                .expect("frame arrives")
                .expect("pump stays alive");
            assert_eq!(
                judge_frame("epoch", cursor, &next),
                FrameVerdict::Accept,
                "gap before sequence {}",
                next.sequence
            );
            cursor = next.sequence;
            received += 1;
            if let ServiceEvent::Daemon(DaemonEvent::Engine(WsServerMsg::TaskProgress {
                task_id,
                downloaded_bytes,
                ..
            })) = next.event
            {
                last_by_task.insert(task_id, downloaded_bytes);
            }
        }
        assert!(
            received < 1_000,
            "{received} frames: backlog must be coalesced per task"
        );
        assert_eq!(last_by_task.len(), tasks as usize);
        for (task, downloaded) in last_by_task {
            let index: u64 = task
                .trim_start_matches("task-")
                .parse()
                .expect("task index");
            // 每个任务取到的是它最后一次进度。
            assert_eq!(
                u64::try_from(downloaded).expect("positive"),
                total - (total - index) % tasks
            );
        }
    }

    /// 不可合并的事件超过上限：回退为 `Overflow`，并丢弃积压。
    #[tokio::test]
    async fn unmergeable_backlog_beyond_the_limit_ends_the_stream() {
        let (sender, receiver) = broadcast::channel(64);
        let mut pump = EventPump::new();
        pump.attach(receiver, 8, true);
        let reader = pump.reader();
        for sequence in 1..=32 {
            let event = DaemonEvent::TaskDeleted {
                task_id: format!("task-{sequence}"),
            };
            if sender.send(frame(sequence, event)).is_err() {
                // 接收任务已因超限结束。
                break;
            }
            tokio::task::yield_now().await;
        }
        let end = tokio::time::timeout(Duration::from_secs(5), reader.next())
            .await
            .expect("stream ends");
        assert!(
            matches!(end, Err(PumpEnd::Overflow { pending: 9 })),
            "{end:?}"
        );
    }

    #[tokio::test]
    async fn broadcast_lag_and_close_are_reported() {
        let (sender, receiver) = broadcast::channel(2);
        let mut pump = EventPump::new();
        // 不让出：接收任务没机会运行，广播环被写穿。
        pump.attach(receiver, MAX_PENDING_FRAMES, true);
        let reader = pump.reader();
        for sequence in 1..=8 {
            let stats = DaemonEvent::RuntimeStatsChanged(DaemonRuntimeStatsDto::default());
            assert!(sender.send(frame(sequence, stats)).is_ok());
        }
        let end = tokio::time::timeout(Duration::from_secs(5), reader.next())
            .await
            .expect("stream ends");
        assert!(matches!(end, Err(PumpEnd::Lagged { .. })), "{end:?}");
    }

    #[tokio::test]
    async fn legacy_peer_skips_single_success_batch_notice_without_losing_cursor() {
        let (sender, receiver) = broadcast::channel(8);
        let mut legacy = EventPump::new();
        let mut current = EventPump::new();
        current.attach(sender.subscribe(), 8, true);
        legacy.attach(receiver, 8, false);

        sender
            .send(Arc::new(EventFrame {
                epoch: "epoch".to_owned(),
                sequence: 2,
                previous: None,
                event: ServiceEvent::Agent(AgentEvent::CaptureBatchTasksStarted(vec![
                    "created".to_owned(),
                ])),
            }))
            .unwrap();
        sender.send(progress(3, "created", 42)).unwrap();

        let current_reader = current.reader();
        let legacy_reader = legacy.reader();
        let (current, legacy) = tokio::time::timeout(Duration::from_secs(2), async {
            tokio::join!(current_reader.next(), legacy_reader.next())
        })
        .await
        .expect("both peers advance");

        let current = current.unwrap();
        assert!(matches!(
            current.event,
            ServiceEvent::Agent(AgentEvent::CaptureBatchTasksStarted(ids)) if ids == ["created"]
        ));
        let legacy = legacy.unwrap();
        assert_eq!(legacy.sequence, 3);
        assert_eq!(judge_frame("epoch", 1, &legacy), FrameVerdict::Accept);
    }
}
