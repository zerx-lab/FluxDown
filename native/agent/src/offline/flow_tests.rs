//! 离线服务端到端行为：mock FluxCloud（axum）+ 脚本化 daemon + 真实 `CloudApi` / 事件 hub /
//! 状态存储。覆盖取回落点、凭据只进 daemon、续签换发与解绑、未登录不发请求、拒收畸形交付地址。

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use axum::body::Body;
use axum::extract::{Path, Query, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use fluxdown_protocol::{
    AgentSnapshot, ApplicationErrorCode, DaemonEvent, DaemonSnapshot, DownloadRequest, ErrorReason,
    METHOD_NOT_FOUND_CODE, OfflineCreateParams, OfflineFetchParams, OfflineHttpRequestDto,
    OfflineListParams, OfflineSourceDto, OfflineSourceKind, RpcErrorData, RpcErrorObject, TaskDto,
    WsServerMsg, method,
};
use serde_json::{Value, json};
use tokio::sync::{Mutex, oneshot};
use tokio_util::sync::CancellationToken;

use super::{OfflineCaptures, OfflineDaemon, OfflineService, renew};
use crate::capture::CaptureOutcome;
use crate::cloud::{CloudApi, CloudClient};
use crate::daemon_client::DaemonClient;
use crate::event_hub::AgentEventHub;
use crate::state::{AgentState, CloudCredentials, StateStore};

const TASK_ID: &str = "0b1d6f9e-2c1a-4a43-9e0e-6b2f4f0c9a11";

#[derive(Clone, Copy, PartialEq)]
enum Delivery {
    Normal,
    Headerless,
    /// 被篡改的响应：试图让 daemon 带上 Cookie。
    HostileHeader,
    /// 被篡改的响应：非 http(s) 地址。
    HostileUrl,
    /// 分轨任务的两条轨签发了对不上的防盗链密钥。
    SplitKeys,
}

#[derive(Clone, Copy)]
enum CreateReply {
    Accepted,
    Refused,
    QuotaExceeded,
    UnknownRefusal(StatusCode),
    Unreadable,
    MissingTaskId,
    GatewayError,
    Redirect,
}

struct Mock {
    calls: AtomicUsize,
    url_queries: std::sync::Mutex<Vec<HashMap<String, String>>>,
    next_issuance: Mutex<Option<(oneshot::Sender<()>, oneshot::Receiver<()>)>>,
    delivery: std::sync::Mutex<Delivery>,
    /// 云端已删除 / 过期清理该任务：详情与签发都 404。
    gone: AtomicBool,
    /// `POST tasks` 收到的正文。
    created: std::sync::Mutex<Vec<Value>>,
    create_reply: std::sync::Mutex<CreateReply>,
    /// 任务视图是视频 + 音频分轨任务（0 号文件 = 视频、1 号文件 = 音频）。
    track_pair: AtomicBool,
}

fn task_json(with_files: bool, pair: bool) -> Value {
    let files = match (with_files, pair) {
        (false, _) => json!([]),
        (true, true) => json!([
            { "idx": 0, "path": "Clip.mp4", "size": 100, "ready": true },
            { "idx": 1, "path": "Clip.m4a", "size": 50, "ready": true }
        ]),
        (true, false) => json!([
            { "idx": 0, "path": "../../etc/evil.bin", "size": 100, "ready": true },
            { "idx": 1, "path": "Pack/sub/b.bin", "size": 200, "ready": true },
            { "idx": 2, "path": "Pack/c.bin", "size": 0, "ready": false }
        ]),
    };
    let (name, source, total) = if pair {
        (
            "Clip",
            json!({ "kind": "http", "url": "https://v.example.com/v.mp4" }),
            150,
        )
    } else {
        (
            "Pack",
            json!({ "kind": "magnet", "url": "magnet:?xt=urn:btih:x" }),
            300,
        )
    };
    json!({
        "id": TASK_ID, "name": name, "source": source, "trackPair": pair,
        "phase": "done", "bytesTotal": total, "bytesDone": total, "cacheHit": false,
        "files": files, "createdAt": "2026-12-04T00:00:00Z", "expiresAt": "2026-12-11T00:00:00Z"
    })
}

fn not_found() -> (StatusCode, Json<Value>) {
    (
        StatusCode::NOT_FOUND,
        Json(json!({ "code": "not_found", "message": "not found" })),
    )
}

async fn quota(State(mock): State<Arc<Mock>>) -> Json<Value> {
    mock.calls.fetch_add(1, Ordering::SeqCst);
    Json(json!({
        "enabled": true, "quotaBytes": 1_073_741_824_i64, "usedBytes": -5,
        "retentionDays": 7, "maxConcurrent": 2
    }))
}

async fn list(State(mock): State<Arc<Mock>>) -> Json<Value> {
    mock.calls.fetch_add(1, Ordering::SeqCst);
    let pair = mock.track_pair.load(Ordering::SeqCst);
    Json(json!({ "items": [task_json(false, pair)], "nextCursor": null }))
}

async fn create_task(State(mock): State<Arc<Mock>>, Json(body): Json<Value>) -> Response {
    mock.calls.fetch_add(1, Ordering::SeqCst);
    mock.created.lock().unwrap().push(body);
    let reply = *mock.create_reply.lock().unwrap();
    match reply {
        CreateReply::Accepted | CreateReply::MissingTaskId => {}
        CreateReply::QuotaExceeded => {
            return (
                StatusCode::CONFLICT,
                Json(json!({ "code": "offline_quota_exceeded" })),
            )
                .into_response();
        }
        CreateReply::Refused => {
            return (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(json!({ "code": "offline_source_invalid" })),
            )
                .into_response();
        }
        CreateReply::UnknownRefusal(status) => {
            return (status, Json(json!({ "code": "gateway_error" }))).into_response();
        }
        CreateReply::Unreadable => {
            return Body::from_stream(futures_util::stream::once(async {
                Err::<String, _>(std::io::Error::other("lost create receipt"))
            }))
            .into_response();
        }
        CreateReply::GatewayError => return StatusCode::BAD_GATEWAY.into_response(),
        CreateReply::Redirect => {
            return (
                StatusCode::TEMPORARY_REDIRECT,
                [(header::LOCATION, "/api/v1/offline/tasks/redirect-target")],
            )
                .into_response();
        }
    }
    let mut task = task_json(false, false);
    task["created"] = json!(true);
    if matches!(reply, CreateReply::MissingTaskId) {
        task["id"] = json!(" ");
    }
    Json(task).into_response()
}

async fn task(State(mock): State<Arc<Mock>>, Path(id): Path<String>) -> (StatusCode, Json<Value>) {
    mock.calls.fetch_add(1, Ordering::SeqCst);
    if id != TASK_ID || mock.gone.load(Ordering::SeqCst) {
        return not_found();
    }
    let pair = mock.track_pair.load(Ordering::SeqCst);
    (StatusCode::OK, Json(task_json(true, pair)))
}

async fn file_url(
    State(mock): State<Arc<Mock>>,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> (StatusCode, Json<Value>) {
    mock.calls.fetch_add(1, Ordering::SeqCst);
    if id != TASK_ID || mock.gone.load(Ordering::SeqCst) {
        return not_found();
    }
    let file = query.get("file").cloned().unwrap_or_default();
    let serial = {
        let mut queries = mock.url_queries.lock().unwrap();
        queries.push(query);
        queries.len()
    };
    let blocked = mock.next_issuance.lock().await.take();
    if let Some((started, release)) = blocked {
        started.send(()).unwrap();
        release.await.unwrap();
    }
    let delivery = *mock.delivery.lock().unwrap();
    let (url, headers) = match delivery {
        Delivery::Normal => (
            format!("https://dl.example.com/c/{file}?auth_key=sig{serial}"),
            json!({ "X-Fd-Key": "k1" }),
        ),
        Delivery::Headerless => (
            format!("https://dl.example.com/c/{file}?auth_key=sig{serial}"),
            json!({}),
        ),
        Delivery::HostileHeader => (
            "https://dl.example.com/c/x".to_owned(),
            json!({ "Cookie": "session=stolen" }),
        ),
        Delivery::HostileUrl => ("file:///etc/passwd".to_owned(), json!({})),
        Delivery::SplitKeys => (
            format!("https://dl.example.com/c/{file}?auth_key=sig{serial}"),
            json!({ "X-Fd-Key": format!("k{file}") }),
        ),
    };
    (
        StatusCode::OK,
        Json(json!({
            "url": url, "expiresAt": "2026-12-04T00:15:00Z", "fileName": "x", "size": 100,
            "domainId": format!("d{serial}"), "headers": headers
        })),
    )
}

#[derive(Default)]
struct ScriptedDaemon {
    calls: Mutex<Vec<(String, Value)>>,
    /// 建组时第一个成员落库失败（成员 ID 回空串）。
    drop_first_member: AtomicBool,
    /// `daemon.siteAuth.match` 命中已保存的站点凭据。
    saved_auth: AtomicBool,
    /// `daemon.plugin.resolveSource` 的脚本化应答；缺省 = 没有插件命中。
    resolve: std::sync::Mutex<Option<Result<Value, RpcErrorData>>>,
    next_renewal_error: Mutex<Option<oneshot::Receiver<RpcErrorData>>>,
    next_renewal_not_dispatched: Mutex<Option<oneshot::Sender<()>>>,
    next_target_error: Mutex<Option<oneshot::Receiver<RpcErrorData>>>,
    busy_renewal_task: std::sync::Mutex<Option<String>>,
    audio_only_renewal: AtomicBool,
    failed_audio_renewal: AtomicBool,
    failure_revision: AtomicUsize,
    failure_messages: std::sync::Mutex<HashMap<String, String>>,
    installed_sources: Mutex<HashMap<String, Value>>,
    legacy: AtomicBool,
}

#[async_trait::async_trait]
impl OfflineDaemon for ScriptedDaemon {
    async fn call(&self, method: &str, params: Value) -> Result<Value, RpcErrorData> {
        let members = params["items"].as_array().map_or(0, Vec::len);
        let busy = method == method::DAEMON_TASK_RENEW_OFFLINE
            && self
                .busy_renewal_task
                .lock()
                .unwrap()
                .as_deref()
                .is_some_and(|task_id| params["taskId"] == task_id);
        let mut calls = self.calls.lock().await;
        calls.push((method.to_owned(), params));
        let serial = calls.len();
        if method == method::DAEMON_TASK_CREATE {
            return Ok(json!({ "taskId": format!("L{serial}") }));
        }
        if method == method::DAEMON_SITE_AUTH_MATCH {
            return Ok(if self.saved_auth.load(Ordering::SeqCst) {
                json!({ "site": "example.com", "user": "saved", "pass": "pw" })
            } else {
                Value::Null
            });
        }
        if method == method::DAEMON_PLUGIN_RESOLVE_SOURCE {
            return match self.resolve.lock().unwrap().clone() {
                Some(scripted) => scripted,
                None => Ok(json!({ "matched": false })),
            };
        }
        if method == method::DAEMON_GROUP_CREATE {
            let dropped = self.drop_first_member.load(Ordering::SeqCst);
            let ids: Vec<String> = (0..members)
                .map(|member| {
                    if dropped && member == 0 {
                        String::new()
                    } else {
                        format!("G{serial}-{member}")
                    }
                })
                .collect();
            return Ok(json!({ "groupId": format!("group-{serial}"), "taskIds": ids }));
        }
        if method == method::DAEMON_TASK_OFFLINE_RENEWAL_TARGET {
            let task_id = calls.last().unwrap().1["taskId"]
                .as_str()
                .unwrap()
                .to_owned();
            let error_message = self
                .failure_messages
                .lock()
                .unwrap()
                .get(&task_id)
                .cloned()
                .unwrap_or_else(|| "HTTP 403".into());
            drop(calls);
            let reply = self.next_target_error.lock().await.take();
            if let Some(reply) = reply {
                return Err(reply.await.unwrap());
            }
            let audio_only = self.audio_only_renewal.load(Ordering::SeqCst);
            let mut target = json!({
                "audioOnly": audio_only,
                "failureRevision": self.failure_revision.load(Ordering::SeqCst).max(1),
                "errorMessage": error_message,
            });
            let failed_audio = self.failed_audio_renewal.load(Ordering::SeqCst);
            if failed_audio {
                target["failedAudio"] = json!(true);
            }
            if let Some(domain) =
                self.installed_sources
                    .lock()
                    .await
                    .get(&task_id)
                    .and_then(|sources| {
                        sources[if failed_audio || audio_only {
                            "audio"
                        } else {
                            "primary"
                        }]
                        .get("domain")
                    })
            {
                target["domain"] = domain.clone();
            }
            return Ok(target);
        }
        if method == method::DAEMON_TASK_RENEW_OFFLINE {
            drop(calls);
            if busy {
                return Err(publication_busy());
            }
            let reply = self.next_renewal_error.lock().await.take();
            if let Some(reply) = reply {
                return Err(reply.await.unwrap());
            }
        }
        Ok(json!({ "ok": true }))
    }

    async fn call_optional(
        &self,
        method: &str,
        params: Value,
    ) -> Result<Option<Value>, RpcErrorData> {
        if method == method::DAEMON_TASK_RENEW_OFFLINE {
            let rejected = self.next_renewal_not_dispatched.lock().await.take();
            if let Some(rejected) = rejected {
                let result = DaemonClient::disconnected()
                    .call_optional(method, params)
                    .await;
                rejected.send(()).unwrap();
                return result;
            }
        }
        if matches!(
            method,
            method::DAEMON_TASK_RENEW_OFFLINE | method::DAEMON_TASK_OFFLINE_RENEWAL_TARGET
        ) && self.legacy.load(Ordering::SeqCst)
        {
            self.calls
                .lock()
                .await
                .push((method.to_owned(), params.clone()));
            return DaemonClient::answering(|_| {
                Err(RpcErrorObject::application(
                    "method is not supported by this daemon build",
                    RpcErrorData::new(ApplicationErrorCode::Unsupported, false),
                ))
            })
            .call_optional(method, params)
            .await;
        }
        self.call(method, params).await.map(Some)
    }
}

impl ScriptedDaemon {
    async fn script_renewal_error(&self) -> oneshot::Sender<RpcErrorData> {
        let (reply, receive) = oneshot::channel();
        assert!(
            self.next_renewal_error
                .lock()
                .await
                .replace(receive)
                .is_none()
        );
        reply
    }

    async fn calls_of(&self, name: &str) -> Vec<Value> {
        self.calls
            .lock()
            .await
            .iter()
            .filter(|(method, _)| method == name)
            .map(|(_, params)| params.clone())
            .collect()
    }
}

/// 内存版确认队列：取出即删除，记下每个事务的结局。
#[derive(Default)]
struct FakeCaptures {
    pending: std::sync::Mutex<HashMap<String, DownloadRequest>>,
    settled: std::sync::Mutex<Vec<(String, CaptureOutcome)>>,
}

impl FakeCaptures {
    fn with(id: &str, request: Value) -> Self {
        let captures = Self::default();
        captures
            .pending
            .lock()
            .unwrap()
            .insert(id.to_owned(), serde_json::from_value(request).unwrap());
        captures
    }

    fn settled(&self) -> Vec<(String, CaptureOutcome)> {
        self.settled.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl OfflineCaptures for FakeCaptures {
    async fn take(&self, transaction_id: &str) -> Result<DownloadRequest, RpcErrorData> {
        self.pending
            .lock()
            .unwrap()
            .remove(transaction_id)
            .ok_or_else(|| RpcErrorData::new(ApplicationErrorCode::NotFound, false))
    }

    fn settle(&self, transaction_id: &str, outcome: CaptureOutcome) {
        self.settled
            .lock()
            .unwrap()
            .push((transaction_id.to_owned(), outcome));
    }
}

fn http_params(url: &str) -> OfflineCreateParams {
    OfflineCreateParams {
        source: OfflineSourceDto {
            kind: OfflineSourceKind::Http,
            url: Some(url.to_owned()),
            torrent_base64: None,
            audio_url: None,
        },
        name: None,
        request: None,
        capture_id: None,
    }
}

struct Fixture {
    service: Arc<OfflineService>,
    daemon: Arc<ScriptedDaemon>,
    events: AgentEventHub,
    state: Arc<Mutex<AgentState>>,
    mock: Arc<Mock>,
    cancel: CancellationToken,
    dir: std::path::PathBuf,
    save_dir: std::path::PathBuf,
}

impl Fixture {
    async fn start(logged_in: bool) -> Self {
        let fixture = Self::new(logged_in).await;
        tokio::spawn(fixture.service.clone().run(fixture.cancel.clone()));
        fixture
    }

    async fn new(logged_in: bool) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let mock = Arc::new(Mock {
            calls: AtomicUsize::new(0),
            url_queries: std::sync::Mutex::new(Vec::new()),
            next_issuance: Mutex::new(None),
            delivery: std::sync::Mutex::new(Delivery::Normal),
            gone: AtomicBool::new(false),
            track_pair: AtomicBool::new(false),
            created: std::sync::Mutex::new(Vec::new()),
            create_reply: std::sync::Mutex::new(CreateReply::Accepted),
        });
        let router = Router::new()
            .route("/api/v1/offline/quota", get(quota))
            .route("/api/v1/offline/tasks", get(list).post(create_task))
            .route("/api/v1/offline/tasks/redirect-target", post(create_task))
            .route(
                "/api/v1/offline/tasks/{id}",
                get(task).delete(|| async { StatusCode::NO_CONTENT }),
            )
            .route("/api/v1/offline/tasks/{id}/url", get(file_url))
            .with_state(mock.clone());
        tokio::spawn(async move {
            if let Err(error) = axum::serve(listener, router).await {
                tracing::debug!(%error, "mock cloud stopped");
            }
        });
        let dir = std::env::temp_dir().join(format!(
            "fluxdown_offline_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let save_dir = dir.join("downloads");
        let store = Arc::new(StateStore::open(dir.join("agent")).await.unwrap());
        let initial = AgentState {
            device_id: "device-1".to_owned(),
            credentials: logged_in.then(|| CloudCredentials {
                access_token: "access".to_owned(),
                refresh_token: "refresh".to_owned(),
                expires_at_unix: i64::MAX,
                session: None,
                issuer: String::new(),
            }),
            ..AgentState::default()
        };
        store.save(&initial).await.unwrap();
        let state = Arc::new(Mutex::new(initial));
        let events = AgentEventHub::new(AgentSnapshot::default());
        let cloud = CloudApi::new(
            CloudClient::new(format!("http://{address}"), state.clone(), store.clone())
                .unwrap()
                .with_events(events.clone()),
        );
        let daemon = Arc::new(ScriptedDaemon::default());
        let service = Arc::new(OfflineService::new(
            cloud,
            daemon.clone(),
            events.clone(),
            state.clone(),
            store,
        ));
        let cancel = CancellationToken::new();
        Self {
            service,
            daemon,
            events,
            state,
            mock,
            cancel,
            dir,
            save_dir,
        }
    }

    fn fetch_all(&self) -> OfflineFetchParams {
        OfflineFetchParams {
            task_id: TASK_ID.to_owned(),
            files: Vec::new(),
            save_dir: Some(self.save_dir.to_string_lossy().into_owned()),
        }
    }

    fn fail(&self, local_id: &str, message: &str) {
        self.daemon
            .failure_messages
            .lock()
            .unwrap()
            .insert(local_id.to_owned(), message.to_owned());
        self.progress(local_id, 4, message);
    }

    fn restart(&self, local_id: &str) {
        self.progress(local_id, 0, "");
    }

    fn reconnect_failed(&self, id: &str, message: &str, revision: i64) {
        self.events.replace_daemon_snapshot(DaemonSnapshot {
            tasks: vec![
                serde_json::from_value(json!({
                    "taskId": id,
                    "url": "https://dl.example.com/c/1?auth_key=sig1",
                    "fileName": "b.bin",
                    "saveDir": self.save_dir,
                    "status": 4,
                    "errorMessage": message,
                    "offlineFailureRevision": revision,
                    "downloadedBytes": 0,
                    "totalBytes": 100,
                    "createdAt": ""
                }))
                .unwrap(),
            ],
            ..DaemonSnapshot::default()
        });
    }

    fn progress(&self, local_id: &str, status: i32, message: &str) {
        self.events
            .apply_daemon_event(DaemonEvent::Engine(WsServerMsg::TaskProgress {
                task_id: local_id.to_owned(),
                status,
                downloaded_bytes: 10,
                total_bytes: 100,
                speed: 0,
                upload_speed: 0,
                file_name: String::new(),
                save_dir: String::new(),
                url: String::new(),
                error_message: message.to_owned(),
                uploaded_bytes: 0,
                seeding_status: 0,
                seeding_message: String::new(),
                seeding_time_secs: 0,
            }));
    }

    async fn fetch_one(&self) -> String {
        self.service
            .fetch(OfflineFetchParams {
                files: vec![1],
                ..self.fetch_all()
            })
            .await
            .unwrap()
            .task_ids
            .pop()
            .unwrap()
    }

    fn install_legacy_task(&self, task_id: &str) {
        let task: TaskDto = serde_json::from_value(json!({
            "taskId": task_id,
            "url": "https://dl.example.com/c/1?auth_key=sig1",
            "fileName": "b.bin",
            "saveDir": self.save_dir,
            "status": 4,
            "errorMessage": "HTTP 403",
            "downloadedBytes": 0,
            "totalBytes": 100,
            "createdAt": ""
        }))
        .unwrap();
        self.daemon.legacy.store(true, Ordering::SeqCst);
        self.events.replace_daemon_snapshot(DaemonSnapshot {
            tasks: vec![task],
            ..DaemonSnapshot::default()
        });
    }

    async fn wait_for(&self, method: &str, count: usize) -> Vec<Value> {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                let calls = self.daemon.calls_of(method).await;
                if calls.len() >= count {
                    return calls;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap()
    }

    async fn wait_for_domain(&self, local_id: &str, domain: &str) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.state.lock().await.offline_bindings[local_id]
                .domain_id
                .as_deref()
                != Some(domain)
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.cancel.cancel();
        if let Err(error) = std::fs::remove_dir_all(&self.dir) {
            tracing::debug!(%error, "removing offline test dir failed");
        }
    }
}

#[tokio::test]
async fn signed_out_reads_skip_the_cloud_and_writes_need_a_session() {
    let fixture = Fixture::start(false).await;
    let quota = fixture.service.quota().await.unwrap();
    assert!(!quota.signed_in);
    let page = fixture
        .service
        .list(OfflineListParams::default())
        .await
        .unwrap();
    assert!(!page.signed_in && page.items.is_empty());
    let error = fixture
        .service
        .fetch(fixture.fetch_all())
        .await
        .unwrap_err();
    assert_eq!(error.code, ApplicationErrorCode::Unauthorized);
    assert_eq!(fixture.mock.calls.load(Ordering::SeqCst), 0);
    assert!(fixture.daemon.calls.lock().await.is_empty());
}

#[tokio::test]
async fn quota_clamps_corrupt_numbers() {
    let fixture = Fixture::start(true).await;
    let quota = fixture.service.quota().await.unwrap();
    assert!(quota.signed_in && quota.enabled);
    assert_eq!(quota.used_bytes, 0);
    assert_eq!(quota.max_concurrent, 2);
}

#[tokio::test]
async fn fetching_several_files_builds_one_local_group_and_binds_members() {
    let fixture = Fixture::start(true).await;
    let result = fixture.service.fetch(fixture.fetch_all()).await.unwrap();
    assert_eq!(
        result.task_ids,
        ["G1-0", "G1-1"],
        "the unfinished file is skipped"
    );
    assert_eq!(result.failed, 0);
    assert!(
        fixture
            .daemon
            .calls_of(method::DAEMON_TASK_CREATE)
            .await
            .is_empty()
    );

    let groups = fixture.daemon.calls_of(method::DAEMON_GROUP_CREATE).await;
    assert_eq!(groups.len(), 1);
    let group = &groups[0];
    assert_eq!(group["saveDir"], json!(fixture.save_dir.to_str().unwrap()));
    assert_eq!(group["groupName"], json!("Pack"));
    let items = group["items"].as_array().unwrap();
    // 没有共同顶层目录：整体包进任务名目录，成员保留原层级；`..` 段被丢弃。
    let placed: Vec<(&str, &str)> = items
        .iter()
        .map(|item| {
            (
                item["relPath"].as_str().unwrap(),
                item["fileName"].as_str().unwrap(),
            )
        })
        .collect();
    assert_eq!(
        placed,
        [("Pack/etc", "evil.bin"), ("Pack/Pack/sub", "b.bin")]
    );
    for item in items {
        assert_eq!(item["extraHeaders"]["X-Fd-Key"], json!("k1"));
        assert!(
            item["url"]
                .as_str()
                .unwrap()
                .starts_with("https://dl.example.com/c/")
        );
        assert!(item.get("resolverItem").is_none_or(|id| id == ""), "{item}");
    }

    let bindings = fixture.state.lock().await.offline_bindings.clone();
    assert_eq!(bindings.len(), 2);
    assert!(bindings.values().all(|binding| binding.task_id == TASK_ID));
    assert_eq!(bindings["G1-1"].file_idx, 1);

    // 再取一次：已取回的文件不重复建任务。
    let again = fixture.service.fetch(fixture.fetch_all()).await.unwrap();
    assert_eq!(again.existing, 2);
    assert!(again.task_ids.is_empty());
    assert_eq!(
        fixture
            .daemon
            .calls_of(method::DAEMON_GROUP_CREATE)
            .await
            .len(),
        1
    );

    // 列表与详情带出本机对应关系，但不回传任何签名地址。
    let page = fixture
        .service
        .list(OfflineListParams::default())
        .await
        .unwrap();
    assert_eq!(page.items[0].fetched_files, 2);
    let detail = fixture.service.get(TASK_ID).await.unwrap();
    assert!(detail.files[0].local_task_id.is_some());
    let wire = serde_json::to_string(&detail).unwrap();
    assert!(
        !wire.contains("auth_key") && !wire.contains("X-Fd-Key"),
        "{wire}"
    );
}

#[tokio::test]
async fn group_members_the_host_failed_to_create_count_as_failed_and_are_retried() {
    let fixture = Fixture::start(true).await;
    fixture
        .daemon
        .drop_first_member
        .store(true, Ordering::SeqCst);
    let result = fixture.service.fetch(fixture.fetch_all()).await.unwrap();
    assert_eq!(result.task_ids, ["G1-1"]);
    assert_eq!(result.failed, 1);
    assert_eq!(fixture.state.lock().await.offline_bindings.len(), 1);

    // 只补没建成的那一个：单个文件建普通任务，落在同一个任务目录里。
    fixture
        .daemon
        .drop_first_member
        .store(false, Ordering::SeqCst);
    let again = fixture.service.fetch(fixture.fetch_all()).await.unwrap();
    assert_eq!(again.existing, 1);
    let creates = fixture.daemon.calls_of(method::DAEMON_TASK_CREATE).await;
    assert_eq!(creates.len(), 1);
    let request = &creates[0]["request"];
    assert_eq!(creates[0]["unattended"], json!(true));
    assert_eq!(request["fileName"], json!("evil.bin"));
    assert_eq!(request["headers"]["X-Fd-Key"], json!("k1"));
    let save_dir = std::path::PathBuf::from(request["saveDir"].as_str().unwrap());
    assert_eq!(save_dir, fixture.save_dir.join("Pack").join("etc"));
    assert!(save_dir.is_dir(), "the target directory is created");
    assert_eq!(again.task_ids, ["L2"]);
    assert_eq!(fixture.state.lock().await.offline_bindings.len(), 2);
}

#[tokio::test]
async fn tampered_delivery_responses_never_reach_the_daemon() {
    for delivery in [Delivery::HostileHeader, Delivery::HostileUrl] {
        let fixture = Fixture::start(true).await;
        *fixture.mock.delivery.lock().unwrap() = delivery;
        let error = fixture
            .service
            .fetch(fixture.fetch_all())
            .await
            .unwrap_err();
        assert_eq!(error.reason, Some(ErrorReason::OfflineDeliveryUnavailable));
        assert!(fixture.daemon.calls.lock().await.is_empty());
        assert!(fixture.state.lock().await.offline_bindings.is_empty());
    }
}

#[tokio::test]
async fn unknown_task_ids_are_rejected_before_any_request() {
    let fixture = Fixture::start(true).await;
    let error = fixture.service.get("../quota").await.unwrap_err();
    assert_eq!(error.code, ApplicationErrorCode::InvalidArgument);
    let error = fixture
        .service
        .get("7c1f0000-0000-4000-8000-000000000000")
        .await
        .unwrap_err();
    assert_eq!(error.code, ApplicationErrorCode::NotFound);
    assert_eq!(fixture.mock.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn failed_fetches_renew_the_address_and_resume() {
    let fixture = Fixture::start(true).await;
    let result = fixture
        .service
        .fetch(OfflineFetchParams {
            files: vec![1],
            ..fixture.fetch_all()
        })
        .await
        .unwrap();
    let local_id = result.task_ids[0].clone();

    // 地址过期：同域换发，不排除交付域名。
    fixture.fail(
        &local_id,
        "HTTP status client error (403 Forbidden) for url (https://dl.example.com/c/1)",
    );
    let changes = fixture.wait_for(method::DAEMON_TASK_RENEW_OFFLINE, 1).await;
    assert_eq!(changes[0]["taskId"], json!(local_id));
    assert!(
        changes[0]["primary"]["url"]
            .as_str()
            .unwrap()
            .ends_with("auth_key=sig2")
    );
    assert_eq!(changes[0]["primary"]["headers"]["X-Fd-Key"], "k1");
    assert!(!fixture.mock.url_queries.lock().unwrap()[1].contains_key("exclude"));
    fixture.wait_for_domain(&local_id, "d2").await;

    // Reconnect sees the restarted task without an incremental running update.
    // Its next delivery failure should exclude the previously used domain (d2).
    fixture.events.replace_daemon_snapshot(DaemonSnapshot {
        tasks: vec![
            serde_json::from_value(json!({
                "taskId": local_id,
                "url": "https://dl.example.com/c/1?auth_key=sig2",
                "fileName": "b.bin",
                "saveDir": fixture.save_dir,
                "status": 0,
                "downloadedBytes": 0,
                "totalBytes": 100,
                "createdAt": ""
            }))
            .unwrap(),
        ],
        ..DaemonSnapshot::default()
    });
    fixture.fail(&local_id, "error sending request [net:timeout]");
    fixture.wait_for(method::DAEMON_TASK_RENEW_OFFLINE, 2).await;
    assert_eq!(
        fixture.mock.url_queries.lock().unwrap()[2]
            .get("exclude")
            .map(String::as_str),
        Some("d2")
    );

    // 本地错误（磁盘满）不续签。
    fixture.restart(&local_id);
    fixture.fail(&local_id, "No space left on device (os error 28)");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        fixture
            .daemon
            .calls_of(method::DAEMON_TASK_RENEW_OFFLINE)
            .await
            .len(),
        2
    );

    // 云端任务已删除：不再续签并解绑。
    fixture.mock.gone.store(true, Ordering::SeqCst);
    fixture.restart(&local_id);
    fixture.fail(&local_id, "HTTP 403");
    tokio::time::timeout(Duration::from_secs(5), async {
        while !fixture.state.lock().await.offline_bindings.is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        fixture
            .daemon
            .calls_of(method::DAEMON_TASK_RENEW_OFFLINE)
            .await
            .len(),
        2
    );
}

#[tokio::test]
async fn offline_pair_renewal_issues_only_the_outstanding_audio_address() {
    let fixture = Fixture::start(true).await;
    fixture.mock.track_pair.store(true, Ordering::SeqCst);
    let id = fixture
        .service
        .fetch(fixture.fetch_all())
        .await
        .unwrap()
        .task_ids
        .remove(0);
    let initial = fixture.state.lock().await.offline_bindings[&id].clone();
    assert_eq!(fixture.mock.url_queries.lock().unwrap().len(), 2);
    fixture
        .daemon
        .audio_only_renewal
        .store(true, Ordering::SeqCst);
    *fixture.mock.delivery.lock().unwrap() = Delivery::SplitKeys;

    fixture
        .service
        .renew(&id, &fixture.cancel, &renew::Job::new(None))
        .await;
    let renewed = fixture.state.lock().await.offline_bindings[&id].clone();
    fixture.daemon.failure_messages.lock().unwrap().insert(
        id.clone(),
        "HTTP status 503 Service Unavailable: retained direct-track checkpoint".into(),
    );
    assert_eq!(renewed.domain_id, initial.domain_id);
    assert_ne!(renewed.audio_domain_id, initial.audio_domain_id);
    fixture
        .service
        .renew(&id, &fixture.cancel, &renew::Job::new(None))
        .await;

    let changes = fixture
        .daemon
        .calls_of(method::DAEMON_TASK_RENEW_OFFLINE)
        .await;
    assert_eq!(changes.len(), 2);
    assert!(changes.iter().all(|change| change.get("primary").is_none()));
    assert_eq!(changes[0]["audio"]["headers"]["X-Fd-Key"], "k1");
    let queries = fixture.mock.url_queries.lock().unwrap();
    assert_eq!(
        queries.len(),
        4,
        "the completed video must not get reissued"
    );
    assert!(queries[2..].iter().all(|query| query["file"] == "1"));
    assert!(!queries[2].contains_key("exclude"));
    assert_eq!(queries[3].get("exclude"), renewed.audio_domain_id.as_ref());
}

#[tokio::test]
async fn offline_pair_renewal_reissues_for_the_current_target() {
    for audio_only in [false, true] {
        let fixture = Fixture::start(true).await;
        fixture.mock.track_pair.store(true, Ordering::SeqCst);
        let id = fixture
            .service
            .fetch(fixture.fetch_all())
            .await
            .unwrap()
            .task_ids
            .remove(0);
        fixture
            .daemon
            .audio_only_renewal
            .store(audio_only, Ordering::SeqCst);

        let (started, uploading) = oneshot::channel();
        let (release, blocked) = oneshot::channel();
        *fixture.mock.next_issuance.lock().await = Some((started, blocked));
        let job = renew::Job::new(None);
        let renewal = fixture.service.renew(&id, &fixture.cancel, &job);
        tokio::pin!(renewal);
        tokio::select! {
            () = async { uploading.await.unwrap() } => {}
            _ = &mut renewal => panic!("renewal completed before issuance was released"),
        }
        fixture
            .daemon
            .audio_only_renewal
            .store(!audio_only, Ordering::SeqCst);
        release.send(()).unwrap();
        assert!(renewal.await.is_some());

        let changes = fixture
            .daemon
            .calls_of(method::DAEMON_TASK_RENEW_OFFLINE)
            .await;
        assert_eq!(
            changes.len(),
            1,
            "the obsolete issuance must not reach the daemon"
        );
        assert_eq!(changes[0].get("primary").is_some(), audio_only);
        let queries = fixture.mock.url_queries.lock().unwrap();
        assert_eq!(
            queries.len(),
            5,
            "two initial addresses and three renewed addresses"
        );
        let audio = changes[0]["audio"]["url"].as_str().unwrap();
        assert!(audio.ends_with("sig5") || (audio_only && audio.ends_with("sig4")));
    }
}

#[tokio::test]
async fn offline_renewal_requires_ownership_checks_even_for_checkpoint_free_legacy_tasks() {
    for (pair, delivery, partial) in [
        (true, Delivery::Headerless, false),
        (false, Delivery::Normal, false),
        (false, Delivery::Headerless, false),
        (false, Delivery::Headerless, true),
    ] {
        let fixture = Fixture::start(true).await;
        *fixture.mock.delivery.lock().unwrap() = delivery;
        fixture.mock.track_pair.store(pair, Ordering::SeqCst);
        let id = if pair {
            fixture
                .service
                .fetch(fixture.fetch_all())
                .await
                .unwrap()
                .task_ids
                .remove(0)
        } else {
            fixture.fetch_one().await
        };
        fixture.install_legacy_task(&id);
        let partial_path = fixture.save_dir.join("b.bin.fdownloading");
        if partial {
            std::fs::create_dir_all(&fixture.save_dir).unwrap();
            std::fs::write(&partial_path, b"uncommitted bytes").unwrap();
        }

        assert_eq!(
            fixture
                .service
                .renew(&id, &fixture.cancel, &renew::Job::new(None))
                .await,
            None
        );
        assert_eq!(
            fixture
                .events
                .inspect(|snapshot| { snapshot.daemon.task(&id).unwrap().error_message.clone() }),
            super::RENEWAL_REQUIRES_UPGRADE
        );
        assert!(
            fixture
                .daemon
                .calls_of(method::DAEMON_TASK_CHANGE_URL)
                .await
                .is_empty()
        );
        assert!(
            fixture
                .daemon
                .calls_of(method::DAEMON_TASK_RESUME)
                .await
                .is_empty()
        );
        assert_eq!(
            fixture.mock.url_queries.lock().unwrap().len(),
            if pair { 2 } else { 1 },
            "no new signed URL without proof of ownership"
        );
        if partial {
            assert_eq!(std::fs::read(partial_path).unwrap(), b"uncommitted bytes");
        }
    }
}

#[tokio::test]
async fn offline_renewal_only_treats_method_not_found_as_missing_support() {
    let modern_method = method::DAEMON_TASK_RENEW_OFFLINE;
    let legacy = DaemonClient::answering(|_| {
        Err(RpcErrorObject {
            code: METHOD_NOT_FOUND_CODE,
            message: "method not found".into(),
            data: None,
        })
    });
    assert!(
        legacy
            .call_optional(modern_method, json!({}))
            .await
            .unwrap()
            .is_none()
    );
    let unsupported = DaemonClient::answering(|_| {
        Err(RpcErrorObject::application(
            "operation unavailable",
            RpcErrorData::new(ApplicationErrorCode::Unsupported, false),
        ))
    });
    assert_eq!(
        unsupported
            .call_optional(modern_method, json!({}))
            .await
            .unwrap_err()
            .code,
        ApplicationErrorCode::Unsupported
    );
}

fn publication_busy() -> RpcErrorData {
    RpcErrorData::new(ApplicationErrorCode::Conflict, true)
        .with_reason(ErrorReason::OfflinePublicationBusy)
}

#[tokio::test]
async fn offline_renewal_retries_precommit_contention_without_a_new_failure_event() {
    for reason in [
        ErrorReason::OfflinePublicationBusy,
        ErrorReason::OfflineTaskBusy,
    ] {
        let fixture = Fixture::start(true).await;
        let local_id = fixture.fetch_one().await;
        let reply = fixture.daemon.script_renewal_error().await;
        let renew_method = method::DAEMON_TASK_RENEW_OFFLINE;
        fixture.fail(&local_id, "HTTP 403");
        fixture.wait_for(renew_method, 1).await;
        reply
            .send(RpcErrorData::new(ApplicationErrorCode::Conflict, true).with_reason(reason))
            .unwrap();

        let calls = fixture.wait_for(renew_method, 2).await;
        assert_eq!(calls[0], calls[1], "retry must reuse the signed issuance");
        assert_eq!(fixture.mock.url_queries.lock().unwrap().len(), 2);
        fixture.wait_for_domain(&local_id, "d2").await;
    }
}

#[tokio::test]
async fn offline_renewal_publication_backoff_does_not_delay_another_task() {
    let fixture = Fixture::start(true).await;
    let [busy, other]: [String; 2] = fixture
        .service
        .fetch(fixture.fetch_all())
        .await
        .unwrap()
        .task_ids
        .try_into()
        .unwrap();
    let renew_method = method::DAEMON_TASK_RENEW_OFFLINE;
    *fixture.daemon.busy_renewal_task.lock().unwrap() = Some(busy.clone());
    fixture.fail(&busy, "HTTP 403");
    let first = fixture.wait_for(renew_method, 1).await.remove(0);

    fixture.fail(&busy, "HTTP 403"); // Duplicate indication of the original failure.
    fixture.fail(&other, "HTTP 403");
    fixture.wait_for_domain(&other, "d4").await;

    // The first task cannot succeed until the second renewal has committed.
    *fixture.daemon.busy_renewal_task.lock().unwrap() = None;
    fixture.wait_for_domain(&busy, "d3").await;
    for change in fixture.daemon.calls_of(renew_method).await {
        if change["taskId"] == busy.as_str() {
            assert_eq!(
                change, first,
                "busy retries must reuse the original issuance"
            );
        }
    }
    assert_eq!(fixture.mock.url_queries.lock().unwrap().len(), 4);
}

async fn advance_renewal_clock(duration: Duration) {
    // Only jump while there are no cloud requests in flight, to keep HTTP timeouts on real time.
    tokio::time::pause();
    tokio::time::advance(duration).await;
    tokio::time::resume();
}

#[tokio::test]
async fn offline_renewal_refresh_is_charged_to_the_rolling_budget() {
    let fixture = Fixture::start(true).await;
    let local_id = fixture.fetch_one().await;
    let renew_method = method::DAEMON_TASK_RENEW_OFFLINE;
    let renew = || async {
        fixture
            .service
            .renew(&local_id, &fixture.cancel, &renew::Job::new(None))
            .await
    };
    for _ in 0..4 {
        renew().await;
    }
    advance_renewal_clock(Duration::from_secs(5 * 60)).await;

    let fifth = fixture.daemon.script_renewal_error().await;
    let worker = tokio::spawn({
        let service = fixture.service.clone();
        let local_id = local_id.clone();
        let cancel = fixture.cancel.clone();
        async move {
            service
                .renew(&local_id, &cancel, &renew::Job::new(None))
                .await
        }
    });
    fixture.wait_for(renew_method, 5).await;
    let sixth = fixture.daemon.script_renewal_error().await;
    advance_renewal_clock(Duration::from_secs(11 * 60)).await;
    fifth.send(publication_busy()).unwrap();

    let calls = fixture.wait_for(renew_method, 6).await;
    assert_ne!(calls[4]["primary"]["url"], calls[5]["primary"]["url"]);
    let retry = fixture.daemon.script_renewal_error().await;
    sixth.send(publication_busy()).unwrap();
    let calls = fixture.wait_for(renew_method, 7).await;
    assert_eq!(calls[5], calls[6], "same-URL retry is free even at the cap");

    advance_renewal_clock(Duration::from_secs(11 * 60)).await;
    retry.send(publication_busy()).unwrap();
    tokio::time::timeout(Duration::from_secs(5), worker)
        .await
        .unwrap()
        .unwrap();
    // One URL for the initial fetch, six renewals, and no issuance or replay on rejection.
    assert_eq!(fixture.mock.url_queries.lock().unwrap().len(), 7);
    assert_eq!(fixture.daemon.calls_of(renew_method).await.len(), 7);

    // Only the older renewals have aged out; a new failure can now issue a fresh URL.
    advance_renewal_clock(Duration::from_secs(4 * 60)).await;
    renew().await;
    assert_eq!(fixture.mock.url_queries.lock().unwrap().len(), 8);
    let calls = fixture.daemon.calls_of(renew_method).await;
    assert_eq!(calls.len(), 8);
    assert_ne!(calls[6]["primary"]["url"], calls[7]["primary"]["url"]);
}

#[tokio::test]
async fn offline_renewal_does_not_resend_after_a_lost_reply() {
    let fixture = Fixture::start(true).await;
    let local_id = fixture.fetch_one().await;
    fixture
        .daemon
        .script_renewal_error()
        .await
        .send(
            RpcErrorData::new(ApplicationErrorCode::Unavailable, true)
                .with_reason(ErrorReason::RpcReplyLost),
        )
        .unwrap();
    fixture
        .service
        .renew(&local_id, &fixture.cancel, &renew::Job::new(None))
        .await;

    let calls = fixture
        .daemon
        .calls_of(method::DAEMON_TASK_RENEW_OFFLINE)
        .await;
    assert_eq!(calls.len(), 1);
    assert!(
        fixture
            .daemon
            .calls_of(method::DAEMON_TASK_CHANGE_URL)
            .await
            .is_empty()
    );
    assert!(
        fixture
            .daemon
            .calls_of(method::DAEMON_TASK_RESUME)
            .await
            .is_empty()
    );
    assert_eq!(
        fixture.state.lock().await.offline_bindings[&local_id]
            .domain_id
            .as_deref(),
        Some("d1"),
    );
}

#[tokio::test]
async fn offline_renewal_retries_a_lost_lookup_for_the_same_failure_on_reconnect() {
    let fixture = Fixture::start(true).await;
    let id = fixture.fetch_one().await;
    let (reply, receive) = oneshot::channel();
    *fixture.daemon.next_target_error.lock().await = Some(receive);
    let target = method::DAEMON_TASK_OFFLINE_RENEWAL_TARGET;
    fixture.fail(&id, "HTTP 403");
    fixture.wait_for(target, 1).await;
    reply
        .send(
            RpcErrorData::new(ApplicationErrorCode::Unavailable, true)
                .with_reason(ErrorReason::RpcReplyLost),
        )
        .unwrap();
    fixture.reconnect_failed(&id, "HTTP 403", 1);
    let calls = fixture.wait_for(method::DAEMON_TASK_RENEW_OFFLINE, 1).await;
    assert_eq!(calls[0]["expectedFailureRevision"], 1);
    assert_eq!(fixture.daemon.calls_of(target).await.len(), 2);
    assert_eq!(fixture.mock.url_queries.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn offline_renewal_retries_a_mutation_rejected_before_dispatch_on_reconnect() {
    let fixture = Fixture::start(true).await;
    let id = fixture.fetch_one().await;
    let (rejected, rejection) = oneshot::channel();
    *fixture.daemon.next_renewal_not_dispatched.lock().await = Some(rejected);
    fixture.fail(&id, "HTTP 403");
    tokio::time::timeout(Duration::from_secs(5), rejection)
        .await
        .expect("issued URL reached the disconnected client")
        .unwrap();
    let renew = method::DAEMON_TASK_RENEW_OFFLINE;
    assert!(fixture.daemon.calls_of(renew).await.is_empty());
    assert_eq!(fixture.mock.url_queries.lock().unwrap().len(), 2);

    fixture.reconnect_failed(&id, "HTTP 403", 1);
    let calls = fixture.wait_for(renew, 1).await;
    assert_eq!(calls[0]["expectedFailureRevision"], 1);
    assert_eq!(fixture.mock.url_queries.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn offline_renewal_uses_the_lookup_failure_instead_of_delayed_progress() {
    let fixture = Fixture::start(true).await;
    let id = fixture.fetch_one().await;
    fixture.daemon.failure_revision.store(2, Ordering::SeqCst);
    fixture
        .daemon
        .failure_messages
        .lock()
        .unwrap()
        .insert(id.clone(), "HTTP 503".into());
    fixture.progress(&id, 4, "HTTP 403");
    let calls = fixture.wait_for(method::DAEMON_TASK_RENEW_OFFLINE, 1).await;
    assert_eq!(calls[0]["expectedFailureRevision"], 2);
    let queries = fixture.mock.url_queries.lock().unwrap();
    assert_eq!(queries[1].get("exclude").map(String::as_str), Some("d1"));
}

#[tokio::test]
async fn offline_renewal_observer_recovers_already_projected_failure_once() {
    let fixture = Fixture::new(true).await;
    let [id, other]: [String; 2] = fixture
        .service
        .fetch(fixture.fetch_all())
        .await
        .unwrap()
        .task_ids
        .try_into()
        .unwrap();
    fixture.daemon.failure_revision.store(2, Ordering::SeqCst);
    fixture.reconnect_failed(&id, "HTTP 403", 2);

    let observer = tokio::spawn(fixture.service.clone().run(fixture.cancel.clone()));
    let method = method::DAEMON_TASK_RENEW_OFFLINE;
    let calls = fixture.wait_for(method, 1).await;
    assert_eq!(calls[0]["taskId"], id);
    assert_eq!(calls[0]["expectedFailureRevision"], 2);
    fixture.wait_for_domain(&id, "d3").await;

    fixture.reconnect_failed(&id, "HTTP 403", 2);
    fixture.progress(&id, 4, "HTTP 403");
    // A different task's renewal shows the observer processed the queued notifications.
    fixture.fail(&other, "HTTP 403");
    let calls = fixture.wait_for(method, 2).await;
    assert_eq!(calls[1]["taskId"], other);
    fixture.wait_for_domain(&other, "d4").await;

    fixture.cancel.cancel();
    tokio::time::timeout(Duration::from_secs(5), observer)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(fixture.daemon.calls_of(method).await.len(), 2);
}

#[tokio::test]
async fn offline_renewal_reconciles_a_failure_missed_after_successful_restart() {
    let fixture = Fixture::start(true).await;
    let id = fixture.fetch_one().await;
    fixture.fail(&id, "HTTP 403");
    fixture.wait_for_domain(&id, "d2").await;
    fixture.progress(&id, 1, "");

    // No failure frame was delivered while disconnected. The reconnect
    // snapshot is the only evidence that the new attempt failed.
    fixture.daemon.failure_revision.store(2, Ordering::SeqCst);
    fixture.reconnect_failed(&id, "HTTP 403", 2);
    fixture.wait_for_domain(&id, "d3").await;
    let calls = fixture
        .daemon
        .calls_of(method::DAEMON_TASK_RENEW_OFFLINE)
        .await;
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0]["expectedFailureRevision"], 1);
    assert_eq!(calls[1]["expectedFailureRevision"], 2);
}

#[tokio::test]
async fn offline_renewal_does_not_replace_a_manually_changed_source() {
    let fixture = Fixture::start(true).await;
    let [id, other]: [String; 2] = fixture
        .service
        .fetch(fixture.fetch_all())
        .await
        .unwrap()
        .task_ids
        .try_into()
        .unwrap();
    fixture.fail(&id, "HTTP 403");
    fixture.wait_for_domain(&id, "d3").await;
    fixture.progress(&id, 2, "");

    // The binding survives a manual URL change, but the daemon has revoked
    // ownership. NotFound is not a missing method or permission to changeUrl.
    let (reply, receive) = oneshot::channel();
    *fixture.daemon.next_target_error.lock().await = Some(receive);
    reply
        .send(RpcErrorData::new(ApplicationErrorCode::NotFound, false))
        .unwrap();
    fixture.fail(&id, "HTTP 403");
    fixture
        .wait_for(method::DAEMON_TASK_OFFLINE_RENEWAL_TARGET, 2)
        .await;

    // A subsequent successful renewal is a barrier for the serialized slot.
    fixture.fail(&other, "HTTP 403");
    fixture.wait_for_domain(&other, "d4").await;
    let calls = fixture
        .daemon
        .calls_of(method::DAEMON_TASK_RENEW_OFFLINE)
        .await;
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1]["taskId"], other);
    assert!(
        fixture
            .daemon
            .calls_of(method::DAEMON_TASK_CHANGE_URL)
            .await
            .is_empty()
    );
    assert_eq!(
        fixture.state.lock().await.offline_bindings[&id]
            .domain_id
            .as_deref(),
        Some("d3")
    );
}

#[tokio::test]
async fn offline_renewal_reconnects_to_a_new_failed_revision_after_lost_reply() {
    let fixture = Fixture::start(true).await;
    let id = fixture.fetch_one().await;
    let reply = fixture.daemon.script_renewal_error().await;
    fixture.fail(&id, "HTTP 403");
    let initial = fixture.wait_for(method::DAEMON_TASK_RENEW_OFFLINE, 1).await;
    assert_eq!(initial[0]["expectedFailureRevision"], 1);
    reply
        .send(
            RpcErrorData::new(ApplicationErrorCode::Unavailable, true)
                .with_reason(ErrorReason::RpcReplyLost),
        )
        .unwrap();

    fixture.daemon.failure_revision.store(2, Ordering::SeqCst);
    // The primary URL does not need to change (e.g. an audio-only renewal).
    fixture.reconnect_failed(&id, "HTTP 403", 2);
    let calls = fixture.wait_for(method::DAEMON_TASK_RENEW_OFFLINE, 2).await;
    assert_eq!(calls[1]["expectedFailureRevision"], 2);
    assert_ne!(calls[0]["primary"]["url"], calls[1]["primary"]["url"]);
}

#[tokio::test]
async fn offline_renewal_excludes_the_installed_track_domain_after_a_lost_reply() {
    const DELIVERY_ERROR: &str = "HTTP status 503 Service Unavailable";
    for (audio_only, failed_audio) in [(false, false), (true, true), (false, true)] {
        let fixture = Fixture::start(true).await;
        fixture.mock.track_pair.store(true, Ordering::SeqCst);
        let id = fixture
            .service
            .fetch(fixture.fetch_all())
            .await
            .unwrap()
            .task_ids
            .remove(0);
        let initial_binding = fixture.state.lock().await.offline_bindings[&id].clone();
        let renew = method::DAEMON_TASK_RENEW_OFFLINE;
        let reply = fixture.daemon.script_renewal_error().await;
        fixture.fail(&id, "HTTP 403");
        let initial = fixture.wait_for(renew, 1).await;
        let installed = &initial[0];
        assert_eq!(installed["expectedFailureRevision"], 1);
        let track = if failed_audio { "audio" } else { "primary" };
        let active_domain = installed[track]["domain"]["id"].as_str().unwrap();
        // Commit both addresses to the daemon before disconnecting. The
        // agent's primary and audio binding may both still be stale.
        fixture
            .daemon
            .installed_sources
            .lock()
            .await
            .insert(id.clone(), installed.clone());
        reply
            .send(
                RpcErrorData::new(ApplicationErrorCode::Unavailable, true)
                    .with_reason(ErrorReason::RpcReplyLost),
            )
            .unwrap();
        assert!(fixture.state.lock().await.offline_bindings[&id] == initial_binding);

        fixture
            .daemon
            .audio_only_renewal
            .store(audio_only, Ordering::SeqCst);
        fixture
            .daemon
            .failed_audio_renewal
            .store(failed_audio, Ordering::SeqCst);
        fixture.daemon.failure_revision.store(2, Ordering::SeqCst);
        fixture
            .daemon
            .failure_messages
            .lock()
            .unwrap()
            .insert(id.clone(), DELIVERY_ERROR.into());
        fixture.reconnect_failed(&id, DELIVERY_ERROR, 2);
        let calls = fixture.wait_for(renew, 2).await;
        assert_eq!(calls[1]["expectedFailureRevision"], 2);
        assert_eq!(calls[1].get("primary").is_none(), audio_only);
        let queries = fixture.mock.url_queries.lock().unwrap();
        let retries = &queries[4..];
        assert_eq!(retries.len(), if audio_only { 1 } else { 2 });
        assert!(
            retries
                .iter()
                .all(|query| { query.get("exclude").map(String::as_str) == Some(active_domain) })
        );
        if audio_only {
            assert_eq!(retries[0]["file"], "1");
        }
    }
}

#[tokio::test]
async fn offline_pair_renewal_excludes_failed_audio_binding_when_both_tracks_are_needed() {
    let fixture = Fixture::start(true).await;
    fixture.mock.track_pair.store(true, Ordering::SeqCst);
    let id = fixture
        .service
        .fetch(fixture.fetch_all())
        .await
        .unwrap()
        .task_ids
        .remove(0);
    let binding = fixture.state.lock().await.offline_bindings[&id].clone();
    let failed_domain = binding.audio_domain_id.as_deref().unwrap();
    assert_ne!(binding.domain_id.as_deref(), Some(failed_domain));
    // On the first failure the daemon knows the track, but only the binding
    // has the initial issuance's domain.
    fixture
        .daemon
        .failed_audio_renewal
        .store(true, Ordering::SeqCst);
    fixture.daemon.failure_revision.store(2, Ordering::SeqCst);
    fixture
        .daemon
        .failure_messages
        .lock()
        .unwrap()
        .insert(id.clone(), "HTTP status 503 Service Unavailable".into());

    assert!(
        fixture
            .service
            .renew(&id, &fixture.cancel, &renew::Job::new(Some(2)))
            .await
            .is_some()
    );
    let changes = fixture
        .daemon
        .calls_of(method::DAEMON_TASK_RENEW_OFFLINE)
        .await;
    let [change] = changes.as_slice() else {
        panic!("expected one renewal");
    };
    assert_eq!(change["expectedFailureRevision"], 2);
    assert!(change["primary"]["url"].is_string());
    assert!(change["audio"]["url"].is_string());
    let queries = fixture.mock.url_queries.lock().unwrap();
    let mut files: Vec<_> = queries[2..]
        .iter()
        .map(|query| {
            assert_eq!(
                query.get("exclude").map(String::as_str),
                Some(failed_domain)
            );
            query["file"].as_str()
        })
        .collect();
    files.sort_unstable();
    assert_eq!(files, ["0", "1"]);
}

#[tokio::test]
async fn offline_renewal_observer_processes_deletion_while_state_writes_are_blocked() {
    let fixture = Fixture::start(true).await;
    let ids = fixture
        .service
        .fetch(fixture.fetch_all())
        .await
        .unwrap()
        .task_ids;
    let [missing, deleted]: [String; 2] = ids.try_into().unwrap();
    let another = "another".to_owned();
    {
        let mut state = fixture.state.lock().await;
        let binding = state.offline_bindings[&deleted].clone();
        state.offline_bindings.insert(another.clone(), binding);
    }
    let write_gate = fixture.service.store.hold_state_write().await;
    fixture.mock.gone.store(true, Ordering::SeqCst);
    fixture.fail(&missing, "HTTP 403");
    tokio::time::timeout(Duration::from_secs(5), async {
        while fixture
            .state
            .lock()
            .await
            .offline_bindings
            .contains_key(&missing)
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    fixture.events.apply_daemon_event(DaemonEvent::TaskDeleted {
        task_id: deleted.clone(),
    });
    fixture.mock.gone.store(false, Ordering::SeqCst);
    fixture.fail(&another, "HTTP 403");
    let renewals = fixture.wait_for(method::DAEMON_TASK_RENEW_OFFLINE, 1).await;
    assert_eq!(renewals[0]["taskId"], another);
    assert!(
        !fixture
            .state
            .lock()
            .await
            .offline_bindings
            .contains_key(&deleted)
    );
    drop(write_gate);
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let saved = fixture.service.store.load().await.unwrap();
            if !saved.offline_bindings.contains_key(&missing)
                && !saved.offline_bindings.contains_key(&deleted)
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn offline_renewal_stops_on_cancellation_or_task_deletion() {
    for cancel in [true, false] {
        let fixture = Fixture::start(true).await;
        let local_id = fixture.fetch_one().await;
        let reply = fixture.daemon.script_renewal_error().await;
        let worker = tokio::spawn({
            let service = fixture.service.clone();
            let local_id = local_id.clone();
            let cancel = fixture.cancel.clone();
            async move {
                service
                    .renew(&local_id, &cancel, &renew::Job::new(None))
                    .await
            }
        });
        fixture.wait_for(method::DAEMON_TASK_RENEW_OFFLINE, 1).await;
        if cancel {
            fixture.cancel.cancel();
        } else {
            fixture.events.apply_daemon_event(DaemonEvent::TaskDeleted {
                task_id: local_id.clone(),
            });
            tokio::time::timeout(Duration::from_secs(5), async {
                while fixture
                    .state
                    .lock()
                    .await
                    .offline_bindings
                    .contains_key(&local_id)
                {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            reply.send(publication_busy()).unwrap();
        }
        tokio::time::timeout(Duration::from_secs(5), worker)
            .await
            .unwrap()
            .unwrap();
        let calls = fixture
            .daemon
            .calls_of(method::DAEMON_TASK_RENEW_OFFLINE)
            .await;
        assert_eq!(calls.len(), 1, "cancel={cancel}");
    }
}

#[tokio::test]
async fn deleting_local_tasks_or_the_cloud_task_drops_bindings() {
    let fixture = Fixture::start(true).await;
    let result = fixture.service.fetch(fixture.fetch_all()).await.unwrap();
    fixture.events.apply_daemon_event(DaemonEvent::TaskDeleted {
        task_id: result.task_ids[0].clone(),
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while fixture.state.lock().await.offline_bindings.len() != 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();

    fixture.service.delete(TASK_ID).await.unwrap();
    assert!(fixture.state.lock().await.offline_bindings.is_empty());
}

#[tokio::test]
async fn captured_requests_reach_the_cloud_merged_with_the_form() {
    let fixture = Fixture::start(true).await;
    let url = "https://dl.example.com/f?token=once";
    let captures = FakeCaptures::with(
        "tx-1",
        json!({
            "url": url,
            "filename": "report.pdf",
            "referrer": "https://example.com/page",
            "cookies": "sid=1",
            "headers": { "Authorization": "Bearer cap", "X-Req": "1", "Range": "bytes=0-" },
            "method": "POST",
            "body": { "kind": "urlencoded", "raw": "a=1" }
        }),
    );
    let mut params = http_params(url);
    params.capture_id = Some("tx-1".to_owned());
    params.request = Some(OfflineHttpRequestDto {
        user_agent: "FormUA".to_owned(),
        headers: [("x-req".to_owned(), "2".to_owned())].into_iter().collect(),
        ..OfflineHttpRequestDto::default()
    });
    let created = fixture.service.create(params, &captures).await.unwrap();
    assert!(created.created);
    assert_eq!(
        captures.settled(),
        [("tx-1".to_owned(), CaptureOutcome::Accepted)]
    );

    let body = fixture.mock.created.lock().unwrap()[0].clone();
    assert_eq!(body["source"], json!({ "kind": "http", "url": url }));
    // 没填任务名：取浏览器定下的文件名。
    assert_eq!(body["name"], "report.pdf");
    assert_eq!(
        body["request"],
        json!({
            "method": "POST",
            "headers": {
                "Authorization": "Bearer cap",
                "Cookie": "sid=1",
                "Referer": "https://example.com/page",
                "User-Agent": "FormUA",
                "x-req": "2"
            },
            "body": { "contentType": "application/x-www-form-urlencoded", "base64": "YT0x" }
        })
    );
    // 捕获自带 Authorization：不查已保存的站点凭据。
    assert!(
        fixture
            .daemon
            .calls_of(method::DAEMON_SITE_AUTH_MATCH)
            .await
            .is_empty()
    );
}

#[tokio::test]
async fn manual_http_tasks_carry_saved_site_auth_and_plain_ones_carry_nothing() {
    let fixture = Fixture::start(true).await;
    let captures = FakeCaptures::default();
    fixture
        .service
        .create(http_params("https://example.com/a.iso"), &captures)
        .await
        .unwrap();
    fixture.daemon.saved_auth.store(true, Ordering::SeqCst);
    fixture
        .service
        .create(http_params("https://example.com/b.iso"), &captures)
        .await
        .unwrap();

    let bodies = fixture.mock.created.lock().unwrap().clone();
    assert!(bodies[0].get("request").is_none(), "{}", bodies[0]);
    assert_eq!(
        bodies[1]["request"],
        json!({ "headers": { "Authorization": "Basic c2F2ZWQ6cHc=" } })
    );
    let lookups = fixture
        .daemon
        .calls_of(method::DAEMON_SITE_AUTH_MATCH)
        .await;
    assert_eq!(lookups[1], json!({ "url": "https://example.com/b.iso" }));
}

#[tokio::test]
async fn captures_are_kept_when_signed_out_and_failed_when_unusable() {
    let pair = json!({
        "url": "https://v.example.com/video.mp4",
        "audioUrl": "https://v.example.com/audio.m4a"
    });
    let signed_out = Fixture::start(false).await;
    let captures = FakeCaptures::with("tx-pair", pair.clone());
    let mut params = http_params("https://v.example.com/video.mp4");
    params.capture_id = Some("tx-pair".to_owned());
    let error = signed_out
        .service
        .create(params.clone(), &captures)
        .await
        .unwrap_err();
    assert_eq!(error.code, ApplicationErrorCode::Unauthorized);
    // 未登录：捕获原样留在确认队列。
    assert!(captures.settled().is_empty());
    assert!(captures.pending.lock().unwrap().contains_key("tx-pair"));

    let fixture = Fixture::start(true).await;
    let created = fixture.service.create(params, &captures).await.unwrap();
    // 视频 + 音频轨成对的捕获：音频轨作为 `audioUrl` 发给云端，由离线节点分别取回两轨。
    assert!(created.created);
    assert_eq!(
        captures.settled(),
        [("tx-pair".to_owned(), CaptureOutcome::Accepted)]
    );
    let body = fixture.mock.created.lock().unwrap()[0].clone();
    assert_eq!(
        body["source"],
        json!({
            "kind": "http",
            "url": "https://v.example.com/video.mp4",
            "audioUrl": "https://v.example.com/audio.m4a"
        })
    );
    // 带音频轨的捕获是浏览器给出的最终分轨地址：不再交插件解析。
    assert!(
        fixture
            .daemon
            .calls_of(method::DAEMON_PLUGIN_RESOLVE_SOURCE)
            .await
            .is_empty()
    );

    let unknown = FakeCaptures::default();
    let mut params = http_params("https://example.com/a");
    params.capture_id = Some("gone".to_owned());
    let error = fixture.service.create(params, &unknown).await.unwrap_err();
    assert_eq!(error.code, ApplicationErrorCode::NotFound);
    assert!(unknown.settled().is_empty());

    let oversized = FakeCaptures::with(
        "tx-big",
        json!({ "url": "https://example.com/big", "cookies": "c".repeat(9000) }),
    );
    let mut params = http_params("https://example.com/big");
    params.capture_id = Some("tx-big".to_owned());
    let error = fixture
        .service
        .create(params, &oversized)
        .await
        .unwrap_err();
    assert_eq!(error.field.as_deref(), Some("request"));
    assert_eq!(
        oversized.settled(),
        [("tx-big".to_owned(), CaptureOutcome::Failed)]
    );
}

#[tokio::test]
async fn cloud_create_distinguishes_explicit_refusal_from_a_missing_receipt() {
    let fixture = Fixture::start(true).await;
    let url = "https://example.com/captured";
    let uncertain = ErrorReason::DispatchDeliveryUncertain;
    for (index, (reply, outcome, reason)) in [
        (
            CreateReply::Refused,
            CaptureOutcome::Failed,
            ErrorReason::OfflineSourceInvalid,
        ),
        (
            CreateReply::QuotaExceeded,
            CaptureOutcome::Failed,
            ErrorReason::OfflineQuotaExceeded,
        ),
        (
            CreateReply::UnknownRefusal(StatusCode::UNPROCESSABLE_ENTITY),
            CaptureOutcome::Uncertain,
            uncertain,
        ),
        (
            CreateReply::UnknownRefusal(StatusCode::UNAUTHORIZED),
            CaptureOutcome::Uncertain,
            uncertain,
        ),
        (
            CreateReply::Unreadable,
            CaptureOutcome::Uncertain,
            uncertain,
        ),
        (
            CreateReply::MissingTaskId,
            CaptureOutcome::Uncertain,
            uncertain,
        ),
        (
            CreateReply::GatewayError,
            CaptureOutcome::Uncertain,
            uncertain,
        ),
        (CreateReply::Redirect, CaptureOutcome::Uncertain, uncertain),
    ]
    .into_iter()
    .enumerate()
    {
        *fixture.mock.create_reply.lock().unwrap() = reply;
        let id = format!("tx-{index}");
        let captures = FakeCaptures::with(&id, json!({ "url": url }));
        let mut params = http_params(url);
        params.capture_id = Some(id.clone());

        let error = fixture
            .service
            .create(params.clone(), &captures)
            .await
            .unwrap_err();
        assert_eq!(error.reason, Some(reason));
        assert!(!error.retryable);
        assert_eq!(captures.settled(), [(id, outcome)]);
        let retry = fixture.service.create(params, &captures).await.unwrap_err();
        assert_eq!(retry.code, ApplicationErrorCode::NotFound);
        assert_eq!(fixture.mock.created.lock().unwrap().len(), index + 1);
    }
}

#[tokio::test]
async fn captured_manifests_and_manifest_audio_tracks_fail_the_capture() {
    let fixture = Fixture::start(true).await;
    for (id, request) in [
        (
            "tx-hls",
            json!({ "url": "https://v.example.com/live/index.m3u8?t=1" }),
        ),
        (
            "tx-audio",
            json!({
                "url": "https://v.example.com/video.mp4",
                "audioUrl": "https://v.example.com/audio.MPD"
            }),
        ),
    ] {
        let captures = FakeCaptures::with(id, request);
        let mut params = http_params("https://v.example.com/video.mp4");
        params.capture_id = Some(id.to_owned());
        let error = fixture.service.create(params, &captures).await.unwrap_err();
        assert_eq!(
            error.reason,
            Some(ErrorReason::OfflineSourceUnsupported),
            "{id}"
        );
        // 拒绝并记 failed：扩展据此回退到本机下载。
        assert_eq!(
            captures.settled(),
            [(id.to_owned(), CaptureOutcome::Failed)]
        );
    }
    assert!(fixture.mock.created.lock().unwrap().is_empty());
}

#[tokio::test]
async fn manifest_suffixes_are_rejected_before_any_request() {
    let fixture = Fixture::start(true).await;
    for url in [
        "https://v.example.com/live/INDEX.M3U8?token=a#frag",
        "https://v.example.com/a/list.m3u",
        "http://v.example.com/dash/manifest.mpd",
    ] {
        let error = fixture
            .service
            .create(http_params(url), &FakeCaptures::default())
            .await
            .unwrap_err();
        assert_eq!(
            error.reason,
            Some(ErrorReason::OfflineSourceUnsupported),
            "{url}"
        );
    }
    let mut params = http_params("https://v.example.com/video.mp4");
    params.source.audio_url = Some("https://v.example.com/audio.m3u8".to_owned());
    let error = fixture
        .service
        .create(params, &FakeCaptures::default())
        .await
        .unwrap_err();
    assert_eq!(error.reason, Some(ErrorReason::OfflineSourceUnsupported));
    assert!(fixture.daemon.calls.lock().await.is_empty());
    assert_eq!(fixture.mock.calls.load(Ordering::SeqCst), 0);
}

fn resolved_reply() -> Value {
    json!({
        "matched": true,
        "pluginId": "demo.bilibili",
        "url": "https://cdn.example.com/v.m4s?sig=1",
        "audioUrl": "https://cdn.example.com/a.m4s?sig=2",
        "fileName": "Plugin Title.mp4",
        "cookies": "sid=plugin-secret",
        "referrer": "https://www.example.com/video/1",
        "userAgent": "PluginUA",
        "headers": { "X-Token": "t" }
    })
}

#[tokio::test]
async fn plugin_hits_replace_the_source_and_the_request_context() {
    let fixture = Fixture::start(true).await;
    *fixture.daemon.resolve.lock().unwrap() = Some(Ok(resolved_reply()));
    let mut params = http_params("https://www.example.com/video/1");
    params.request = Some(OfflineHttpRequestDto {
        cookies: "form=1".to_owned(),
        referrer: "https://form.example/".to_owned(),
        headers: [("X-Form".to_owned(), "f".to_owned())]
            .into_iter()
            .collect(),
        http_user: "u".to_owned(),
        http_password: "p".to_owned(),
        ..OfflineHttpRequestDto::default()
    });
    let created = fixture
        .service
        .create(params, &FakeCaptures::default())
        .await
        .unwrap();
    assert!(created.created);

    // 交给插件的是表单的上下文（HTTP Basic 以 Authorization 头）。
    let asked = fixture
        .daemon
        .calls_of(method::DAEMON_PLUGIN_RESOLVE_SOURCE)
        .await;
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0]["url"], "https://www.example.com/video/1");
    assert_eq!(asked[0]["cookies"], "form=1");
    assert_eq!(asked[0]["referrer"], "https://form.example/");
    assert_eq!(asked[0]["extraHeaders"]["X-Form"], "f");
    assert_eq!(asked[0]["extraHeaders"]["Authorization"], "Basic dTpw");

    // 云端拿到的是解析后的分轨来源与合并后的取源上下文；没填任务名时取插件给出的文件名。
    let body = fixture.mock.created.lock().unwrap()[0].clone();
    assert_eq!(
        body["source"],
        json!({
            "kind": "http",
            "url": "https://cdn.example.com/v.m4s?sig=1",
            "audioUrl": "https://cdn.example.com/a.m4s?sig=2"
        })
    );
    assert_eq!(body["name"], "Plugin Title.mp4");
    let headers = &body["request"]["headers"];
    assert_eq!(headers["Cookie"], "sid=plugin-secret");
    assert_eq!(headers["Referer"], "https://www.example.com/video/1");
    assert_eq!(headers["User-Agent"], "PluginUA");
    assert_eq!(headers["X-Token"], "t");
    assert_eq!(
        headers["X-Form"], "f",
        "form headers the plugin left alone stay"
    );
    assert_eq!(headers["Authorization"], "Basic dTpw");

    // 用户自己填的任务名优先于插件文件名。
    let mut named = http_params("https://www.example.com/video/2");
    named.name = Some("  My Name  ".to_owned());
    fixture
        .service
        .create(named, &FakeCaptures::default())
        .await
        .unwrap();
    assert_eq!(fixture.mock.created.lock().unwrap()[1]["name"], "My Name");
}

#[tokio::test]
async fn plugin_unsupported_or_failed_results_never_reach_the_cloud() {
    let fixture = Fixture::start(true).await;
    let mut replies = Vec::new();
    for patch in [
        json!({ "error": "login required" }),
        json!({ "unsupported": "manifest" }),
        json!({ "unsupported": "ephemeral" }),
        json!({ "unsupported": "request" }),
        json!({ "unsupported": "segmented" }),
        json!({ "url": "https://cdn.example.com/master.m3u8" }),
        json!({ "audioUrl": "https://cdn.example.com/audio.mpd?x=1" }),
        json!({ "url": "" }),
    ] {
        let mut reply = resolved_reply();
        for (key, value) in patch.as_object().into_iter().flatten() {
            reply[key] = value.clone();
        }
        replies.push(reply);
    }
    for reply in replies {
        let label = reply.to_string();
        *fixture.daemon.resolve.lock().unwrap() = Some(Ok(reply));
        let error = fixture
            .service
            .create(
                http_params("https://www.example.com/video/1"),
                &FakeCaptures::default(),
            )
            .await
            .unwrap_err();
        assert_eq!(
            error.reason,
            Some(ErrorReason::OfflineSourceUnsupported),
            "{label}"
        );
        // 解析结果里的凭据不进错误。
        let shown = format!("{error:?}");
        assert!(!shown.contains("plugin-secret"), "{shown}");
    }
    assert!(fixture.mock.created.lock().unwrap().is_empty());
}

#[tokio::test]
async fn unmatched_links_and_daemons_without_the_resolver_fall_back_to_the_original_link() {
    let fixture = Fixture::start(true).await;
    // daemon 没有插件解析（未编插件 / 旧版）：按原链接继续。
    *fixture.daemon.resolve.lock().unwrap() = Some(Err(RpcErrorData::new(
        ApplicationErrorCode::Unsupported,
        false,
    )));
    fixture
        .service
        .create(
            http_params("https://example.com/a.iso"),
            &FakeCaptures::default(),
        )
        .await
        .unwrap();
    // 没有插件命中：同样按原链接继续，无音频轨。
    *fixture.daemon.resolve.lock().unwrap() = None;
    fixture
        .service
        .create(
            http_params("https://example.com/b.iso"),
            &FakeCaptures::default(),
        )
        .await
        .unwrap();
    let bodies = fixture.mock.created.lock().unwrap().clone();
    assert_eq!(bodies.len(), 2);
    assert_eq!(
        bodies[0]["source"],
        json!({ "kind": "http", "url": "https://example.com/a.iso" })
    );
    assert_eq!(
        bodies[1]["source"],
        json!({ "kind": "http", "url": "https://example.com/b.iso" })
    );
    assert!(bodies.iter().all(|body| body.get("name").is_none()));

    // 其他 daemon 故障不当作「没有插件」：原样报错，不把链接发往云端。
    *fixture.daemon.resolve.lock().unwrap() =
        Some(Err(RpcErrorData::new(ApplicationErrorCode::Timeout, true)));
    let error = fixture
        .service
        .create(
            http_params("https://example.com/c.iso"),
            &FakeCaptures::default(),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, ApplicationErrorCode::Timeout);
    assert_eq!(fixture.mock.created.lock().unwrap().len(), 2);
}

#[tokio::test]
async fn explicit_audio_tracks_skip_the_plugin_and_non_http_sources_are_not_resolved() {
    let fixture = Fixture::start(true).await;
    *fixture.daemon.resolve.lock().unwrap() = Some(Ok(resolved_reply()));
    let mut params = http_params("https://v.example.com/video.mp4");
    params.source.audio_url = Some("https://v.example.com/audio.m4a".to_owned());
    fixture
        .service
        .create(params, &FakeCaptures::default())
        .await
        .unwrap();
    let magnet = OfflineCreateParams {
        source: OfflineSourceDto {
            kind: OfflineSourceKind::Magnet,
            url: Some("magnet:?xt=urn:btih:c12fe1c06bba254a9dc9f519b335aa7c1367a88a".to_owned()),
            torrent_base64: None,
            audio_url: Some("https://v.example.com/audio.m4a".to_owned()),
        },
        name: None,
        request: None,
        capture_id: None,
    };
    fixture
        .service
        .create(magnet, &FakeCaptures::default())
        .await
        .unwrap();
    assert!(
        fixture
            .daemon
            .calls_of(method::DAEMON_PLUGIN_RESOLVE_SOURCE)
            .await
            .is_empty()
    );
    let bodies = fixture.mock.created.lock().unwrap().clone();
    assert_eq!(
        bodies[0]["source"]["audioUrl"],
        "https://v.example.com/audio.m4a"
    );
    assert!(
        bodies[1]["source"].get("audioUrl").is_none(),
        "{}",
        bodies[1]
    );
}

#[tokio::test]
async fn plugin_task_captures_are_resolved_before_reaching_the_cloud() {
    let fixture = Fixture::start(true).await;
    *fixture.daemon.resolve.lock().unwrap() = Some(Ok(resolved_reply()));
    // 插件页面脚本经扩展交来的捕获：只有本机插件认得的任务地址。
    let placeholder = "https://pan.example.com/__accountdl/demo?key=abc";
    let captures = FakeCaptures::with(
        "tx-plugin",
        json!({
            "url": placeholder,
            "filename": "demo",
            "referrer": "https://pan.example.com/s/abc",
            "cookies": "page=1"
        }),
    );
    let mut params = http_params(placeholder);
    params.capture_id = Some("tx-plugin".to_owned());
    let created = fixture.service.create(params, &captures).await.unwrap();
    assert!(created.created);
    assert_eq!(
        captures.settled(),
        [("tx-plugin".to_owned(), CaptureOutcome::Accepted)]
    );

    // 交给插件的是捕获的上下文。
    let asked = fixture
        .daemon
        .calls_of(method::DAEMON_PLUGIN_RESOLVE_SOURCE)
        .await;
    assert_eq!(asked.len(), 1);
    assert_eq!(asked[0]["url"], placeholder);
    assert_eq!(asked[0]["cookies"], "page=1");
    assert_eq!(asked[0]["referrer"], "https://pan.example.com/s/abc");

    // 云端拿到解析后的来源与插件给的上下文；插件文件名优先于捕获推出的文件名。
    let body = fixture.mock.created.lock().unwrap()[0].clone();
    assert_eq!(body["source"]["url"], "https://cdn.example.com/v.m4s?sig=1");
    assert_eq!(
        body["source"]["audioUrl"],
        "https://cdn.example.com/a.m4s?sig=2"
    );
    assert_eq!(body["name"], "Plugin Title.mp4");
    assert_eq!(body["request"]["headers"]["Cookie"], "sid=plugin-secret");

    // 插件命中但结果离不开本机：拒绝并记 failed，扩展据此回退到本机下载。
    let mut unsupported = resolved_reply();
    unsupported["unsupported"] = json!("manifest");
    *fixture.daemon.resolve.lock().unwrap() = Some(Ok(unsupported));
    let captures = FakeCaptures::with("tx-folder", json!({ "url": placeholder }));
    let mut params = http_params(placeholder);
    params.capture_id = Some("tx-folder".to_owned());
    let error = fixture.service.create(params, &captures).await.unwrap_err();
    assert_eq!(error.reason, Some(ErrorReason::OfflineSourceUnsupported));
    assert_eq!(
        captures.settled(),
        [("tx-folder".to_owned(), CaptureOutcome::Failed)]
    );
    assert_eq!(fixture.mock.created.lock().unwrap().len(), 1);
}

#[tokio::test]
async fn unmatched_and_post_captures_keep_the_captured_request() {
    let fixture = Fixture::start(true).await;
    // 没有插件命中：按捕获地址与浏览器定下的文件名建任务（与原先一致）。
    let url = "https://dl.example.com/file.zip";
    let captures = FakeCaptures::with("tx-1", json!({ "url": url, "filename": "file.zip" }));
    let mut params = http_params(url);
    params.capture_id = Some("tx-1".to_owned());
    fixture.service.create(params, &captures).await.unwrap();

    // POST 原请求不交插件（换地址会丢掉请求体语义），即使有插件会命中。
    *fixture.daemon.resolve.lock().unwrap() = Some(Ok(resolved_reply()));
    let captures = FakeCaptures::with(
        "tx-post",
        json!({
            "url": "https://dl.example.com/export",
            "method": "POST",
            "body": { "kind": "urlencoded", "raw": "a=1" }
        }),
    );
    let mut params = http_params("https://dl.example.com/export");
    params.capture_id = Some("tx-post".to_owned());
    fixture.service.create(params, &captures).await.unwrap();

    let asked = fixture
        .daemon
        .calls_of(method::DAEMON_PLUGIN_RESOLVE_SOURCE)
        .await;
    assert_eq!(asked.len(), 1, "only the GET capture is offered to plugins");
    assert_eq!(asked[0]["url"], url);
    let bodies = fixture.mock.created.lock().unwrap().clone();
    assert_eq!(bodies[0]["source"], json!({ "kind": "http", "url": url }));
    assert_eq!(bodies[0]["name"], "file.zip");
    assert_eq!(
        bodies[1]["source"],
        json!({ "kind": "http", "url": "https://dl.example.com/export" })
    );
    assert_eq!(bodies[1]["request"]["method"], "POST");
}

#[tokio::test]
async fn track_pair_tasks_are_fetched_as_one_local_task_with_an_audio_address() {
    let fixture = Fixture::start(true).await;
    fixture.mock.track_pair.store(true, Ordering::SeqCst);
    let page = fixture
        .service
        .list(OfflineListParams::default())
        .await
        .unwrap();
    assert!(page.items[0].track_pair);

    let result = fixture.service.fetch(fixture.fetch_all()).await.unwrap();
    assert_eq!(result.failed, 0);
    assert_eq!(result.task_ids.len(), 1, "{:?}", result.task_ids);
    assert!(
        fixture
            .daemon
            .calls_of(method::DAEMON_GROUP_CREATE)
            .await
            .is_empty()
    );
    let created = fixture.daemon.calls_of(method::DAEMON_TASK_CREATE).await;
    assert_eq!(created.len(), 1);
    let request = &created[0]["request"];
    assert!(
        request["url"]
            .as_str()
            .unwrap()
            .starts_with("https://dl.example.com/c/0?auth_key=")
    );
    assert!(
        request["audioUrl"]
            .as_str()
            .unwrap()
            .starts_with("https://dl.example.com/c/1?auth_key=")
    );
    // 成品是单个文件：文件名取视频的目标文件名、落在保存目录本身。
    assert_eq!(request["fileName"], "Clip.mp4");
    assert_eq!(
        request["saveDir"],
        json!(fixture.save_dir.to_str().unwrap())
    );
    assert_eq!(request["headers"], json!({ "X-Fd-Key": "k1" }));
    assert_eq!(created[0]["hintFileSize"], 150);

    let local_id = result.task_ids[0].clone();
    let bindings = fixture.state.lock().await.offline_bindings.clone();
    assert_eq!(bindings.len(), 1);
    assert_eq!(bindings[&local_id].task_id, TASK_ID);
    assert_eq!(bindings[&local_id].file_idx, 0);
    assert_eq!(bindings[&local_id].audio_file_idx, Some(1));

    // 两个文件都视为已取回：再取不重复建任务，视图两个文件都指向同一个本机任务。
    let again = fixture.service.fetch(fixture.fetch_all()).await.unwrap();
    assert_eq!((again.existing, again.task_ids.len()), (2, 0));
    assert_eq!(
        fixture
            .daemon
            .calls_of(method::DAEMON_TASK_CREATE)
            .await
            .len(),
        1
    );
    let detail = fixture.service.get(TASK_ID).await.unwrap();
    assert!(detail.track_pair);
    assert_eq!(detail.fetched_files, 2);
    assert_eq!(
        detail
            .files
            .iter()
            .map(|file| file.local_task_id.as_deref())
            .collect::<Vec<_>>(),
        [Some(local_id.as_str()), Some(local_id.as_str())]
    );
    let wire = serde_json::to_string(&detail).unwrap();
    assert!(
        !wire.contains("auth_key") && !wire.contains("X-Fd-Key"),
        "{wire}"
    );

    // 删除本机任务：两个文件一起解绑。
    fixture.events.apply_daemon_event(DaemonEvent::TaskDeleted {
        task_id: local_id.clone(),
    });
    tokio::time::timeout(Duration::from_secs(5), async {
        while !fixture.state.lock().await.offline_bindings.is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn selecting_one_track_of_a_pair_fetches_a_plain_single_file_task() {
    let fixture = Fixture::start(true).await;
    fixture.mock.track_pair.store(true, Ordering::SeqCst);
    let result = fixture
        .service
        .fetch(OfflineFetchParams {
            files: vec![1],
            ..fixture.fetch_all()
        })
        .await
        .unwrap();
    assert_eq!(result.task_ids.len(), 1);
    let created = fixture.daemon.calls_of(method::DAEMON_TASK_CREATE).await;
    let request = &created[0]["request"];
    assert!(request["url"].as_str().unwrap().contains("/c/1?"));
    assert!(request["audioUrl"].is_null(), "{request}");
    assert_eq!(request["fileName"], "Clip.m4a");
    // 多文件任务的单个文件：按任务的文件布局落在任务文件夹里（与不选分轨时一致）。
    assert_eq!(
        request["saveDir"],
        json!(fixture.save_dir.join("Clip").to_str().unwrap())
    );
    let bindings = fixture.state.lock().await.offline_bindings.clone();
    assert_eq!(bindings[&result.task_ids[0]].file_idx, 1);
    assert_eq!(bindings[&result.task_ids[0]].audio_file_idx, None);
    // 只取回了音频：视频还没有，之后可以再单独取。
    let detail = fixture.service.get(TASK_ID).await.unwrap();
    assert_eq!(detail.fetched_files, 1);
    assert!(detail.files[0].local_task_id.is_none());
}

#[tokio::test]
async fn track_pair_tracks_with_conflicting_keys_are_not_fetched() {
    let fixture = Fixture::start(true).await;
    fixture.mock.track_pair.store(true, Ordering::SeqCst);
    *fixture.mock.delivery.lock().unwrap() = Delivery::SplitKeys;
    let error = fixture
        .service
        .fetch(fixture.fetch_all())
        .await
        .unwrap_err();
    assert_eq!(error.reason, Some(ErrorReason::OfflineDeliveryUnavailable));
    assert!(
        fixture
            .daemon
            .calls_of(method::DAEMON_TASK_CREATE)
            .await
            .is_empty()
    );
    assert!(fixture.state.lock().await.offline_bindings.is_empty());
}

#[tokio::test]
async fn track_pair_renewals_issue_both_addresses() {
    let fixture = Fixture::start(true).await;
    fixture.mock.track_pair.store(true, Ordering::SeqCst);
    let local_id = fixture
        .service
        .fetch(fixture.fetch_all())
        .await
        .unwrap()
        .task_ids[0]
        .clone();
    let issued_before = fixture.mock.url_queries.lock().unwrap().len();
    assert_eq!(issued_before, 2);
    let old_domain = fixture.state.lock().await.offline_bindings[&local_id]
        .domain_id
        .clone();
    *fixture.mock.delivery.lock().unwrap() = Delivery::SplitKeys;

    fixture.fail(
        &local_id,
        "HTTP status client error (403 Forbidden) for url (https://dl.example.com/c/0)",
    );
    let changes = fixture.wait_for(method::DAEMON_TASK_RENEW_OFFLINE, 1).await;
    assert_eq!(changes[0]["taskId"], json!(local_id));
    assert!(
        changes[0]["primary"]["url"]
            .as_str()
            .unwrap()
            .starts_with("https://dl.example.com/c/0?auth_key=")
    );
    assert!(
        changes[0]["audio"]["url"]
            .as_str()
            .unwrap()
            .starts_with("https://dl.example.com/c/1?auth_key=")
    );
    assert_eq!(changes[0]["primary"]["headers"]["X-Fd-Key"], "k0");
    assert_eq!(changes[0]["audio"]["headers"]["X-Fd-Key"], "k1");
    let files: Vec<String> = {
        let queries = fixture.mock.url_queries.lock().unwrap();
        let mut files: Vec<String> = queries[issued_before..]
            .iter()
            .map(|query| query["file"].clone())
            .collect();
        files.sort();
        assert!(
            queries[issued_before..]
                .iter()
                .all(|q| !q.contains_key("exclude"))
        );
        files
    };
    assert_eq!(files, ["0", "1"]);

    // 交付故障：两条轨的换发都排除上一次的交付域名（视频轨记下的那个）。
    let domain = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let domain = fixture.state.lock().await.offline_bindings[&local_id]
                .domain_id
                .clone();
            if domain != old_domain {
                break domain.unwrap();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    fixture.restart(&local_id);
    fixture.fail(&local_id, "error sending request [net:timeout]");
    fixture.wait_for(method::DAEMON_TASK_RENEW_OFFLINE, 2).await;
    let queries = fixture.mock.url_queries.lock().unwrap().clone();
    assert_eq!(queries.len(), issued_before + 4);
    for query in &queries[issued_before + 2..] {
        assert_eq!(query.get("exclude"), Some(&domain), "{query:?}");
    }
}
