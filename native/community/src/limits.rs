//! 上传的限制与计量：用户的设置、运营者的规则、本机的状态，取其中最严格的。

use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use chrono::{Datelike as _, Timelike as _};
use fluxlink_path::RateCap;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::watch;

use crate::private;

#[cfg(test)]
mod tests;

/// 本实现认识的 `sharing.version`。
const VERSION: u64 = 1;
/// 每个会话至少分到这么多带宽，否则一次请求可能超过对方的时限。
const SESSION_RATE: u64 = 100_000;
/// 不限速时同时接待的会话数。
const MOST_SESSIONS: u32 = 32;

/// 用户的设置。`0` = 不限。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UserLimits {
    pub enabled: bool,
    pub bytes_per_sec: u64,
    pub daily_bytes: u64,
}

/// 宿主得知的本机状态；`None` = 判断不了。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Conditions {
    pub metered: Option<bool>,
    pub on_battery: Option<bool>,
    pub vpn: Option<bool>,
    pub free_disk_bytes: Option<u64>,
}

/// 打开了共享却没有在上传的原因，取值见 FluxLink `docs/11` 第 4.10 节。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PausedBy {
    Metered,
    Schedule,
    DailyLimit,
    Battery,
    Vpn,
    Disk,
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    /// 用户没有打开共享。
    Off,
    Paused(PausedBy),
    Open,
}

/// 运营者的规则。上传速度与每日上传量只由用户决定，这里没有。
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Transfer {
    max_concurrent_uploads: u32,
    upload_windows: Vec<Window>,
    allow_metered: bool,
    allow_on_battery: bool,
    min_battery_percent: u8,
    allow_on_vpn: bool,
    min_free_disk_bytes: u64,
    max_cache_age_secs: i64,
}

impl Default for Transfer {
    /// 没有出现的字段按不限制处理。
    fn default() -> Self {
        Self {
            max_concurrent_uploads: 0,
            upload_windows: Vec::new(),
            allow_metered: true,
            allow_on_battery: true,
            min_battery_percent: 0,
            allow_on_vpn: true,
            min_free_disk_bytes: 0,
            max_cache_age_secs: 0,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Window {
    /// 第 0 位是周一。
    days: u8,
    start_minute: u16,
    end_minute: u16,
}

impl Window {
    fn contains(&self, now: Moment) -> bool {
        let on = |weekday: u8| self.days & (1 << weekday) != 0;
        if self.start_minute < self.end_minute {
            return on(now.weekday) && (self.start_minute..self.end_minute).contains(&now.minute);
        }
        // 到次日结束，按开始那天计。
        let yesterday = (now.weekday + 6) % 7;
        (on(now.weekday) && now.minute >= self.start_minute)
            || (on(yesterday) && now.minute < self.end_minute)
    }
}

/// 本地时间的一刻。
#[derive(Debug, Clone, Copy, PartialEq)]
struct Moment {
    /// 本地日期，公元以来的天数。
    day: i32,
    /// 周一为 0，不大于 6。
    weekday: u8,
    minute: u16,
}

impl Moment {
    fn now() -> Self {
        let now = chrono::Local::now();
        let weekday = now.weekday().num_days_from_monday();
        Self {
            day: now.num_days_from_ce(),
            weekday: u8::try_from(weekday).unwrap_or(0),
            minute: u16::try_from(now.hour() * 60 + now.minute()).unwrap_or(0),
        }
    }
}

/// 读出 `/config` 的 `sharing`。看不懂或不许上传时为 `None`。
fn operator_rules(sharing: &Value) -> Option<Transfer> {
    // 先看版本：别的版本里，其余字段的含义可能不同。
    if sharing.get("version").and_then(Value::as_u64) != Some(VERSION)
        || sharing.get("role").and_then(Value::as_str) != Some("full")
    {
        return None;
    }
    let Some(transfer) = sharing.get("transfer") else {
        return Some(Transfer::default());
    };
    Transfer::deserialize(transfer)
        .inspect_err(|error| tracing::warn!(%error, "the upload rules are not understood"))
        .ok()
}

/// 一个本地自然日的上传量。
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
struct Uploaded {
    day: i32,
    bytes: u64,
}

#[derive(Default)]
struct Amount {
    today: Uploaded,
    stored: Uploaded,
}

/// 今天的上传量，本机的各个账号合计。
pub(crate) struct Usage {
    path: PathBuf,
    amount: Mutex<Amount>,
}

impl Usage {
    /// 会读磁盘。
    pub(crate) fn open(path: PathBuf) -> io::Result<Self> {
        let today = match std::fs::read(&path) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap_or_else(|error| {
                tracing::warn!(%error, "the uploaded amount was not read");
                Uploaded::default()
            }),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Uploaded::default(),
            Err(error) => return Err(error),
        };
        Ok(Self {
            path,
            amount: Mutex::new(Amount {
                today,
                stored: today,
            }),
        })
    }

    fn amount(&self) -> MutexGuard<'_, Amount> {
        self.amount.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn bytes_on(&self, day: i32) -> u64 {
        self.add(day, 0)
    }

    /// 返回这一天的总量。
    fn add(&self, day: i32, bytes: u64) -> u64 {
        let mut amount = self.amount();
        if amount.today.day != day {
            amount.today = Uploaded { day, bytes: 0 };
        }
        amount.today.bytes = amount.today.bytes.saturating_add(bytes);
        amount.today.bytes
    }

    /// 没有变化时不访问磁盘。
    pub(crate) fn save(&self) -> io::Result<()> {
        // 写盘期间也持有：先写的不能盖掉后写的。
        let mut amount = self.amount();
        if amount.today != amount.stored {
            private::store(&self.path, &serde_json::to_vec(&amount.today)?)?;
            amount.stored = amount.today;
        }
        Ok(())
    }
}

struct Book {
    user: UserLimits,
    /// `None` = 还没有取得，或不许上传。
    operator: Option<Transfer>,
    conditions: Conditions,
    usage: Arc<Usage>,
    sessions: u32,
}

impl Book {
    fn most_sessions(&self) -> u32 {
        let fair = match self.user.bytes_per_sec {
            0 => MOST_SESSIONS,
            rate => u32::try_from(rate / SESSION_RATE).unwrap_or(MOST_SESSIONS),
        };
        let operator = self.operator.as_ref();
        let operator = operator.map_or(0, |rules| rules.max_concurrent_uploads);
        let most = if operator == 0 {
            fair
        } else {
            fair.min(operator)
        };
        most.clamp(1, MOST_SESSIONS)
    }

    fn status(&self, now: Moment) -> Status {
        if !self.user.enabled {
            return Status::Off;
        }
        self.pause(now).map_or(Status::Open, Status::Paused)
    }

    /// 本机明确在计费网络、用电池或经 VPN 时总是暂停。判断不了时，只有运营者要求才暂停。
    fn pause(&self, now: Moment) -> Option<PausedBy> {
        let Some(rules) = &self.operator else {
            return Some(PausedBy::Other);
        };
        let own = &self.conditions;
        let windows = &rules.upload_windows;
        let daily = self.user.daily_bytes;
        let battery_allowed = rules.allow_on_battery && rules.min_battery_percent == 0;
        let space = own.free_disk_bytes.unwrap_or(0);
        [
            (
                own.metered.unwrap_or(!rules.allow_metered),
                PausedBy::Metered,
            ),
            (
                own.on_battery.unwrap_or(!battery_allowed),
                PausedBy::Battery,
            ),
            (own.vpn.unwrap_or(!rules.allow_on_vpn), PausedBy::Vpn),
            (space < rules.min_free_disk_bytes, PausedBy::Disk),
            (
                !windows.is_empty() && !windows.iter().any(|window| window.contains(now)),
                PausedBy::Schedule,
            ),
            (
                daily > 0 && self.usage.bytes_on(now.day) >= daily,
                PausedBy::DailyLimit,
            ),
        ]
        .into_iter()
        .find_map(|(paused, reason)| paused.then_some(reason))
    }
}

pub(crate) struct Limits {
    /// 全部会话共用。它按连接生效，因此总速度平分给各个会话。
    cap: RateCap,
    book: Mutex<Book>,
    status: watch::Sender<Status>,
}

/// 占着一个上传会话的名额。
pub(crate) struct Seat<'a>(&'a Limits);

impl Drop for Seat<'_> {
    fn drop(&mut self) {
        let mut book = self.0.book();
        book.sessions = book.sessions.saturating_sub(1);
        self.0.divide(&book);
    }
}

impl Limits {
    pub(crate) fn new(usage: Arc<Usage>, cap: RateCap) -> Self {
        Self {
            cap,
            book: Mutex::new(Book {
                user: UserLimits::default(),
                operator: None,
                conditions: Conditions::default(),
                usage,
                sessions: 0,
            }),
            status: watch::Sender::new(Status::Off),
        }
    }

    fn book(&self) -> MutexGuard<'_, Book> {
        self.book.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn divide(&self, book: &Book) {
        let share = match book.user.bytes_per_sec {
            0 => 0,
            rate => (rate / u64::from(book.sessions.max(1))).max(1),
        };
        self.cap.set(share);
    }

    fn change(&self, change: impl FnOnce(&mut Book)) {
        let mut book = self.book();
        change(&mut book);
        self.divide(&book);
        self.publish(&book);
    }

    fn publish(&self, book: &Book) {
        let status = book.status(Moment::now());
        self.status
            .send_if_modified(|known| std::mem::replace(known, status) != status);
    }

    pub(crate) fn set_user(&self, user: UserLimits) {
        self.change(|book| book.user = user);
    }

    /// 采用 `/config` 的 `sharing`，对正在进行的会话立即生效。
    pub(crate) fn set_operator(&self, sharing: &Value) {
        self.change(|book| book.operator = operator_rules(sharing));
    }

    pub(crate) fn set_conditions(&self, conditions: Conditions) {
        self.change(|book| book.conditions = conditions);
    }

    /// 时段与自然日会自己变化，共享期间定时调用。
    pub(crate) fn refresh(&self) {
        self.publish(&self.book());
    }

    pub(crate) fn subscribe(&self) -> watch::Receiver<Status> {
        self.status.subscribe()
    }

    /// 可以在公告里承诺的 `(上传速度, 会话数)`。不限速时速度写一个足够大的值。
    pub(crate) fn offer(&self) -> (u64, u32) {
        let book = self.book();
        let rate = match book.user.bytes_per_sec {
            0 => u64::from(MOST_SESSIONS) * SESSION_RATE * 10,
            rate => rate,
        };
        (rate, book.most_sessions())
    }

    /// 为共享保留记录的最长时间（秒）；`0` = 不限。
    pub(crate) fn retention_secs(&self) -> i64 {
        let book = self.book();
        book.operator
            .as_ref()
            .map_or(0, |rules| rules.max_cache_age_secs)
    }

    /// 开始一次上传会话。总比公告里写的多接待一个，资格检查因此总能连上。
    pub(crate) fn enter(&self) -> Option<Seat<'_>> {
        let mut book = self.book();
        if book.sessions > book.most_sessions() {
            return None;
        }
        book.sessions += 1;
        self.divide(&book);
        Some(Seat(self))
    }

    /// 计入已经上传的字节。
    pub(crate) fn count(&self, bytes: u64) {
        if bytes > 0 {
            let book = self.book();
            book.usage.add(Moment::now().day, bytes);
            self.publish(&book);
        }
    }

    /// 存下今天的上传量，重启之后接着算。没有变化时不访问磁盘。
    pub(crate) fn save(&self) -> io::Result<()> {
        let usage = Arc::clone(&self.book().usage);
        usage.save()
    }
}
