//! 发往控制面的运行记录：用到社区的下载有什么结果，每次连接是否成功。运营者据此找出错误的文件
//! 记录并改进调度。
//!
//! 下载结果存盘，送到为止；连接结果只在内存里，没有送到就丢弃。

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use fluxlink_path::native::{NativeError, NativeSession};
use fluxlink_proto::control::SessionCloseReason;
use fluxlink_proto::ticket::{AuditTraceId, TicketId};
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use tokio::task::spawn_blocking;
use tokio::time::Instant;

use crate::{Control, Failed, Reach, Resource, private, unix_now};

#[cfg(test)]
mod tests;

const FILE: &str = "reports.json";
/// 控制面单次接受的条数。
const BATCH: usize = 64;
/// 每种记录最多留这么多条，新的替换最旧的。
const MOST: usize = 256;
/// 控制面接受的期限，从下载结束算起。
const KEEP_SECS: i64 = 7 * 24 * 3600;
/// 等几乎同时发生的几条一起送出。
const GATHER: Duration = Duration::from_secs(2);
const RETRY_MIN: Duration = Duration::from_secs(30);
const RETRY_MAX: Duration = Duration::from_secs(3600);

/// 一次用到社区的下载。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Outcome {
    /// 随机编号，重试时不变。
    pub id: [u8; 16],
    pub resource: Resource,
    /// 查询到的来源映射。
    pub mapping: [u8; 16],
    /// 完成的文件的哈希；`None` = 与查询到的不一致，社区的数据已经丢弃。
    pub root: Option<[u8; 32]>,
    pub peer_bytes: u64,
    /// Unix 秒。
    pub started_at: i64,
    pub duration_ms: u64,
}

impl Outcome {
    fn is_expired(&self, now: i64) -> bool {
        let secs = i64::try_from(self.duration_ms / 1000).unwrap_or(i64::MAX);
        self.started_at.saturating_add(secs) < now.saturating_sub(KEEP_SECS)
    }
}

/// 会话最初怎样建成。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Route {
    V4,
    V6,
    Lan,
}

/// 没有连上时走到了哪一步，后面的更远。
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Stage {
    Punch,
    Handshake,
    Authorization,
}

impl Stage {
    pub(crate) const fn of(error: &NativeError) -> Self {
        match error {
            NativeError::HandshakeTimeout
            | NativeError::Connect(_)
            | NativeError::Connection(_) => Self::Handshake,
            NativeError::AuthorizationTimeout | NativeError::Ticket(_) => Self::Authorization,
            _ => Self::Punch,
        }
    }
}

/// 粗粒度的 NAT 类型。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Nat {
    /// 可以直接连入。
    Open,
    /// 对外的端口不随目标变化。
    Stable,
}

impl Nat {
    pub(crate) const fn new(inbound: bool, stable_mapping: bool) -> Option<Self> {
        match (inbound, stable_mapping) {
            (true, _) => Some(Self::Open),
            (false, true) => Some(Self::Stable),
            // 也可能只是没有测出来。
            (false, false) => None,
        }
    }
}

impl Reach {
    pub(crate) fn nat(&self) -> Option<Nat> {
        Nat::new(self.inbound, self.stable_mapping)
    }
}

/// 一次由本机发起的连接。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Connection {
    pub ticket: TicketId,
    pub trace: AuditTraceId,
    pub result: Result<Route, Stage>,
    /// 没有连上时为空。
    pub closed: Option<Closed>,
    pub nat: Option<Nat>,
    pub peer_nat: Option<Nat>,
    /// 从开始连接到有结果。
    pub took: Duration,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Closed {
    Released,
    Denied,
    PeerClosed,
    PeerDenied,
    RelayClosed,
    TransportLost,
}

impl Closed {
    pub(crate) fn of(session: &NativeSession) -> Self {
        let Some(end) = session.end_reason() else {
            return Self::Released;
        };
        match end.reason {
            SessionCloseReason::Released => Self::Released,
            SessionCloseReason::Denied(_) => Self::Denied,
            SessionCloseReason::PeerClosed(None) => Self::PeerClosed,
            SessionCloseReason::PeerClosed(Some(_)) => Self::PeerDenied,
            SessionCloseReason::RelayClosed(_) => Self::RelayClosed,
            SessionCloseReason::TransportLost => Self::TransportLost,
        }
    }
}

#[derive(Default)]
struct State {
    downloads: Vec<Outcome>,
    connections: Vec<Connection>,
    /// `downloads` 与磁盘上的不同。
    dirty: bool,
}

/// 由服务持有，节点重开时不丢。
pub(crate) struct Outbox {
    path: PathBuf,
    state: Mutex<State>,
    /// 一次只有一个写盘。
    writing: Mutex<()>,
    /// 每多一条记录加一。
    changed: watch::Sender<u64>,
}

fn load(path: &Path) -> io::Result<Vec<Outcome>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(error) => Err(error),
    }
}

impl Outbox {
    pub(crate) fn open(dir: &Path) -> Self {
        let path = dir.join(FILE);
        // 只是统计，读不出来不妨碍使用社区。
        let downloads = load(&path).unwrap_or_else(|error| {
            tracing::warn!(%error, "saved download reports were not read");
            Vec::new()
        });
        Self {
            path,
            state: Mutex::new(State {
                downloads,
                ..State::default()
            }),
            writing: Mutex::default(),
            changed: watch::Sender::new(0),
        }
    }

    /// 有新的记录时变化。
    pub(crate) fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// 有值得为它联网的下载结果。
    pub(crate) fn has_unsent(&self) -> bool {
        let now = unix_now();
        self.state().downloads.iter().any(|it| !it.is_expired(now))
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn download(&self, outcome: Outcome) {
        let mut state = self.state();
        let excess = (state.downloads.len() + 1).saturating_sub(MOST);
        state.downloads.drain(..excess);
        state.downloads.push(outcome);
        state.dirty = true;
        drop(state);
        self.changed.send_modify(|count| *count += 1);
    }

    pub(crate) fn connection(&self, connection: Connection) {
        let mut state = self.state();
        let excess = (state.connections.len() + 1).saturating_sub(MOST);
        state.connections.drain(..excess);
        state.connections.push(connection);
        drop(state);
        self.changed.send_modify(|count| *count += 1);
    }

    pub(crate) async fn save(self: &Arc<Self>) {
        let this = Arc::clone(self);
        let saved = spawn_blocking(move || this.write()).await;
        if let Err(error) = saved.map_err(io::Error::other).flatten() {
            tracing::warn!(%error, "download reports were not saved");
        }
    }

    /// 没有变化时不访问磁盘。
    pub(crate) fn write(&self) -> io::Result<()> {
        let _writing = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        let downloads = {
            let mut state = self.state();
            if !std::mem::take(&mut state.dirty) {
                return Ok(());
            }
            state.downloads.clone()
        };
        let stored = if downloads.is_empty() {
            private::remove_if_exists(&self.path)
        } else {
            serde_json::to_vec(&downloads)
                .map_err(io::Error::from)
                .and_then(|bytes| private::store(&self.path, &bytes))
        };
        if stored.is_err() {
            self.state().dirty = true;
        }
        stored
    }

    fn is_empty(&self) -> bool {
        let state = self.state();
        state.downloads.is_empty() && state.connections.is_empty()
    }

    /// 存盘并送出，直到取消。没有记录时不唤醒，也不访问磁盘。
    pub(crate) async fn run(self: Arc<Self>, control: Arc<dyn Control>) {
        let mut pause = RETRY_MIN;
        let mut next = Instant::now();
        let mut changed = self.subscribe();
        loop {
            changed.borrow_and_update();
            self.save().await;
            if !self.is_empty() && Instant::now() >= next {
                tokio::time::sleep(GATHER).await;
                match self.submit(control.as_ref()).await {
                    Ok(()) => pause = RETRY_MIN,
                    Err(failed) => {
                        next = Instant::now() + pause.max(failed.retry_after);
                        pause = (pause * 2).min(RETRY_MAX);
                    }
                }
                self.save().await;
            }
            let waiting = !self.is_empty();
            tokio::select! {
                _ = changed.changed() => {}
                () = tokio::time::sleep_until(next), if waiting => {}
            }
        }
    }

    /// 送出全部记录。
    pub(crate) async fn submit(&self, control: &dyn Control) -> Result<(), Failed> {
        loop {
            let connections: Vec<_> = {
                let mut state = self.state();
                let count = state.connections.len().min(BATCH);
                state.connections.drain(..count).collect()
            };
            if !connections.is_empty() {
                control.report_connections(&connections).await?;
                continue;
            }
            let batch: Vec<_> = {
                let mut state = self.state();
                let (now, before) = (unix_now(), state.downloads.len());
                state.downloads.retain(|outcome| !outcome.is_expired(now));
                state.dirty |= state.downloads.len() != before;
                state.downloads.iter().take(BATCH).cloned().collect()
            };
            if batch.is_empty() {
                return Ok(());
            }
            control.report_downloads(&batch).await?;
            let mut state = self.state();
            state
                .downloads
                .retain(|outcome| batch.iter().all(|sent| sent.id != outcome.id));
            state.dirty = true;
        }
    }
}
