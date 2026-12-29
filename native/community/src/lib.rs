//! 社区加速的数据面：与其他用户的设备直连，向引擎提供已校验的数据块。
//!
//! 只负责会话、校验与回执；账号令牌与发往控制面的 HTTP 请求由宿主经 [`Control`] 完成。

mod cloud;
mod disk;
mod downloads;
mod keys;
mod ledger;
mod library;
mod limits;
mod network;
mod node;
mod private;
mod records;
mod remote;
mod reports;
mod resource;
mod service;
mod share;
mod shelf;
mod stun;
#[cfg(test)]
mod testing;

use std::net::SocketAddr;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use async_trait::async_trait;
use fluxlink_proto::control::ContentId;
use fluxlink_proto::ticket::{AuditTraceId, ContentBinding, PeerId, SignedTicket, TicketId};

pub use cloud::{Account, Answer, Call, Method, SPEC_HEADER, Transport};
pub use downloads::Downloads;
pub use keys::{KeyRing, NamedKey};
pub use library::Library;
pub use limits::{Conditions, PausedBy, Status, UserLimits};
pub use node::{Admission, Node, NodeConfig, NodeError, expire, load_or_create_key, retire};
pub use records::{Received, received};
pub use reports::{Closed, Connection, Nat, Outcome, Route, Stage};
pub use resource::Resource;
pub use service::{Community, Options, Settings};

/// 数据面需要控制面代办的事。实现方持有账号令牌，这里不接触它。
/// 社区不可用时下载照常由源站完成，因此失败只影响何时再试。
#[async_trait]
pub trait Control: Send + Sync {
    /// 查找同一个文件。账号没有加速资格，或文件要求独立证据而没有时，返回 `None`。
    async fn lookup(&self, resource: &Resource) -> Result<Option<ContentBinding>, Failed>;

    async fn matching(&self, request: MatchRequest) -> Result<Matched, Failed>;

    /// 为进行中的会话换一张更晚到期的票据。
    async fn renew(&self, ticket: TicketId) -> Renewal;

    /// 公告本机。每次替换之前的全部内容。
    async fn announce(&self, announcement: Announcement) -> Result<Announced, Failed>;

    /// 撤回公告。
    async fn withdraw(&self) -> Result<(), Failed>;

    /// 等待发给本机的票据，没有时至多等 25 秒。`after` 之前的已经存盘，服务端可以删除。
    /// `policy` 是本机已经应用到的策略序号。
    async fn inbox(&self, after: Option<u64>, policy: u64) -> Result<Inbox, Failed>;

    /// 上报一个完整的、全部来自源站的文件。`None` = 控制面不收录它，不必再报。
    async fn report(&self, report: Report) -> Result<Option<Reported>, Failed>;

    /// 提交签名回执（base64），结果与 `receipts` 逐项对应。
    async fn submit(&self, receipts: &[String]) -> Result<Vec<Verdict>, Failed>;

    /// 上报用到社区的下载的结果。成功之后不再重报。
    async fn report_downloads(&self, outcomes: &[Outcome]) -> Result<(), Failed>;

    /// 上报连接的结果。运营者没有打开这项统计时不发送。
    async fn report_connections(&self, connections: &[Connection]) -> Result<(), Failed>;
}

/// 请求没有结果，稍后可以再试。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Failed {
    /// 控制面要求的最短等待；没有要求时为零。
    pub retry_after: Duration,
    pub cause: Cause,
}

/// 再试之前本机须做什么。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Cause {
    #[default]
    Other,
    /// 控制面没有本机的公告，例如它重启过。
    NotAnnounced,
    /// 欠交这些票据的回执，补交之前不再撮合。
    Overdue(Vec<Debt>),
}

/// 控制面认为本机欠交回执的一张票据。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Debt {
    pub ticket: TicketId,
    pub trace: AuditTraceId,
    /// 发起方的应用。
    pub app_id: u32,
    /// 本机当时的节点。
    pub local: PeerId,
    pub remote: PeerId,
    pub content: Option<ContentId>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchRequest {
    pub binding: ContentBinding,
    pub limit: usize,
    /// 本任务已经用过或没有连上的对端。
    pub exclude: Vec<PeerId>,
}

#[derive(Debug, Default)]
pub struct Matched {
    pub offers: Vec<Offer>,
    /// 使用这些票据之前须应用到的策略序号。
    pub policy: u64,
    /// 控制面要求的最短等待。
    pub retry_after: Duration,
}

/// 一个可以连接的对端。
#[derive(Debug)]
pub struct Offer {
    pub ticket: SignedTicket,
    pub endpoints: Vec<SocketAddr>,
    /// 票据要求经中继连接。
    pub relayed: bool,
    pub nat: Option<Nat>,
}

/// 其他设备怎样连到本机。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Reach {
    pub endpoints: Vec<SocketAddr>,
    pub ipv6: bool,
    pub inbound: bool,
    pub stable_mapping: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Announcement {
    pub reach: Reach,
    /// 用户打开了共享。
    pub sharing: bool,
    /// 打开了但此刻不上传的原因；这时 `items` 为空，速度为 0。
    pub paused_by: Option<PausedBy>,
    pub upload_bytes_per_sec: u64,
    pub max_sessions: u32,
    pub items: Vec<ContentBinding>,
    /// 本机已经应用到的策略序号。
    pub policy: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Announced {
    /// 服务端重启后变化，那时须重新公告。
    pub generation: String,
    /// 不再接受的映射。
    pub rejected: Vec<[u8; 16]>,
}

#[derive(Debug, Default)]
pub struct Inbox {
    pub generation: String,
    pub policy: u64,
    pub deliveries: Vec<Delivery>,
}

/// 另一台设备将凭这张票据来取数据。
#[derive(Debug)]
pub struct Delivery {
    pub cursor: u64,
    /// 本软件不处理的票据为空。
    pub offer: Option<Offer>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Report {
    pub resource: Resource,
    pub root: [u8; 32],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reported {
    pub mapping: [u8; 16],
    /// 已经放行，可以公告。
    pub active: bool,
}

#[derive(Debug)]
pub enum Renewal {
    Fresh(Box<SignedTicket>),
    /// 不再续签，会话到期自然结束。
    Refused,
    /// 请求没有结果，到期之前再试。
    Failed,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// 已采信或永久拒绝，删除本地副本。
    Final,
    /// 属于另一个账号，留到它登录。
    Keep,
}

fn unix_now() -> i64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |now| i64::try_from(now.as_secs()).unwrap_or(i64::MAX))
}
