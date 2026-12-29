//! 社区加速账号侧的行为测试：mock FluxCloud（axum）+ 真实 `CloudApi` / 状态存储。

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use axum::extract::State;
use axum::http::StatusCode;
use axum::routing::get;
use axum::{Json, Router};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxdown_protocol::{
    ApplicationErrorCode, COMMUNITY_DEFAULT_DAILY_UPLOAD, COMMUNITY_DEFAULT_UPLOAD_LIMIT,
    CommunityAnswerParams, CommunityCallDto, CommunityConfigureParams, CommunityLimitsParams,
    CommunitySessionDto, RpcErrorData,
};
use serde_json::{Value, json};

use super::CommunityService;
use crate::cloud::{CloudApi, CloudClient};
use crate::state::{AgentState, CloudCredentials, StateStore};

const BINARY: &[u8] = &[0, 0xBD, 0xFF, b'a'];
const FAR_FUTURE: i64 = 4_000_000_000;

struct Mock {
    me: std::sync::Mutex<Value>,
    me_calls: AtomicUsize,
    me_down: AtomicBool,
    config_down: AtomicBool,
    min_spec: std::sync::atomic::AtomicU32,
}

fn me_json() -> Value {
    json!({
        "eligible": true, "reason": null, "ban": null, "peers": [],
        "contribution30d": {
            "ticketsServed": 9, "ticketsReceived": 9, "uploadedBytes": 9, "downloadedBytes": 9
        },
        "contributionMonth": {
            "startsAt": "2026-11-30T16:00:00Z", "resetsAt": "2026-12-31T16:00:00Z",
            "uploadedBytes": 123, "downloadedBytes": 45, "timesHelped": 6,
            "previousUploadedBytes": 7
        },
        "limits": { "dailyReports": 50, "reportsUsed": 0 },
        "acceleration": {
            "available": true, "basis": "shared",
            "sharedMinutes": 60, "usedMinutes": 20, "remainingMinutes": 100, "deviceLimit": 3,
            "devices": [
                { "deviceId": "other", "appId": 1, "current": false, "sharing": true,
                  "reason": null, "pausedBy": null, "sharedMinutes": 60 },
                { "deviceId": "device1", "appId": 1000, "current": true, "sharing": true,
                  "reason": null, "pausedBy": null, "sharedMinutes": 0 },
                { "deviceId": "device1", "appId": 1, "current": true, "sharing": false,
                  "reason": "no_content", "pausedBy": null, "sharedMinutes": 0 }
            ]
        }
    })
}

async fn me(State(mock): State<Arc<Mock>>) -> (StatusCode, Json<Value>) {
    mock.me_calls.fetch_add(1, Ordering::SeqCst);
    if mock.me_down.load(Ordering::SeqCst) {
        return down();
    }
    let body = mock.me.lock().expect("me lock").clone();
    (StatusCode::OK, Json(body))
}

async fn config(State(mock): State<Arc<Mock>>) -> (StatusCode, Json<Value>) {
    if mock.config_down.load(Ordering::SeqCst) {
        return down();
    }
    let min = mock.min_spec.load(Ordering::SeqCst);
    let body = json!({ "spec": { "current": min, "min": min }, "acceleration": { "enforceAt": FAR_FUTURE, "exchangePercent": 200 } });
    (StatusCode::OK, Json(body))
}

/// 原样说出收到的身份与参数。
async fn echo(headers: axum::http::HeaderMap, uri: axum::http::Uri) -> Json<Value> {
    let header = |name: &str| headers.get(name).and_then(|value| value.to_str().ok());
    Json(json!({
        "token": header("authorization"), "device": header("x-fluxdown-device-id"),
        "spec": header("x-fluxlink-spec"), "query": uri.query(),
    }))
}

fn down() -> (StatusCode, Json<Value>) {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({ "code": "down", "message": "down" })),
    )
}

struct Fixture {
    service: Arc<CommunityService>,
    mock: Arc<Mock>,
    state: Arc<tokio::sync::Mutex<AgentState>>,
    dir: std::path::PathBuf,
    server: tokio::task::JoinHandle<()>,
}

fn credentials(user: &str) -> CloudCredentials {
    let session = serde_json::from_value(json!({
        "user": { "id": user, "email": "user@example.com" },
        "device": { "id": "row1", "deviceId": "device1" }
    }))
    .expect("session dto");
    CloudCredentials {
        access_token: "access".to_owned(),
        refresh_token: "refresh".to_owned(),
        expires_at_unix: i64::MAX,
        session: Some(session),
        issuer: String::new(),
    }
}

impl Fixture {
    async fn start(user: Option<&str>) -> Self {
        let mock = Arc::new(Mock {
            me: std::sync::Mutex::new(me_json()),
            me_calls: AtomicUsize::new(0),
            me_down: AtomicBool::new(false),
            config_down: AtomicBool::new(false),
            min_spec: 1.into(),
        });
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind mock cloud");
        let address = listener.local_addr().expect("mock cloud address");
        let router = Router::new()
            .route("/api/v1/fluxlink/me", get(me))
            .route("/api/v1/fluxlink/config", get(config))
            .route("/api/v1/fluxlink/echo", get(echo).post(echo))
            .route("/api/v1/fluxlink/policy/envelope", get(|| async { BINARY }))
            .with_state(mock.clone());
        let server = tokio::spawn(async move {
            if let Err(error) = axum::serve(listener, router).await {
                tracing::debug!(%error, "mock cloud stopped");
            }
        });
        let dir = std::env::temp_dir().join(format!(
            "fluxdown_community_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let store = Arc::new(StateStore::open(dir.clone()).await.expect("state store"));
        let state = Arc::new(tokio::sync::Mutex::new(AgentState {
            device_id: "device1".to_owned(),
            credentials: user.map(credentials),
            ..AgentState::default()
        }));
        let client = CloudClient::new(format!("http://{address}"), state.clone(), store.clone())
            .expect("cloud client");
        Self {
            service: Arc::new(CommunityService::new(
                CloudApi::new(client),
                state.clone(),
                store,
            )),
            mock,
            state,
            dir,
            server,
        }
    }

    async fn finish(self) {
        self.server.abort();
        drop(self.service);
        if let Err(error) = tokio::fs::remove_dir_all(&self.dir).await {
            tracing::warn!(path = %self.dir.display(), %error, "community test cleanup failed");
        }
    }
}

#[tokio::test]
async fn signed_out_shows_defaults_without_asking_the_cloud() {
    let fixture = Fixture::start(None).await;
    let state = fixture.service.get().await.expect("state");
    assert!(!state.signed_in && !state.sharing && state.account.is_none());
    assert_eq!(state.upload_limit_bytes, COMMUNITY_DEFAULT_UPLOAD_LIMIT);
    assert_eq!(state.daily_upload_bytes, COMMUNITY_DEFAULT_DAILY_UPLOAD);
    assert_eq!(fixture.mock.me_calls.load(Ordering::SeqCst), 0);
    let error = fixture
        .service
        .set_sharing(true)
        .await
        .expect_err("sharing needs an account");
    assert_eq!(error.code, ApplicationErrorCode::Unauthorized);
    fixture.finish().await;
}

#[tokio::test]
async fn the_month_and_this_device_are_projected() {
    let fixture = Fixture::start(Some("u1")).await;
    let account = fixture.service.get().await.expect("state").account;
    let account = account.expect("account");
    assert_eq!(account.month.uploaded_bytes, 123);
    assert_eq!(account.month.times_helped, 6);
    assert_eq!(account.month.resets_at, "2026-12-31T16:00:00Z");
    let acceleration = account.acceleration.expect("acceleration");
    assert_eq!(acceleration.basis.as_deref(), Some("shared"));
    assert_eq!(acceleration.remaining_minutes, 100);
    assert_eq!(acceleration.device_limit, Some(3));
    assert_eq!(acceleration.exchange_percent, Some(200));
    assert_eq!(acceleration.enforce_at, Some(FAR_FUTURE));
    // 别的设备、本机上别的应用在共享，都不算本机。
    assert!(!acceleration.counted_as_sharing);
    assert_eq!(
        acceleration.not_counted_reason.as_deref(),
        Some("no_content")
    );
    fixture.finish().await;
}

#[tokio::test]
async fn a_banned_account_cannot_accelerate() {
    let fixture = Fixture::start(Some("u1")).await;
    {
        let mut me = fixture.mock.me.lock().expect("me lock");
        me["eligible"] = json!(false);
        me["reason"] = json!("banned");
        me["ban"] = json!({ "reason": "滥用", "expiresAt": null });
    }
    let account = fixture.service.get().await.expect("state").account;
    let account = account.expect("account");
    let blocked = account.blocked.expect("blocked");
    assert_eq!(blocked.reason, "banned");
    assert_eq!(blocked.message.as_deref(), Some("滥用"));
    assert!(!account.acceleration.expect("acceleration").available);
    fixture.finish().await;
}

#[tokio::test]
async fn numbers_survive_an_unreachable_cloud() {
    let fixture = Fixture::start(Some("u1")).await;
    fixture.mock.config_down.store(true, Ordering::SeqCst);
    let first = fixture.service.get().await.expect("state");
    assert!(!first.stale);
    let acceleration = first.account.as_ref().and_then(|a| a.acceleration.as_ref());
    assert_eq!(acceleration.expect("acceleration").exchange_percent, None);

    // 短时间内重复打开页面不重复请求。
    fixture.service.get().await.expect("cached state");
    assert_eq!(fixture.mock.me_calls.load(Ordering::SeqCst), 1);

    fixture.mock.me_down.store(true, Ordering::SeqCst);
    let stale = fixture.service.refresh().await.expect("stale state");
    assert!(stale.stale);
    assert_eq!(stale.account, first.account);
    fixture.finish().await;
}

#[tokio::test]
async fn a_failed_first_read_is_an_error_not_zeroes() {
    let fixture = Fixture::start(Some("u1")).await;
    fixture.mock.me_down.store(true, Ordering::SeqCst);
    assert!(fixture.service.get().await.is_err());
    fixture.finish().await;
}

#[tokio::test]
async fn consent_belongs_to_the_account_and_is_persisted() {
    let fixture = Fixture::start(Some("u1")).await;
    assert!(!fixture.service.get().await.expect("state").sharing);
    let state = fixture.service.set_sharing(true).await.expect("enable");
    assert!(state.sharing && state.account.is_some());

    let saved = tokio::fs::read(fixture.dir.join("agent-state.json"))
        .await
        .expect("state file");
    let saved: AgentState = serde_json::from_slice(&saved).expect("saved state");
    assert!(saved.community.consented("u1"));

    fixture.state.lock().await.credentials = Some(credentials("u2"));
    assert!(!fixture.service.get().await.expect("state").sharing);

    fixture.state.lock().await.credentials = Some(credentials("u1"));
    let state = fixture.service.set_sharing(false).await.expect("disable");
    assert!(!state.sharing);
    fixture.finish().await;
}

#[tokio::test]
async fn an_older_consent_no_longer_counts() {
    let fixture = Fixture::start(Some("u1")).await;
    fixture
        .state
        .lock()
        .await
        .community
        .consents
        .insert("u1".to_owned(), super::CONSENT_VERSION - 1);
    assert!(!fixture.service.get().await.expect("state").sharing);
    fixture.finish().await;
}

#[tokio::test]
async fn limits_are_checked_before_they_are_saved() {
    let fixture = Fixture::start(None).await;
    for (upload, daily, field) in [
        (99_999, 0, "uploadLimitBytes"),
        (1_000_000_001, 0, "uploadLimitBytes"),
        (100_000, 1, "dailyUploadBytes"),
    ] {
        let error = fixture
            .service
            .set_limits(CommunityLimitsParams {
                upload_limit_bytes: Some(upload),
                daily_upload_bytes: Some(daily),
            })
            .await
            .expect_err("out of range");
        assert_eq!(error.field.as_deref(), Some(field));
    }
    let state = fixture
        .service
        .set_limits(CommunityLimitsParams {
            upload_limit_bytes: Some(100_000),
            daily_upload_bytes: Some(0),
        })
        .await
        .expect("smallest limit without a daily cap");
    assert_eq!(
        (state.upload_limit_bytes, state.daily_upload_bytes),
        (100_000, 0)
    );
    let state = fixture
        .service
        .set_limits(CommunityLimitsParams {
            daily_upload_bytes: Some(100_000_000),
            ..CommunityLimitsParams::default()
        })
        .await
        .expect("change only the daily cap");
    assert_eq!(
        (state.upload_limit_bytes, state.daily_upload_bytes),
        (100_000, 100_000_000)
    );
    let state = fixture
        .service
        .set_limits(CommunityLimitsParams {
            upload_limit_bytes: Some(0),
            ..CommunityLimitsParams::default()
        })
        .await
        .expect("no speed limit");
    assert_eq!(
        (state.upload_limit_bytes, state.daily_upload_bytes),
        (0, 100_000_000)
    );
    fixture.finish().await;
}

/// 记下配置、按给定的次序交出请求的 daemon。
#[derive(Clone)]
struct FakePlane(Arc<FakeDaemon>);

struct FakeDaemon {
    forgotten: std::sync::Mutex<Vec<String>>,
    sessions: tokio::sync::mpsc::UnboundedSender<Option<CommunitySessionDto>>,
    calls: tokio::sync::Mutex<tokio::sync::mpsc::UnboundedReceiver<CommunityCallDto>>,
    answers: tokio::sync::mpsc::UnboundedSender<CommunityAnswerParams>,
    down: AtomicBool,
    /// 停用数据面时先发出这个请求，等到应答才算办完。
    farewell: std::sync::Mutex<Option<CommunityCallDto>>,
    farewell_answer: tokio::sync::Notify,
    outgoing: tokio::sync::mpsc::UnboundedSender<CommunityCallDto>,
}

struct Ends {
    daemon: Arc<FakeDaemon>,
    sessions: tokio::sync::mpsc::UnboundedReceiver<Option<CommunitySessionDto>>,
    answers: tokio::sync::mpsc::UnboundedReceiver<CommunityAnswerParams>,
}

impl Ends {
    fn new() -> Self {
        let (sessions, seen) = tokio::sync::mpsc::unbounded_channel();
        let (outgoing, calls) = tokio::sync::mpsc::unbounded_channel();
        let (answers, answered) = tokio::sync::mpsc::unbounded_channel();
        let daemon = Arc::new(FakeDaemon {
            forgotten: std::sync::Mutex::default(),
            sessions,
            calls: tokio::sync::Mutex::new(calls),
            answers,
            down: AtomicBool::new(false),
            farewell: std::sync::Mutex::default(),
            farewell_answer: tokio::sync::Notify::new(),
            outgoing,
        });
        Self {
            daemon,
            sessions: seen,
            answers: answered,
        }
    }

    async fn session(&mut self) -> Option<CommunitySessionDto> {
        let next = tokio::time::timeout(LIMIT, self.sessions.recv()).await;
        next.expect("a session in time").expect("the worker runs")
    }

    async fn ask(&mut self, call: CommunityCallDto) -> Option<Value> {
        let body = self.ask_raw(call).await?;
        Some(serde_json::from_slice(&body).expect("a JSON body"))
    }

    async fn ask_raw(&mut self, call: CommunityCallDto) -> Option<Vec<u8>> {
        self.daemon.outgoing.send(call).expect("queue a call");
        let answer = tokio::time::timeout(LIMIT, self.answers.recv()).await;
        let answer = answer.expect("an answer in time").expect("the worker runs");
        answer
            .answer
            .map(|answer| STANDARD.decode(answer.body_b64).expect("base64"))
    }
}

const LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

#[async_trait::async_trait]
impl super::worker::Plane for FakePlane {
    async fn configure(&self, params: CommunityConfigureParams) -> Result<(), RpcErrorData> {
        let session = params.session;
        if self.0.down.load(Ordering::SeqCst) {
            return Err(RpcErrorData::new(ApplicationErrorCode::Unavailable, true));
        }
        if session.is_none() {
            let farewell = self.0.farewell.lock().expect("farewell").take();
            if let Some(call) = farewell {
                self.0.outgoing.send(call).expect("queue the farewell");
                self.0.farewell_answer.notified().await;
            }
        }
        self.0
            .forgotten
            .lock()
            .expect("forgotten")
            .extend(params.forget);
        self.0.sessions.send(session).expect("record a session");
        Ok(())
    }

    async fn calls(&self) -> Result<Vec<CommunityCallDto>, RpcErrorData> {
        if self.0.down.swap(false, Ordering::SeqCst) {
            return Err(RpcErrorData::new(ApplicationErrorCode::Unavailable, true));
        }
        let mut calls = self.0.calls.lock().await;
        let limit = std::time::Duration::from_millis(50);
        let next = tokio::time::timeout(limit, calls.recv()).await;
        Ok(next.ok().flatten().into_iter().collect())
    }

    async fn answer(&self, answer: CommunityAnswerParams) -> Result<(), RpcErrorData> {
        self.0.farewell_answer.notify_one();
        self.0.answers.send(answer).expect("record an answer");
        Ok(())
    }
}

fn idle() -> tokio::sync::watch::Receiver<bool> {
    tokio::sync::watch::channel(false).1
}

fn call(user: &str, signed_in: bool) -> CommunityCallDto {
    CommunityCallDto {
        id: 7,
        user_id: user.to_owned(),
        method: "POST".to_owned(),
        path: "echo".to_owned(),
        query: vec![("after".to_owned(), "a b".to_owned())],
        body: Some(json!({})),
        signed_in,
        wait_secs: 0,
    }
}

#[tokio::test]
async fn the_data_plane_follows_the_account_and_the_consent() {
    let fixture = Fixture::start(Some("u1")).await;
    let mut ends = Ends::new();
    let cancel = tokio_util::sync::CancellationToken::new();
    let plane = FakePlane(ends.daemon.clone());
    let worker = tokio::spawn(fixture.service.clone().run(plane, idle(), cancel.clone()));

    let session = ends.session().await.expect("signed in");
    assert_eq!(
        (session.user_id.as_str(), session.device_id.as_str()),
        ("u1", "device1")
    );
    assert!(session.accelerated && !session.sharing);

    fixture.service.set_sharing(true).await.expect("enable");
    assert!(ends.session().await.expect("signed in").sharing);

    // daemon 重启之后不知道先前的账号，须再告诉它一次。
    ends.daemon.down.store(true, Ordering::SeqCst);
    assert!(ends.session().await.expect("signed in").sharing);

    // 账号被限制后不再加速。
    fixture.mock.me.lock().expect("me lock")["eligible"] = json!(false);
    fixture.service.refresh().await.expect("refresh");
    assert!(!ends.session().await.expect("signed in").accelerated);

    cancel.cancel();
    worker.await.expect("worker");
    fixture.finish().await;
}

#[tokio::test]
async fn calls_carry_the_account_only_when_they_must() {
    let fixture = Fixture::start(Some("u1")).await;
    let mut ends = Ends::new();
    let cancel = tokio_util::sync::CancellationToken::new();
    let plane = FakePlane(ends.daemon.clone());
    let worker = tokio::spawn(fixture.service.clone().run(plane, idle(), cancel.clone()));
    ends.session().await.expect("signed in");

    let expected = json!({
        "token": "Bearer access", "device": "device1", "spec": "1", "query": "after=a+b"
    });
    assert_eq!(ends.ask(call("u1", true)).await, Some(expected));
    let anonymous = json!({ "token": null, "device": null, "spec": "1", "query": "after=a+b" });
    assert_eq!(ends.ask(call("u1", false)).await, Some(anonymous));

    let mut policy = call("u1", false);
    (policy.method, policy.path) = ("GET".to_owned(), "policy/envelope".to_owned());
    assert_eq!(ends.ask_raw(policy).await.as_deref(), Some(BINARY));

    // 前一个账号留下的请求不得以当前账号的名义发出。
    assert_eq!(ends.ask(call("u0", true)).await, None);
    // 令牌不得带到别的接口上。
    let mut stray = call("u1", true);
    stray.path = "../me".to_owned();
    assert_eq!(ends.ask(stray).await, None);

    cancel.cancel();
    worker.await.expect("worker");
    fixture.finish().await;
}

#[tokio::test]
async fn leaving_lets_the_data_plane_finish_with_its_account() {
    let fixture = Fixture::start(Some("u1")).await;
    // 没有数据面在工作时不耽误退出。
    fixture.service.leave().await;
    let mut ends = Ends::new();
    let cancel = tokio_util::sync::CancellationToken::new();
    let plane = FakePlane(ends.daemon.clone());
    let worker = tokio::spawn(fixture.service.clone().run(plane, idle(), cancel.clone()));
    ends.session().await.expect("signed in");

    *ends.daemon.farewell.lock().expect("farewell") = Some(call("u1", true));
    fixture.service.leave().await;
    let answer = ends.answers.try_recv().expect("the receipt was sent");
    assert!(answer.answer.is_some());
    assert_eq!(ends.sessions.try_recv(), Ok(None));

    cancel.cancel();
    worker.await.expect("worker");
    fixture.finish().await;
}

#[tokio::test]
async fn an_outdated_client_is_told_to_update() {
    let fixture = Fixture::start(Some("u1")).await;
    fixture.mock.min_spec.store(2, Ordering::SeqCst);
    let account = fixture.service.refresh().await.expect("state").account;
    let account = account.expect("account");
    assert_eq!(account.blocked.expect("blocked").reason, "upgrade");
    assert!(!account.acceleration.expect("acceleration").available);
    fixture.finish().await;
}

#[tokio::test]
async fn a_deleted_account_is_forgotten_even_when_the_daemon_was_away() {
    let fixture = Fixture::start(Some("u1")).await;
    fixture.service.set_sharing(true).await.expect("enable");
    let mut ends = Ends::new();
    let cancel = tokio_util::sync::CancellationToken::new();
    let plane = FakePlane(ends.daemon.clone());
    let worker = tokio::spawn(fixture.service.clone().run(plane, idle(), cancel.clone()));
    ends.session().await.expect("signed in");

    ends.daemon.down.store(true, Ordering::SeqCst);
    fixture.state.lock().await.credentials = None;
    fixture.service.forget("u1").await;
    // 存在盘上：agent 此刻退出，重启后仍会继续。
    let saved = tokio::fs::read(fixture.dir.join("agent-state.json"))
        .await
        .expect("saved state");
    let saved: Value = serde_json::from_slice(&saved).expect("state JSON");
    assert_eq!(saved["community"]["forgotten"], json!(["u1"]));
    while ends.daemon.forgotten.lock().expect("forgotten").is_empty() {
        assert_eq!(ends.session().await, None);
    }
    assert_eq!(*ends.daemon.forgotten.lock().expect("forgotten"), ["u1"]);
    assert!(!fixture.state.lock().await.community.consented("u1"));
    let done = async {
        while !fixture.state.lock().await.community.forgotten.is_empty() {
            tokio::task::yield_now().await;
        }
    };
    tokio::time::timeout(LIMIT, done)
        .await
        .expect("removed from the list");

    cancel.cancel();
    worker.await.expect("worker");
    fixture.finish().await;
}

#[tokio::test]
async fn an_idle_agent_does_not_ask_the_cloud_again() {
    let fixture = Fixture::start(Some("u1")).await;
    let mut ends = Ends::new();
    let cancel = tokio_util::sync::CancellationToken::new();
    let plane = FakePlane(ends.daemon.clone());
    let (downloading, activity) = tokio::sync::watch::channel(false);
    let worker = tokio::spawn(fixture.service.clone().run(plane, activity, cancel.clone()));
    ends.session().await.expect("signed in");

    // 资格已经过时，但没有下载也没有共享。
    if let Some(known) = fixture.service.lock_known().as_mut() {
        let hour = std::time::Duration::from_secs(3600);
        known.read_at = known.read_at.checked_sub(hour).expect("an earlier instant");
    }
    let limits = |bytes| CommunityLimitsParams {
        upload_limit_bytes: Some(bytes),
        daily_upload_bytes: None,
    };
    for bytes in [200_000, 300_000] {
        let changed = fixture.service.set_limits(limits(bytes)).await;
        changed.expect("limits");
        ends.session().await.expect("signed in");
    }
    assert_eq!(fixture.mock.me_calls.load(Ordering::SeqCst), 1);

    downloading.send(true).expect("the worker listens");
    let asked = async {
        while fixture.mock.me_calls.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(LIMIT, asked)
        .await
        .expect("read again");

    cancel.cancel();
    worker.await.expect("worker");
    fixture.finish().await;
}

#[tokio::test]
async fn a_failed_read_is_not_repeated_at_every_change() {
    let fixture = Fixture::start(Some("u1")).await;
    fixture.mock.me_down.store(true, Ordering::SeqCst);
    fixture.service.set_sharing(true).await.expect("enable");
    let before = fixture.mock.me_calls.load(Ordering::SeqCst);
    let mut ends = Ends::new();
    let cancel = tokio_util::sync::CancellationToken::new();
    let plane = FakePlane(ends.daemon.clone());
    let worker = tokio::spawn(fixture.service.clone().run(plane, idle(), cancel.clone()));
    assert!(!ends.session().await.expect("signed in").accelerated);
    for bytes in [200_000, 300_000, 400_000] {
        let changed = fixture.service.set_limits(CommunityLimitsParams {
            upload_limit_bytes: Some(bytes),
            daily_upload_bytes: None,
        });
        changed.await.expect("limits");
        ends.session().await.expect("signed in");
    }
    assert_eq!(fixture.mock.me_calls.load(Ordering::SeqCst), before + 1);

    cancel.cancel();
    worker.await.expect("worker");
    fixture.finish().await;
}

#[tokio::test]
async fn a_signed_out_agent_rests_during_downloads() {
    let fixture = Fixture::start(None).await;
    let mut ends = Ends::new();
    let cancel = tokio_util::sync::CancellationToken::new();
    let plane = FakePlane(ends.daemon.clone());
    let (_downloading, activity) = tokio::sync::watch::channel(true);
    let worker = tokio::spawn(fixture.service.clone().run(plane, activity, cancel.clone()));
    assert_eq!(ends.session().await, None);
    // 时间只在没有任务可运行时前进：空转的话这里永远等不到。
    tokio::time::pause();
    tokio::time::sleep(std::time::Duration::from_secs(3600)).await;
    tokio::time::resume();
    assert_eq!(fixture.mock.me_calls.load(Ordering::SeqCst), 0);

    cancel.cancel();
    worker.await.expect("worker");
    fixture.finish().await;
}
