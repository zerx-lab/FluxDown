//! 界面事件流：把驱动已接受的状态按协议原样 JSON 分批交给 TSX 界面。
//!
//! 与 `next_signal` 并行、互不影响：驱动下发类型化信号的同时，把事件交给 [`WireHub`]，
//! 由它分给 0..n 条 [`WireStream`]。没有流在跟进时不序列化、不复制。
//!
//! 界面会暂停拉取（退到后台），也会被整个重建。每条流只积压有限的事件，超出就全部丢弃，下次
//! [`WireStream::next_batch`] 从一份当前快照重新开始：不阻塞驱动，也不让界面看到缺口。
//!
//! 投影由驱动独占，所以快照要由驱动交出（[`WireHub::snapshot_wanted`]），而且只在界面来取时才
//! 复制；断线期间没有投影，用断线那一刻留下的最后一份。任务很多时快照不带任务表，表随后分页
//! 下发：界面引擎的单次调用有时间与内存限额。
//!
//! 批内元素以 `t` 区分，见 [`WireItem`]；TSX 侧的同名类型在 `app/src/bridge/types.ts`。

use std::collections::{HashMap, VecDeque};
use std::ops::Range;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::time::Duration;

use fluxdown_protocol::{
    AgentEvent, AgentSnapshot, QueuePositionDto, ServiceEvent, ServiceHello, TaskDto,
};
use futures_util::FutureExt;
use serde::Serialize;
use tokio::runtime::Handle;
use tokio::sync::Notify;
use tokio::time::{Instant, sleep_until};

use crate::error::{ErrorCodeDto, HostErrorDto};
use crate::import::{ImportHandle, ImportUpdateDto};

/// 一条流最多积压的事件字节数。
const MAX_BACKLOG: usize = 4 * 1024 * 1024;
/// 单批上限（字节）；更大的单个元素独占一批。
const MAX_BATCH: usize = 1024 * 1024;
/// 只含事件的相邻两批的最短间隔：进度事件很密，合并后界面每次只更新一遍。
const EVENT_INTERVAL: Duration = Duration::from_millis(100);
/// 任务表每页的行数；不超过一页的表直接放在快照里。
const TASK_PAGE: usize = 512;
/// 排队位置表每页的行数；它的一行约为任务行的十分之一。
const QUEUE_PAGE: usize = 4096;
/// 相邻两页的最短间隔：给界面留出绘制的时间，也不让页在它的消息队列里堆积。
const PAGE_INTERVAL: Duration = Duration::from_millis(16);

/// 一批里的元素。
#[derive(Serialize)]
#[serde(tag = "t", rename_all = "camelCase", rename_all_fields = "camelCase")]
enum WireItem<'a> {
    /// 完整状态，取代此前收到的一切。`taskTotal` / `queueTotal` 有值表示对应的表还没给全：
    /// 由随后的 `Page` 补齐；主机自己还在分页载入时没有 `Page`，等下一份快照。
    Snapshot {
        hello: &'a ServiceHello,
        snapshot: &'a AgentSnapshot,
    },
    /// 上一份快照的表的下一段；收满总数即完整，之后才会有事件。
    Page {
        tasks: &'a [TaskDto],
        queue_positions: &'a [QueuePositionDto],
    },
    /// 驱动已按游标接受的事件，顺序与投影一致。
    Event { event: &'a AgentEvent },
    /// 断线超过宽限：数据只读，等下一份快照。
    Stale,
    /// 会话不可恢复；还在收尾的导入结束后，流随之结束。
    Fatal { error: &'a HostErrorDto },
    /// 批量导入的进度与结果；界面确认之前，新接入的流会再收到最近一次。
    Import {
        import_id: &'a str,
        update: &'a ImportUpdateDto,
    },
}

fn encode(item: &WireItem<'_>) -> Option<Arc<str>> {
    match serde_json::to_string(item) {
        Ok(text) => Some(text.into()),
        Err(error) => {
            tracing::error!(%error, "wire item cannot be encoded");
            None
        }
    }
}

/// 从快照移出、另行分页的表。
#[derive(Default)]
struct Tables {
    tasks: Vec<TaskDto>,
    queue_positions: Vec<QueuePositionDto>,
}

/// 多条流共享的一份快照，取用时才序列化。
#[derive(Clone)]
struct WireSnapshot {
    hello: Arc<ServiceHello>,
    snapshot: Arc<AgentSnapshot>,
    tables: Arc<Tables>,
}

impl WireSnapshot {
    fn new(hello: Arc<ServiceHello>, mut snapshot: AgentSnapshot) -> Self {
        let mut tables = Tables::default();
        let daemon = &mut snapshot.daemon;
        if daemon.tasks.len() > TASK_PAGE {
            daemon.task_total = u64::try_from(daemon.tasks.len()).ok();
            tables.tasks = std::mem::take(&mut daemon.tasks);
        }
        if daemon.queue_positions.len() > QUEUE_PAGE {
            daemon.queue_total = u64::try_from(daemon.queue_positions.len()).ok();
            tables.queue_positions = std::mem::take(&mut daemon.queue_positions);
        }
        Self {
            hello,
            snapshot: Arc::new(snapshot),
            tables: Arc::new(tables),
        }
    }

    fn to_json(&self) -> serde_json::Result<String> {
        serde_json::to_string(&[WireItem::Snapshot {
            hello: &self.hello,
            snapshot: &self.snapshot,
        }])
    }
}

/// 一份快照的表已给到哪里。
struct TableCursor {
    tables: Arc<Tables>,
    tasks: usize,
    queue: usize,
}

impl TableCursor {
    fn new(tables: &Arc<Tables>) -> Self {
        Self {
            tables: Arc::clone(tables),
            tasks: 0,
            queue: 0,
        }
    }

    fn is_done(&self) -> bool {
        self.tasks >= self.tables.tasks.len() && self.queue >= self.tables.queue_positions.len()
    }

    /// 下一页，先任务表后排队位置表，不混在一页里。
    fn next_page(&mut self) -> Page {
        let tasks = self.tasks..self.tables.tasks.len().min(self.tasks + TASK_PAGE);
        let queue = if tasks.is_empty() {
            self.queue
                ..self
                    .tables
                    .queue_positions
                    .len()
                    .min(self.queue + QUEUE_PAGE)
        } else {
            self.queue..self.queue
        };
        self.tasks = tasks.end;
        self.queue = queue.end;
        Page {
            tables: Arc::clone(&self.tables),
            tasks,
            queue,
        }
    }
}

struct Page {
    tables: Arc<Tables>,
    tasks: Range<usize>,
    queue: Range<usize>,
}

impl Page {
    fn to_json(&self) -> serde_json::Result<String> {
        let Tables {
            tasks,
            queue_positions,
        } = &*self.tables;
        serde_json::to_string(&[WireItem::Page {
            tasks: tasks.get(self.tasks.clone()).unwrap_or_default(),
            queue_positions: queue_positions.get(self.queue.clone()).unwrap_or_default(),
        }])
    }
}

enum Queued {
    Snapshot(WireSnapshot),
    /// 前一份快照还没给完的表。
    Tables(TableCursor),
    Event(Arc<str>),
    /// `stale` / `fatal`。
    State(Arc<str>),
    Import {
        id: Arc<str>,
        text: Arc<str>,
    },
}

/// 一条流与投影的衔接。
#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum Phase {
    /// 没有可接续的状态，事件都不收；界面来取时再要快照。
    #[default]
    Detached,
    /// 界面正在等驱动交出快照。
    Requested,
    /// 事件接在已有内容之后。
    Synced,
}

#[derive(Default)]
struct Queue {
    items: VecDeque<Queued>,
    /// 积压的事件字节数。
    backlog: usize,
    phase: Phase,
    /// 会话与它的导入都已结束：交付完积压就返回 `None`。
    ended: bool,
    /// 界面不再需要这条流：立即返回 `None`。
    stopped: bool,
}

impl Queue {
    /// 丢弃状态类内容；导入进度与状态无关，保留。
    fn clear_state(&mut self) {
        self.items
            .retain(|item| matches!(item, Queued::Import { .. }));
        self.backlog = 0;
    }

    /// 从队首取一批，至少一个元素。快照与表的一页各自独占一批。
    fn take_batch(&mut self) -> Batch {
        if let Some(Queued::Tables(cursor)) = self.items.front_mut() {
            let page = cursor.next_page();
            if cursor.is_done() {
                self.items.pop_front();
            }
            return Batch::Page(page);
        }
        if let Some(Queued::Snapshot(_)) = self.items.front()
            && let Some(Queued::Snapshot(snapshot)) = self.items.pop_front()
        {
            let cursor = TableCursor::new(&snapshot.tables);
            if !cursor.is_done() {
                self.items.push_front(Queued::Tables(cursor));
            }
            return Batch::Snapshot(snapshot);
        }
        let mut texts = Vec::new();
        let mut size = 0;
        let mut events_only = true;
        while let Some(Queued::Event(text) | Queued::State(text) | Queued::Import { text, .. }) =
            self.items.front()
        {
            if !texts.is_empty() && size + text.len() > MAX_BATCH {
                break;
            }
            size += text.len();
            texts.push(Arc::clone(text));
            if matches!(self.items.pop_front(), Some(Queued::Event(_))) {
                self.backlog -= texts.last().map_or(0, |text| text.len());
            } else {
                events_only = false;
            }
        }
        Batch::Texts { texts, events_only }
    }
}

enum Batch {
    Snapshot(WireSnapshot),
    Page(Page),
    Texts {
        texts: Vec<Arc<str>>,
        events_only: bool,
    },
}

/// 上一批的交付时刻，用来拉开相邻两批。
#[derive(Default)]
struct Pace {
    /// 上一批只含事件的时刻。
    events: Option<Instant>,
    /// 上一份快照或上一页的时刻。
    table: Option<Instant>,
}

/// 下一步该做什么。
enum Next {
    Deliver(Batch),
    /// 离上一批太近。
    WaitUntil(Instant),
    Wait,
    Finished,
}

/// 一条流的积压，由汇聚点写入、由 [`WireStream`] 取走。
#[derive(Default)]
struct Shared {
    queue: Mutex<Queue>,
    /// 队列有变化。只有一个等待者（`next_batch` 互斥），`notify_one` 会留住错过的通知。
    changed: Notify,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn update(&self, change: impl FnOnce(&mut Queue)) {
        change(&mut self.lock());
        self.changed.notify_one();
    }

    /// 已有内容都过时了，等界面来取时再要新的快照。
    fn detach(&self) {
        self.update(|queue| {
            queue.clear_state();
            queue.phase = Phase::Detached;
        });
    }

    fn push_snapshot(&self, snapshot: WireSnapshot) {
        self.update(|queue| {
            queue.clear_state();
            queue.phase = Phase::Synced;
            queue.items.push_back(Queued::Snapshot(snapshot));
        });
    }

    fn push_event(&self, text: &Arc<str>) {
        self.update(|queue| {
            if queue.phase != Phase::Synced {
                return;
            }
            if queue.backlog + text.len() > MAX_BACKLOG {
                // 还没取走的快照与表也一并丢弃：后面的事件已经接不上它们。
                queue.clear_state();
                queue.phase = Phase::Detached;
                return;
            }
            queue.backlog += text.len();
            queue.items.push_back(Queued::Event(Arc::clone(text)));
        });
    }

    /// 没取走的旧进度没有用了，每个导入只留最新一条。
    fn push_import(&self, id: &Arc<str>, text: &Arc<str>) {
        self.update(|queue| {
            queue
                .items
                .retain(|item| !matches!(item, Queued::Import { id: queued, .. } if queued == id));
            queue.items.push_back(Queued::Import {
                id: Arc::clone(id),
                text: Arc::clone(text),
            });
        });
    }

    /// 界面来取，而这条流没有可接续的状态：登记需要快照，返回是否要通知驱动。
    fn request_snapshot(&self) -> bool {
        let mut queue = self.lock();
        let detached = queue.phase == Phase::Detached && !queue.stopped;
        if detached {
            queue.phase = Phase::Requested;
        }
        detached
    }

    fn next(&self, pace: &Pace) -> Next {
        let mut queue = self.lock();
        if queue.stopped {
            return Next::Finished;
        }
        let due = match queue.items.front() {
            None if queue.ended => return Next::Finished,
            None => return Next::Wait,
            Some(Queued::Tables(_)) => pace.table.map(|at| at + PAGE_INTERVAL),
            Some(_)
                if !queue.ended
                    && queue
                        .items
                        .iter()
                        .all(|item| matches!(item, Queued::Event(_))) =>
            {
                pace.events.map(|at| at + EVENT_INTERVAL)
            }
            Some(_) => None,
        };
        match due {
            Some(due) if due > Instant::now() => Next::WaitUntil(due),
            _ => Next::Deliver(queue.take_batch()),
        }
    }
}

/// 界面发起的一次批量导入。
struct Import {
    handle: Arc<ImportHandle>,
    /// 最近一次更新。界面重建后靠它补上错过的结果，确认前一直留着。
    last: Option<Arc<str>>,
    finished: bool,
}

#[derive(Default)]
struct HubState {
    streams: Vec<Weak<Shared>>,
    hello: Option<Arc<ServiceHello>>,
    /// 断线时给界面看的最后一份状态。重新载入任务表期间仍留着上一份：没载完又断线时还有数据可看。
    last: Option<WireSnapshot>,
    /// 投影不在驱动手里，`last` 就是当前状态。
    offline: bool,
    /// 已报告过断线，且还没有新的快照。
    stale: bool,
    /// 驱动已退出。
    ended: bool,
    imports: HashMap<Arc<str>, Import>,
}

impl HubState {
    /// 仍在使用的流；顺便移除已释放和已停止的。
    fn live(&mut self) -> Vec<Arc<Shared>> {
        let mut live = Vec::with_capacity(self.streams.len());
        self.streams.retain(|stream| match stream.upgrade() {
            Some(shared) if !shared.lock().stopped => {
                live.push(shared);
                true
            }
            _ => false,
        });
        live
    }

    /// 断线期间把最后一份状态交给一条流；断线已报告过时接着告诉它。
    fn serve_last(&self, stream: &Shared) {
        let Some(last) = self.last.as_ref().filter(|_| self.offline) else {
            return;
        };
        stream.push_snapshot(last.clone());
        if self.stale
            && let Some(text) = encode(&WireItem::Stale)
        {
            stream.update(|queue| queue.items.push_back(Queued::State(text)));
        }
    }

    /// 不会再有新内容：驱动已退出，导入也都有了结果。
    fn is_over(&self) -> bool {
        self.ended && self.imports.values().all(|import| import.finished)
    }

    fn finish_streams(&mut self) {
        if !self.is_over() {
            return;
        }
        for stream in self.live() {
            stream.update(|queue| queue.ended = true);
        }
    }
}

/// 一个会话的驱动与它的界面事件流之间的汇聚点。
#[derive(Default)]
pub(crate) struct WireHub {
    state: Mutex<HubState>,
    /// 有流在等快照，而投影在驱动手里。
    wanted: Notify,
}

/// 驱动侧。
impl WireHub {
    fn lock(&self) -> MutexGuard<'_, HubState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// 新连接已握手；之后的快照都带上它。
    pub(crate) fn connected(&self, hello: ServiceHello) {
        self.lock().hello = Some(Arc::new(hello));
    }

    /// 投影整体更新（首次同步、重连、分页载入完成）：所有流都从新的快照重新开始。
    /// `complete` = 表已载全，上一份状态不必再留。
    pub(crate) fn restarted(&self, complete: bool) {
        let mut state = self.lock();
        state.offline = false;
        state.stale = false;
        if complete {
            state.last = None;
        }
        for stream in state.live() {
            stream.detach();
        }
    }

    /// 等到有流需要快照；随后驱动应调用 [`Self::provide`]。可取消。
    pub(crate) async fn snapshot_wanted(&self) {
        self.wanted.notified().await;
    }

    /// 把当前投影交给正在等的流。
    pub(crate) fn provide(&self, snapshot: &AgentSnapshot) {
        let hello = {
            let mut state = self.lock();
            let waiting = |stream: &Arc<Shared>| stream.lock().phase == Phase::Requested;
            if !state.live().iter().any(waiting) {
                return;
            }
            // 握手总在第一份投影之前，因此这里必有 `hello`。
            let Some(hello) = state.hello.clone() else {
                return;
            };
            hello
        };
        // 任务很多时复制要几十毫秒，不能占着锁：外壳会在主线程上接入新的流。
        let snapshot = WireSnapshot::new(hello, snapshot.clone());
        for stream in self.lock().live() {
            if stream.lock().phase == Phase::Requested {
                stream.push_snapshot(snapshot.clone());
            }
        }
    }

    /// 投影随连接一起结束：留下最后一份，断线期间新开的界面仍能看到数据。
    pub(crate) fn park(&self, snapshot: AgentSnapshot) {
        let mut state = self.lock();
        state.offline = true;
        let loading = snapshot.daemon.task_total.is_some() || snapshot.daemon.queue_total.is_some();
        if !(loading && state.last.is_some()) {
            state.last = state
                .hello
                .clone()
                .map(|hello| WireSnapshot::new(hello, snapshot));
        }
        for stream in state.live() {
            if stream.lock().phase != Phase::Synced {
                state.serve_last(&stream);
            }
        }
    }

    /// 投影即将消费这一帧，先取出文本；没有流需要时返回 `None`，不做序列化。
    pub(crate) fn encode_event(&self, event: &ServiceEvent) -> Option<Arc<str>> {
        let ServiceEvent::Agent(event) = event else {
            return None;
        };
        let needed = self
            .lock()
            .live()
            .iter()
            .any(|stream| stream.lock().phase == Phase::Synced);
        needed.then(|| encode(&WireItem::Event { event })).flatten()
    }

    /// 下发一个已被投影接受的事件。
    pub(crate) fn event(&self, text: &Arc<str>) {
        for stream in self.lock().live() {
            stream.push_event(text);
        }
    }

    /// 断线超过宽限。
    pub(crate) fn stale(&self) {
        let mut state = self.lock();
        state.stale = true;
        self.push_state(&mut state, &WireItem::Stale);
    }

    pub(crate) fn fatal(&self, error: &HostErrorDto) {
        self.push_state(&mut self.lock(), &WireItem::Fatal { error });
    }

    fn push_state(&self, state: &mut HubState, item: &WireItem<'_>) {
        let Some(text) = encode(item) else { return };
        for stream in state.live() {
            stream.update(|queue| queue.items.push_back(Queued::State(Arc::clone(&text))));
        }
    }

    /// 驱动已退出：各流交付完积压、导入都有结果之后结束。
    pub(crate) fn end(&self) {
        let mut state = self.lock();
        state.ended = true;
        state.finish_streams();
    }
}

/// 会话侧。
impl WireHub {
    pub(crate) fn attach(self: &Arc<Self>, runtime: Handle) -> Arc<WireStream> {
        let shared = Arc::new(Shared::default());
        {
            let mut state = self.lock();
            state.serve_last(&shared);
            for (id, import) in &state.imports {
                if let Some(text) = &import.last {
                    shared.push_import(id, text);
                }
            }
            shared.lock().ended = state.is_over();
            state.streams.push(Arc::downgrade(&shared));
        }
        Arc::new(WireStream {
            hub: Arc::clone(self),
            shared,
            runtime,
            pace: tokio::sync::Mutex::default(),
        })
    }

    /// 把一次导入的更新转给全部流，直到它结束；返回导入编号。
    /// 返回时进度已经登记：之后接入的流收不到这个编号，就说明导入不在这个会话里。
    pub(crate) fn track_import(
        self: &Arc<Self>,
        runtime: &Handle,
        handle: Arc<ImportHandle>,
    ) -> Arc<str> {
        // 界面会跨会话、跨重启记住编号，所以不能从 1 数起。
        let id: Arc<str> = format!("import-{:016x}", rand::random::<u64>()).into();
        self.lock().imports.insert(
            Arc::clone(&id),
            Import {
                handle: Arc::clone(&handle),
                last: None,
                finished: false,
            },
        );
        // 句柄一建好就带着起始进度，这里不会等待。
        if let Some(Some(update)) = handle.next_update().now_or_never() {
            self.import(&id, &update);
        }
        let hub = Arc::clone(self);
        let import = Arc::clone(&id);
        runtime.spawn(async move {
            while let Some(update) = handle.next_update().await {
                hub.import(&import, &update);
            }
        });
        id
    }

    /// 取消一次导入；已结束或未知的编号没有作用。
    pub(crate) fn cancel_import(&self, id: &str) {
        if let Some(import) = self.lock().imports.get(id) {
            import.handle.cancel();
        }
    }

    /// 界面已处理完结果，之后接入的流不再收到它。还没结束的导入不受影响。
    pub(crate) fn acknowledge_import(&self, id: &str) {
        let mut state = self.lock();
        if state.imports.get(id).is_some_and(|import| import.finished) {
            state.imports.remove(id);
        }
    }

    fn import(&self, id: &Arc<str>, update: &ImportUpdateDto) {
        let text = encode(&WireItem::Import {
            import_id: id,
            update,
        });
        let mut state = self.lock();
        if let Some(import) = state.imports.get_mut(id) {
            import.last.clone_from(&text);
            import.finished = matches!(update, ImportUpdateDto::Finished { .. });
        }
        if let Some(text) = text {
            for stream in state.live() {
                stream.push_import(id, &text);
            }
        }
        state.finish_streams();
    }
}

/// 一个界面的事件流。由 [`crate::HostSession::attach_wire`] 创建；界面重建时另开一条。
///
/// 停止时先 [`Self::stop`]，让挂起的 [`Self::next_batch`] 返回；直接取消 `next_batch`
/// 可能丢掉正在交付的那一批。
#[derive(uniffi::Object)]
pub struct WireStream {
    hub: Arc<WireHub>,
    shared: Arc<Shared>,
    /// 快照的序列化放到它的阻塞线程上，不占用调用方线程。
    runtime: Handle,
    /// 同时让并发的 `next_batch` 逐个执行。
    pace: tokio::sync::Mutex<Pace>,
}

#[uniffi::export(async_runtime = "tokio")]
impl WireStream {
    /// 下一批信号，JSON 数组文本。先是还没确认的导入结果（如果有）与当前快照，之后是增量。
    /// 会话结束且积压已交付、或已 [`Self::stop`] 后返回 `None`。
    pub async fn next_batch(&self) -> Option<String> {
        let mut pace = self.pace.lock().await;
        let batch = loop {
            if self.shared.request_snapshot() {
                self.hub.wanted.notify_one();
            }
            match self.shared.next(&pace) {
                Next::Deliver(batch) => break batch,
                Next::Finished => return None,
                Next::Wait => self.shared.changed.notified().await,
                Next::WaitUntil(due) => tokio::select! {
                    () = self.shared.changed.notified() => {}
                    () = sleep_until(due) => {}
                },
            }
        };
        let encoded = match batch {
            Batch::Texts { texts, events_only } => {
                if events_only {
                    pace.events = Some(Instant::now());
                }
                return Some(format!("[{}]", texts.join(",")));
            }
            Batch::Page(page) => {
                pace.table = Some(Instant::now());
                page.to_json().map_err(|error| error.to_string())
            }
            Batch::Snapshot(snapshot) => {
                pace.table = Some(Instant::now());
                match self
                    .runtime
                    .spawn_blocking(move || snapshot.to_json())
                    .await
                {
                    Ok(encoded) => encoded.map_err(|error| error.to_string()),
                    Err(error) => Err(error.to_string()),
                }
            }
        };
        Some(encoded.unwrap_or_else(|reason| self.fail(reason)))
    }
}

#[uniffi::export]
impl WireStream {
    /// 停止这条流（幂等）：挂起与之后的 [`Self::next_batch`] 都立即返回 `None`。
    /// 不影响会话与其他流。
    pub fn stop(&self) {
        self.shared.update(|queue| {
            *queue = Queue {
                stopped: true,
                ..Queue::default()
            };
        });
    }
}

impl WireStream {
    /// 状态没能交出去，后面的事件都无从接续：报告错误并结束这条流。
    fn fail(&self, reason: String) -> String {
        tracing::error!(%reason, "wire state cannot be encoded");
        self.shared.update(|queue| {
            queue.clear_state();
            queue.ended = true;
        });
        let error = HostErrorDto::new(ErrorCodeDto::Internal, reason);
        encode(&WireItem::Fatal { error: &error })
            .map_or_else(String::new, |text| format!("[{text}]"))
    }
}
