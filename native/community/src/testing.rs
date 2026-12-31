//! 测试共用：回环上的真实 QUIC 端点、真实的票据签名与策略守卫。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::fs::File;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use async_trait::async_trait;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxdown_engine::peer_source::{OriginHop, PeerFile, PeerQuery};
use fluxlink_path::native::NativeSession;
use fluxlink_proto::admission::SignedReceipt;
use fluxlink_proto::control::ContentId;
use fluxlink_proto::ticket::{ContentBinding, SignedTicket};
use fluxlink_xfer::FileSeed;
use fluxlink_xfer::range::CHUNK_GROUP_SIZE_BYTES;
use fluxlink_xfer::swarm::Exchange;
use std::net::{Ipv4Addr, UdpSocket};
use tokio::sync::{Notify, watch};

use ed25519_dalek::SigningKey;
use fluxlink_path::community::CommunityGuard;
use fluxlink_path::native::{NativeEndpoint, SessionGuards};
use fluxlink_path::rpk::Identity;
use fluxlink_path::{ObservabilitySink, PeerConnConfig, SessionEvents};
use fluxlink_proto::control::{
    ObservabilityEvent, PolicyAction, PolicyEnvelope, PolicyRevision, PolicyTarget,
    RevocationEntry, TransferReceipt,
};
use fluxlink_proto::registry::AppScope;
use fluxlink_proto::ticket::{
    AuditTraceId, PROTOCOL_VERSION, PeerId, RelayTarget, TicketFlags, TicketId, TicketPayload,
};
use fluxlink_sock::DefaultNetworkPolicy;
use fluxlink_xfer::merkle::compute_outboard;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::ledger::{Claim, Ledger};
use crate::library::Books;
use crate::limits::Usage;
use crate::remote::RemoteFile;
use crate::{
    Announced, Announcement, Connection, Control, Delivery, Failed, Inbox, KeyRing, MatchRequest,
    Matched, NamedKey, Node, NodeConfig, Offer, Outcome, Reach, Renewal, Report, Reported,
    Resource, Route, Verdict, unix_now,
};

pub(crate) const GROUP: u64 = CHUNK_GROUP_SIZE_BYTES;
pub(crate) const LIMIT: Duration = Duration::from_secs(10);

pub(crate) fn issuer() -> SigningKey {
    SigningKey::from_bytes(&[5; 32])
}

pub(crate) fn governance() -> SigningKey {
    SigningKey::from_bytes(&[9; 32])
}

pub(crate) fn named(id: &str, key: &SigningKey) -> NamedKey {
    NamedKey {
        id: id.into(),
        key: key.verifying_key(),
    }
}

pub(crate) fn policy(sequence: u64, revoked: Option<ContentId>) -> PolicyEnvelope {
    let issued_at = unix_now() - 1;
    let entries = revoked.map(|content| RevocationEntry {
        target: PolicyTarget::Content(content),
        action: PolicyAction::Revoke,
        reason: "test".into(),
    });
    PolicyEnvelope::sign(
        PolicyRevision {
            sequence,
            base_sequence: (sequence > 1).then(|| sequence - 1),
            min_policy_epoch: 1,
            issued_at,
            expires_at: issued_at + 60,
        },
        entries.into_iter().collect(),
        "policy".into(),
        &governance(),
    )
}

#[derive(Default)]
pub(crate) struct Receipts(pub(crate) Mutex<Vec<TransferReceipt>>);

impl ObservabilitySink for Receipts {
    fn emit(&self, _: &ObservabilityEvent) {}

    fn emit_receipt(&self, receipt: &TransferReceipt) {
        self.0.lock().unwrap().push(receipt.clone());
    }
}

pub(crate) struct Host {
    pub(crate) endpoint: NativeEndpoint,
    pub(crate) guard: Arc<CommunityGuard>,
    pub(crate) receipts: Arc<Receipts>,
    pub(crate) id: PeerId,
}

pub(crate) fn host(seed: u8) -> Host {
    let guard = Arc::new(CommunityGuard::new(
        1,
        "issuer".into(),
        issuer().verifying_key(),
        "policy".into(),
        governance().verifying_key(),
        1,
        1,
    ));
    guard.apply(policy(1, None)).unwrap();
    let receipts = Arc::new(Receipts::default());
    let identity = Identity::from_seed([seed; 32]).unwrap();
    let id = identity.peer_id();
    let endpoint = NativeEndpoint::from_udp(
        UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap(),
        identity,
        SessionGuards {
            network: Arc::new(DefaultNetworkPolicy),
            policy: Arc::clone(&guard) as _,
            authorizer: Arc::clone(&guard) as _,
            min_policy_epoch: 1,
            events: Some(Arc::new(SessionEvents::new(Arc::clone(&receipts) as _))),
        },
        PeerConnConfig::default(),
    )
    .unwrap();
    Host {
        endpoint,
        guard,
        receipts,
        id,
    }
}

pub(crate) fn ticket(
    from: PeerId,
    to: PeerId,
    binding: ContentBinding,
    serial: u8,
    secs: i64,
) -> SignedTicket {
    let now = unix_now();
    SignedTicket::sign(
        "issuer".into(),
        TicketPayload {
            version: PROTOCOL_VERSION,
            ticket_id: TicketId([serial; 16]),
            // 同一撮合的续签票据编号相同，不同对端必须不同。
            audit_trace_id: AuditTraceId(*to.0.first_chunk().unwrap()),
            app_id: 1,
            app_scope: AppScope::P2SP,
            app_claims: Vec::new(),
            policy_epoch: 1,
            flags: TicketFlags::ALLOW_REFRESH,
            initiator_pk: from,
            responder_pk: to,
            relay_target: RelayTarget::Direct,
            relay_instance: [0; 16],
            relay_quota_bytes: 0,
            punch_budget: 2,
            issued_at: now - 1,
            expires_at: now + secs,
            binding: Some(binding),
        },
        &issuer(),
    )
}

/// 按脚本应答的控制面，并记下收到的一切。
pub(crate) struct Cloud {
    pub(crate) binding: Mutex<Option<ContentBinding>>,
    pub(crate) offers: Mutex<Vec<Offer>>,
    /// 续签时交出的票据；用完即拒绝。
    pub(crate) renewals: Mutex<Vec<SignedTicket>>,
    pub(crate) deliveries: Mutex<Vec<Delivery>>,
    pub(crate) reported: Option<Reported>,
    pub(crate) policy: u64,
    /// 收到撮合请求，以及应答它要多久。
    pub(crate) matching: Notify,
    pub(crate) delay: Duration,
    /// 收下回执；为 `false` 时提交总是失败。
    pub(crate) online: bool,
    pub(crate) lookups: Mutex<Vec<String>>,
    pub(crate) receipts: Mutex<Vec<TransferReceipt>>,
    pub(crate) announcement: watch::Sender<Option<Announcement>>,
    pub(crate) reports: Mutex<Vec<Report>>,
    pub(crate) outcomes: Mutex<Vec<Outcome>>,
    pub(crate) connections: Mutex<Vec<Connection>>,
    /// 公告照常生效，但应答丢失。
    pub(crate) mute: AtomicBool,
    /// 下一次领取时报告没有公告。
    pub(crate) forgotten: AtomicBool,
    /// 接下来这么多次上报没有结果。
    pub(crate) lost_reports: AtomicUsize,
}

impl Default for Cloud {
    fn default() -> Self {
        Self {
            binding: Mutex::default(),
            offers: Mutex::default(),
            renewals: Mutex::default(),
            deliveries: Mutex::default(),
            reported: None,
            policy: 0,
            matching: Notify::new(),
            delay: Duration::ZERO,
            online: true,
            lookups: Mutex::default(),
            receipts: Mutex::default(),
            announcement: watch::Sender::new(None),
            reports: Mutex::default(),
            outcomes: Mutex::default(),
            connections: Mutex::default(),
            mute: AtomicBool::new(false),
            forgotten: AtomicBool::new(false),
            lost_reports: AtomicUsize::new(0),
        }
    }
}

#[async_trait]
impl Control for Cloud {
    async fn lookup(&self, resource: &Resource) -> Result<Option<ContentBinding>, Failed> {
        self.lookups.lock().unwrap().push(resource.url().to_owned());
        tokio::time::sleep(self.delay).await;
        Ok(*self.binding.lock().unwrap())
    }

    async fn matching(&self, request: MatchRequest) -> Result<Matched, Failed> {
        self.matching.notify_one();
        tokio::time::sleep(self.delay).await;
        let mut waiting = self.offers.lock().unwrap();
        let (kept, offers) = std::mem::take(&mut *waiting)
            .into_iter()
            .partition(|offer| request.exclude.contains(&offer.ticket.payload.responder_pk));
        *waiting = kept;
        Ok(Matched {
            offers,
            policy: self.policy,
            ..Matched::default()
        })
    }

    async fn renew(&self, _: TicketId) -> Renewal {
        let fresh = self.renewals.lock().unwrap().pop();
        fresh.map_or(Renewal::Refused, |ticket| Renewal::Fresh(Box::new(ticket)))
    }

    async fn announce(&self, announcement: Announcement) -> Result<Announced, Failed> {
        self.announcement.send_replace(Some(announcement));
        if self.mute.load(Ordering::Relaxed) {
            return Err(Failed::default());
        }
        Ok(Announced::default())
    }

    async fn withdraw(&self) -> Result<(), Failed> {
        self.announcement.send_replace(None);
        Ok(())
    }

    async fn inbox(&self, _: Option<u64>, _: u64) -> Result<Inbox, Failed> {
        for _ in 0..500 {
            if self.forgotten.swap(false, Ordering::Relaxed) {
                return Err(Failed {
                    cause: crate::Cause::NotAnnounced,
                    ..Failed::default()
                });
            }
            let deliveries = std::mem::take(&mut *self.deliveries.lock().unwrap());
            if !deliveries.is_empty() {
                return Ok(Inbox {
                    deliveries,
                    ..Inbox::default()
                });
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        Ok(Inbox::default())
    }

    async fn report(&self, report: Report) -> Result<Option<Reported>, Failed> {
        let lost = &self.lost_reports;
        if lost.load(Ordering::Relaxed) > 0 {
            lost.fetch_sub(1, Ordering::Relaxed);
            return Err(Failed::default());
        }
        self.reports.lock().unwrap().push(report);
        Ok(self.reported)
    }

    async fn submit(&self, receipts: &[String]) -> Result<Vec<Verdict>, Failed> {
        if !self.online {
            return Err(Failed::default());
        }
        let decoded = receipts.iter().map(|text| {
            SignedReceipt::decode(&STANDARD.decode(text).unwrap())
                .unwrap()
                .receipt
        });
        self.receipts.lock().unwrap().extend(decoded);
        Ok(vec![Verdict::Final; receipts.len()])
    }

    async fn report_downloads(&self, outcomes: &[Outcome]) -> Result<(), Failed> {
        if !self.online {
            return Err(Failed::default());
        }
        self.outcomes.lock().unwrap().extend_from_slice(outcomes);
        Ok(())
    }

    async fn report_connections(&self, connections: &[Connection]) -> Result<(), Failed> {
        let mut known = self.connections.lock().unwrap();
        known.extend_from_slice(connections);
        Ok(())
    }
}

impl Cloud {
    pub(crate) async fn receipts(&self, count: usize) -> Vec<TransferReceipt> {
        tokio::time::timeout(LIMIT, async {
            while self.receipts.lock().unwrap().len() < count {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("receipts");
        self.receipts.lock().unwrap().clone()
    }

    /// 等到收到一条下载结果与一条连接结果。
    pub(crate) async fn reported(&self) -> (Outcome, Connection) {
        tokio::time::timeout(LIMIT, async {
            loop {
                let outcome = self.outcomes.lock().unwrap().first().cloned();
                let connection = self.connections.lock().unwrap().first().cloned();
                if let Some(both) = outcome.zip(connection) {
                    return both;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("reports")
    }

    /// 等到最近的公告符合条件。
    pub(crate) async fn announced(&self, test: impl Fn(&Announcement) -> bool) -> Announcement {
        let mut announcement = self.announcement.subscribe();
        let found = announcement.wait_for(|now| now.as_ref().is_some_and(&test));
        let found = tokio::time::timeout(LIMIT, found).await;
        found.expect("announcement").unwrap().clone().unwrap()
    }
}

/// `serial` 决定密钥与目录；已经公告了回环地址。
pub(crate) fn node(fixture: &Fixture, cloud: &Arc<Cloud>, serial: u8) -> Node {
    let dir = fixture.dir.path().join(serial.to_string());
    let books = Arc::new(Books::open(&dir).unwrap());
    node_with(fixture, cloud, serial, books)
}

/// 节点关闭后用同一份 `books` 重开。
pub(crate) fn node_with(
    fixture: &Fixture,
    cloud: &Arc<Cloud>,
    serial: u8,
    books: Arc<Books>,
) -> Node {
    let keys = Arc::new(KeyRing::new(1, named("policy", &governance()), (1, 1)));
    keys.set_issuers(&[named("issuer", &issuer())]);
    keys.apply(&policy(1, None)).unwrap();
    let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let endpoint = socket.local_addr().unwrap();
    let config = NodeConfig {
        key: [serial; 32],
        dir: fixture.dir.path().join(serial.to_string()),
        keys,
        sockets: vec![socket],
        downloads: Arc::default(),
        usage: Arc::new(Usage::open(fixture.dir.path().join("uploaded.json")).unwrap()),
        lease: Arc::clone(&books.lease).try_lock_owned().unwrap(),
        books,
    };
    let node = Node::open(config, Arc::clone(cloud) as _).unwrap();
    node.set_reach(Reach {
        endpoints: vec![endpoint],
        ..Reach::default()
    });
    node
}

pub(crate) const URL: &str = "https://example.com/a.iso";

pub(crate) fn query(fixture: &Fixture, url: &str) -> PeerQuery {
    PeerQuery {
        task_id: "t".into(),
        url: url.into(),
        total_bytes: fixture.binding.content_id.total_bytes,
        etag: "\"v1\"".into(),
        last_modified: String::new(),
        route: vec![OriginHop {
            url: url.into(),
            address: Some(Ipv4Addr::new(1, 1, 1, 1).into()),
        }],
    }
}

pub(crate) struct Fixture {
    pub(crate) data: Vec<u8>,
    pub(crate) dir: TempDir,
    pub(crate) seed: Arc<FileSeed>,
    pub(crate) binding: ContentBinding,
    pub(crate) local: Host,
    pub(crate) control: Arc<Cloud>,
}

impl Fixture {
    pub(crate) fn new(groups: u64) -> Self {
        let size = usize::try_from(GROUP * groups + 37).unwrap();
        let data: Vec<u8> = (1..=251_u8).cycle().take(size).collect();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source");
        std::fs::write(&path, &data).unwrap();
        let (content_id, _) = compute_outboard(&data).unwrap();
        let seed = Arc::new(FileSeed::open(File::open(path).unwrap(), content_id).unwrap());
        Self {
            data,
            dir,
            seed,
            binding: ContentBinding {
                content_id,
                mapping_id: [4; 16],
            },
            local: host(6),
            control: Arc::default(),
        }
    }

    /// 一张已经记账、正要使用的票据。
    pub(crate) fn claim(&self, session: &NativeSession) -> Claim {
        let ledger = Ledger::open(self.dir.path(), SigningKey::from_bytes(&[6; 32])).unwrap();
        Arc::new(ledger)
            .owe(session.admission_ticket().clone(), true)
            .unwrap()
    }

    pub(crate) fn join(&self, file: &RemoteFile, session: NativeSession) {
        let claim = self.claim(&session);
        let connection = Connection {
            ticket: claim.ticket().payload.ticket_id,
            trace: claim.ticket().payload.audit_trace_id,
            result: Ok(Route::Lan),
            closed: None,
            nat: None,
            peer_nat: None,
            took: Duration::ZERO,
        };
        file.join(session, claim, connection);
    }

    pub(crate) fn file(&self) -> RemoteFile {
        RemoteFile::open(
            self.binding,
            Arc::clone(&self.local.guard),
            Arc::clone(&self.control) as _,
            crate::remote::Local {
                scratch: self.dir.path().join("scratch"),
                books: Arc::new(Books::open(self.dir.path()).unwrap()),
                task_id: "t".into(),
                downloads: Arc::default(),
            },
            TaskTracker::new(),
            CancellationToken::new(),
        )
        .unwrap()
    }

    /// 连上一个新的对端；返回的句柄一直供数，取消即离开。
    pub(crate) async fn peer(
        &self,
        serial: u8,
        secs: i64,
    ) -> (NativeSession, Host, tokio::task::JoinHandle<()>) {
        let remote = host(serial);
        let ticket = ticket(self.local.id, remote.id, self.binding, serial, secs);
        let address = remote.endpoint.local_addr().unwrap();
        let (near, far) = tokio::time::timeout(LIMIT, async {
            tokio::try_join!(
                self.local.endpoint.connect(address, remote.id, ticket),
                remote.endpoint.accept()
            )
        })
        .await
        .unwrap()
        .unwrap();
        let seed = Arc::clone(&self.seed);
        let serving = tokio::spawn(async move {
            let exchange = Exchange::new(&far).unwrap();
            while far.ticket().is_ok() {
                if exchange.serve(Arc::clone(&seed)).await.is_err() {
                    tokio::task::yield_now().await;
                }
            }
        });
        (near, remote, serving)
    }

    pub(crate) async fn receipt(&self) -> TransferReceipt {
        tokio::time::timeout(LIMIT, async {
            loop {
                if let Some(receipt) = self.local.receipts.0.lock().unwrap().pop() {
                    return receipt;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("receipt")
    }
}

pub(crate) async fn wait_lanes(file: &RemoteFile, lanes: usize) {
    tokio::time::timeout(LIMIT, async {
        while file.lanes() != lanes {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("lanes");
}
