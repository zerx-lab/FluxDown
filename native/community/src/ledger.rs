//! 一个账号在本机欠下的回执：取得的票据，以及签名后还没有送达的回执。
//!
//! 票据写进磁盘之后才能使用；进程中途退出时，下次打开据此补签。每个账号一个目录，
//! 换账号不会混在一起，也不会删掉前一个账号的。

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::SigningKey;
use fluxlink_path::native::Totals;
use fluxlink_proto::admission::SignedReceipt;
use fluxlink_proto::control::{TERMINAL_RECOVERED, TransferReceipt};
use fluxlink_proto::ticket::{AuditTraceId, PeerId, SignedTicket, TicketId};
use serde::{Deserialize, Serialize};
use tokio::sync::Notify;
use tokio::task::spawn_blocking;
use tokio::time::Instant;

use crate::{Control, Debt, Failed, Verdict, private, unix_now};

#[cfg(test)]
mod tests;

pub(crate) const FILE: &str = "receipts.json";
/// 控制面单次接受的份数。
const BATCH: usize = 64;
/// 控制面接受补交的期限。
pub(crate) const KEEP: Duration = Duration::from_secs(7 * 24 * 3600);
const RETRY_MIN: Duration = Duration::from_secs(10);
const RETRY_MAX: Duration = Duration::from_secs(600);

/// 一张还没有回执的票据。
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Owed {
    ticket: String,
    /// 可能已经用它连接过。
    used: bool,
    /// 它与各次续票中最晚的到期时间。
    until: i64,
    received: u64,
    sent: u64,
    duration_ms: u64,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Signed {
    at: i64,
    ticket: [u8; 16],
    receipt: String,
    /// 控制面要求保留（不属于提交的账号）：本次运行不再重复提交。
    #[serde(skip)]
    held: bool,
    /// 签名的次序；由磁盘读出的为 0。
    #[serde(skip)]
    number: u64,
}

/// 已经签过回执的撮合，到期之前不得再用。
#[derive(Clone, Serialize, Deserialize)]
struct Spent {
    trace: [u8; 16],
    until: i64,
}

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(default)]
struct Book {
    owed: Vec<Owed>,
    signed: Vec<Signed>,
    spent: Vec<Spent>,
}

struct Entry {
    id: TicketId,
    trace: AuditTraceId,
    owed: Owed,
}

#[derive(Default)]
struct State {
    owed: Vec<Entry>,
    signed: Vec<Signed>,
    spent: Vec<Spent>,
    last: u64,
    /// 不大于此次序的回执已经在磁盘上，可以提交。
    stored: u64,
    dirty: bool,
}

pub(crate) struct Ledger {
    path: PathBuf,
    key: SigningKey,
    local: PeerId,
    state: Mutex<State>,
    /// 写盘时持有，后写的内容总是更新。
    writing: Mutex<()>,
    changed: Notify,
}

impl Ledger {
    /// 读出上次留下的，并为没有结果的票据补签。文件损坏时返回错误，不覆盖它。
    pub(crate) fn open(dir: &Path, key: SigningKey) -> io::Result<Self> {
        let path = dir.join(FILE);
        let book: Book = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => Book::default(),
            Err(error) => return Err(error),
        };
        let ledger = Self {
            path,
            local: PeerId(key.verifying_key().to_bytes()),
            key,
            state: Mutex::new(State {
                signed: book.signed,
                spent: book.spent,
                ..State::default()
            }),
            writing: Mutex::default(),
            changed: Notify::new(),
        };
        for owed in book.owed {
            ledger.recover(owed);
        }
        Ok(ledger)
    }

    fn recover(&self, owed: Owed) {
        let ticket = STANDARD
            .decode(&owed.ticket)
            .ok()
            .and_then(|bytes| SignedTicket::decode(&bytes).ok());
        let Some(ticket) = ticket else {
            tracing::warn!("an owed ticket could not be read back");
            return;
        };
        let (ticket, local) = (ticket.payload, self.local);
        let receipt = if owed.used {
            TransferReceipt::recovered(&ticket, local, owed.received, owed.sent, owed.duration_ms)
        } else {
            TransferReceipt::unused(&ticket, local)
        };
        match receipt {
            Ok(receipt) => {
                self.state().owed.push(Entry {
                    id: ticket.ticket_id,
                    trace: ticket.audit_trace_id,
                    owed,
                });
                self.settle(receipt);
            }
            Err(error) => tracing::warn!(%error, "an owed ticket belongs to another key"),
        }
    }

    pub(crate) const fn local(&self) -> PeerId {
        self.local
    }

    /// 已经签过回执、还没有到期的撮合。
    pub(crate) fn spent(&self) -> Vec<(AuditTraceId, i64)> {
        let state = self.state();
        let spent = state.spent.iter();
        spent
            .map(|spent| (AuditTraceId(spent.trace), spent.until))
            .collect()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn touch(&self, mut state: MutexGuard<'_, State>) {
        state.dirty = true;
        drop(state);
        self.changed.notify_one();
    }

    /// 记下一张票据。[`Self::save`] 成功之后才能使用；`used` = 之后会用它连接。
    /// 这个撮合已经记过账或签过回执时为 `None`。
    pub(crate) fn owe(self: &Arc<Self>, ticket: SignedTicket, used: bool) -> Option<Claim> {
        let trace = ticket.payload.audit_trace_id;
        let mut state = self.state();
        if state.owed.iter().any(|entry| entry.trace == trace)
            || state.spent.iter().any(|spent| spent.trace == trace.0)
        {
            return None;
        }
        state.owed.push(Entry {
            id: ticket.payload.ticket_id,
            trace,
            owed: Owed {
                ticket: STANDARD.encode(ticket.encode()),
                used,
                until: ticket.payload.expires_at,
                received: 0,
                sent: 0,
                duration_ms: 0,
            },
        });
        self.touch(state);
        Some(Claim {
            ledger: Arc::clone(self),
            ticket,
            fate: Fate::Unused,
        })
    }

    /// 更新一张还没有回执的票据；`change` 返回是否有变化。
    fn update(&self, id: TicketId, change: impl FnOnce(&mut Owed) -> bool) {
        let mut state = self.state();
        if let Some(entry) = state.owed.iter_mut().find(|entry| entry.id == id)
            && change(&mut entry.owed)
        {
            self.touch(state);
        }
    }

    /// 这个撮合的会话换上了更晚到期的票据。
    pub(crate) fn renewed(&self, trace: AuditTraceId, until: i64) {
        let mut state = self.state();
        let entry = state.owed.iter_mut().find(|entry| entry.trace == trace);
        if let Some(entry) = entry.filter(|entry| entry.owed.until < until) {
            entry.owed.until = until;
            self.touch(state);
        }
    }

    /// 签名并等待送出，它的票据从此不能再用。每张票据只有第一次有效。
    pub(crate) fn settle(&self, receipt: TransferReceipt) {
        let id = receipt.ticket_id;
        let mut state = self.state();
        let Some(at) = state.owed.iter().position(|entry| entry.id == id) else {
            tracing::warn!("a receipt names a ticket that is not owed");
            return;
        };
        let Entry { trace, owed, .. } = state.owed.swap_remove(at);
        state.spent.push(Spent {
            trace: trace.0,
            until: owed.until,
        });
        self.sign(&mut state, receipt);
        self.touch(state);
    }

    /// 为控制面催交的票据补签。本机仍记着的不必管：正在使用，或回执还没有送到。
    pub(crate) fn answer_for(&self, debts: &[Debt]) {
        let mut state = self.state();
        for debt in debts {
            let known = state.owed.iter().any(|entry| entry.trace == debt.trace)
                || state
                    .signed
                    .iter()
                    .any(|signed| signed.ticket == debt.ticket.0);
            if known || debt.local != self.local {
                continue;
            }
            // 记录已经丢失，说不出当时传了多少。
            let receipt = TransferReceipt {
                audit_trace_id: debt.trace,
                ticket_id: debt.ticket,
                app_id: debt.app_id,
                local_peer: debt.local,
                remote_peer: debt.remote,
                content_id: debt.content,
                verified_bytes: 0,
                sent_bytes: 0,
                duration_ms: 0,
                terminal_code: Some(TERMINAL_RECOVERED.to_owned()),
            };
            self.sign(&mut state, receipt);
        }
        self.touch(state);
    }

    fn sign(&self, state: &mut State, receipt: TransferReceipt) {
        let ticket = receipt.ticket_id.0;
        match SignedReceipt::sign(receipt, &self.key) {
            Ok(signed) => {
                state.last += 1;
                state.signed.push(Signed {
                    at: unix_now(),
                    ticket,
                    receipt: STANDARD.encode(signed.encode()),
                    held: false,
                    number: state.last,
                });
            }
            Err(error) => tracing::warn!(%error, "a receipt could not be signed"),
        }
    }

    /// 留下了没有交代或没有送出的票据，并且控制面还接受，须打开节点处理。
    pub(crate) fn has_debts(dir: &Path) -> bool {
        let book = std::fs::read(dir.join(FILE)).ok();
        let book = book.and_then(|bytes| serde_json::from_slice::<Book>(&bytes).ok());
        let oldest = unix_now().saturating_sub(KEEP.as_secs() as i64);
        book.is_some_and(|book| {
            book.owed.iter().any(|owed| owed.until >= oldest)
                || book.signed.iter().any(|signed| signed.at >= oldest)
        })
    }

    pub(crate) async fn save(self: &Arc<Self>) -> io::Result<()> {
        let this = Arc::clone(self);
        spawn_blocking(move || this.write())
            .await
            .map_err(io::Error::other)?
    }

    fn write(&self) -> io::Result<()> {
        let _writing = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        let (book, last) = {
            let mut state = self.state();
            if !state.dirty {
                return Ok(());
            }
            let now = unix_now();
            let oldest = now.saturating_sub(KEEP.as_secs() as i64);
            state.signed.retain(|signed| signed.at >= oldest);
            state.spent.retain(|spent| spent.until >= now);
            state.dirty = false;
            let book = Book {
                owed: state.owed.iter().map(|entry| entry.owed.clone()).collect(),
                signed: state.signed.clone(),
                spent: state.spent.clone(),
            };
            (book, state.last)
        };
        let stored = serde_json::to_vec(&book)
            .map_err(io::Error::from)
            .and_then(|bytes| private::store(&self.path, &bytes));
        let mut state = self.state();
        if stored.is_ok() {
            state.stored = last;
        } else {
            state.dirty = true;
        }
        stored
    }

    /// 存盘并送出，直到取消。没有欠账时不唤醒，也不访问磁盘。
    pub(crate) async fn run(self: Arc<Self>, control: Arc<dyn Control>) {
        let mut pause = RETRY_MIN;
        let mut next = Instant::now();
        loop {
            if let Err(error) = self.save().await {
                tracing::warn!(%error, "receipts were not saved");
                tokio::time::sleep(RETRY_MIN).await;
                continue;
            }
            if !self.batch(1).is_empty() && Instant::now() >= next {
                match self.submit(control.as_ref()).await {
                    Ok(()) => pause = RETRY_MIN,
                    Err(failed) => {
                        next = Instant::now() + pause.max(failed.retry_after);
                        pause = (pause * 2).min(RETRY_MAX);
                    }
                }
            }
            // 等待重试期间的变化照常存盘。
            let waiting = !self.batch(1).is_empty();
            tokio::select! {
                () = self.changed.notified() => {}
                () = tokio::time::sleep_until(next), if waiting => {}
            }
        }
    }

    /// 最早的至多 `most` 份已存盘、等待提交的回执。
    fn batch(&self, most: usize) -> Vec<String> {
        let state = self.state();
        let waiting = |signed: &&Signed| !signed.held && signed.number <= state.stored;
        let waiting = state.signed.iter().filter(waiting).take(most);
        waiting.map(|signed| signed.receipt.clone()).collect()
    }

    /// 送出全部已存盘的回执。
    pub(crate) async fn submit(&self, control: &dyn Control) -> Result<(), Failed> {
        loop {
            let batch = self.batch(BATCH);
            if batch.is_empty() {
                return Ok(());
            }
            let verdicts = control.submit(&batch).await?;
            if verdicts.len() != batch.len() {
                return Err(Failed::default());
            }
            self.close(&batch, &verdicts);
        }
    }

    fn close(&self, batch: &[String], verdicts: &[Verdict]) {
        let mut state = self.state();
        for (receipt, verdict) in batch.iter().zip(verdicts) {
            match verdict {
                Verdict::Final => state.signed.retain(|signed| signed.receipt != *receipt),
                Verdict::Keep => {
                    let kept = state.signed.iter_mut().filter(|s| s.receipt == *receipt);
                    kept.for_each(|signed| signed.held = true);
                }
            }
        }
        self.touch(state);
    }
}

/// 丢弃 [`Claim`] 时怎样交代它。
enum Fate {
    /// 没有连接过，或连上后没有用它传输。
    Unused,
    /// 尝试过连接，但没有得到可用的会话。
    Unreachable,
    /// 传输已经开始，回执由库产生。
    Library,
}

/// 一张记在账上的票据。不论在哪一步放弃，丢弃时都会交代它的结果。
pub(crate) struct Claim {
    ledger: Arc<Ledger>,
    ticket: SignedTicket,
    fate: Fate,
}

impl Claim {
    pub(crate) const fn ticket(&self) -> &SignedTicket {
        &self.ticket
    }

    /// 即将连接，或会话在传输开始之前就由对端结束了。
    pub(crate) fn unreachable(&mut self) {
        self.fate = Fate::Unreachable;
    }

    pub(crate) fn connected(&mut self) {
        self.fate = Fate::Unused;
    }

    /// 传输已经开始，回执由库产生。
    pub(crate) fn started(&mut self) {
        self.fate = Fate::Library;
    }

    /// 续票时记到期时间用。
    pub(crate) fn record(&self) -> (Arc<Ledger>, AuditTraceId) {
        (Arc::clone(&self.ledger), self.ticket.payload.audit_trace_id)
    }

    /// 即将用它传输。存盘之后，中途退出会按「用过」补签。
    pub(crate) fn in_use(&self) {
        let id = self.ticket.payload.ticket_id;
        self.ledger
            .update(id, |owed| !std::mem::replace(&mut owed.used, true));
    }

    /// 记下至今的字节数，供补签时填写。
    pub(crate) fn note(&self, totals: Totals) {
        self.ledger.update(self.ticket.payload.ticket_id, |owed| {
            if (owed.received, owed.sent) == (totals.verified_bytes, totals.sent_bytes) {
                return false;
            }
            owed.received = totals.verified_bytes;
            owed.sent = totals.sent_bytes;
            owed.duration_ms = totals.duration_ms;
            true
        });
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let state = match self.fate {
            Fate::Unused => TransferReceipt::unused,
            Fate::Unreachable => TransferReceipt::unreachable,
            Fate::Library => return,
        };
        match state(&self.ticket.payload, self.ledger.local) {
            Ok(receipt) => self.ledger.settle(receipt),
            Err(error) => tracing::warn!(%error, "a ticket was issued for another node"),
        }
    }
}
