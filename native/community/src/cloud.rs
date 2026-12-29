//! 控制面接口的 JSON 写法，见 FluxLink `docs/11` 第 4 节。
//!
//! 令牌与 HTTP 由宿主的 [`Transport`] 负责，这里只见得到请求与应答。

use std::fmt::Write as _;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signer as _, SigningKey, VerifyingKey};
use fluxlink_proto::control::ContentId;
use fluxlink_proto::ticket::{AuditTraceId, ContentBinding, PeerId, SignedTicket, TicketId};
use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::{Value, json};
use tokio::sync::watch;

use crate::keys::NamedKey;
use crate::{
    Announced, Announcement, Cause, Closed, Connection, Control, Debt, Delivery, Failed, Inbox,
    MatchRequest, Matched, Nat, Offer, Outcome, PausedBy, Renewal, Report, Reported, Resource,
    Route, Stage, Verdict, unix_now,
};

#[cfg(test)]
mod tests;

/// 每个社区请求都须带上的请求头：本软件实现的规范版本。
pub const SPEC_HEADER: (&str, &str) = ("X-Fluxlink-Spec", "1");
const SPEC: u32 = 1;
const PROTOCOL: u8 = 2;
/// 没有票据或新策略时，控制面最多等这么久才应答。
const LONG_POLL_SECS: u64 = 25;
const TTL_SECS: u32 = 600;
/// 控制面没有说等多久时。
const RATE_LIMITED: Duration = Duration::from_secs(60);
const QUOTA_SPENT: Duration = Duration::from_secs(3600);
/// 本任务不再使用这个内容。
const NEVER: Duration = Duration::from_secs(24 * 3600);
/// 撮合的应答丢失后，用同一个编号再取几次。
const MATCH_RETRIES: [Duration; 2] = [Duration::from_secs(1), Duration::from_secs(4)];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Delete,
}

/// 一个发往 `/api/v1/fluxlink/<path>` 的请求。
#[derive(Debug, Clone, PartialEq)]
pub struct Call {
    pub method: Method,
    pub path: &'static str,
    pub query: Vec<(&'static str, String)>,
    pub body: Option<Value>,
    /// 须带访问令牌；其余的不得带，以免把匿名请求与账号联系起来。
    pub signed_in: bool,
    /// 应答前控制面可能等待的时间，超时须另加余量。
    pub wait: Duration,
}

impl Call {
    fn new(method: Method, path: &'static str) -> Self {
        Self {
            method,
            path,
            query: Vec::new(),
            body: None,
            signed_in: true,
            wait: Duration::ZERO,
        }
    }

    fn post(path: &'static str, body: Value) -> Self {
        Self {
            body: Some(body),
            ..Self::new(Method::Post, path)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub status: u16,
    pub body: Vec<u8>,
}

/// 宿主的 HTTP 出口。401 时刷新令牌再试一次也由它负责。
#[async_trait]
pub trait Transport: Send + Sync {
    /// `None` = 没有得到应答。
    async fn send(&self, call: Call) -> Option<Answer>;
}

#[async_trait]
impl<T: Transport + ?Sized> Transport for std::sync::Arc<T> {
    async fn send(&self, call: Call) -> Option<Answer> {
        (**self).send(call).await
    }
}

/// 请求没有成功。
#[derive(Debug, Default)]
struct Refused {
    /// 没有应答时为 0。
    status: u16,
    code: String,
    retry_after: Duration,
    owed: Vec<Debt>,
}

impl Refused {
    /// 这个请求本身不被接受，重试也一样。没有错误码的来自途中的网关，不算。
    const fn is_final(&self) -> bool {
        matches!(self.status, 400..=499)
            && self.status != 401
            && self.status != 429
            && !self.code.is_empty()
    }
}

impl From<Refused> for Failed {
    fn from(refused: Refused) -> Self {
        let usual = match refused.code.as_str() {
            "fluxlink_ticket_quota" => QUOTA_SPENT,
            "fluxlink_not_eligible" => NEVER,
            _ if refused.status == 429 => RATE_LIMITED,
            _ => Duration::ZERO,
        };
        Self {
            retry_after: refused.retry_after.max(usual),
            cause: match refused.code.as_str() {
                "fluxlink_not_announced" => Cause::NotAnnounced,
                "fluxlink_receipts_overdue" => Cause::Overdue(refused.owed),
                _ => Cause::Other,
            },
        }
    }
}

/// 收到这些之后停止社区功能，等条件恢复。
fn halts(code: &str) -> bool {
    matches!(
        code,
        "account_disabled"
            | "fluxlink_app_denied"
            | "fluxlink_consent_required"
            | "fluxlink_device_required"
            | "fluxlink_disabled"
            | "fluxlink_member_banned"
            | "fluxlink_not_in_rollout"
            | "fluxlink_peer_blocked"
            | "fluxlink_upgrade_required"
    )
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        // 写入 String 不会失败。
        if write!(text, "{byte:02x}").is_err() {
            break;
        }
    }
    text
}

fn unhex<const N: usize>(text: &str) -> Option<[u8; N]> {
    let mut bytes = [0; N];
    if text.len() != N * 2 || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    for (byte, pair) in bytes.iter_mut().zip(text.as_bytes().as_chunks::<2>().0) {
        *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
    }
    Some(bytes)
}

pub(crate) fn random<const N: usize>() -> std::io::Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(std::io::Error::other)?;
    Ok(bytes)
}

// ── 应答 ──

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ErrorBody {
    #[serde(default)]
    code: String,
    #[serde(default)]
    retry_after_secs: Option<u64>,
    #[serde(default)]
    owed: Vec<OwedBody>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct OwedBody {
    ticket_id: String,
    audit_trace_id: String,
    app_id: u32,
    local_peer: String,
    remote_peer: String,
    root_hash: Option<String>,
    total_bytes: Option<u64>,
}

impl OwedBody {
    fn debt(&self) -> Option<Debt> {
        let content = self.root_hash.as_deref().zip(self.total_bytes);
        Some(Debt {
            ticket: TicketId(unhex(&self.ticket_id)?),
            trace: AuditTraceId(unhex(&self.audit_trace_id)?),
            app_id: self.app_id,
            local: PeerId(unhex(&self.local_peer)?),
            remote: PeerId(unhex(&self.remote_peer)?),
            content: match content {
                Some((root, total_bytes)) => Some(ContentId {
                    blake3_root_hash: unhex(root)?,
                    total_bytes,
                }),
                None => None,
            },
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct KeyBody {
    key_id: String,
    public_key: String,
}

impl KeyBody {
    fn named(&self) -> Option<NamedKey> {
        let raw = STANDARD.decode(&self.public_key).ok()?;
        Some(NamedKey {
            id: self.key_id.clone(),
            key: VerifyingKey::from_bytes(&raw.try_into().ok()?).ok()?,
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SpecBody {
    min: u32,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ConfigBody {
    enabled: bool,
    protocol_version: u8,
    spec: SpecBody,
    policy_sequence: Option<u64>,
    min_policy_epoch: Option<u64>,
    ticket_keys: Vec<KeyBody>,
    #[serde(default)]
    min_file_bytes: u64,
    max_file_bytes: Option<u64>,
    #[serde(default)]
    verified_only_classes: Vec<String>,
    #[serde(default)]
    connection_reports: bool,
    #[serde(default)]
    sharing: Value,
}

/// `/config` 中本软件用到的部分。
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Config {
    /// 社区开放，并且本软件的版本可用。
    pub(crate) usable: bool,
    pub(crate) policy_sequence: u64,
    pub(crate) policy_epoch: u64,
    pub(crate) ticket_keys: Vec<NamedKey>,
    pub(crate) file_bytes: std::ops::RangeInclusive<u64>,
    pub(crate) sharing: Value,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TicketBody {
    ticket: String,
    peer: PeerBody,
    #[serde(default)]
    relay: Option<Value>,
}

#[derive(Deserialize)]
struct PeerBody {
    endpoints: Vec<SocketAddr>,
    #[serde(default)]
    network: NetworkBody,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct NetworkBody {
    inbound: bool,
    stable_mapping: bool,
}

impl TicketBody {
    fn offer(self) -> Option<Offer> {
        let ticket = decode_ticket(&self.ticket);
        if ticket.is_none() {
            tracing::warn!("a ticket from the control plane could not be read");
        }
        Some(Offer {
            ticket: ticket?,
            endpoints: self.peer.endpoints,
            relayed: self.relay.is_some(),
            nat: Nat::new(self.peer.network.inbound, self.peer.network.stable_mapping),
        })
    }
}

fn decode_ticket(text: &str) -> Option<SignedTicket> {
    SignedTicket::decode(&STANDARD.decode(text).ok()?).ok()
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct MatchBody {
    policy_sequence: u64,
    #[serde(default)]
    retry_after_secs: Option<u64>,
    tickets: Vec<TicketBody>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RenewBody {
    ticket: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct AnnounceBody {
    generation: String,
    #[serde(default)]
    rejected: Vec<RejectedBody>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RejectedBody {
    mapping_id: String,
    code: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct InboxBody {
    generation: String,
    #[serde(default)]
    policy_sequence: Option<u64>,
    deliveries: Vec<DeliveryBody>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct DeliveryBody {
    cursor: u64,
    #[serde(default)]
    mapping_id: Option<String>,
    #[serde(flatten)]
    ticket: TicketBody,
}

#[derive(Deserialize)]
struct LookupBody {
    results: Vec<LookupResult>,
}

#[derive(Deserialize)]
#[serde(tag = "result", rename_all = "camelCase")]
enum LookupResult {
    #[serde(rename_all = "camelCase")]
    Hit {
        mapping_id: String,
        root_hash: String,
        total_bytes: u64,
        trust: String,
        #[serde(default)]
        classes: Vec<String>,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ReportBody {
    mapping_id: String,
    mapping_status: String,
    content_status: String,
}

#[derive(Deserialize)]
struct ReceiptsBody {
    results: Vec<String>,
}

// ── 请求 ──

/// 登录的账号与设备。登记节点公钥时签入证明。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Account {
    pub user_id: String,
    pub device_id: String,
}

pub(crate) struct ControlPlane<T> {
    transport: T,
    app_id: u32,
    account: Account,
    key: SigningKey,
    peer: String,
    /// 同一时间只登记一次；登记过为 `true`。
    registered: tokio::sync::Mutex<bool>,
    verified_only: Mutex<Vec<String>>,
    /// 运营者打开了连接统计。
    connection_reports: AtomicBool,
    /// 停止社区功能的错误码。
    halted: watch::Sender<Option<String>>,
}

impl<T: Transport> ControlPlane<T> {
    pub(crate) fn new(transport: T, app_id: u32, account: Account, key: [u8; 32]) -> Self {
        let key = SigningKey::from_bytes(&key);
        Self {
            transport,
            app_id,
            account,
            peer: hex(key.verifying_key().as_bytes()),
            key,
            registered: tokio::sync::Mutex::new(false),
            verified_only: Mutex::default(),
            connection_reports: AtomicBool::new(false),
            halted: watch::Sender::new(None),
        }
    }

    /// 等到控制面要求停止，返回错误码。
    pub(crate) async fn halted(&self) -> String {
        let mut halted = self.halted.subscribe();
        let code = halted.wait_for(Option::is_some).await;
        // 发送端与 `self` 同寿，因此不会先关闭。
        code.ok().and_then(|code| code.clone()).unwrap_or_default()
    }

    async fn send(&self, call: Call) -> Result<Answer, Refused> {
        let path = call.path;
        let Some(answer) = self.transport.send(call).await else {
            return Err(Refused::default());
        };
        if matches!(answer.status, 200..=299) {
            return Ok(answer);
        }
        // 网关的错误页不是 JSON。
        let body = serde_json::from_slice::<ErrorBody>(&answer.body).ok();
        let (code, after, owed) = body.map_or_else(Default::default, |body| {
            (body.code, body.retry_after_secs, body.owed)
        });
        tracing::debug!(
            path,
            status = answer.status,
            code,
            "the control plane refused"
        );
        if halts(&code) {
            self.halted.send_replace(Some(code.clone()));
        }
        Err(Refused {
            status: answer.status,
            code,
            retry_after: Duration::from_secs(after.unwrap_or(0).min(QUOTA_SPENT.as_secs())),
            owed: owed.iter().filter_map(OwedBody::debt).collect(),
        })
    }

    /// 以本节点的身份请求。公钥没有登记过时先登记。
    async fn member(&self, call: Call) -> Result<Answer, Refused> {
        self.register(false).await?;
        match self.send(call.clone()).await {
            Err(refused) if refused.code == "fluxlink_peer_unregistered" => {
                self.register(true).await?;
                self.send(call).await
            }
            other => other,
        }
    }

    async fn register(&self, again: bool) -> Result<(), Refused> {
        let mut registered = self.registered.lock().await;
        if *registered && !again {
            return Ok(());
        }
        let now = unix_now();
        let text = registration(&self.account, self.app_id, &self.peer, now);
        let body = json!({
            "appId": self.app_id,
            "peerId": self.peer,
            "timestamp": now,
            "signature": STANDARD.encode(self.key.sign(text.as_bytes()).to_bytes()),
        });
        self.send(Call::post("peers/register", body)).await?;
        *registered = true;
        Ok(())
    }

    fn parse<R: DeserializeOwned>(answer: &Answer) -> Result<R, Refused> {
        serde_json::from_slice(&answer.body).map_err(|error| {
            tracing::warn!(%error, "an answer of the control plane is not understood");
            Refused::default()
        })
    }

    pub(crate) async fn config(&self) -> Result<Config, Failed> {
        let mut call = Call::new(Method::Get, "config");
        call.signed_in = false;
        call.query = vec![("appId", self.app_id.to_string())];
        let body: ConfigBody = Self::parse(&self.send(call).await?)?;
        *self
            .verified_only
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = body.verified_only_classes;
        self.connection_reports
            .store(body.connection_reports, Ordering::Relaxed);
        let ticket_keys: Vec<_> = body.ticket_keys.iter().filter_map(KeyBody::named).collect();
        Ok(Config {
            usable: body.enabled
                && body.protocol_version == PROTOCOL
                && body.spec.min <= SPEC
                && !ticket_keys.is_empty(),
            policy_sequence: body.policy_sequence.unwrap_or(0),
            policy_epoch: body.min_policy_epoch.unwrap_or(0),
            ticket_keys,
            file_bytes: body.min_file_bytes..=body.max_file_bytes.unwrap_or(u64::MAX),
            sharing: body.sharing,
        })
    }

    /// 比 `since` 新的一版签名策略。`since` 为 0 时立即给出完整的一份。
    pub(crate) async fn policy(&self, since: u64) -> Result<Option<Vec<u8>>, Failed> {
        let wait = if since == 0 { 0 } else { LONG_POLL_SECS };
        let mut call = Call::new(Method::Get, "policy/envelope");
        call.signed_in = false;
        call.query = vec![("since", since.to_string()), ("wait", wait.to_string())];
        call.wait = Duration::from_secs(wait);
        let answer = self.send(call).await?;
        Ok((answer.status != 204).then_some(answer.body))
    }

    /// 送出一批统计。永久拒绝的不再重试。
    async fn deliver(&self, path: &'static str, reports: Vec<Value>) -> Result<(), Failed> {
        let call = Call::post(path, json!({ "reports": reports }));
        match self.send(call).await {
            Err(refused) if !refused.is_final() => Err(refused.into()),
            _ => Ok(()),
        }
    }

    fn resource(resource: &Resource) -> Value {
        json!({
            "kind": "http",
            "url": resource.url(),
            "totalBytes": resource.total_bytes(),
            "etag": resource.etag(),
        })
    }
}

fn registration(account: &Account, app_id: u32, peer: &str, now: i64) -> String {
    let Account { user_id, device_id } = account;
    format!("fluxlink-peer-register-v1\n{user_id}\n{device_id}\n{app_id}\n{peer}\n{now}")
}

const fn nat(nat: Nat) -> &'static str {
    match nat {
        Nat::Open => "open",
        Nat::Stable => "eim",
    }
}

const fn paused_by(reason: PausedBy) -> &'static str {
    match reason {
        PausedBy::Metered => "metered",
        PausedBy::Schedule => "schedule",
        PausedBy::DailyLimit => "daily_limit",
        PausedBy::Battery => "battery",
        PausedBy::Vpn => "vpn",
        PausedBy::Disk => "disk",
        PausedBy::Other => "other",
    }
}

#[async_trait]
impl<T: Transport> Control for ControlPlane<T> {
    async fn lookup(&self, resource: &Resource) -> Result<Option<ContentBinding>, Failed> {
        let body = json!({
            "appId": self.app_id,
            "consent": true,
            "resources": [Self::resource(resource)],
        });
        let answer = match self.send(Call::post("catalog/lookup", body)).await {
            Ok(answer) => answer,
            Err(refused) if refused.is_final() => return Ok(None),
            Err(refused) => return Err(refused.into()),
        };
        let body: LookupBody = Self::parse(&answer)?;
        let Some(LookupResult::Hit {
            mapping_id,
            root_hash,
            total_bytes,
            trust,
            classes,
        }) = body.results.into_iter().next()
        else {
            return Ok(None);
        };
        let strict = {
            let required = self.verified_only.lock();
            let required = required.unwrap_or_else(PoisonError::into_inner);
            classes.iter().any(|class| required.contains(class))
        };
        if strict && trust != "verified" {
            return Ok(None);
        }
        Ok(unhex(&mapping_id)
            .zip(unhex(&root_hash))
            .map(|(mapping_id, blake3_root_hash)| ContentBinding {
                content_id: ContentId {
                    blake3_root_hash,
                    total_bytes,
                },
                mapping_id,
            }))
    }

    async fn matching(&self, request: MatchRequest) -> Result<Matched, Failed> {
        let id = random::<16>().map_err(|_| Failed::default())?;
        let exclude: Vec<String> = request.exclude.iter().map(|peer| hex(&peer.0)).collect();
        let body = json!({
            "appId": self.app_id,
            "peerId": self.peer,
            "consent": true,
            "mappingId": hex(&request.binding.mapping_id),
            "limit": request.limit.max(1),
            "excludePeers": exclude,
            "requestId": hex(&id),
        });
        let call = Call::post("peers/match", body);
        let mut answer = self.member(call.clone()).await;
        // 应答丢失时票据可能已经签出，不取回来就无法交代。
        for pause in MATCH_RETRIES {
            match &answer {
                Err(refused) if refused.status == 0 => {
                    tokio::time::sleep(pause).await;
                    answer = self.member(call.clone()).await;
                }
                _ => break,
            }
        }
        let body: MatchBody = Self::parse(&answer?)?;
        Ok(Matched {
            offers: body
                .tickets
                .into_iter()
                .filter_map(TicketBody::offer)
                .collect(),
            policy: body.policy_sequence,
            retry_after: Duration::from_secs(body.retry_after_secs.unwrap_or(0)),
        })
    }

    async fn renew(&self, ticket: TicketId) -> Renewal {
        let body = json!({
            "appId": self.app_id,
            "peerId": self.peer,
            "ticketId": hex(&ticket.0),
            "consent": true,
        });
        match self.member(Call::post("peers/renew", body)).await {
            Ok(answer) => {
                let body = Self::parse::<RenewBody>(&answer).ok();
                let fresh = body.and_then(|body| decode_ticket(&body.ticket));
                fresh.map_or(Renewal::Failed, |ticket| Renewal::Fresh(Box::new(ticket)))
            }
            // 欠交的回执补上之后就能续，其他有等待时间的也只是暂时的。
            Err(refused)
                if !refused.is_final()
                    || !refused.retry_after.is_zero()
                    || refused.code == "fluxlink_receipts_overdue" =>
            {
                Renewal::Failed
            }
            Err(_) => Renewal::Refused,
        }
    }

    async fn announce(&self, announcement: Announcement) -> Result<Announced, Failed> {
        let Announcement {
            reach,
            sharing,
            paused_by: paused,
            upload_bytes_per_sec,
            max_sessions,
            items,
            policy,
        } = announcement;
        let items: Vec<Value> = items
            .iter()
            .map(|item| {
                json!({
                    "mappingId": hex(&item.mapping_id),
                    "spans": [[0, item.content_id.total_bytes]],
                })
            })
            .collect();
        let body = json!({
            "appId": self.app_id,
            "peerId": self.peer,
            "consent": true,
            "switches": {
                "useCommunity": true,
                "helpCommunity": sharing,
                "helpOwnDevices": false,
            },
            "accepting": sharing && paused.is_none(),
            "pausedBy": paused.map(paused_by),
            "maxSessions": max_sessions,
            "network": {
                "ipv6": reach.ipv6,
                "inbound": reach.inbound,
                "stableMapping": reach.stable_mapping,
            },
            "endpoints": reach.endpoints,
            "uploadBytesPerSec": upload_bytes_per_sec,
            "ttlSecs": TTL_SECS,
            "policySequence": policy,
            "items": items,
        });
        let answer = self.member(Call::post("peers/announce", body)).await?;
        let body: AnnounceBody = Self::parse(&answer)?;
        let rejected = body.rejected.into_iter();
        Ok(Announced {
            generation: body.generation,
            rejected: rejected
                .filter(|item| matches!(item.code.as_str(), "unknown" | "revoked"))
                .filter_map(|item| unhex(&item.mapping_id))
                .collect(),
        })
    }

    async fn withdraw(&self) -> Result<(), Failed> {
        let mut call = Call::new(Method::Delete, "peers/announce");
        call.query = vec![
            ("appId", self.app_id.to_string()),
            ("peerId", self.peer.clone()),
        ];
        match self.send(call).await {
            Ok(_) => Ok(()),
            // 不认识这个节点，也就没有它的公告。
            Err(refused) if refused.is_final() => Ok(()),
            Err(refused) => Err(refused.into()),
        }
    }

    async fn inbox(&self, after: Option<u64>, policy: u64) -> Result<Inbox, Failed> {
        let mut call = Call::new(Method::Get, "peers/inbox");
        call.query = vec![
            ("appId", self.app_id.to_string()),
            ("peerId", self.peer.clone()),
            ("wait", LONG_POLL_SECS.to_string()),
            ("policySequence", policy.to_string()),
        ];
        call.query
            .extend(after.map(|after| ("after", after.to_string())));
        call.wait = Duration::from_secs(LONG_POLL_SECS);
        let body: InboxBody = Self::parse(&self.member(call).await?)?;
        let deliveries = body.deliveries.into_iter().map(|delivery| Delivery {
            cursor: delivery.cursor,
            // 代取与设备直连的票据没有映射，本软件不处理，只推进游标。
            offer: delivery
                .mapping_id
                .and_then(|_| TicketBody::offer(delivery.ticket)),
        });
        Ok(Inbox {
            deliveries: deliveries.collect(),
            generation: body.generation,
            policy: body.policy_sequence.unwrap_or(0),
        })
    }

    async fn report(&self, report: Report) -> Result<Option<Reported>, Failed> {
        let body = json!({
            "appId": self.app_id,
            "consent": true,
            "resource": Self::resource(&report.resource),
            "rootHash": hex(&report.root),
            "fileName": report.resource.file_name(),
            "originBytes": report.resource.total_bytes(),
            "peerBytes": 0,
        });
        let answer = match self.send(Call::post("catalog/report", body)).await {
            Ok(answer) => answer,
            Err(refused)
                if refused.is_final() && matches!(refused.status, 400 | 404 | 409 | 422) =>
            {
                return Ok(None);
            }
            Err(refused) => return Err(refused.into()),
        };
        let body: ReportBody = Self::parse(&answer)?;
        Ok(unhex(&body.mapping_id).map(|mapping| Reported {
            mapping,
            active: body.mapping_status == "active" && body.content_status == "active",
        }))
    }

    async fn submit(&self, receipts: &[String]) -> Result<Vec<Verdict>, Failed> {
        let call = Call::post("audit/receipts", json!({ "receipts": receipts }));
        let body: ReceiptsBody = Self::parse(&self.send(call).await?)?;
        let verdicts = body.results.iter().map(|result| match result.as_str() {
            "accepted" | "duplicate" | "expired" | "unknownTicket" => Verdict::Final,
            "notOwner" => Verdict::Keep,
            other => {
                tracing::warn!(result = other, "a receipt was refused");
                Verdict::Final
            }
        });
        Ok(verdicts.collect())
    }

    async fn report_downloads(&self, outcomes: &[Outcome]) -> Result<(), Failed> {
        let reports = outcomes.iter().map(|outcome| {
            let total = outcome.resource.total_bytes();
            json!({
                "reportId": hex(&outcome.id),
                // 本机的任务编号不外传，一次下载只报一条。
                "taskId": hex(&outcome.id),
                "resource": {
                    "url": outcome.resource.url(),
                    "totalBytes": total,
                    "etag": outcome.resource.etag(),
                },
                "mappingId": hex(&outcome.mapping),
                "root": outcome.root.map(|root| hex(&root)),
                "verification": if outcome.root.is_some() { "community" } else { "mismatch" },
                "originBytes": total.saturating_sub(outcome.peer_bytes),
                "peerBytes": outcome.peer_bytes,
                "startedAt": outcome.started_at,
                "durationMs": outcome.duration_ms,
            })
        });
        self.deliver("downloads/report", reports.collect()).await
    }

    async fn report_connections(&self, connections: &[Connection]) -> Result<(), Failed> {
        if !self.connection_reports.load(Ordering::Relaxed) {
            return Ok(());
        }
        let reports = connections.iter().map(|connection| {
            json!({
                "ticketId": hex(&connection.ticket.0),
                "traceId": hex(&connection.trace.0),
                "peerId": self.peer,
                "path": match connection.result {
                    Ok(Route::V4) => "directV4",
                    Ok(Route::V6) => "directV6",
                    Ok(Route::Lan) => "lan",
                    Err(_) => "failed",
                },
                "failureStage": connection.result.err().map(|stage| match stage {
                    Stage::Punch => "punch",
                    Stage::Handshake => "handshake",
                    Stage::Authorization => "authorization",
                }),
                "closeReason": connection.closed.map(|closed| match closed {
                    Closed::Released => "released",
                    Closed::Denied => "denied",
                    Closed::PeerClosed => "peerClosed",
                    Closed::PeerDenied => "peerDenied",
                    Closed::RelayClosed => "relayClosed",
                    Closed::TransportLost => "transportLost",
                }),
                "nat": connection.nat.map(nat),
                "peerNat": connection.peer_nat.map(nat),
                "timings": {
                    "totalMs": u64::try_from(connection.took.as_millis()).unwrap_or(u64::MAX),
                },
            })
        });
        self.deliver("audit/connections", reports.collect()).await
    }
}
