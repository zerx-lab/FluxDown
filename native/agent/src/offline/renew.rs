//! FluxCloud 文件的签名地址会过期，交付域名也可能故障。本机任务因此失败时，按失败原因换发
//! 地址（必要时排除故障域名），再用 `daemon.task.renewOffline` 从新地址重新下载。
//!
//! 由失败事件驱动；只重试明确未提交的写操作，以及重连后失败的只读查询。
//! 每个本机任务在时间窗内的换发次数有上限，避免源头真的不可用时无限循环。

use std::collections::{HashMap, VecDeque};
use std::io::ErrorKind;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use fluxdown_protocol::daemon::OfflineDeliverySource;
use fluxdown_protocol::{ApplicationErrorCode, ErrorReason, RpcErrorData, TaskDto};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

/// 时间窗内单个本机任务最多换发的次数。
const MAX_RENEWALS: usize = 6;
/// 换发计数的时间窗。
const RENEWAL_WINDOW: Duration = Duration::from_secs(30 * 60);

pub(super) const FIRST_BUSY_RETRY_DELAY: Duration = Duration::from_millis(250);
pub(super) const MAX_BUSY_RETRY_DELAY: Duration = Duration::from_secs(5);
/// Renew again before the roughly 15-minute lifetime of the signed links elapses.
pub(super) const MAX_PENDING_ISSUANCE_AGE: Duration = Duration::from_secs(10 * 60);

/// Only these pre-commit conflicts guarantee that resending the same renewal is safe.
pub(super) fn precommit_busy(error: &RpcErrorData) -> bool {
    error.code == ApplicationErrorCode::Conflict
        && error.retryable
        && matches!(
            error.reason,
            Some(ErrorReason::OfflinePublicationBusy | ErrorReason::OfflineTaskBusy)
        )
}

/// The legacy daemon can recover a checkpoint from disk even when the task row
/// shows zero progress. Do not let changeUrl reuse such bytes from another source.
pub(super) async fn legacy_source_safe(task: &TaskDto, source: &OfflineDeliverySource) -> bool {
    fn plain_http(value: &str) -> Option<reqwest::Url> {
        let url = reqwest::Url::parse(value).ok()?;
        (matches!(url.scheme(), "http" | "https")
            && url.host_str().is_some()
            && url.username().is_empty()
            && url.password().is_none()
            && !Path::new(url.path())
                .extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| {
                    ["m3u", "m3u8", "mpd"]
                        .iter()
                        .any(|kind| extension.eq_ignore_ascii_case(kind))
                }))
        .then_some(url)
    }

    let Some(old_url) = plain_http(&task.url) else {
        return false;
    };
    let Some(url) = plain_http(&source.url) else {
        return false;
    };
    let dir = Path::new(&task.save_dir);
    // The legacy RPC preserves existing headers. Never send those credentials to a new origin.
    if (!source.headers.is_empty() && old_url.origin() != url.origin())
        || !dir.is_absolute()
        || Path::new(&task.file_name)
            .file_name()
            .and_then(|name| name.to_str())
            != Some(task.file_name.as_str())
    {
        return false;
    }
    let mut partial = dir.join(&task.file_name).into_os_string();
    partial.push(".fdownloading");
    matches!(
        tokio::fs::symlink_metadata(std::path::PathBuf::from(partial)).await,
        Err(error) if error.kind() == ErrorKind::NotFound
    )
}

/// 本机任务失败的原因中可以靠换发地址解决的两类。
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Failure {
    /// 地址过期 / 被拒（401 / 403 / 404 / 410）：同一交付域名换发即可。
    Expired,
    /// 交付侧故障（5xx / 408 / 429 / 连接失败）：换发时排除上一次的交付域名。
    Delivery,
}

/// 由 daemon 任务的错误文本判断能否靠换发地址恢复；本地错误（磁盘、权限等）返回 `None`。
///
/// 引擎错误没有结构化字段：HTTP 失败形如 `HTTP status client error (403 Forbidden) for url (…)`
/// 或 `HTTP 403`，网络失败带稳定的 `[net:<类别>]` 标签（`fluxdown_engine::net_failure`）。
pub(super) fn classify(error_message: &str) -> Option<Failure> {
    let lower = error_message.to_ascii_lowercase();
    if let Some(status) = http_status(&lower) {
        return match status {
            401 | 403 | 404 | 410 => Some(Failure::Expired),
            408 | 429 | 500..=599 => Some(Failure::Delivery),
            _ => None,
        };
    }
    lower.contains("[net:").then_some(Failure::Delivery)
}

/// 错误文本里的 HTTP 状态码：只看 `http` 字样后的 32 个字符，跳过地址里的 `http://` /
/// `https://`（地址本身可能含数字），状态码限 100–599。
fn http_status(lower: &str) -> Option<u16> {
    let mut rest = lower;
    while let Some(at) = rest.find("http") {
        let after = rest.get(at + 4..)?;
        if !(after.starts_with(':') || after.starts_with("s:")) {
            let window: String = after.chars().take(32).collect();
            let status = window
                .split(|ch: char| !ch.is_ascii_digit())
                .filter(|digits| digits.len() == 3)
                .find_map(|digits| digits.parse::<u16>().ok())
                .filter(|status| (100..=599).contains(status));
            if status.is_some() {
                return status;
            }
        }
        rest = after;
    }
    None
}

/// 每个本机任务的换发次数限制。
#[derive(Default)]
pub(super) struct Attempts {
    recent: Mutex<HashMap<String, VecDeque<Instant>>>,
}

impl Attempts {
    /// 记一次换发；时间窗内已达上限时返回 `false`（不换发）。
    pub(super) fn allow(&self, local_id: &str, now: Instant) -> bool {
        let mut recent = self
            .recent
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        recent.retain(|_, stamps| {
            while stamps
                .front()
                .is_some_and(|stamp| now.saturating_duration_since(*stamp) > RENEWAL_WINDOW)
            {
                stamps.pop_front();
            }
            !stamps.is_empty()
        });
        let stamps = recent.entry(local_id.to_owned()).or_default();
        if stamps.len() >= MAX_RENEWALS {
            return false;
        }
        stamps.push_back(now);
        true
    }
}

#[derive(Default)]
enum Indication {
    #[default]
    AwaitingFailure,
    Queued(Failure),
    RetryOnReconnect(Failure),
    Handled,
}

pub(super) struct Job {
    pub(super) ended: CancellationToken,
    revision: AtomicI64,
    pub(super) commit_possible: AtomicBool,
    pub(super) retry_on_reconnect: AtomicBool,
}

impl Job {
    pub(super) fn new(revision: Option<i64>) -> Self {
        Self {
            ended: CancellationToken::new(),
            revision: AtomicI64::new(revision.unwrap_or(-1)),
            commit_possible: AtomicBool::new(false),
            retry_on_reconnect: AtomicBool::new(false),
        }
    }

    pub(super) fn revision(&self) -> Option<i64> {
        let revision = self.revision.load(Ordering::Relaxed);
        (revision >= 0).then_some(revision)
    }

    pub(super) fn match_revision(&self, revision: i64) -> bool {
        let previous =
            self.revision
                .compare_exchange(-1, revision, Ordering::Relaxed, Ordering::Relaxed);
        previous.is_ok() || previous == Err(revision)
    }
}

#[derive(Default)]
struct TaskRenewal {
    running: Option<(Failure, Arc<Job>)>,
    revision: Option<i64>,
    indication: Indication,
    reconnected: bool,
}

/// A restart starts a new attempt, even while the previous renewal RPC is
/// in flight. Only one renewal for a task can run at a time.
#[derive(Default)]
pub(super) struct Queue {
    tasks: HashMap<Arc<str>, TaskRenewal>,
    ready: VecDeque<Arc<str>>,
}

impl Queue {
    pub(super) fn failed(&mut self, id: Arc<str>, failure: Failure, revision: Option<i64>) {
        let task = self.tasks.entry(Arc::clone(&id)).or_default();
        if let Some(revision) = revision {
            let previous = task
                .revision
                .or_else(|| task.running.as_ref()?.1.revision());
            if previous.is_some_and(|previous| previous > revision) {
                return;
            }
            if previous.is_some_and(|previous| previous < revision) {
                if let Some((_, job)) = &task.running {
                    job.ended.cancel();
                }
                task.indication = Indication::AwaitingFailure;
            } else if let Some((_, job)) = &task.running {
                job.match_revision(revision);
            }
            task.revision = Some(revision);
        }
        match &mut task.indication {
            Indication::AwaitingFailure => {
                task.indication = Indication::Queued(failure);
                if task.running.is_none() {
                    self.ready.push_back(id);
                }
            }
            Indication::Queued(existing) if failure == Failure::Delivery => *existing = failure,
            _ => {}
        }
    }

    pub(super) fn tracks(&self, id: &str) -> bool {
        self.tasks.contains_key(id)
    }

    pub(super) fn reconnected(&mut self, id: &str) {
        let Some((id, task)) = self.tasks.get_key_value(id) else {
            return;
        };
        let id = Arc::clone(id);
        let task = self.tasks.get_mut(&id).expect("tracked task");
        task.reconnected = true;
        if let Indication::RetryOnReconnect(failure) = task.indication {
            task.indication = Indication::Queued(failure);
            self.ready.push_back(id);
        }
    }

    pub(super) fn restarted(&mut self, id: &str) {
        if let Some(task) = self.tasks.get_mut(id) {
            if let Some((_, job)) = &task.running {
                job.ended.cancel();
                task.revision = None;
                task.indication = Indication::AwaitingFailure;
            } else {
                self.tasks.remove(id);
            }
        }
    }

    pub(super) fn lagged(&mut self) {
        // A gap is not proof of a new attempt. Cancel pre-commit work and
        // consult the job on completion to distinguish it from an ambiguous RPC.
        for task in self.tasks.values() {
            if let Some((_, job)) = &task.running {
                job.ended.cancel();
            }
        }
    }

    pub(super) fn completed(&mut self, id: Arc<str>) {
        let Some(task) = self.tasks.get_mut(&id) else {
            return;
        };
        let Some((failure, job)) = task.running.take() else {
            return;
        };
        if matches!(task.indication, Indication::Handled) {
            task.revision = task.revision.or_else(|| job.revision());
            if !job.commit_possible.load(Ordering::Relaxed) {
                let retry = job.retry_on_reconnect.load(Ordering::Relaxed);
                if retry && !task.reconnected {
                    task.indication = Indication::RetryOnReconnect(failure);
                } else if retry || job.ended.is_cancelled() {
                    task.indication = Indication::Queued(failure);
                }
            }
        }
        match task.indication {
            Indication::Queued(_) => self.ready.push_back(id),
            Indication::AwaitingFailure => {
                self.tasks.remove(&id);
            }
            Indication::Handled | Indication::RetryOnReconnect(_) => {}
        }
    }

    pub(super) fn next(&mut self) -> Option<(Arc<str>, Failure, Arc<Job>)> {
        while let Some(id) = self.ready.pop_front() {
            if let Some(task) = self.tasks.get_mut(&id)
                && task.running.is_none()
                && let Indication::Queued(failure) = task.indication
            {
                let job = Arc::new(Job::new(task.revision));
                task.running = Some((failure, Arc::clone(&job)));
                task.indication = Indication::Handled;
                task.reconnected = false;
                return Some((id, failure, job));
            }
        }
        None
    }
}
