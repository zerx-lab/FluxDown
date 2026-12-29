use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::IntoResponse;
use axum::routing::{get, post};
use fluxdown_protocol::{
    AgentEvent, CloudDevice, PathStyle, RemoteCommandAction, RemoteCommandParams,
    RemoteDispatchParams, RemoteTaskDto, RemoteTaskStatus, TaskDto,
};
use serde_json::{Value, json};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use super::{
    BoundedIds, CreateFailure, IncomingCommand, MISSING_GRACE_ROUNDS, RemoteError,
    RemoteTaskService, SseEnd, UNCONFIRMED_LOCAL_CREATION, accept_save_dir, apply_progress_items,
    local_status, parse_task_list, progress_item, validate_target_save_dir,
};
use crate::state::{AgentState, CloudCredentials, StateStore};

fn remote_task(value: Value) -> RemoteTaskDto {
    serde_json::from_value(value).expect("remote task")
}

#[test]
fn progress_events_read_task_id_clamp_values_and_skip_terminal_tasks() {
    let mut tasks = vec![
        remote_task(json!({"id": "r1", "status": "accepted"})),
        remote_task(json!({"id": "r2", "status": "completed", "progress": 1.0})),
    ];
    let items = [
        json!({"taskId": "r1", "downloadedBytes": 50, "speed": 7, "progress": 1.7}),
        // 旧字段名 `id` 不再被识别。
        json!({"id": "r1", "downloadedBytes": 999}),
        json!({"taskId": "r2", "downloadedBytes": 5, "progress": 0.1}),
        json!({"taskId": "missing", "downloadedBytes": 5}),
    ];
    assert!(apply_progress_items(&mut tasks, &items));
    assert_eq!(tasks[0].status, RemoteTaskStatus::Downloading);
    assert_eq!(tasks[0].downloaded_bytes, 50);
    assert_eq!(tasks[0].speed, 7);
    assert!(
        (tasks[0].progress - 1.0).abs() < f64::EPSILON,
        "progress is clamped to 1"
    );
    assert_eq!(tasks[1].status, RemoteTaskStatus::Completed);
    assert!((tasks[1].progress - 1.0).abs() < f64::EPSILON);

    assert!(!apply_progress_items(
        &mut tasks,
        &[json!({"taskId": "nope"})]
    ));
    assert!(!apply_progress_items(&mut tasks, &[json!({"id": "r1"})]));
}

#[test]
fn reported_progress_is_clamped_and_never_negative() {
    let item = progress_item("r1", 200, 100, 5);
    assert!((item["progress"].as_f64().expect("progress") - 1.0).abs() < f64::EPSILON);
    let empty = progress_item("r1", -5, 0, -1);
    assert_eq!(empty["downloadedBytes"], 0);
    assert_eq!(empty["speed"], 0);
    assert!((empty["progress"].as_f64().expect("progress")).abs() < f64::EPSILON);
}

#[test]
fn local_status_maps_preparing_to_downloading_and_queued_to_accepted() {
    assert_eq!(local_status(0), RemoteTaskStatus::Accepted);
    assert_eq!(local_status(1), RemoteTaskStatus::Downloading);
    assert_eq!(local_status(5), RemoteTaskStatus::Downloading);
    assert_eq!(local_status(2), RemoteTaskStatus::Paused);
    assert_eq!(local_status(3), RemoteTaskStatus::Completed);
    assert_eq!(local_status(4), RemoteTaskStatus::Failed);
}

#[test]
fn malformed_task_entries_are_skipped_and_null_file_names_tolerated() {
    let value = json!({"tasks": [
        {"id": "ok", "fileName": null, "status": "pending"},
        {"noId": true},
        {"id": "future", "status": "brand-new-status"},
    ]});
    let tasks = parse_task_list(&value);
    assert_eq!(tasks.len(), 2);
    assert_eq!(tasks[0].file_name, "");
    assert_eq!(tasks[1].status, RemoteTaskStatus::Unknown);
}

#[test]
fn accept_directory_must_be_an_absolute_local_style_path_without_parent_segments() {
    assert_eq!(accept_save_dir(None), None);
    assert_eq!(accept_save_dir(Some("  ")), None);
    assert_eq!(accept_save_dir(Some("relative/dir")), None);
    assert_eq!(accept_save_dir(Some("/data/../etc")), None);
    if cfg!(windows) {
        assert_eq!(
            accept_save_dir(Some(r"D:\Downloads")),
            Some(r"D:\Downloads".to_owned())
        );
        assert_eq!(accept_save_dir(Some("/mnt/data")), None);
    } else {
        assert_eq!(
            accept_save_dir(Some("/mnt/data")),
            Some("/mnt/data".to_owned())
        );
        assert_eq!(accept_save_dir(Some(r"D:\Downloads")), None);
    }
}

#[test]
fn accept_directory_rejects_unc_and_device_paths() {
    assert_eq!(accept_save_dir(Some(r"\\host\share\dl")), None);
    assert_eq!(accept_save_dir(Some(r"\\?\C:\dl")), None);
    assert_eq!(accept_save_dir(Some(r"\\.\pipe\x")), None);
    assert_eq!(accept_save_dir(Some("//host/share")), None);
}

#[tokio::test]
async fn bound_tasks_are_not_failed_while_the_daemon_snapshot_is_unavailable() {
    let harness = Harness::new("cold_start", |router| router).await;
    bind(&harness, "r1", "l1").await;
    for _ in 0..(MISSING_GRACE_ROUNDS + 2) {
        harness
            .service
            .report_local_progress()
            .await
            .expect("progress round");
    }
    assert_eq!(bound_remote_ids(&harness).await, ["r1".to_owned()]);
    harness.finish().await;
}

#[tokio::test]
async fn canceled_create_before_journaling_completes_is_retried() {
    let mut harness = Harness::new("cancel_create_before_journal", command_mock).await;
    let service = Arc::get_mut(&mut harness.service).expect("unshared service");
    service.daemon = Arc::new(crate::daemon_client::DaemonClient::answering(|method| {
        assert_eq!(method, fluxdown_protocol::method::DAEMON_TASK_CREATE);
        Ok(json!({"taskId": "local-1"}))
    }));
    let task = remote_task(json!({
        "id": "r1", "toDevice": "device-1", "fromDevice": "device-2",
        "url": "https://example.com/a.bin", "status": "pending",
    }));
    let mut state = harness.state.lock().await;
    state.remote_tasks.push(task.clone());

    // Queue the create's epoch check first, then take the state lock ahead
    // of its persistence snapshot. Cancel after the journal entry is inserted.
    let epoch = harness.service.cloud.request_epoch();
    let mut create = Box::pin(harness.service.accept_one(&task, epoch));
    assert!(futures_util::poll!(&mut create).is_pending());
    let mut block_snapshot = Box::pin(harness.state.lock());
    assert!(futures_util::poll!(&mut block_snapshot).is_pending());
    drop(state);
    assert!(futures_util::poll!(&mut create).is_pending());
    let state = block_snapshot.await;
    assert!(state.remote_pending_creates.contains("r1"));
    drop(create);
    drop(state);

    harness.service.accept_pending_dispatches().await;
    let saved = harness.store.load().await.expect("load binding");
    assert_eq!(
        saved.remote_bindings.get("r1").map(String::as_str),
        Some("local-1")
    );
    let statuses = harness.mock.statuses.lock().await;
    assert_eq!(
        statuses.as_slice(),
        &[("r1".to_owned(), json!({"status": "accepted"}))]
    );
    drop(statuses);
    harness.finish().await;
}

#[tokio::test]
async fn canceled_create_after_enqueue_is_not_replayed() {
    let mut harness = Harness::new("cancel_create_after_enqueue", command_mock).await;
    let received = Arc::new(tokio::sync::Notify::new());
    let attempts = Arc::new(AtomicUsize::new(0));
    let service = Arc::get_mut(&mut harness.service).expect("unshared service");
    let daemon_received = received.clone();
    let daemon_attempts = attempts.clone();
    service.daemon = Arc::new(crate::daemon_client::DaemonClient::answering(
        move |method| {
            assert_eq!(method, fluxdown_protocol::method::DAEMON_TASK_CREATE);
            daemon_attempts.fetch_add(1, Ordering::Relaxed);
            daemon_received.notify_one();
            Ok(json!({"taskId": "local-1"}))
        },
    ));
    let task = remote_task(json!({
        "id": "r1", "toDevice": "device-1", "fromDevice": "device-2",
        "url": "https://example.com/a.bin", "status": "pending",
    }));
    harness.state.lock().await.remote_tasks.push(task);
    let mut create = Box::pin(harness.service.accept_pending_dispatches());
    tokio::select! {
        biased;
        _ = received.notified() => {}
        () = &mut create => panic!("create completed before cancellation"),
        _ = tokio::time::sleep(std::time::Duration::from_secs(2)) => {
            panic!("daemon did not receive create")
        }
    }
    drop(create);

    let saved = harness.store.load().await.expect("load receipt journal");
    assert!(saved.remote_pending_creates.contains("r1"));
    harness.service.accept_pending_dispatches().await;
    assert_eq!(attempts.load(Ordering::Relaxed), 1);
    let statuses = harness.mock.statuses.lock().await;
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].1["error"], UNCONFIRMED_LOCAL_CREATION);
    drop(statuses);
    harness.finish().await;
}

#[tokio::test]
async fn missing_daemon_receipt_is_persisted_and_never_replayed() {
    let harness = Harness::with_daemon("unconfirmed_receipt", |router| {
        command_mock(router).route(
            "/api/v1/tasks/remote",
            get(|| async { axum::Json(json!({"tasks": []})) }),
        )
    })
    .await;
    let task = remote_task(json!({
        "id": "r1", "toDevice": "device-1", "fromDevice": "device-2",
        "url": "https://example.com/a.bin", "status": "pending",
        "saveDir": harness.dir.join("incoming"),
    }));
    harness.state.lock().await.remote_tasks.push(task.clone());

    // The recording daemon answers create with an empty result.
    harness.service.accept_pending_dispatches().await;
    let saved = harness.store.load().await.expect("load receipt journal");
    assert!(saved.remote_pending_creates.contains("r1"));
    assert!(!saved.remote_bindings.contains_key("r1"));
    // A snapshot may omit a row before a delayed dispatch event arrives.
    // An absent projection is not proof that the write was never made.
    harness.service.refresh_snapshot().await.unwrap();
    harness.state.lock().await.remote_tasks.push(task);
    harness.service.accept_pending_dispatches().await;
    assert_eq!(harness.daemon_calls.lock().await.len(), 1);
    let statuses = harness.mock.statuses.lock().await;
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].1["error"], UNCONFIRMED_LOCAL_CREATION);
    drop(statuses);
    harness.finish().await;
}

fn device(value: Value) -> CloudDevice {
    serde_json::from_value(value).expect("cloud device")
}

#[test]
fn dispatch_directory_is_validated_against_the_target_path_style() {
    let windows = device(json!({"id": "1", "deviceId": "w", "platform": "windows"}));
    assert!(validate_target_save_dir(Some(&windows), r"D:\Downloads").is_ok());
    let rejected = validate_target_save_dir(Some(&windows), "/mnt/data");
    assert!(matches!(
        rejected,
        Err(RemoteError::InvalidArgument {
            field: "saveDir",
            reason: Some(_),
            ..
        })
    ));

    // 目标自报风格优先于平台推断。
    let posix_reported =
        device(json!({"id": "2", "deviceId": "p", "platform": "windows", "pathStyle": "posix"}));
    assert_eq!(
        posix_reported.effective_path_style(),
        Some(PathStyle::Posix)
    );
    assert!(validate_target_save_dir(Some(&posix_reported), "/srv/dl").is_ok());
    assert!(validate_target_save_dir(Some(&posix_reported), r"C:\dl").is_err());

    // 风格未知：放行，由执行端兜底。
    let unknown = device(json!({"id": "3", "deviceId": "u", "platform": "web"}));
    assert!(validate_target_save_dir(Some(&unknown), "anything").is_ok());
    assert!(validate_target_save_dir(None, "anything").is_ok());
}

#[test]
fn command_id_window_is_bounded() {
    let mut ids = BoundedIds::default();
    for index in 0..(super::CONFIRMED_COMMAND_CAPACITY + 50) {
        ids.insert(format!("c{index}"));
    }
    assert!(!ids.contains("c0"));
    assert!(ids.contains(&format!("c{}", super::CONFIRMED_COMMAND_CAPACITY + 49)));
    assert_eq!(ids.order.len(), super::CONFIRMED_COMMAND_CAPACITY);
}

#[test]
fn incoming_command_without_command_id_gets_a_unique_id_per_event() {
    let event = json!({"type": "task.command", "taskId": "r1", "action": "pause"});
    let first = IncomingCommand::from_event(&event).expect("first");
    let second = IncomingCommand::from_event(&event).expect("second");
    assert_ne!(first.command_id, second.command_id);
    assert!(!first.delete_files);
    let delete = IncomingCommand::from_event(
        &json!({"taskId": "r1", "action": "delete", "commandId": "c9", "deleteFiles": true}),
    )
    .expect("delete");
    assert_eq!(delete.command_id, "c9");
    assert!(delete.delete_files);
    assert_eq!(delete.action, RemoteCommandAction::Delete);
    assert!(IncomingCommand::from_event(&json!({"taskId": "r1", "action": "explode"})).is_err());
}

#[derive(Default)]
struct RemoteMockState {
    snapshots: AtomicUsize,
    events: AtomicUsize,
    presence: AtomicUsize,
    rosters: AtomicUsize,
    snapshot_ready: tokio::sync::Notify,
    presence_ready: tokio::sync::Notify,
    commands: Mutex<Vec<Value>>,
    statuses: Mutex<Vec<(String, Value)>>,
    /// `/api/v1/tasks/ws` 握手（鉴权通过后）的次数与请求信息 `(Authorization, deviceId)`。
    ws_connects: AtomicUsize,
    ws_requests: Mutex<Vec<(Option<String>, Option<String>)>>,
    /// 服务端收到的 `ping` 帧数。
    ws_pings: AtomicUsize,
    ws_unauthorized: AtomicUsize,
    refreshes: AtomicUsize,
    /// 通知 mock 连接向客户端推一条 `presence` 帧。
    ws_release: tokio::sync::Notify,
    ws_mode: std::sync::Mutex<WsMode>,
}

/// mock WebSocket 服务端的行为脚本。
#[derive(Clone, Copy, Default, Eq, PartialEq)]
enum WsMode {
    /// 每个 `ping` 回 `pong`。
    #[default]
    Healthy,
    /// 第一个 `ping` 回 `online_device_limit` error 帧后关闭。
    LimitOnPing,
    /// 第一个 `ping` 回 `presence_connection_missing` error 帧后关闭。
    MissingOnPing,
    /// 建连后立刻推本机的 `presence.kicked`。
    KickedOnConnect,
    /// 回第一个 `pong` 后服务端主动 Close。
    CloseAfterFirstPong,
    /// 从不应答。
    Silent,
    /// 一帧二进制 + 三条命令，然后 Close。
    CommandsThenClose,
    /// 一帧二进制 + 三条命令 + `resync`，然后 Close。
    CommandsThenResync,
    /// 建连后立刻 Close，不发 pong。
    CloseBeforePong,
    /// 突发超过队列容量的 pause / resume 命令，之后只回 pong。
    Burst,
}

async fn mock_remote_snapshot(State(state): State<Arc<RemoteMockState>>) -> impl IntoResponse {
    state.snapshots.fetch_add(1, Ordering::SeqCst);
    state.snapshot_ready.notify_one();
    axum::Json(json!({"tasks": []}))
}

async fn mock_remote_events(
    State(state): State<Arc<RemoteMockState>>,
    headers: HeaderMap,
) -> impl IntoResponse {
    assert_eq!(
        headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok()),
        Some("Bearer access")
    );
    state.events.fetch_add(1, Ordering::SeqCst);
    let body = Body::from_stream(futures_util::stream::once(async move {
        state.snapshot_ready.notified().await;
        state.presence_ready.notified().await;
        Ok::<_, std::convert::Infallible>(axum::body::Bytes::from_static(b": end\n\n"))
    }));
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/event-stream")],
        body,
    )
}

async fn mock_presence(State(state): State<Arc<RemoteMockState>>) -> impl IntoResponse {
    state.presence.fetch_add(1, Ordering::SeqCst);
    state.presence_ready.notify_one();
    StatusCode::NO_CONTENT
}

async fn mock_command(
    State(state): State<Arc<RemoteMockState>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    axum::Json(mut body): axum::Json<Value>,
) -> impl IntoResponse {
    body["taskId"] = json!(id);
    state.commands.lock().await.push(body);
    StatusCode::NO_CONTENT
}

async fn mock_status(
    State(state): State<Arc<RemoteMockState>>,
    axum::extract::Path(id): axum::extract::Path<String>,
    axum::Json(body): axum::Json<Value>,
) -> impl IntoResponse {
    state.statuses.lock().await.push((id, body));
    StatusCode::NO_CONTENT
}

type DaemonCalls = Arc<Mutex<Vec<(String, Option<Value>)>>>;

#[tokio::test]
async fn ended_stream_epoch_cannot_commit_tasks_or_revoke_replacement_session() {
    let harness = Harness::new("stale_stream_epoch", |app| app).await;
    let epoch = harness.service.cloud.request_epoch();
    let replacement = harness.state.lock().await.credentials.clone();
    harness
        .service
        .cloud
        .clear_session()
        .await
        .expect("end old stream");
    let task: RemoteTaskDto =
        serde_json::from_value(json!({"id": "new-account-task"})).expect("task");
    {
        let mut state = harness.state.lock().await;
        state.credentials = replacement;
        state.remote_tasks = vec![task.clone()];
    }
    harness
        .service
        .events
        .publish(AgentEvent::RemoteTasksChanged(vec![task.clone()]));
    for event in [
        json!({"type": "task.dispatch", "id": "old-task"}),
        json!({"type": "task.progress", "items": []}),
        json!({"type": "task.removed", "taskId": "new-account-task"}),
        json!({"type": "session.revoked"}),
    ] {
        assert!(
            harness
                .service
                .apply_remote_event_epoch(event, epoch)
                .await
                .is_err()
        );
    }
    // Even a decoded event paused immediately before its state-lock commit
    // must be rejected, independently of the stream's outer cancellation.
    assert!(harness.service.upsert_task(task, epoch).await.is_err());
    assert!(
        harness
            .service
            .replace_tasks(Vec::new(), true, epoch)
            .await
            .is_err()
    );
    let state = harness.state.lock().await;
    assert!(state.credentials.is_some());
    assert_eq!(state.remote_tasks[0].id, "new-account-task");
    drop(state);
    harness.finish().await;
}

struct Harness {
    service: Arc<RemoteTaskService>,
    state: Arc<Mutex<AgentState>>,
    store: Arc<StateStore>,
    mock: Arc<RemoteMockState>,
    /// 发给 daemon 的调用（仅 [`Harness::with_daemon`]；其余 harness 的 daemon 永远未连接）。
    daemon_calls: DaemonCalls,
    dir: std::path::PathBuf,
    server: tokio::task::JoinHandle<std::io::Result<()>>,
}

impl Harness {
    async fn new(
        label: &str,
        app: impl FnOnce(Router<Arc<RemoteMockState>>) -> Router<Arc<RemoteMockState>>,
    ) -> Self {
        Self::build(label, None, false, app).await
    }

    /// daemon 已连接：调用被记录并成功返回。
    async fn with_daemon(
        label: &str,
        app: impl FnOnce(Router<Arc<RemoteMockState>>) -> Router<Arc<RemoteMockState>>,
    ) -> Self {
        Self::build(label, None, true, app).await
    }

    async fn with_idle_timeout(
        label: &str,
        idle_timeout: Option<std::time::Duration>,
        app: impl FnOnce(Router<Arc<RemoteMockState>>) -> Router<Arc<RemoteMockState>>,
    ) -> Self {
        Self::build(label, idle_timeout, false, app).await
    }

    async fn build(
        label: &str,
        idle_timeout: Option<std::time::Duration>,
        daemon_connected: bool,
        app: impl FnOnce(Router<Arc<RemoteMockState>>) -> Router<Arc<RemoteMockState>>,
    ) -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind remote mock");
        let address = listener.local_addr().expect("remote mock address");
        let mock = Arc::new(RemoteMockState::default());
        let router = app(Router::new()).with_state(mock.clone());
        let server = tokio::spawn(async move { axum::serve(listener, router).await });
        let dir = std::env::temp_dir().join(format!(
            "fluxdown_remote_{label}_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let store = Arc::new(
            StateStore::open(dir.clone())
                .await
                .expect("remote state store"),
        );
        let initial = AgentState {
            device_id: "device-1".to_owned(),
            credentials: Some(CloudCredentials {
                access_token: "access".to_owned(),
                refresh_token: "refresh".to_owned(),
                expires_at_unix: i64::MAX,
                session: None,
                issuer: String::new(),
            }),
            ..Default::default()
        };
        store.save(&initial).await.expect("save remote state");
        let state = Arc::new(Mutex::new(initial));
        let events =
            crate::event_hub::AgentEventHub::new(fluxdown_protocol::AgentSnapshot::default());
        let cloud = crate::cloud::CloudApi::new(
            crate::cloud::CloudClient::new(
                format!("http://{address}"),
                state.clone(),
                store.clone(),
            )
            .expect("remote cloud client")
            .with_events(events.clone()),
        );
        let (daemon, daemon_calls) = if daemon_connected {
            crate::daemon_client::DaemonClient::recording()
        } else {
            (
                crate::daemon_client::DaemonClient::disconnected(),
                DaemonCalls::default(),
            )
        };
        let mut service = RemoteTaskService::new(
            cloud,
            Arc::new(daemon),
            events,
            state.clone(),
            store.clone(),
        );
        if let Some(idle_timeout) = idle_timeout {
            service.sse_idle_timeout = idle_timeout;
        }
        service.sse_connect_timeout = std::time::Duration::from_secs(2);
        service.heartbeat_interval = std::time::Duration::from_millis(100);
        let service = Arc::new(service);
        Self {
            service,
            state,
            store,
            mock,
            daemon_calls,
            dir,
            server,
        }
    }

    async fn finish(self) {
        let Self {
            service,
            state,
            store,
            dir,
            server,
            ..
        } = self;
        drop(service);
        server.abort();
        match server.await {
            Ok(result) => result.expect("remote mock server completes successfully"),
            Err(error) if error.is_cancelled() => tracing::debug!("remote mock server stopped"),
            Err(error) => panic!("remote mock server panicked: {error}"),
        }
        drop(state);
        drop(store);
        if let Err(error) = tokio::fs::remove_dir_all(&dir).await {
            tracing::warn!(path = %dir.display(), %error, "remote test cleanup failed");
        }
    }
}

#[tokio::test]
async fn silent_suffix_rule_drops_only_browser_replay_hints() {
    use crate::capture::{CaptureOrigin, CaptureService};
    use axum::http::StatusCode;

    let refresh_started = Arc::new(tokio::sync::Notify::new());
    let finish_refresh = Arc::new(tokio::sync::Notify::new());
    let started = refresh_started.clone();
    let finish = finish_refresh.clone();
    let harness = Harness::new("capture_suffix_route", |router| {
        router
            .route(
                "/api/v1/auth/refresh",
                post(move || {
                    let started = started.clone();
                    let finish = finish.clone();
                    async move {
                        started.notify_one();
                        finish.notified().await;
                        StatusCode::UNAUTHORIZED
                    }
                }),
            )
            .route(
                "/api/v1/tasks/dispatch",
                post(
                    |State(state): State<Arc<RemoteMockState>>,
                     axum::Json(request): axum::Json<Value>| async move {
                        state.commands.lock().await.push(request.clone());
                        let (status, body) = match request["url"].as_str() {
                            Some("https://example.test/offline.zip") => (
                                StatusCode::CONFLICT,
                                json!({"code": "target_device_offline"}),
                            ),
                            Some("https://example.test/proxy.zip") => (
                                StatusCode::NOT_FOUND,
                                json!({"message": "proxy has no upstream route"}),
                            ),
                            _ => (
                                StatusCode::OK,
                                json!({
                                    "id": "routed-task",
                                    "url": request["url"],
                                    "fromDevice": request["deviceId"],
                                    "toDevice": request["toDevice"],
                                    "status": "pending",
                                }),
                            ),
                        };
                        (status, axum::Json(body))
                    },
                ),
            )
    })
    .await;
    let events = harness.service.events.clone();
    events.publish(AgentEvent::CloudDevicesChanged(vec![device(json!({
        "id": "phone-roster-row",
        "deviceId": "phone",
        "name": "Phone",
    }))]));
    events.publish(AgentEvent::PreferencesChanged(
        fluxdown_protocol::AgentPreferencesDto {
            revision: 1,
            values: [
                ("download.silent_download".to_owned(), json!(true)),
                (
                    "download.capture_device_rules".to_owned(),
                    json!("pdf,zip=cloud:phone"),
                ),
            ]
            .into(),
        },
    ));
    let daemon = harness.service.daemon.clone();
    let shell = crate::shell::ShellState::new(
        crate::shell::TrayAvailability::Unavailable(
            fluxdown_protocol::TrayUnavailableReason::NotBuilt,
        ),
        daemon.clone(),
        events.clone(),
    );
    let capture = Arc::new(
        CaptureService::new(daemon, events, shell).with_dispatch(harness.service.clone(), None),
    );
    let mut frames = harness.service.events.subscribe();
    let url = "https://example.test/file.zip";
    let referer = "https://example.test/source-page";
    let request = serde_json::from_value(json!({
        "url": url,
        "fileSize": -1,
        "referrer": referer,
        "headers": { "User-Agent": "fallback UA" },
        "routingHints": { "pageReferrer": true, "fallbackUserAgent": true },
    }))
    .unwrap();
    let receipt = capture
        .submit(request, CaptureOrigin::External)
        .await
        .unwrap();
    assert_eq!(receipt["dispatchedCount"], 1);
    assert_eq!(receipt["transactionIds"], json!([null]));
    assert!(capture.list().await.is_empty());
    while !frames.is_empty() {
        let frame = frames.try_recv().expect("silent capture event");
        assert!(!matches!(
            &frame.event,
            fluxdown_protocol::ServiceEvent::Agent(AgentEvent::PendingCapturesChanged(_))
        ));
    }

    let request = serde_json::from_value(json!({
        "url": url,
        "referrer": referer,
        "headers": { "Referer": referer, "User-Agent": "fallback UA" },
        "routingHints": { "pageReferrer": true, "fallbackUserAgent": true },
    }))
    .unwrap();
    capture
        .submit(request, CaptureOrigin::External)
        .await
        .unwrap();
    let pending = capture.list().await;
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].referrer, referer);
    assert_eq!(
        pending[0].routing_error.as_deref(),
        Some("captureRoutingContextRequired")
    );
    let offline_url = "https://example.test/offline.zip";
    let proxy_url = "https://example.test/proxy.zip";
    let requests = [offline_url, proxy_url]
        .into_iter()
        .map(|url| serde_json::from_value(json!({"url": url})).unwrap())
        .collect();
    let receipt = capture
        .submit_many(requests, CaptureOrigin::External)
        .await
        .unwrap();
    let pending = capture.list().await;
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[1].url, offline_url);
    assert_eq!(
        receipt["transactionIds"],
        json!([pending[1].transaction_id, null])
    );
    assert_eq!(receipt["pendingCount"], 1);
    assert_eq!(receipt["uncertainCount"], 1);
    assert_eq!(
        *harness.mock.commands.lock().await,
        [url, offline_url, proxy_url].map(|url| json!({
            "deviceId": "device-1",
            "toDevice": "phone",
            "url": url,
            "fileName": null,
            "saveDir": null,
        }))
    );
    // Expire the next capture's budget while credential refresh is in flight,
    // before any task POST can be constructed. Keep its confirmation available.
    harness
        .state
        .lock()
        .await
        .credentials
        .as_mut()
        .unwrap()
        .expires_at_unix = 1;
    let refresh_url = "https://example.test/after-refresh.zip";
    let capture_job = {
        let capture = capture.clone();
        tokio::spawn(async move {
            let request = serde_json::from_value(json!({"url": refresh_url})).unwrap();
            capture
                .submit(request, CaptureOrigin::External)
                .await
                .unwrap()
        })
    };
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        refresh_started.notified(),
    )
    .await
    .expect("capture started credential refresh");
    // A user confirmation on the live gateway waits on the same refresh.
    // Neither route has crossed the task POST boundary when the budget expires.
    let id = &pending[1].transaction_id;
    let receipt = {
        let manual = capture.resolve_routed(id, "cloud:phone".to_owned(), None, false);
        tokio::pin!(manual);
        assert!(futures_util::poll!(&mut manual).is_pending());
        tokio::time::pause();
        tokio::time::advance(std::time::Duration::from_secs(25)).await;
        let receipt = capture_job.await.unwrap();
        let result = manual.await;
        tokio::time::resume();
        assert!(matches!(
            result,
            Err(crate::capture::CaptureError::NotDelivered)
        ));
        receipt
    };
    harness.service.events.inspect(|snapshot| {
        assert!(
            snapshot
                .pending_captures
                .iter()
                .any(|row| &row.transaction_id == id)
        );
    });
    assert_eq!(harness.mock.commands.lock().await.len(), 3);
    let pending = capture.list().await;
    let row = pending.iter().find(|row| row.url == refresh_url).unwrap();
    assert_eq!(receipt["transactionIds"], json!([row.transaction_id]));
    assert_eq!(receipt["pendingCount"], 1);
    assert_eq!(receipt["uncertainCount"], 0);
    assert!(
        harness
            .mock
            .commands
            .lock()
            .await
            .iter()
            .all(|request| request["url"] != refresh_url)
    );
    finish_refresh.notify_one();
    drop(capture);
    harness.finish().await;
}

#[tokio::test]
async fn worker_reconnects_sse_and_renews_presence_after_disconnect() {
    let harness = Harness::new("worker", |router| {
        router
            .route("/api/v1/tasks/remote", get(mock_remote_snapshot))
            .route("/api/v1/tasks/events", get(mock_remote_events))
            .route("/api/v1/tasks/presence", post(mock_presence))
    })
    .await;
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(harness.service.clone().run(cancel.clone()));
    let mock = harness.mock.clone();
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        while mock.snapshots.load(Ordering::SeqCst) < 2
            || mock.events.load(Ordering::SeqCst) < 2
            || mock.presence.load(Ordering::SeqCst) < 2
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("remote worker reconnected SSE and heartbeat");
    cancel.cancel();
    worker.await.expect("join remote worker");
    harness.finish().await;
}

/// 只发响应头、之后一直沉默的 SSE：模拟合盖唤醒 / NAT 静默断流的半开连接。
async fn silent_events() -> impl IntoResponse {
    let body = Body::from_stream(futures_util::stream::pending::<
        Result<axum::body::Bytes, std::convert::Infallible>,
    >());
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "text/event-stream")],
        body,
    )
}

async fn live_events(State(state): State<Arc<RemoteMockState>>) -> impl IntoResponse {
    state.events.fetch_add(1, Ordering::SeqCst);
    silent_events().await
}

async fn online_roster(State(state): State<Arc<RemoteMockState>>) -> impl IntoResponse {
    state.rosters.fetch_add(1, Ordering::SeqCst);
    axum::Json(json!({"devices": [{
        "id": "d1", "deviceId": "device-1", "isCurrent": true,
        "isOnline": state.presence.load(Ordering::SeqCst) > 0
    }]}))
}

fn connection_state(service: &RemoteTaskService) -> fluxdown_protocol::CloudConnectionDto {
    let fluxdown_protocol::SnapshotBody::Agent(snapshot) = service.events.snapshot().body else {
        panic!("agent snapshot");
    };
    snapshot.cloud_connection
}

async fn wait_until(mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(std::time::Duration::from_secs(8), async {
        while !condition() {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("lifecycle condition");
}

#[tokio::test]
async fn snapshot_failure_does_not_block_sse_and_snapshot_recovers_without_reconnect() {
    async fn snapshot(State(state): State<Arc<RemoteMockState>>) -> axum::response::Response {
        if state.snapshots.fetch_add(1, Ordering::SeqCst) == 0 {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        axum::Json(json!({"tasks": [{"id": "recovered", "url": "https://example.test/a", "fromDevice": "device-1", "toDevice": "device-2", "status": "completed"}]})).into_response()
    }
    let harness = Harness::new("snapshot_recovery", |router| {
        router
            .route("/api/v1/tasks/events", get(live_events))
            .route("/api/v1/tasks/remote", get(snapshot))
            .route("/api/v1/tasks/presence", post(mock_presence))
            .route("/api/v1/devices", get(online_roster))
    })
    .await;
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(harness.service.clone().run(cancel.clone()));
    wait_until(|| {
        connection_state(&harness.service).state
            == fluxdown_protocol::CloudConnectionState::Connected
    })
    .await;
    wait_until(|| {
        let fluxdown_protocol::SnapshotBody::Agent(snapshot) =
            harness.service.events.snapshot().body
        else {
            return false;
        };
        snapshot
            .remote_tasks
            .iter()
            .any(|task| task.id == "recovered")
            && snapshot
                .cloud_devices
                .iter()
                .any(|device| device.is_current && device.is_online)
    })
    .await;
    assert_eq!(harness.mock.events.load(Ordering::SeqCst), 1);
    assert!(harness.mock.snapshots.load(Ordering::SeqCst) >= 2);
    cancel.cancel();
    worker.await.expect("worker joined");
    assert_eq!(
        connection_state(&harness.service).state,
        fluxdown_protocol::CloudConnectionState::Disconnected
    );
    harness.finish().await;
}

#[tokio::test]
async fn slow_snapshot_does_not_block_heartbeat_or_logout_and_cannot_write_back() {
    async fn blocked_snapshot(State(state): State<Arc<RemoteMockState>>) -> impl IntoResponse {
        state.snapshots.fetch_add(1, Ordering::SeqCst);
        state.snapshot_ready.notified().await;
        axum::Json(
            json!({"tasks": [{"id": "old-account", "url": "https://example.test/a", "status": "completed"}]}),
        )
    }
    let harness = Harness::new("slow_business", |router| {
        router
            .route("/api/v1/tasks/events", get(live_events))
            .route("/api/v1/tasks/remote", get(blocked_snapshot))
            .route("/api/v1/tasks/presence", post(mock_presence))
    })
    .await;
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(harness.service.clone().run(cancel.clone()));
    wait_until(|| {
        harness.mock.snapshots.load(Ordering::SeqCst) == 1
            && harness.mock.presence.load(Ordering::SeqCst) >= 3
    })
    .await;
    tokio::time::timeout(
        std::time::Duration::from_secs(1),
        harness.service.cloud.clear_session(),
    )
    .await
    .expect("bounded logout")
    .expect("logout");
    wait_until(|| {
        connection_state(&harness.service).state
            == fluxdown_protocol::CloudConnectionState::Disconnected
    })
    .await;
    harness.mock.snapshot_ready.notify_one();
    cancel.cancel();
    tokio::time::timeout(std::time::Duration::from_secs(1), worker)
        .await
        .expect("bounded cancellation")
        .expect("joined worker");
    assert!(harness.service.tasks().await.is_empty());
    let persisted = harness.store.load().await.expect("read persisted state");
    assert!(persisted.credentials.is_none());
    assert!(persisted.remote_tasks.is_empty());
    harness.finish().await;
}

#[tokio::test]
async fn missing_response_headers_timeout_and_manual_retry_wakes_backoff() {
    async fn no_headers(State(state): State<Arc<RemoteMockState>>) -> impl IntoResponse {
        state.events.fetch_add(1, Ordering::SeqCst);
        std::future::pending::<()>().await;
        StatusCode::OK
    }
    let harness = Harness::new("headers_timeout", |router| {
        router.route("/api/v1/tasks/events", get(no_headers))
    })
    .await;
    // 本用例只测 SSE 响应头超时：预先进入 WebSocket 回退期，不探测 ws。
    *harness
        .service
        .ws_fallback_until
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        Some(std::time::Instant::now() + super::WS_FALLBACK_STICKY);
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(harness.service.clone().run(cancel.clone()));
    wait_until(|| connection_state(&harness.service).last_error.is_some()).await;
    assert_eq!(harness.mock.events.load(Ordering::SeqCst), 1);
    assert_eq!(harness.mock.presence.load(Ordering::SeqCst), 0);
    assert_eq!(
        connection_state(&harness.service).state,
        fluxdown_protocol::CloudConnectionState::Reconnecting
    );
    assert!(
        connection_state(&harness.service)
            .last_error
            .unwrap()
            .contains("headers timeout")
    );
    harness.service.request_reconnect();
    tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while harness.mock.events.load(Ordering::SeqCst) < 2 {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("manual retry bypasses 5s backoff");
    cancel.cancel();
    tokio::time::timeout(std::time::Duration::from_secs(1), worker)
        .await
        .expect("cancel headers wait")
        .expect("joined worker");
    harness.finish().await;
}

#[tokio::test]
async fn missing_presence_connection_requests_resync_without_network_error() {
    async fn missing_presence() -> impl IntoResponse {
        (
            StatusCode::CONFLICT,
            axum::Json(json!({
                "code": "presence_connection_missing",
                "message": "Reconnect the task event stream"
            })),
        )
    }
    let harness = Harness::new("presence_missing", |router| {
        router.route("/api/v1/tasks/presence", post(missing_presence))
    })
    .await;
    let result = harness
        .service
        .heartbeat_loop(
            &tokio::sync::Notify::new(),
            harness.service.cloud.request_epoch(),
            None,
        )
        .await;
    assert!(matches!(result, Ok(SseEnd::Resync)));
    harness.finish().await;
}

#[tokio::test]
async fn full_event_queue_backpressures_without_discarding_commands() {
    async fn burst() -> impl IntoResponse {
        let mut payload = "data: {\"type\":\"ignored\"}\n\n".repeat(super::SSE_QUEUE_CAPACITY);
        for action in ["pause", "resume", "delete"] {
            payload.push_str(&format!(
                    "data: {{\"type\":\"task.command\",\"action\":\"{action}\",\"taskId\":\"r1\",\"commandId\":\"{action}\",\"deleteFiles\":true}}\n\n"
                ));
        }
        let stream = futures_util::StreamExt::chain(
            futures_util::stream::once(async move {
                Ok::<_, std::convert::Infallible>(axum::body::Bytes::from(payload))
            }),
            futures_util::stream::pending(),
        );
        (
            [(header::CONTENT_TYPE, "text/event-stream")],
            Body::from_stream(stream),
        )
    }
    let harness = Harness::new("queue_backpressure", |router| {
        router.route("/api/v1/tasks/events", get(burst))
    })
    .await;
    let response = harness
        .service
        .cloud
        .remote_events("device-1")
        .await
        .expect("SSE");
    let (sender, mut receiver) = tokio::sync::mpsc::channel(super::SSE_QUEUE_CAPACITY);
    let capacity = sender.clone();
    let roster = tokio::sync::Notify::new();
    let stop_reading = CancellationToken::new();
    let mut reader = Box::pin(harness.service.read_stream(
        response,
        sender,
        &roster,
        harness.service.cloud.request_epoch(),
        &stop_reading,
    ));
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        tokio::select! {
            result = &mut reader => panic!("queue overflow must not discard commands: {result:?}"),
            () = async {
                while capacity.capacity() != 0 {
                    tokio::task::yield_now().await;
                }
            } => {}
        }
    })
    .await
    .expect("queue filled");
    let max_queued_payload = receiver.len() * super::MAX_SSE_LINE_BYTES;
    assert_eq!(max_queued_payload, 16 * 1024 * 1024);
    // A failed heartbeat asks the reader to stop, but cannot drop its pending
    // send or the remaining commands from the chunk it has already received.
    stop_reading.cancel();
    let mut reader_ended = false;
    for index in 0..super::SSE_QUEUE_CAPACITY + 3 {
        let line = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                tokio::select! {
                    result = &mut reader, if !reader_ended => {
                        assert!(matches!(result, Ok(SseEnd::Resync)));
                        reader_ended = true;
                    }
                    line = receiver.recv() => break line.expect("queued event"),
                }
            }
        })
        .await
        .expect("business queue drains");
        if index >= super::SSE_QUEUE_CAPACITY {
            let command: Value = serde_json::from_slice(&line).expect("command");
            let action = ["pause", "resume", "delete"][index - super::SSE_QUEUE_CAPACITY];
            assert_eq!(command["commandId"], action);
            assert_eq!(command["action"], action);
            assert_eq!(command["deleteFiles"], true);
        }
    }
    if !reader_ended {
        assert!(matches!(reader.as_mut().await, Ok(SseEnd::Resync)));
    }
    drop(reader);
    drop(capacity);
    drop(receiver);
    harness.finish().await;
}

#[tokio::test]
async fn consume_drains_commands_before_resync_or_eof_from_the_same_chunk() {
    for ending in ["", "data: {\"type\":\"resync\"}\n\n"] {
        let mut payload = String::new();
        for action in ["pause", "resume", "delete"] {
            payload.push_str(&format!(
                    "data: {{\"type\":\"task.command\",\"action\":\"{action}\",\"taskId\":\"r1\",\"toDevice\":\"device-1\",\"commandId\":\"{action}\",\"deleteFiles\":true}}\n\n"
                ));
        }
        payload.push_str(ending);
        let harness = Harness::with_daemon("terminal_fifo", move |router| {
            command_mock(router)
                .route(
                    "/api/v1/tasks/events",
                    get(move || {
                        let payload = payload.clone();
                        async move { ([(header::CONTENT_TYPE, "text/event-stream")], payload) }
                    }),
                )
                .route("/api/v1/tasks/presence", post(mock_presence))
        })
        .await;
        seed_daemon_tasks(&harness, vec![local_task("l1", 1)]);
        bind(&harness, "r1", "l1").await;
        let response = harness
            .service
            .cloud
            .remote_events("device-1")
            .await
            .expect("SSE");
        let cancel = CancellationToken::new();
        let (mut events, _) = harness.service.events.subscribe_and_snapshot();
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            harness
                .service
                .consume_events(response, &cancel, &mut events),
        )
        .await
        .expect("accepted commands drain before reconnect");
        if ending.is_empty() {
            assert!(matches!(result, Err(RemoteError::Protocol(_))));
        } else {
            assert!(matches!(result, Ok(SseEnd::Resync)));
        }
        let calls = harness.daemon_calls.lock().await.clone();
        let methods: Vec<_> = calls.iter().map(|(method, _)| method.as_str()).collect();
        assert_eq!(
            methods,
            [
                fluxdown_protocol::method::DAEMON_TASK_PAUSE,
                fluxdown_protocol::method::DAEMON_TASK_RESUME,
                fluxdown_protocol::method::DAEMON_TASK_DELETE,
            ]
        );
        assert_eq!(daemon_deletes(&harness).await, [("l1".to_owned(), true)]);
        harness.finish().await;
    }
}

fn ws_text(value: Value) -> axum::extract::ws::Message {
    axum::extract::ws::Message::text(value.to_string())
}

async fn mock_ws(
    State(state): State<Arc<RemoteMockState>>,
    headers: HeaderMap,
    axum::extract::Query(query): axum::extract::Query<std::collections::HashMap<String, String>>,
    ws: axum::extract::ws::WebSocketUpgrade,
) -> axum::response::Response {
    state.ws_connects.fetch_add(1, Ordering::SeqCst);
    let bearer = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned);
    state
        .ws_requests
        .lock()
        .await
        .push((bearer, query.get("deviceId").cloned()));
    let mode = *state
        .ws_mode
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    ws.on_upgrade(move |socket| run_mock_socket(socket, state, mode))
}

/// 旧令牌 401，刷新后的令牌 `fresh` 才升级。
async fn mock_ws_fresh_only(
    State(state): State<Arc<RemoteMockState>>,
    headers: HeaderMap,
    query: axum::extract::Query<std::collections::HashMap<String, String>>,
    ws: axum::extract::ws::WebSocketUpgrade,
) -> axum::response::Response {
    let fresh = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        == Some("Bearer fresh");
    if !fresh {
        state.ws_unauthorized.fetch_add(1, Ordering::SeqCst);
        return StatusCode::UNAUTHORIZED.into_response();
    }
    mock_ws(State(state), headers, query, ws).await
}

async fn mock_ws_missing(State(state): State<Arc<RemoteMockState>>) -> StatusCode {
    state.ws_connects.fetch_add(1, Ordering::SeqCst);
    StatusCode::NOT_FOUND
}

async fn mock_refresh(State(state): State<Arc<RemoteMockState>>) -> impl IntoResponse {
    state.refreshes.fetch_add(1, Ordering::SeqCst);
    axum::Json(json!({
        "accessToken": "fresh",
        "refreshToken": "fresh-refresh",
        "expiresIn": 3600,
        "user": {
            "id": "u1", "email": "user@example.com", "nickname": "User",
            "plan": "free", "status": "active", "createdAt": ""
        },
        "entitlements": {},
        "device": {
            "id": "row1", "deviceId": "device-1", "name": "Desktop",
            "createdAt": "", "lastSeenAt": ""
        }
    }))
}

/// 发完 Close 后与真实服务端一样等对端 Close 或短超时再丢弃 socket，避免提前 RST。
async fn linger_until_peer_closes(socket: &mut axum::extract::ws::WebSocket) {
    let drained = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        while let Some(Ok(_)) = socket.recv().await {}
    })
    .await;
    tracing::debug!(timed_out = drained.is_err(), "mock socket linger finished");
}

async fn mock_ws_hang(State(state): State<Arc<RemoteMockState>>) -> StatusCode {
    state.ws_connects.fetch_add(1, Ordering::SeqCst);
    std::future::pending::<()>().await;
    StatusCode::OK
}

async fn run_mock_socket(
    mut socket: axum::extract::ws::WebSocket,
    state: Arc<RemoteMockState>,
    mode: WsMode,
) {
    use axum::extract::ws::Message as WsMessage;
    let mut opening = Vec::new();
    match mode {
        WsMode::KickedOnConnect => opening.push(ws_text(
            json!({"type": "presence.kicked", "deviceId": "device-1"}),
        )),
        WsMode::CommandsThenClose | WsMode::CommandsThenResync => {
            opening.push(WsMessage::Binary(vec![1, 2, 3].into()));
            for action in ["pause", "resume", "delete"] {
                opening.push(ws_text(json!({
                    "type": "task.command", "action": action, "taskId": "r1",
                    "toDevice": "device-1", "commandId": action, "deleteFiles": true
                })));
            }
            if mode == WsMode::CommandsThenResync {
                opening.push(ws_text(json!({"type": "resync"})));
            }
            opening.push(WsMessage::Close(None));
        }
        WsMode::CloseBeforePong => opening.push(WsMessage::Close(None)),
        WsMode::Burst => {
            for index in 0..super::SSE_QUEUE_CAPACITY + 8 {
                opening.push(ws_text(json!({
                    "type": "task.command",
                    "action": if index % 2 == 0 { "pause" } else { "resume" },
                    "taskId": "r1", "toDevice": "device-1",
                    "commandId": format!("burst-{index}")
                })));
            }
        }
        _ => {}
    }
    for message in opening {
        if socket.send(message).await.is_err() {
            return;
        }
    }
    if matches!(
        mode,
        WsMode::CommandsThenClose | WsMode::CommandsThenResync | WsMode::CloseBeforePong
    ) {
        linger_until_peer_closes(&mut socket).await;
        return;
    }
    let mut pings_on_connection = 0_usize;
    loop {
        tokio::select! {
            () = state.ws_release.notified() => {
                let presence = ws_text(json!({"type": "presence", "deviceId": "device-2", "online": true}));
                if socket.send(presence).await.is_err() {
                    return;
                }
            }
            message = socket.recv() => {
                let Some(Ok(WsMessage::Text(text))) = message else {
                    if matches!(message, Some(Ok(_))) {
                        continue;
                    }
                    return;
                };
                let is_ping = serde_json::from_str::<Value>(text.as_str())
                    .is_ok_and(|frame| frame["type"] == "ping");
                if !is_ping {
                    continue;
                }
                state.ws_pings.fetch_add(1, Ordering::SeqCst);
                pings_on_connection += 1;
                let pong = ws_text(json!({"type": "pong"}));
                let (replies, finished) = match mode {
                    WsMode::Silent => (Vec::new(), false),
                    WsMode::LimitOnPing => (
                        vec![
                            ws_text(json!({"type": "error", "code": "online_device_limit", "message": "too many online devices"})),
                            WsMessage::Close(None),
                        ],
                        true,
                    ),
                    WsMode::MissingOnPing => (
                        vec![
                            ws_text(json!({"type": "error", "code": "presence_connection_missing", "message": "reconnect"})),
                            WsMessage::Close(None),
                        ],
                        true,
                    ),
                    WsMode::CloseAfterFirstPong if pings_on_connection == 1 => {
                        (vec![pong, WsMessage::Close(None)], true)
                    }
                    _ => (vec![pong], false),
                };
                for reply in replies {
                    if socket.send(reply).await.is_err() {
                        return;
                    }
                }
                if finished {
                    linger_until_peer_closes(&mut socket).await;
                    return;
                }
            }
        }
    }
}

/// 除 `/tasks/ws` 外的共用路由；`events` / `presence` 是回退通道的探针，WebSocket 可用时不应被触碰。
fn ws_probes(router: Router<Arc<RemoteMockState>>) -> Router<Arc<RemoteMockState>> {
    router
        .route("/api/v1/tasks/remote", get(mock_remote_snapshot))
        .route("/api/v1/devices", get(online_roster))
        .route("/api/v1/tasks/events", get(live_events))
        .route("/api/v1/tasks/presence", post(mock_presence))
}

fn ws_mock(router: Router<Arc<RemoteMockState>>) -> Router<Arc<RemoteMockState>> {
    ws_probes(router).route("/api/v1/tasks/ws", get(mock_ws))
}

fn set_ws_mode(harness: &Harness, mode: WsMode) {
    *harness
        .mock
        .ws_mode
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) = mode;
}

async fn wait_connected(harness: &Harness) {
    wait_until(|| {
        connection_state(&harness.service).state
            == fluxdown_protocol::CloudConnectionState::Connected
    })
    .await;
}

#[tokio::test]
async fn socket_channel_heartbeats_inside_the_connection_without_http_requests() {
    let harness = Harness::new("ws_healthy", ws_mock).await;
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(harness.service.clone().run(cancel.clone()));
    wait_connected(&harness).await;
    // 心跳间隔 100ms：多个周期内全部走连接内的 ping / pong。
    wait_until(|| harness.mock.ws_pings.load(Ordering::SeqCst) >= 4).await;
    let mock = &harness.mock;
    assert_eq!(mock.ws_connects.load(Ordering::SeqCst), 1);
    assert_eq!(mock.events.load(Ordering::SeqCst), 0, "no SSE fallback");
    assert_eq!(mock.presence.load(Ordering::SeqCst), 0, "no HTTP heartbeat");
    assert_eq!(
        mock.rosters.load(Ordering::SeqCst),
        1,
        "roster is fetched once when presence is established, not per heartbeat"
    );
    assert_eq!(
        *mock.ws_requests.lock().await,
        [(
            Some("Bearer access".to_owned()),
            Some("device-1".to_owned())
        )]
    );
    // `presence` 事件帧才会再触发名册刷新。
    mock.ws_release.notify_one();
    wait_until(|| mock.rosters.load(Ordering::SeqCst) >= 2).await;
    assert_eq!(mock.presence.load(Ordering::SeqCst), 0);
    assert_eq!(mock.events.load(Ordering::SeqCst), 0);
    assert_eq!(
        harness.service.ws_unusable_streak.load(Ordering::Relaxed),
        0
    );
    assert_eq!(mock.ws_connects.load(Ordering::SeqCst), 1);
    assert_eq!(
        connection_state(&harness.service).state,
        fluxdown_protocol::CloudConnectionState::Connected
    );
    cancel.cancel();
    worker.await.expect("joined worker");
    harness.finish().await;
}

#[tokio::test]
async fn socket_online_device_limit_frame_waits_for_a_free_slot() {
    let harness = Harness::new("ws_limit", ws_mock).await;
    set_ws_mode(&harness, WsMode::LimitOnPing);
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(harness.service.clone().run(cancel.clone()));
    wait_until(|| {
        connection_state(&harness.service).last_error_reason
            == Some(fluxdown_protocol::ErrorReason::OnlineDeviceLimit)
    })
    .await;
    assert_eq!(
        connection_state(&harness.service).state,
        fluxdown_protocol::CloudConnectionState::Reconnecting
    );
    // 固定 30 秒等待，不指数退避；手动重连才提前重试。
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(harness.mock.ws_connects.load(Ordering::SeqCst), 1);
    harness.service.request_reconnect();
    wait_until(|| harness.mock.ws_connects.load(Ordering::SeqCst) >= 2).await;
    assert_eq!(harness.mock.events.load(Ordering::SeqCst), 0);
    // 服务端 error 帧是有效应答，不计入「通道不可用」。
    assert_eq!(
        harness.service.ws_unusable_streak.load(Ordering::Relaxed),
        0
    );
    cancel.cancel();
    worker.await.expect("joined worker");
    harness.finish().await;
}

#[tokio::test]
async fn socket_presence_missing_frame_reconnects_quickly_without_error() {
    let harness = Harness::new("ws_missing", ws_mock).await;
    set_ws_mode(&harness, WsMode::MissingOnPing);
    let (mut frames, _) = harness.service.events.subscribe_and_snapshot();
    let started = std::time::Instant::now();
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(harness.service.clone().run(cancel.clone()));
    // RESYNC_PAUSE（1s）后自动重连，无需手动唤醒，更不能走 RETRY_DELAYS[0]（5s）。
    wait_until(|| harness.mock.ws_connects.load(Ordering::SeqCst) >= 2).await;
    assert!(
        started.elapsed() < std::time::Duration::from_secs(3),
        "reconnected after {:?}",
        started.elapsed()
    );
    // 窗口内从未投影过带错误的连接状态。
    let mut projected = 0_usize;
    loop {
        match frames.try_recv() {
            Ok(frame) => {
                if let fluxdown_protocol::ServiceEvent::Agent(AgentEvent::CloudConnectionChanged(
                    connection,
                )) = &frame.event
                {
                    projected += 1;
                    assert_eq!(connection.last_error, None, "{connection:?}");
                    assert_eq!(connection.last_error_reason, None, "{connection:?}");
                }
            }
            Err(tokio::sync::broadcast::error::TryRecvError::Lagged(_)) => {}
            Err(_) => break,
        }
    }
    assert!(projected >= 1, "connection states were projected");
    cancel.cancel();
    worker.await.expect("joined worker");
    harness.finish().await;
}

#[tokio::test]
async fn expired_sse_fallback_reconnects_and_probes_websocket_again() {
    let harness = Harness::new("ws_fallback_expiry", ws_mock).await;
    // 注入很短的回退期：先走 SSE，到期后的下一次心跳成功即 Resync 并重新探测 WebSocket。
    *harness
        .service
        .ws_fallback_until
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner) =
        Some(std::time::Instant::now() + std::time::Duration::from_millis(400));
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(harness.service.clone().run(cancel.clone()));
    wait_until(|| harness.mock.events.load(Ordering::SeqCst) >= 1).await;
    assert_eq!(harness.mock.ws_connects.load(Ordering::SeqCst), 0);
    wait_until(|| harness.mock.ws_connects.load(Ordering::SeqCst) >= 1).await;
    wait_connected(&harness).await;
    wait_until(|| harness.mock.ws_pings.load(Ordering::SeqCst) >= 1).await;
    assert_eq!(harness.mock.events.load(Ordering::SeqCst), 1);
    assert!(!harness.service.ws_fallback_active());
    cancel.cancel();
    worker.await.expect("joined worker");
    harness.finish().await;
}

/// 逐次等到第 `failures` 次「通道不可用」被记账后手动重连（避免退避等待），直到进入粘性回退。
async fn drive_to_unusable_fallback(harness: &Harness) {
    for failure in 1..super::WS_UNUSABLE_THRESHOLD {
        wait_until(|| harness.mock.ws_connects.load(Ordering::SeqCst) >= failure).await;
        wait_until(|| harness.service.ws_unusable_streak.load(Ordering::Relaxed) >= failure).await;
        harness.service.request_reconnect();
    }
    wait_until(|| harness.mock.ws_connects.load(Ordering::SeqCst) >= super::WS_UNUSABLE_THRESHOLD)
        .await;
    wait_until(|| harness.service.ws_fallback_active()).await;
    assert_eq!(
        harness.service.ws_unusable_streak.load(Ordering::Relaxed),
        0,
        "entering fallback resets the streak"
    );
    harness.service.request_reconnect();
    wait_until(|| harness.mock.events.load(Ordering::SeqCst) >= 1).await;
    assert_eq!(
        harness.mock.ws_connects.load(Ordering::SeqCst),
        super::WS_UNUSABLE_THRESHOLD,
        "sticky fallback stops probing WebSocket"
    );
}

#[tokio::test]
async fn repeated_socket_sessions_ending_before_a_pong_fall_back_to_sse() {
    let harness = Harness::new("ws_unusable_close", ws_mock).await;
    set_ws_mode(&harness, WsMode::CloseBeforePong);
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(harness.service.clone().run(cancel.clone()));
    drive_to_unusable_fallback(&harness).await;
    cancel.cancel();
    worker.await.expect("joined worker");
    harness.finish().await;
}

#[tokio::test]
async fn repeated_handshake_header_timeouts_fall_back_to_sse() {
    let mut harness = Harness::new("ws_unusable_timeout", |router| {
        ws_probes(router).route("/api/v1/tasks/ws", get(mock_ws_hang))
    })
    .await;
    Arc::get_mut(&mut harness.service)
        .expect("unshared service")
        .sse_connect_timeout = std::time::Duration::from_millis(300);
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(harness.service.clone().run(cancel.clone()));
    drive_to_unusable_fallback(&harness).await;
    cancel.cancel();
    worker.await.expect("joined worker");
    harness.finish().await;
}

#[tokio::test]
async fn unusable_streak_needs_consecutive_failures_and_resets_on_pong() {
    let harness = Harness::new("ws_streak_unit", |router| router).await;
    let service = &harness.service;
    service.note_ws_unusable("test");
    service.note_ws_unusable("test");
    assert!(!service.ws_fallback_active());
    // 收到 pong 把连续计数清零（read_socket 里的同一操作）。
    service.ws_unusable_streak.store(0, Ordering::Relaxed);
    service.note_ws_unusable("test");
    service.note_ws_unusable("test");
    assert!(!service.ws_fallback_active());
    service.note_ws_unusable("test");
    assert!(service.ws_fallback_active());
    assert_eq!(service.ws_unusable_streak.load(Ordering::Relaxed), 0);
    harness.finish().await;
}

#[tokio::test]
async fn socket_backpressure_keeps_every_command_without_tripping_the_idle_watchdog() {
    let total = super::SSE_QUEUE_CAPACITY + 8;
    // 云端快照里要有这条任务，否则业务循环的首次快照对账会清掉绑定、后续命令就无处执行。
    async fn snapshot_with_task() -> impl IntoResponse {
        axum::Json(json!({"tasks": [{
            "id": "r1", "toDevice": "device-1", "fromDevice": "device-2", "status": "downloading"
        }]}))
    }
    let mut harness = Harness::with_daemon("ws_burst", |router| {
        command_mock(router)
            .route("/api/v1/tasks/ws", get(mock_ws))
            .route("/api/v1/tasks/remote", get(snapshot_with_task))
            .route("/api/v1/devices", get(online_roster))
    })
    .await;
    Arc::get_mut(&mut harness.service)
        .expect("unshared service")
        .sse_idle_timeout = std::time::Duration::from_millis(300);
    set_ws_mode(&harness, WsMode::Burst);
    seed_daemon_tasks(&harness, vec![local_task("l1", 1)]);
    bind(&harness, "r1", "l1").await;
    let socket = harness
        .service
        .cloud
        .remote_socket("device-1")
        .await
        .expect("WebSocket handshake");
    let cancel = CancellationToken::new();
    let (mut events, _) = harness.service.events.subscribe_and_snapshot();
    let controls = |calls: &[(String, Option<Value>)]| {
        calls
            .iter()
            .filter(|(method, _)| {
                method == fluxdown_protocol::method::DAEMON_TASK_PAUSE
                    || method == fluxdown_protocol::method::DAEMON_TASK_RESUME
            })
            .map(|(method, _)| method.clone())
            .collect::<Vec<_>>()
    };
    {
        let consume = harness.service.consume_events_epoch(
            super::EventChannel::Socket(Box::new(socket)),
            &cancel,
            &mut events,
            harness.service.cloud.request_epoch(),
        );
        tokio::pin!(consume);
        let all_applied = async {
            loop {
                if controls(&harness.daemon_calls.lock().await).len() >= total {
                    break;
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        };
        tokio::select! {
            result = &mut consume => panic!("channel ended while draining the burst: {result:?}"),
            applied = tokio::time::timeout(std::time::Duration::from_secs(5), all_applied) => {
                applied.expect("every command is applied");
            }
        }
        // 突发之后只剩 pong：空闲看门狗（300ms）不能被背压期间的停读触发。
        tokio::select! {
            result = &mut consume => panic!("idle watchdog fired after the burst: {result:?}"),
            () = tokio::time::sleep(std::time::Duration::from_millis(900)) => {}
        }
        cancel.cancel();
        assert!(matches!(consume.await, Ok(SseEnd::Cancelled)));
    }
    let methods = controls(&harness.daemon_calls.lock().await);
    let expected: Vec<String> = (0..total)
        .map(|index| {
            if index % 2 == 0 {
                fluxdown_protocol::method::DAEMON_TASK_PAUSE
            } else {
                fluxdown_protocol::method::DAEMON_TASK_RESUME
            }
            .to_owned()
        })
        .collect();
    assert_eq!(methods, expected, "FIFO order, nothing dropped");
    harness.finish().await;
}

#[tokio::test]
async fn socket_presence_kicked_frame_waits_for_a_free_slot() {
    let harness = Harness::new("ws_kicked", ws_mock).await;
    set_ws_mode(&harness, WsMode::KickedOnConnect);
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(harness.service.clone().run(cancel.clone()));
    wait_until(|| {
        connection_state(&harness.service).last_error_reason
            == Some(fluxdown_protocol::ErrorReason::OnlineDeviceLimit)
    })
    .await;
    assert_eq!(
        connection_state(&harness.service).state,
        fluxdown_protocol::CloudConnectionState::Reconnecting
    );
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(harness.mock.ws_connects.load(Ordering::SeqCst), 1);
    harness.service.request_reconnect();
    wait_until(|| harness.mock.ws_connects.load(Ordering::SeqCst) >= 2).await;
    cancel.cancel();
    worker.await.expect("joined worker");
    harness.finish().await;
}

#[tokio::test]
async fn socket_handshake_401_refreshes_once_and_replays() {
    let harness = Harness::new("ws_refresh", |router| {
        ws_probes(router)
            .route("/api/v1/tasks/ws", get(mock_ws_fresh_only))
            .route("/api/v1/auth/refresh", post(mock_refresh))
    })
    .await;
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(harness.service.clone().run(cancel.clone()));
    wait_connected(&harness).await;
    let mock = &harness.mock;
    assert_eq!(mock.ws_unauthorized.load(Ordering::SeqCst), 1);
    assert_eq!(mock.refreshes.load(Ordering::SeqCst), 1);
    assert_eq!(mock.ws_connects.load(Ordering::SeqCst), 1);
    assert_eq!(
        mock.ws_requests.lock().await[0].0.as_deref(),
        Some("Bearer fresh")
    );
    assert_eq!(mock.events.load(Ordering::SeqCst), 0);
    cancel.cancel();
    worker.await.expect("joined worker");
    harness.finish().await;
}

#[tokio::test]
async fn socket_404_falls_back_to_sse_stickily_without_per_heartbeat_roster_fetches() {
    let harness = Harness::new("ws_fallback", |router| {
        ws_probes(router).route("/api/v1/tasks/ws", get(mock_ws_missing))
    })
    .await;
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(harness.service.clone().run(cancel.clone()));
    wait_connected(&harness).await;
    // SSE 回退的 HTTP 心跳多轮成功，名册仍只在 presence 建立时拉了一次。
    wait_until(|| harness.mock.presence.load(Ordering::SeqCst) >= 4).await;
    let mock = &harness.mock;
    assert_eq!(mock.ws_connects.load(Ordering::SeqCst), 1);
    assert_eq!(mock.events.load(Ordering::SeqCst), 1);
    assert_eq!(mock.rosters.load(Ordering::SeqCst), 1);
    // 下一次重连直接走 SSE，不再探测 WebSocket。
    harness.service.request_reconnect();
    wait_until(|| mock.events.load(Ordering::SeqCst) >= 2).await;
    assert_eq!(mock.ws_connects.load(Ordering::SeqCst), 1);
    cancel.cancel();
    worker.await.expect("joined worker");
    harness.finish().await;
}

#[tokio::test]
async fn socket_server_close_reconnects() {
    let harness = Harness::new("ws_close", ws_mock).await;
    set_ws_mode(&harness, WsMode::CloseAfterFirstPong);
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(harness.service.clone().run(cancel.clone()));
    wait_until(|| {
        connection_state(&harness.service)
            .last_error
            .is_some_and(|error| error.contains("closed"))
    })
    .await;
    assert_eq!(
        connection_state(&harness.service).state,
        fluxdown_protocol::CloudConnectionState::Reconnecting
    );
    harness.service.request_reconnect();
    wait_until(|| harness.mock.ws_connects.load(Ordering::SeqCst) >= 2).await;
    assert_eq!(harness.mock.events.load(Ordering::SeqCst), 0);
    cancel.cancel();
    worker.await.expect("joined worker");
    harness.finish().await;
}

#[tokio::test]
async fn silent_socket_hits_the_idle_watchdog() {
    let harness = Harness::with_idle_timeout(
        "ws_idle",
        Some(std::time::Duration::from_millis(400)),
        ws_mock,
    )
    .await;
    set_ws_mode(&harness, WsMode::Silent);
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(harness.service.clone().run(cancel.clone()));
    wait_until(|| {
        connection_state(&harness.service)
            .last_error
            .is_some_and(|error| error.contains("idle timeout"))
    })
    .await;
    assert!(harness.mock.ws_pings.load(Ordering::SeqCst) >= 1);
    cancel.cancel();
    worker.await.expect("joined worker");
    harness.finish().await;
}

#[tokio::test]
async fn socket_consume_drains_commands_before_resync_or_close() {
    for mode in [WsMode::CommandsThenClose, WsMode::CommandsThenResync] {
        let harness =
            Harness::with_daemon("ws_terminal_fifo", |router| command_mock(ws_mock(router))).await;
        set_ws_mode(&harness, mode);
        seed_daemon_tasks(&harness, vec![local_task("l1", 1)]);
        bind(&harness, "r1", "l1").await;
        let socket = harness
            .service
            .cloud
            .remote_socket("device-1")
            .await
            .expect("WebSocket handshake");
        let cancel = CancellationToken::new();
        let (mut events, _) = harness.service.events.subscribe_and_snapshot();
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(3),
            harness.service.consume_events_epoch(
                super::EventChannel::Socket(Box::new(socket)),
                &cancel,
                &mut events,
                harness.service.cloud.request_epoch(),
            ),
        )
        .await
        .expect("accepted commands drain before reconnect");
        if mode == WsMode::CommandsThenClose {
            assert!(matches!(result, Err(RemoteError::Protocol(_))));
        } else {
            assert!(matches!(result, Ok(SseEnd::Resync)));
        }
        let calls = harness.daemon_calls.lock().await.clone();
        let methods: Vec<_> = calls.iter().map(|(method, _)| method.as_str()).collect();
        assert_eq!(
            methods,
            [
                fluxdown_protocol::method::DAEMON_TASK_PAUSE,
                fluxdown_protocol::method::DAEMON_TASK_RESUME,
                fluxdown_protocol::method::DAEMON_TASK_DELETE,
            ]
        );
        assert_eq!(daemon_deletes(&harness).await, [("l1".to_owned(), true)]);
        harness.finish().await;
    }
}

#[test]
fn socket_error_frames_map_to_the_http_heartbeat_outcomes() {
    let limit = super::socket_error_end(
        &json!({"type": "error", "code": "online_device_limit", "message": "full"}),
    )
    .expect_err("limit is an error");
    assert!(limit.is_online_limit());
    let RemoteError::Cloud(cloud) = &limit else {
        panic!("online limit must be a cloud error");
    };
    assert_eq!(cloud.status, Some(403));
    assert_eq!(cloud.message, "full");
    assert!(matches!(
        super::socket_error_end(&json!({"type": "error", "code": "presence_connection_missing"})),
        Ok(SseEnd::Resync)
    ));
    assert!(matches!(
        super::socket_error_end(&json!({"type": "error", "code": "boom"})),
        Err(RemoteError::Protocol(_))
    ));
}

#[tokio::test]
async fn heartbeat_failure_tears_down_sse_and_projects_retryable_error() {
    async fn rejected_presence(State(state): State<Arc<RemoteMockState>>) -> impl IntoResponse {
        let round = state.presence.fetch_add(1, Ordering::SeqCst);
        if round == 0 {
            StatusCode::NO_CONTENT
        } else {
            state.presence_ready.notified().await;
            StatusCode::CONFLICT
        }
    }
    let harness = Harness::new("heartbeat_failure", |router| {
        router
            .route("/api/v1/tasks/events", get(live_events))
            .route("/api/v1/tasks/presence", post(rejected_presence))
            .route("/api/v1/tasks/remote", get(mock_remote_snapshot))
            .route("/api/v1/devices", get(online_roster))
    })
    .await;
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(harness.service.clone().run(cancel.clone()));
    wait_until(|| {
        connection_state(&harness.service).state
            == fluxdown_protocol::CloudConnectionState::Connected
    })
    .await;
    harness.mock.presence_ready.notify_one();
    wait_until(|| {
        connection_state(&harness.service).state
            == fluxdown_protocol::CloudConnectionState::Reconnecting
    })
    .await;
    assert_eq!(
        connection_state(&harness.service).last_error_reason,
        Some(fluxdown_protocol::ErrorReason::CloudUnreachable)
    );
    cancel.cancel();
    worker.await.expect("joined worker");
    harness.finish().await;
}

#[tokio::test]
async fn online_device_limit_waits_without_error_escalation_and_retries_on_request() {
    async fn full(State(state): State<Arc<RemoteMockState>>) -> impl IntoResponse {
        state.events.fetch_add(1, Ordering::SeqCst);
        (
            StatusCode::FORBIDDEN,
            axum::Json(json!({
                "code": "online_device_limit",
                "message": "too many online devices"
            })),
        )
    }
    let harness = Harness::new("online_limit", |router| {
        router.route("/api/v1/tasks/events", get(full))
    })
    .await;
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(harness.service.clone().run(cancel.clone()));
    wait_until(|| {
        connection_state(&harness.service).last_error_reason
            == Some(fluxdown_protocol::ErrorReason::OnlineDeviceLimit)
    })
    .await;
    assert_eq!(
        connection_state(&harness.service).state,
        fluxdown_protocol::CloudConnectionState::Reconnecting
    );
    assert_eq!(harness.mock.events.load(Ordering::SeqCst), 1);
    // 受限等待是固定 30 秒；手动重连立即再试一次，且重试期间不闪回空原因。
    harness.service.request_reconnect();
    wait_until(|| harness.mock.events.load(Ordering::SeqCst) >= 2).await;
    wait_until(|| {
        connection_state(&harness.service).last_error_reason
            == Some(fluxdown_protocol::ErrorReason::OnlineDeviceLimit)
    })
    .await;
    assert_eq!(
        connection_state(&harness.service).state,
        fluxdown_protocol::CloudConnectionState::Reconnecting
    );
    cancel.cancel();
    worker.await.expect("joined worker");
    harness.finish().await;
}

#[tokio::test]
async fn presence_kicked_for_this_device_drops_the_stream_and_waits_for_a_free_slot() {
    async fn kicked_events(State(state): State<Arc<RemoteMockState>>) -> impl IntoResponse {
        state.events.fetch_add(1, Ordering::SeqCst);
        let first = futures_util::stream::once(std::future::ready(
            Ok::<_, std::convert::Infallible>(axum::body::Bytes::from_static(
                b"data: {\"type\":\"presence.kicked\",\"deviceId\":\"device-1\"}\n\n",
            )),
        ));
        let body = Body::from_stream(futures_util::StreamExt::chain(
            first,
            futures_util::stream::pending(),
        ));
        (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/event-stream")],
            body,
        )
    }
    let harness = Harness::new("kicked", |router| {
        router
            .route("/api/v1/tasks/events", get(kicked_events))
            .route("/api/v1/tasks/presence", post(mock_presence))
            .route("/api/v1/tasks/remote", get(mock_remote_snapshot))
            .route("/api/v1/devices", get(online_roster))
    })
    .await;
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(harness.service.clone().run(cancel.clone()));
    wait_until(|| {
        connection_state(&harness.service).last_error_reason
            == Some(fluxdown_protocol::ErrorReason::OnlineDeviceLimit)
    })
    .await;
    assert_eq!(
        connection_state(&harness.service).state,
        fluxdown_protocol::CloudConnectionState::Reconnecting
    );
    // 被踢后不立刻抢回名额：进入 30 秒等待，只有手动重连才提前重试。
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(harness.mock.events.load(Ordering::SeqCst), 1);
    harness.service.request_reconnect();
    wait_until(|| harness.mock.events.load(Ordering::SeqCst) >= 2).await;
    cancel.cancel();
    worker.await.expect("joined worker");
    harness.finish().await;
}

#[tokio::test]
async fn presence_kicked_event_only_ends_the_stream_for_the_targeted_device() {
    let harness = Harness::new("kicked_target", command_mock).await;
    let other = harness
        .service
        .apply_remote_event(json!({"type": "presence.kicked", "deviceId": "device-2"}))
        .await;
    assert!(matches!(other, Ok(None)));
    let own = harness
        .service
        .apply_remote_event(json!({"type": "presence.kicked", "deviceId": "device-1"}))
        .await;
    assert!(matches!(own, Ok(Some(SseEnd::Kicked))));
    harness.finish().await;
}

#[tokio::test]
async fn initial_roster_failure_retries_without_another_presence_event() {
    async fn flaky_roster(State(state): State<Arc<RemoteMockState>>) -> axum::response::Response {
        if state.rosters.fetch_add(1, Ordering::SeqCst) < 1 {
            return StatusCode::SERVICE_UNAVAILABLE.into_response();
        }
        axum::Json(json!({"devices": [{"id": "d1", "deviceId": "device-1", "isCurrent": true, "isOnline": true}]})).into_response()
    }
    let release_retry = Arc::new(tokio::sync::Notify::new());
    let retry_gate = release_retry.clone();
    let mut harness = Harness::new("roster_retry", move |router| {
        router
            .route("/api/v1/tasks/events", get(live_events))
            .route("/api/v1/tasks/presence", post(mock_presence))
            .route("/api/v1/tasks/remote", get(mock_remote_snapshot))
            .route(
                "/api/v1/devices",
                get(move |state| {
                    let retry_gate = retry_gate.clone();
                    async move {
                        let response = flaky_roster(state).await;
                        if response.status().is_success() {
                            retry_gate.notified().await;
                        }
                        response
                    }
                }),
            )
    })
    .await;
    Arc::get_mut(&mut harness.service)
        .expect("unshared service")
        .heartbeat_interval = std::time::Duration::from_secs(60);
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(harness.service.clone().run(cancel.clone()));
    wait_until(|| harness.mock.rosters.load(Ordering::SeqCst) >= 1).await;
    assert_ne!(
        connection_state(&harness.service).state,
        fluxdown_protocol::CloudConnectionState::Connected
    );
    release_retry.notify_one();
    wait_until(|| {
        connection_state(&harness.service).state
            == fluxdown_protocol::CloudConnectionState::Connected
    })
    .await;
    assert_eq!(harness.mock.events.load(Ordering::SeqCst), 1);
    assert_eq!(harness.mock.presence.load(Ordering::SeqCst), 1);
    let fluxdown_protocol::SnapshotBody::Agent(snapshot) = harness.service.events.snapshot().body
    else {
        panic!("agent snapshot");
    };
    assert!(snapshot.cloud_devices[0].is_online);
    cancel.cancel();
    worker.await.expect("joined worker");
    harness.finish().await;
}

#[tokio::test]
async fn worker_revocation_cancels_the_stream_and_finishes_persisting_logout() {
    async fn revoked_events() -> impl IntoResponse {
        (
            [(header::CONTENT_TYPE, "text/event-stream")],
            "data: {\"type\":\"session.revoked\",\"deviceId\":\"device-1\"}\n\n",
        )
    }
    let harness = Harness::new("worker_revocation", |router| {
        router.route("/api/v1/tasks/events", get(revoked_events))
    })
    .await;
    let (mut events, _) = harness.service.events.subscribe_and_snapshot();
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(harness.service.clone().run(cancel.clone()));
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
            loop {
                let frame = events.recv().await.expect("agent event");
                if matches!(frame.event, fluxdown_protocol::ServiceEvent::Agent(AgentEvent::SessionChanged(ref session)) if session.is_none()) {
                    break;
                }
            }
        }).await.expect("revocation disconnects");
    assert!(harness.state.lock().await.credentials.is_none());
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while harness
            .store
            .load()
            .await
            .expect("persisted logout")
            .credentials
            .is_some()
        {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("logout persisted after cancelling revoked scope");
    cancel.cancel();
    worker.await.expect("joined worker");
    harness.finish().await;
}

#[tokio::test]
async fn idle_watchdog_still_expires_while_snapshot_business_is_blocked() {
    async fn blocked_snapshot(State(state): State<Arc<RemoteMockState>>) -> impl IntoResponse {
        state.snapshots.fetch_add(1, Ordering::SeqCst);
        std::future::pending::<()>().await;
        StatusCode::OK
    }
    let harness = Harness::with_idle_timeout(
        "blocked_business_idle",
        Some(std::time::Duration::from_millis(500)),
        |router| {
            router
                .route("/api/v1/tasks/events", get(live_events))
                .route("/api/v1/tasks/remote", get(blocked_snapshot))
                .route("/api/v1/tasks/presence", post(mock_presence))
                .route("/api/v1/devices", get(online_roster))
        },
    )
    .await;
    let cancel = CancellationToken::new();
    let worker = tokio::spawn(harness.service.clone().run(cancel.clone()));
    wait_until(|| {
        connection_state(&harness.service)
            .last_error
            .as_deref()
            .is_some_and(|error| error.contains("idle timeout"))
    })
    .await;
    assert_eq!(harness.mock.snapshots.load(Ordering::SeqCst), 1);
    assert!(harness.mock.presence.load(Ordering::SeqCst) > 1);
    cancel.cancel();
    worker.await.expect("joined worker");
    harness.finish().await;
}

#[tokio::test]
async fn silent_sse_hits_the_idle_watchdog_even_while_periodic_timers_fire() {
    // 空闲阈值大于 1s 的进度上报周期：旧实现每个 tick 都会重建超时而永不触发。
    let harness = Harness::with_idle_timeout(
        "idle",
        Some(std::time::Duration::from_millis(1500)),
        |router| {
            router
                .route("/api/v1/tasks/events", get(silent_events))
                .route("/api/v1/tasks/presence", post(mock_presence))
        },
    )
    .await;
    let service = harness.service.clone();
    let response = service
        .cloud
        .remote_events("device-1")
        .await
        .expect("connect silent SSE");
    let cancel = CancellationToken::new();
    let (mut events, _) = service.events.subscribe_and_snapshot();
    let started = std::time::Instant::now();
    let outcome = tokio::time::timeout(
        std::time::Duration::from_secs(6),
        service.consume_events(response, &cancel, &mut events),
    )
    .await
    .expect("watchdog must end the stream before the test deadline");
    match outcome {
        Err(RemoteError::Protocol(message)) => assert!(message.contains("idle timeout")),
        other => panic!("expected idle timeout, got {other:?}"),
    }
    assert!(started.elapsed() >= std::time::Duration::from_millis(1400));
    drop(service);
    harness.finish().await;
}

#[tokio::test]
async fn resync_event_ends_the_stream_for_a_full_reload() {
    async fn resync_events() -> impl IntoResponse {
        (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/event-stream")],
            "data: {\"type\":\"resync\"}\n\n",
        )
    }
    let harness = Harness::new("resync", |router| {
        router.route("/api/v1/tasks/events", get(resync_events))
    })
    .await;
    let response = harness
        .service
        .cloud
        .remote_events("device-1")
        .await
        .expect("connect SSE");
    let cancel = CancellationToken::new();
    let (mut events, _) = harness.service.events.subscribe_and_snapshot();
    let end = harness
        .service
        .consume_events(response, &cancel, &mut events)
        .await
        .expect("resync is a clean end");
    assert_eq!(end, SseEnd::Resync);
    harness.finish().await;
}

#[tokio::test]
async fn malformed_sse_lines_do_not_tear_down_the_stream() {
    async fn noisy_events() -> impl IntoResponse {
        (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "text/event-stream")],
            "data: not-json\n\ndata: {\"type\":\"task.status\",\"nope\":1}\n\ndata: {\"type\":\"resync\"}\n\n",
        )
    }
    let harness = Harness::new("noisy", |router| {
        router.route("/api/v1/tasks/events", get(noisy_events))
    })
    .await;
    let response = harness
        .service
        .cloud
        .remote_events("device-1")
        .await
        .expect("connect SSE");
    let cancel = CancellationToken::new();
    let (mut events, _) = harness.service.events.subscribe_and_snapshot();
    let end = harness
        .service
        .consume_events(response, &cancel, &mut events)
        .await
        .expect("bad events are skipped");
    assert_eq!(end, SseEnd::Resync);
    harness.finish().await;
}

/// 依次取出已发布的 agent 事件（只保留会话相关的，便于断言顺序）。
fn session_events(
    receiver: &mut tokio::sync::broadcast::Receiver<std::sync::Arc<fluxdown_protocol::EventFrame>>,
) -> Vec<String> {
    let mut seen = Vec::new();
    while let Ok(frame) = receiver.try_recv() {
        if let fluxdown_protocol::ServiceEvent::Agent(event) = frame.event.clone() {
            match event {
                fluxdown_protocol::AgentEvent::SessionRevoked(reason) => {
                    seen.push(format!("revoked:{reason:?}"));
                }
                fluxdown_protocol::AgentEvent::SessionChanged(session) => {
                    seen.push(format!("session:{}", session.is_some()));
                }
                _ => {}
            }
        }
    }
    seen
}

#[tokio::test]
async fn session_revoked_for_this_device_notifies_device_untrusted_before_the_session_clears() {
    let harness = Harness::new("revoked_local", command_mock).await;
    let (mut receiver, _) = harness.service.events.subscribe_and_snapshot();
    harness
        .service
        .apply_remote_event(json!({"type": "session.revoked", "deviceId": "device-1"}))
        .await
        .expect("handle session.revoked");
    assert_eq!(
        session_events(&mut receiver),
        ["revoked:DeviceUntrusted", "session:false"]
    );
    assert!(harness.state.lock().await.credentials.is_none());
    harness.finish().await;
}

#[tokio::test]
async fn an_account_deleted_elsewhere_is_queued_for_removal_on_disk() {
    let harness = Harness::new("revoked_deleted", command_mock).await;
    let session = json!({
        "user": { "id": "u1", "email": "" },
        "device": { "id": "row1", "deviceId": "device-1" }
    });
    let mut state = harness.state.lock().await;
    let credentials = state.credentials.as_mut().expect("signed in");
    credentials.session = Some(serde_json::from_value(session).expect("session"));
    drop(state);
    harness
        .service
        .apply_remote_event(json!({"type": "session.revoked", "reason": "accountDeleted"}))
        .await
        .expect("account deleted");
    let saved = harness.store.load().await.expect("saved state");
    assert!(saved.credentials.is_none());
    assert!(saved.community.forgotten.contains("u1"));
    harness.finish().await;
}

#[tokio::test]
async fn session_revoked_with_password_changed_reason_notifies_password_changed() {
    let harness = Harness::new("revoked_password", command_mock).await;
    let (mut receiver, _) = harness.service.events.subscribe_and_snapshot();
    harness
        .service
        .apply_remote_event(json!({
            "type": "session.revoked",
            "deviceId": "someone-else",
            "reason": "passwordChanged"
        }))
        .await
        .expect("foreign device revoked");
    assert!(session_events(&mut receiver).is_empty());
    assert!(harness.state.lock().await.credentials.is_some());
    harness
        .service
        .apply_remote_event(json!({"type": "session.revoked", "reason": "passwordChanged"}))
        .await
        .expect("revoke all");
    assert_eq!(
        session_events(&mut receiver),
        ["revoked:PasswordChanged", "session:false"]
    );
    harness.finish().await;
}

#[tokio::test]
async fn session_revoked_without_a_device_means_session_expired_and_other_devices_are_ignored() {
    let harness = Harness::new("revoked_all", command_mock).await;
    let (mut receiver, _) = harness.service.events.subscribe_and_snapshot();
    harness
        .service
        .apply_remote_event(json!({"type": "session.revoked", "deviceId": "someone-else"}))
        .await
        .expect("foreign device revoked");
    assert!(session_events(&mut receiver).is_empty());
    assert!(harness.state.lock().await.credentials.is_some());
    harness
        .service
        .apply_remote_event(json!({"type": "session.revoked"}))
        .await
        .expect("revoke all");
    assert_eq!(
        session_events(&mut receiver),
        ["revoked:SessionExpired", "session:false"]
    );
    // 已经登出后再收到撤销：不重复通知。
    harness
        .service
        .apply_remote_event(json!({"type": "session.revoked"}))
        .await
        .expect("revoke again");
    assert!(!session_events(&mut receiver).contains(&"revoked:SessionExpired".to_owned()));
    harness.finish().await;
}

fn command_mock(router: Router<Arc<RemoteMockState>>) -> Router<Arc<RemoteMockState>> {
    router
        .route("/api/v1/tasks/{id}/command", post(mock_command))
        .route("/api/v1/tasks/{id}/status", post(mock_status))
}

async fn seed_remote_task(harness: &Harness, status: &str) {
    harness
        .state
        .lock()
        .await
        .remote_tasks
        .push(remote_task(json!({
            "id": "r1", "toDevice": "device-2", "fromDevice": "device-1", "status": status
        })));
}

#[tokio::test]
async fn repeating_the_same_action_reaches_the_cloud_every_time_but_a_reused_command_id_only_once()
{
    let harness = Harness::new("commands", command_mock).await;
    seed_remote_task(&harness, "downloading").await;
    let pause = |command_id: Option<&str>| RemoteCommandParams {
        task_id: "r1".to_owned(),
        action: RemoteCommandAction::Pause,
        command_id: command_id.map(str::to_owned),
        delete_files: false,
    };
    // pause → pause：缺省 commandId 时每次都是新命令。
    harness
        .service
        .command(pause(None))
        .await
        .expect("first pause");
    harness
        .service
        .command(pause(None))
        .await
        .expect("second pause");
    assert_eq!(harness.mock.commands.lock().await.len(), 2);
    let commands = harness.mock.commands.lock().await.clone();
    assert_ne!(commands[0]["commandId"], commands[1]["commandId"]);
    assert_eq!(commands[0]["action"], "pause");

    // 显式 commandId 幂等：同一个 id 只下发一次。
    harness
        .service
        .command(pause(Some("fixed")))
        .await
        .expect("fixed once");
    harness
        .service
        .command(pause(Some("fixed")))
        .await
        .expect("fixed again");
    assert_eq!(harness.mock.commands.lock().await.len(), 3);
    harness.finish().await;
}

fn local_task(task_id: &str, status: i32) -> TaskDto {
    serde_json::from_value(json!({
        "taskId": task_id, "url": "https://example.com/a", "fileName": "a.bin",
        "saveDir": "/tmp", "status": status, "downloadedBytes": 0, "totalBytes": 0,
        "errorMessage": "", "createdAt": "1", "proxyUrl": "", "queueId": "main", "checksum": ""
    }))
    .expect("local task")
}

fn seed_daemon_tasks(harness: &Harness, tasks: Vec<TaskDto>) {
    harness
        .service
        .events
        .replace_daemon_snapshot(fluxdown_protocol::DaemonSnapshot {
            tasks,
            ..Default::default()
        });
    harness
        .service
        .events
        .publish(AgentEvent::DaemonConnectionChanged(true));
}

async fn bind(harness: &Harness, remote_id: &str, local_id: &str) {
    harness
        .state
        .lock()
        .await
        .remote_bindings
        .insert(remote_id.to_owned(), local_id.to_owned());
}

async fn bound_remote_ids(harness: &Harness) -> Vec<String> {
    let mut ids = harness
        .state
        .lock()
        .await
        .remote_bindings
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    ids.sort();
    ids
}

/// daemon 收到的删除调用：(本机任务 id, deleteFiles)，按任务 id 排序。
async fn daemon_deletes(harness: &Harness) -> Vec<(String, bool)> {
    let mut deletes = harness
        .daemon_calls
        .lock()
        .await
        .iter()
        .filter(|(method, _)| method == fluxdown_protocol::method::DAEMON_TASK_DELETE)
        .map(|(_, params)| {
            let params = params.clone().unwrap_or_default();
            (
                params["taskId"].as_str().unwrap_or_default().to_owned(),
                params["deleteFiles"].as_bool().unwrap_or_default(),
            )
        })
        .collect::<Vec<_>>();
    deletes.sort();
    deletes
}

fn delete_params(command_id: Option<&str>) -> RemoteCommandParams {
    RemoteCommandParams {
        task_id: "r1".to_owned(),
        action: RemoteCommandAction::Delete,
        command_id: command_id.map(str::to_owned),
        delete_files: true,
    }
}

async fn not_found() -> impl IntoResponse {
    (
        StatusCode::NOT_FOUND,
        axum::Json(json!({"code": "not_found", "message": "gone"})),
    )
}

#[tokio::test]
async fn delete_goes_through_the_cloud_command_for_any_status_and_drops_the_row_at_once() {
    let harness = Harness::new("delete", command_mock).await;
    for status in ["completed", "pending"] {
        seed_remote_task(&harness, status).await;
        harness
            .service
            .command(delete_params(None))
            .await
            .expect(status);
        assert!(harness.service.tasks().await.is_empty(), "{status}");
    }
    let commands = harness.mock.commands.lock().await.clone();
    assert_eq!(commands.len(), 2);
    assert!(
        commands
            .iter()
            .all(|command| command["action"] == "delete" && command["deleteFiles"] == true)
    );
    harness.finish().await;
}

#[tokio::test]
async fn commands_on_a_record_the_cloud_no_longer_has_drop_the_row() {
    let harness = Harness::new("delete_gone", |router| {
        router.route("/api/v1/tasks/{id}/command", post(not_found))
    })
    .await;
    // pause：云端 404 → 行被移除，返回 Gone（notFound + remoteTaskGone）。
    seed_remote_task(&harness, "downloading").await;
    let pause = harness
        .service
        .command(RemoteCommandParams {
            action: RemoteCommandAction::Pause,
            delete_files: false,
            ..delete_params(None)
        })
        .await;
    let Err(error) = pause else {
        panic!("pausing a gone record must fail");
    };
    assert!(matches!(error, RemoteError::Gone(_)));
    let data = error.into_rpc_error();
    assert_eq!(data.code, fluxdown_protocol::ApplicationErrorCode::NotFound);
    assert_eq!(
        data.reason,
        Some(fluxdown_protocol::ErrorReason::RemoteTaskGone)
    );
    assert!(harness.service.tasks().await.is_empty());
    // 投影里已没有：再次暂停直接 Gone，不打云端。
    assert!(matches!(
        harness
            .service
            .command(RemoteCommandParams {
                action: RemoteCommandAction::Pause,
                delete_files: false,
                ..delete_params(None)
            })
            .await,
        Err(RemoteError::Gone(_))
    ));
    // cancel / delete：已不存在即达成，即便投影里也没有（重复删除）。
    seed_remote_task(&harness, "pending").await;
    harness
        .service
        .command(RemoteCommandParams {
            action: RemoteCommandAction::Cancel,
            delete_files: false,
            ..delete_params(None)
        })
        .await
        .expect("canceling a gone record counts as canceled");
    assert!(harness.service.tasks().await.is_empty());
    for _ in 0..2 {
        harness
            .service
            .command(delete_params(None))
            .await
            .expect("an already deleted record counts as deleted");
    }
    assert!(harness.service.tasks().await.is_empty());
    harness.finish().await;
}

#[tokio::test]
async fn cancel_marks_the_row_canceled_without_waiting_for_the_event() {
    let harness = Harness::new("cancel_now", command_mock).await;
    seed_remote_task(&harness, "pending").await;
    harness
        .service
        .command(RemoteCommandParams {
            action: RemoteCommandAction::Cancel,
            delete_files: false,
            ..delete_params(None)
        })
        .await
        .expect("cancel");
    let tasks = harness.service.tasks().await;
    assert_eq!(tasks.len(), 1);
    assert_eq!(tasks[0].status, RemoteTaskStatus::Canceled);
    harness.finish().await;
}

/// 新进程（运行期记录为空）的第一次快照：云端已没有的持久化行一律收敛，不论是否终态。
#[tokio::test]
async fn phantom_rows_from_a_previous_process_vanish_on_the_first_snapshot() {
    async fn snapshot() -> impl IntoResponse {
        axum::Json(json!({"tasks": [
            {"id": "kept", "toDevice": "device-2", "fromDevice": "device-1", "status": "downloading"}
        ]}))
    }
    let harness = Harness::new("phantoms", |router| {
        router.route("/api/v1/tasks/remote", get(snapshot))
    })
    .await;
    {
        let mut state = harness.state.lock().await;
        for (id, status) in [
            ("phantom-pending", "pending"),
            ("phantom-failed", "failed"),
            ("kept", "pending"),
        ] {
            state.remote_tasks.push(remote_task(json!({
                "id": id, "toDevice": "device-2", "fromDevice": "device-1", "status": status
            })));
        }
    }
    let merged = harness.service.refresh_snapshot().await.expect("snapshot");
    assert_eq!(
        merged
            .iter()
            .map(|task| (task.id.as_str(), task.status))
            .collect::<Vec<_>>(),
        [("kept", RemoteTaskStatus::Downloading)]
    );
    assert_eq!(harness.service.tasks().await, merged);
    let persisted = harness.store.load().await.expect("persisted state");
    assert_eq!(persisted.remote_tasks, merged);
    harness.finish().await;
}

/// 投影只收本机发起或执行的任务：旧版云端整拉 / 推送里夹带的同账号其它设备之间的任务一律不进投影。
#[tokio::test]
async fn tasks_between_other_devices_never_enter_the_projection() {
    async fn snapshot() -> impl IntoResponse {
        axum::Json(json!({"tasks": [
            {"id": "mine", "toDevice": "device-2", "fromDevice": "device-1", "status": "downloading"},
            {"id": "for-me", "toDevice": "device-1", "fromDevice": "device-2", "status": "paused"},
            {"id": "foreign", "toDevice": "device-3", "fromDevice": "device-2", "status": "downloading"}
        ]}))
    }
    let harness = Harness::new("foreign_tasks", |router| {
        router.route("/api/v1/tasks/remote", get(snapshot))
    })
    .await;
    let merged = harness.service.refresh_snapshot().await.expect("snapshot");
    assert_eq!(
        merged
            .iter()
            .map(|task| task.id.as_str())
            .collect::<Vec<_>>(),
        ["mine", "for-me"]
    );
    for kind in ["task.dispatch", "task.status"] {
        harness
            .service
            .apply_remote_event(json!({
                "type": kind, "id": "foreign-live", "toDevice": "device-3",
                "fromDevice": "device-2", "status": "pending"
            }))
            .await
            .expect("foreign event");
    }
    assert!(
        harness
            .service
            .tasks()
            .await
            .iter()
            .all(|task| task.id != "foreign-live")
    );
    harness.finish().await;
}

/// 快照请求在途时落地的删除 / 下发不被快照覆盖。
#[tokio::test]
async fn writes_during_an_inflight_snapshot_survive_the_merge() {
    async fn slow_snapshot(State(state): State<Arc<RemoteMockState>>) -> impl IntoResponse {
        state.snapshots.fetch_add(1, Ordering::SeqCst);
        state.snapshot_ready.notified().await;
        axum::Json(json!({"tasks": [
            {"id": "r1", "toDevice": "device-2", "fromDevice": "device-1", "status": "pending"}
        ]}))
    }
    let harness = Harness::new("inflight", |router| {
        command_mock(router).route("/api/v1/tasks/remote", get(slow_snapshot))
    })
    .await;
    seed_remote_task(&harness, "pending").await;
    let service = harness.service.clone();
    let refresh = tokio::spawn(async move { service.refresh_snapshot().await });
    while harness.mock.snapshots.load(Ordering::SeqCst) == 0 {
        tokio::task::yield_now().await;
    }
    harness
        .service
        .command(delete_params(None))
        .await
        .expect("delete while the snapshot is in flight");
    harness
        .service
        .upsert_task(
            remote_task(json!({
                "id": "fresh", "toDevice": "device-2", "fromDevice": "device-1", "status": "pending"
            })),
            harness.service.cloud.request_epoch(),
        )
        .await
        .expect("dispatch result lands");
    harness.mock.snapshot_ready.notify_one();
    let merged = refresh.await.expect("join").expect("snapshot");
    assert_eq!(
        merged
            .iter()
            .map(|task| task.id.as_str())
            .collect::<Vec<_>>(),
        ["fresh"]
    );
    harness.finish().await;
}

async fn mock_batch(
    State(state): State<Arc<RemoteMockState>>,
    axum::Json(body): axum::Json<Value>,
) -> impl IntoResponse {
    let ids = body["taskIds"].as_array().cloned().unwrap_or_default();
    state.commands.lock().await.push(body.clone());
    let results = ids
        .iter()
        .map(|id| {
            let outcome = if id == "gone" { "notFound" } else { "ok" };
            json!({"taskId": id, "outcome": outcome})
        })
        .collect::<Vec<_>>();
    axum::Json(json!({ "results": results }))
}

async fn seed_rows(harness: &Harness, rows: &[(&str, &str)]) {
    let mut state = harness.state.lock().await;
    for (id, status) in rows {
        state.remote_tasks.push(remote_task(json!({
            "id": id, "toDevice": "device-2", "fromDevice": "device-1", "status": status
        })));
    }
}

#[tokio::test]
async fn command_many_uses_the_batch_endpoint_and_settles_the_projection_once() {
    let harness = Harness::new("batch", |router| {
        router.route("/api/v1/tasks/commands", post(mock_batch))
    })
    .await;
    seed_rows(
        &harness,
        &[("a", "pending"), ("gone", "pending"), ("b", "failed")],
    )
    .await;
    let result = harness
        .service
        .command_many(fluxdown_protocol::RemoteCommandManyParams {
            task_ids: ["a", "gone", "a", "missing", "b"]
                .map(str::to_owned)
                .to_vec(),
            action: RemoteCommandAction::Delete,
            delete_files: true,
        })
        .await
        .expect("batch delete");
    assert_eq!(result.succeeded, ["a", "gone", "missing", "b"]);
    assert!(result.failed.is_empty());
    assert!(harness.service.tasks().await.is_empty());
    let commands = harness.mock.commands.lock().await.clone();
    assert_eq!(commands.len(), 1, "one cloud request for the whole batch");
    assert_eq!(commands[0]["deleteFiles"], true);
    harness.finish().await;
}

#[tokio::test]
async fn command_many_reports_gone_rows_for_pause_and_rejects_oversized_batches() {
    let harness = Harness::new("batch_pause", |router| {
        router.route("/api/v1/tasks/commands", post(mock_batch))
    })
    .await;
    seed_rows(&harness, &[("a", "downloading"), ("gone", "downloading")]).await;
    let result = harness
        .service
        .command_many(fluxdown_protocol::RemoteCommandManyParams {
            task_ids: ["a", "gone", "unknown"].map(str::to_owned).to_vec(),
            action: RemoteCommandAction::Pause,
            delete_files: false,
        })
        .await
        .expect("batch pause");
    assert_eq!(result.succeeded, ["a"]);
    let failed = result
        .failed
        .iter()
        .map(|failure| (failure.task_id.as_str(), failure.error.reason))
        .collect::<Vec<_>>();
    assert_eq!(
        failed,
        [
            ("gone", Some(fluxdown_protocol::ErrorReason::RemoteTaskGone)),
            (
                "unknown",
                Some(fluxdown_protocol::ErrorReason::RemoteTaskGone)
            ),
        ]
    );
    assert_eq!(
        harness
            .service
            .tasks()
            .await
            .iter()
            .map(|task| task.id.as_str())
            .collect::<Vec<_>>(),
        ["a"]
    );
    let oversized = harness
        .service
        .command_many(fluxdown_protocol::RemoteCommandManyParams {
            task_ids: vec!["x".to_owned(); fluxdown_protocol::REMOTE_COMMAND_MANY_MAX + 1],
            action: RemoteCommandAction::Delete,
            delete_files: false,
        })
        .await;
    assert!(matches!(
        oversized,
        Err(RemoteError::InvalidArgument {
            field: "taskIds",
            ..
        })
    ));
    harness.finish().await;
}

/// 旧版云端没有批量端点（405）：回退逐条下发，之后不再尝试批量端点。
#[tokio::test]
async fn command_many_falls_back_to_single_commands_on_old_clouds() {
    async fn method_not_allowed() -> StatusCode {
        StatusCode::METHOD_NOT_ALLOWED
    }
    let harness = Harness::new("batch_fallback", |router| {
        command_mock(router).route("/api/v1/tasks/commands", post(method_not_allowed))
    })
    .await;
    let rows = (0..10).map(|index| format!("r{index}")).collect::<Vec<_>>();
    seed_rows(
        &harness,
        &rows
            .iter()
            .map(|id| (id.as_str(), "pending"))
            .collect::<Vec<_>>(),
    )
    .await;
    for action in [RemoteCommandAction::Cancel, RemoteCommandAction::Delete] {
        let result = harness
            .service
            .command_many(fluxdown_protocol::RemoteCommandManyParams {
                task_ids: rows.clone(),
                action,
                delete_files: false,
            })
            .await
            .expect("fallback batch");
        assert_eq!(result.succeeded.len(), rows.len());
    }
    assert!(harness.service.batch_unsupported.load(Ordering::Relaxed));
    assert_eq!(harness.mock.commands.lock().await.len(), rows.len() * 2);
    assert!(harness.service.tasks().await.is_empty());
    harness.finish().await;
}

/// 只凭「快照里没有」推断时，本机已失败的任务保留（只解除绑定）；运行中的照常删除。
#[tokio::test]
async fn snapshot_missing_bindings_keep_failed_local_tasks() {
    let harness = Harness::with_daemon("missing_keeps_failed", |router| {
        router.route("/api/v1/tasks/remote", get(mock_remote_snapshot))
    })
    .await;
    seed_daemon_tasks(&harness, vec![local_task("l1", 4), local_task("l2", 1)]);
    bind(&harness, "r1", "l1").await;
    bind(&harness, "r2", "l2").await;
    harness.service.refresh_snapshot().await.expect("snapshot");
    assert_eq!(daemon_deletes(&harness).await, [("l2".to_owned(), false)]);
    assert!(bound_remote_ids(&harness).await.is_empty());
    harness.finish().await;
}

#[tokio::test]
async fn deleting_a_task_this_device_runs_honours_delete_files_and_ignores_the_echoed_command() {
    let harness = Harness::with_daemon("local_delete", command_mock).await;
    seed_daemon_tasks(&harness, vec![local_task("l1", 1)]);
    harness
        .state
        .lock()
        .await
        .remote_tasks
        .push(remote_task(json!({
            "id": "r1", "toDevice": "device-1", "fromDevice": "device-2", "status": "downloading"
        })));
    bind(&harness, "r1", "l1").await;

    harness
        .service
        .command(delete_params(Some("c1")))
        .await
        .expect("delete own task");
    assert_eq!(daemon_deletes(&harness).await, [("l1".to_owned(), true)]);
    let commands = harness.mock.commands.lock().await.clone();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0]["action"], "delete");
    let statuses = harness.mock.statuses.lock().await.clone();
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].1["status"], "canceled");
    assert!(harness.service.tasks().await.is_empty());
    assert!(bound_remote_ids(&harness).await.is_empty());

    // 云端把同一条指令回显给本机：去重，不再触碰 daemon。
    harness
        .service
        .apply_remote_event(json!({
            "type": "task.command", "taskId": "r1", "toDevice": "device-1",
            "action": "delete", "commandId": "c1", "deleteFiles": true
        }))
        .await
        .expect("echoed command");
    assert_eq!(daemon_deletes(&harness).await.len(), 1);
    harness.finish().await;
}

#[tokio::test]
async fn a_cancel_for_a_task_not_yet_accepted_succeeds_without_touching_the_daemon() {
    let harness = Harness::with_daemon("pending_cancel", command_mock).await;
    harness
        .state
        .lock()
        .await
        .remote_tasks
        .push(remote_task(json!({
            "id": "r1", "toDevice": "device-1", "fromDevice": "device-2",
            "url": "https://example.com/a", "status": "pending"
        })));
    seed_daemon_tasks(&harness, vec![local_task("unrelated", 1)]);
    harness
        .service
        .apply_remote_event(json!({
            "type": "task.command", "taskId": "r1", "toDevice": "device-1", "action": "cancel"
        }))
        .await
        .expect("nothing to cancel locally");
    assert!(harness.daemon_calls.lock().await.is_empty());
    harness.finish().await;
}

#[tokio::test]
async fn a_task_this_device_runs_is_removed_locally_when_the_cloud_cancels_or_deletes_it() {
    let harness = Harness::with_daemon("executor_events", |router| {
        command_mock(router).route("/api/v1/tasks/remote", get(mock_remote_snapshot))
    })
    .await;
    seed_daemon_tasks(
        &harness,
        vec![
            local_task("l1", 1),
            local_task("l2", 2),
            local_task("l3", 3),
        ],
    );
    bind(&harness, "r1", "l1").await;
    bind(&harness, "r2", "l2").await;
    bind(&harness, "r3", "l3").await;

    for event in [
        json!({"type": "task.status", "id": "r1", "toDevice": "device-1",
                   "fromDevice": "device-2", "status": "canceled"}),
        json!({"type": "task.removed", "taskId": "r2"}),
        // 本机已下载完成的任务被删除记录：文件与本机任务都保留。
        json!({"type": "task.removed", "taskId": "r3"}),
    ] {
        harness
            .service
            .apply_remote_event(event)
            .await
            .expect("apply event");
    }
    assert_eq!(
        daemon_deletes(&harness).await,
        [("l1".to_owned(), false), ("l2".to_owned(), false)]
    );
    assert!(bound_remote_ids(&harness).await.is_empty());
    harness.finish().await;
}

#[tokio::test]
async fn a_status_report_rejected_with_404_removes_the_local_task() {
    let harness = Harness::with_daemon("report_gone", |router| {
        router
            .route("/api/v1/tasks/{id}/status", post(not_found))
            .route("/api/v1/tasks/remote", get(mock_remote_snapshot))
    })
    .await;
    seed_daemon_tasks(&harness, vec![local_task("l1", 1)]);
    bind(&harness, "r1", "l1").await;
    harness
        .service
        .report_status_if_changed("r1", RemoteTaskStatus::Downloading, None, None)
        .await
        .expect("a deleted record is not a report failure");
    assert_eq!(daemon_deletes(&harness).await, [("l1".to_owned(), false)]);
    assert!(bound_remote_ids(&harness).await.is_empty());
    harness.finish().await;
}

/// 文件名与总大小常在开始下载之后才确定：状态没变也要补报，否则发起端直到下完才看得到。
#[tokio::test]
async fn name_and_size_learned_after_the_start_are_reported_once() {
    let harness = Harness::with_daemon("late_details", command_mock).await;
    bind(&harness, "r1", "l1").await;
    let mut task = local_task("l1", 1);
    for (name, total) in [
        ("", 0),
        ("", 0),
        ("a.bin", 0),
        ("a.bin", 100),
        // 估计值继续变化、名字没变：不再写云端。
        ("a.bin", 120),
    ] {
        task.file_name = name.to_owned();
        task.total_bytes = total;
        harness
            .service
            .report_status_if_changed("r1", RemoteTaskStatus::Downloading, None, Some(&task))
            .await
            .expect("report");
    }
    let statuses = harness.mock.statuses.lock().await;
    let sent = statuses
        .iter()
        .map(|(_, body)| (body["fileName"].clone(), body["totalBytes"].clone()))
        .collect::<Vec<_>>();
    assert_eq!(
        sent,
        [
            (json!(""), json!(0)),
            (json!("a.bin"), json!(0)),
            (json!("a.bin"), json!(100)),
        ]
    );
    drop(statuses);
    harness.finish().await;
}

async fn snapshot_with_file_deletes() -> impl IntoResponse {
    axum::Json(json!({"tasks": [], "pendingFileDeletes": ["r-done", "r-unbound"]}))
}

async fn confirmed_deletes(harness: &Harness) -> Vec<String> {
    let mut ids = harness
        .mock
        .statuses
        .lock()
        .await
        .iter()
        .filter(|(_, body)| body["status"] == "canceled")
        .map(|(id, _)| id.clone())
        .collect::<Vec<_>>();
    ids.sort();
    ids
}

/// 断线期间错过的「连文件一起删」：重连快照补上，已下载完的也删文件，处理完向云端确认。
#[tokio::test]
async fn reconnect_snapshot_deletes_files_the_user_asked_to_delete() {
    let harness = Harness::with_daemon("deferred_delete", |router| {
        command_mock(router).route("/api/v1/tasks/remote", get(snapshot_with_file_deletes))
    })
    .await;
    seed_daemon_tasks(
        &harness,
        vec![local_task("l-done", 3), local_task("l-plain", 1)],
    );
    bind(&harness, "r-done", "l-done").await;
    bind(&harness, "r-plain", "l-plain").await;
    harness.service.refresh_snapshot().await.expect("snapshot");
    assert_eq!(
        daemon_deletes(&harness).await,
        [("l-done".to_owned(), true), ("l-plain".to_owned(), false)]
    );
    assert!(bound_remote_ids(&harness).await.is_empty());
    assert_eq!(confirmed_deletes(&harness).await, ["r-done", "r-unbound"]);
    harness.finish().await;
}

/// 先看到记录消失、没收到指令：查明要不要删文件再动手；查不到时什么都不删，下一轮重新上报。
#[tokio::test]
async fn a_removed_record_is_checked_for_file_deletion_before_the_local_task_goes() {
    let removed = json!({"type": "task.removed", "taskId": "r-done"});
    let harness = Harness::with_daemon("removed_with_files", |router| {
        command_mock(router).route("/api/v1/tasks/remote", get(snapshot_with_file_deletes))
    })
    .await;
    seed_daemon_tasks(&harness, vec![local_task("l1", 1)]);
    bind(&harness, "r-done", "l1").await;
    harness
        .service
        .apply_remote_event(removed.clone())
        .await
        .expect("removed");
    assert_eq!(daemon_deletes(&harness).await, [("l1".to_owned(), true)]);
    assert_eq!(confirmed_deletes(&harness).await, ["r-done", "r-unbound"]);
    harness.finish().await;

    let harness = Harness::with_daemon("removed_unknown", |router| {
        command_mock(router).route(
            "/api/v1/tasks/remote",
            get(|| async { StatusCode::BAD_GATEWAY }),
        )
    })
    .await;
    seed_daemon_tasks(&harness, vec![local_task("l1", 1)]);
    bind(&harness, "r-done", "l1").await;
    harness
        .service
        .runtime
        .lock()
        .await
        .reported_statuses
        .insert("r-done".to_owned(), RemoteTaskStatus::Downloading);
    harness
        .service
        .apply_remote_event(removed)
        .await
        .expect("removed");
    assert!(daemon_deletes(&harness).await.is_empty());
    assert_eq!(bound_remote_ids(&harness).await, ["r-done"]);
    assert!(
        harness
            .service
            .runtime
            .lock()
            .await
            .reported_statuses
            .is_empty()
    );
    harness.finish().await;
}

/// 送出后没有得到可信答复的指令报为结果不明；云端明确拒绝的照原因回报。
#[tokio::test]
async fn commands_without_a_trustworthy_reply_are_reported_as_uncertain() {
    use fluxdown_protocol::ErrorReason::{DispatchDeliveryUncertain, TargetDeviceOffline};
    async fn offline() -> impl IntoResponse {
        (
            StatusCode::CONFLICT,
            axum::Json(json!({"code": "target_device_offline", "message": "offline"})),
        )
    }
    async fn bad_gateway() -> StatusCode {
        StatusCode::BAD_GATEWAY
    }
    for (label, reason) in [
        ("command_lost", DispatchDeliveryUncertain),
        ("command_refused", TargetDeviceOffline),
    ] {
        let harness = Harness::new(label, |router| {
            if reason == TargetDeviceOffline {
                router
                    .route("/api/v1/tasks/{id}/command", post(offline))
                    .route("/api/v1/tasks/commands", post(offline))
            } else {
                router
                    .route("/api/v1/tasks/{id}/command", post(bad_gateway))
                    .route("/api/v1/tasks/commands", post(bad_gateway))
            }
        })
        .await;
        seed_remote_task(&harness, "downloading").await;
        let single = harness
            .service
            .command(RemoteCommandParams {
                action: RemoteCommandAction::Pause,
                delete_files: false,
                ..delete_params(None)
            })
            .await
            .expect_err(label)
            .into_rpc_error();
        assert_eq!(single.reason, Some(reason), "{label}");
        let many = harness
            .service
            .command_many(fluxdown_protocol::RemoteCommandManyParams {
                task_ids: vec!["r1".to_owned()],
                action: RemoteCommandAction::Pause,
                delete_files: false,
            })
            .await
            .expect(label);
        assert_eq!(many.failed[0].error.reason, Some(reason), "{label}");
        assert_eq!(harness.service.tasks().await.len(), 1);
        harness.finish().await;
    }
}

#[tokio::test]
async fn reconnect_snapshot_removes_local_tasks_canceled_or_deleted_while_offline() {
    async fn snapshot() -> impl IntoResponse {
        axum::Json(json!({"tasks": [
            {"id": "r-canceled", "toDevice": "device-1", "fromDevice": "device-2", "status": "canceled"},
            {"id": "r-live", "toDevice": "device-1", "fromDevice": "device-2", "status": "downloading"}
        ]}))
    }
    let harness = Harness::with_daemon("executor_snapshot", |router| {
        router.route("/api/v1/tasks/remote", get(snapshot))
    })
    .await;
    seed_daemon_tasks(
        &harness,
        vec![
            local_task("l1", 1),
            local_task("l2", 1),
            local_task("l3", 1),
            local_task("l4", 0),
        ],
    );
    {
        let mut state = harness.state.lock().await;
        for id in ["r-deleted", "r-fresh"] {
            state.remote_tasks.push(remote_task(json!({
                "id": id, "toDevice": "device-1", "fromDevice": "device-2", "status": "downloading"
            })));
        }
    }
    bind(&harness, "r-canceled", "l1").await;
    bind(&harness, "r-deleted", "l2").await;
    bind(&harness, "r-live", "l3").await;
    bind(&harness, "r-fresh", "l4").await;
    // r-fresh 在快照请求发出之后才下发并接单：快照里没有它不代表记录被删除。
    harness.service.runtime.lock().await.bound_at.insert(
        "r-fresh".to_owned(),
        std::time::Instant::now() + std::time::Duration::from_secs(3600),
    );

    let merged = harness
        .service
        .refresh_snapshot()
        .await
        .expect("refresh snapshot");
    assert_eq!(
        daemon_deletes(&harness).await,
        [("l1".to_owned(), false), ("l2".to_owned(), false)]
    );
    assert_eq!(bound_remote_ids(&harness).await, ["r-fresh", "r-live"]);
    let mut ids = merged
        .iter()
        .map(|task| task.id.as_str())
        .collect::<Vec<_>>();
    ids.sort_unstable();
    assert_eq!(ids, ["r-canceled", "r-fresh", "r-live"]);
    harness.finish().await;
}

#[tokio::test]
async fn cloud_receive_uses_preference_category_route_only_without_explicit_directory() {
    let harness = Harness::with_daemon("receive_category_route", command_mock).await;
    harness
        .service
        .events
        .publish(AgentEvent::PreferencesChanged(
            fluxdown_protocol::AgentPreferencesDto {
                revision: 1,
                values: [(
                    fluxdown_protocol::CUSTOM_CATEGORIES_PREF_KEY.to_owned(),
                    json!([
                        {
                            "id": "binary",
                            "name": "Binary",
                            "extensions": ["bin"],
                            "saveDir": "/category/bin"
                        }
                    ]),
                )]
                .into(),
            },
        ));
    let task = remote_task(json!({
        "id": "r-category",
        "url": "https://example.com/file.bin",
        "fileName": "file.bin",
        "status": "pending"
    }));
    let epoch = harness.service.cloud.request_epoch();

    assert!(
        harness
            .service
            .create_local_task(&task, None, epoch, || {})
            .await
            .is_err()
    );
    let explicit_dir = harness.dir.join("explicit").to_string_lossy().into_owned();
    assert!(
        harness
            .service
            .create_local_task(&task, Some(explicit_dir), epoch, || {})
            .await
            .is_err()
    );
    let calls = harness.daemon_calls.lock().await;
    let create_params = calls
        .iter()
        .filter(|(method, _)| method == fluxdown_protocol::method::DAEMON_TASK_CREATE)
        .map(|(_, params)| {
            serde_json::from_value::<fluxdown_protocol::DaemonCreateTaskParams>(
                params.clone().expect("task creation params"),
            )
            .expect("decode task creation params")
        })
        .collect::<Vec<_>>();
    assert_eq!(create_params.len(), 2);
    assert!(create_params[0].category_route.is_some());
    assert!(create_params[1].category_route.is_none());
    drop(calls);
    harness.finish().await;
}

#[tokio::test]
async fn unknown_status_tasks_cannot_be_controlled() {
    let harness = Harness::new("unknown_status", command_mock).await;
    seed_remote_task(&harness, "brand-new-status").await;
    let result = harness
        .service
        .command(RemoteCommandParams {
            task_id: "r1".to_owned(),
            action: RemoteCommandAction::Pause,
            command_id: None,
            delete_files: false,
        })
        .await;
    assert!(matches!(result, Err(RemoteError::TaskUnavailable(_))));
    assert!(harness.mock.commands.lock().await.is_empty());
    harness.finish().await;
}

#[tokio::test]
async fn accept_failure_is_reported_to_the_cloud_as_failed_with_the_error() {
    let harness = Harness::new("accept_failure", command_mock).await;
    let task = remote_task(json!({
        "id": "r1", "toDevice": "device-1", "fromDevice": "device-2",
        "url": "https://example.com/a.bin", "status": "pending"
    }));
    harness
        .service
        .report_accept_failure(&task, "save directory `/x` is unavailable: denied")
        .await;
    let statuses = harness.mock.statuses.lock().await.clone();
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].0, "r1");
    assert_eq!(statuses[0].1["status"], "failed");
    assert!(
        statuses[0].1["error"]
            .as_str()
            .is_some_and(|error| error.contains("unavailable"))
    );
    harness.finish().await;
}

#[tokio::test]
async fn an_unavailable_daemon_leaves_the_dispatch_pending_instead_of_failing_it() {
    let harness = Harness::new("accept_transient", command_mock).await;
    let task = remote_task(json!({
        "id": "r1", "toDevice": "device-1", "fromDevice": "device-2",
        "url": "https://example.com/a.bin", "status": "pending"
    }));
    harness.state.lock().await.remote_tasks.push(task);
    // 测试里的 daemon 客户端永远未连接。
    harness.service.accept_pending_dispatches().await;
    assert!(
        harness.mock.statuses.lock().await.is_empty(),
        "no failed report for a transient error"
    );
    assert!(harness.state.lock().await.remote_bindings.is_empty());
    harness.finish().await;
}

/// 与 [`local_task`] 同 URL、同名、同目录的已接单远程任务。
fn accepted_twin() -> RemoteTaskDto {
    remote_task(json!({
        "id": "r1", "toDevice": "device-1", "fromDevice": "device-2",
        "url": "https://example.com/a", "fileName": "a.bin", "saveDir": "/tmp",
        "status": "accepted"
    }))
}

#[tokio::test]
async fn deleting_an_unbound_remote_task_never_touches_a_similar_local_task() {
    let harness = Harness::with_daemon("unbound_delete", command_mock).await;
    harness
        .state
        .lock()
        .await
        .remote_tasks
        .push(accepted_twin());
    seed_daemon_tasks(&harness, vec![local_task("mine", 1)]);
    harness
        .service
        .apply_remote_event(json!({
            "type": "task.command", "taskId": "r1", "toDevice": "device-1",
            "action": "delete", "commandId": "c1", "deleteFiles": true
        }))
        .await
        .expect("delete command");
    assert!(daemon_deletes(&harness).await.is_empty());
    assert!(bound_remote_ids(&harness).await.is_empty());
    harness.finish().await;
}

#[tokio::test]
async fn an_unbound_accepted_task_fails_once_after_the_grace_rounds() {
    let harness = Harness::with_daemon("unbound_failed", command_mock).await;
    harness
        .state
        .lock()
        .await
        .remote_tasks
        .push(accepted_twin());
    seed_daemon_tasks(&harness, vec![local_task("mine", 1)]);
    for _ in 1..MISSING_GRACE_ROUNDS {
        harness
            .service
            .report_local_progress()
            .await
            .expect("grace round");
    }
    assert!(harness.mock.statuses.lock().await.is_empty());
    for _ in 0..3 {
        harness
            .service
            .report_local_progress()
            .await
            .expect("report round");
    }
    let statuses = harness.mock.statuses.lock().await.clone();
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].1["status"], "failed");
    assert!(daemon_deletes(&harness).await.is_empty());
    harness.finish().await;
}

/// 本机取消后绑定已解除，`canceled` 却没送达（或还在路上）：补报的必须仍是 `canceled`。
#[tokio::test]
async fn an_unreported_local_cancel_is_never_reported_as_failed() {
    let harness = Harness::with_daemon("unreported_cancel", command_mock).await;
    harness
        .state
        .lock()
        .await
        .remote_tasks
        .push(accepted_twin());
    seed_daemon_tasks(&harness, vec![local_task("mine", 1)]);
    harness
        .state
        .lock()
        .await
        .remote_unreported_cancels
        .insert("r1".to_owned());
    for _ in 0..MISSING_GRACE_ROUNDS + 2 {
        harness
            .service
            .report_local_progress()
            .await
            .expect("report round");
    }
    let statuses = harness.mock.statuses.lock().await.clone();
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].1["status"], "canceled");
    assert!(
        harness
            .state
            .lock()
            .await
            .remote_unreported_cancels
            .is_empty()
    );
    harness.finish().await;
}

/// 投影仍是「待接单」时在本机取消：云端不可达就把标记和解绑一起落盘，云端说记录已不在就此了结；
/// 两种情形都不得重新建任务。
#[tokio::test]
async fn canceling_a_pending_dispatch_never_recreates_it() {
    async fn unavailable() -> StatusCode {
        StatusCode::SERVICE_UNAVAILABLE
    }
    for reachable in [false, true] {
        let harness = Harness::with_daemon("cancel_undelivered", move |router| {
            let route = "/api/v1/tasks/{id}/status";
            if reachable {
                router.route(route, post(not_found))
            } else {
                router.route(route, post(unavailable))
            }
        })
        .await;
        let mut task = accepted_twin();
        task.status = RemoteTaskStatus::Pending;
        harness.state.lock().await.remote_tasks.push(task);
        seed_daemon_tasks(&harness, vec![local_task("l1", 1)]);
        bind(&harness, "r1", "l1").await;
        harness
            .service
            .execute_local_command(
                IncomingCommand {
                    task_id: "r1".to_owned(),
                    action: RemoteCommandAction::Cancel,
                    command_id: "c1".to_owned(),
                    delete_files: false,
                },
                harness.service.cloud.request_epoch(),
            )
            .await
            .expect("cancel locally");

        let saved = harness.store.load().await.expect("persisted state");
        assert!(saved.remote_bindings.is_empty());
        assert_eq!(saved.remote_unreported_cancels.contains("r1"), !reachable);
        harness.service.accept_pending_dispatches().await;
        let calls = harness.daemon_calls.lock().await;
        assert!(
            calls
                .iter()
                .all(|(method, _)| method != fluxdown_protocol::method::DAEMON_TASK_CREATE)
        );
        drop(calls);
        harness.finish().await;
    }
}

/// 接单后随即在本机取消、`canceled` 没送达，投影仍是「待接单」：只补报取消，不重新建任务。
#[tokio::test]
async fn a_locally_canceled_dispatch_is_not_accepted_again() {
    let harness = Harness::with_daemon("canceled_pending", command_mock).await;
    let mut task = accepted_twin();
    task.status = RemoteTaskStatus::Pending;
    harness.state.lock().await.remote_tasks.push(task);
    harness
        .state
        .lock()
        .await
        .remote_unreported_cancels
        .insert("r1".to_owned());
    for _ in 0..2 {
        harness.service.accept_pending_dispatches().await;
    }
    let statuses = harness.mock.statuses.lock().await.clone();
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].1["status"], "canceled");
    assert!(harness.daemon_calls.lock().await.is_empty());
    assert!(
        harness
            .state
            .lock()
            .await
            .remote_unreported_cancels
            .is_empty()
    );
    harness.finish().await;
}

#[tokio::test]
async fn an_unsaved_binding_reports_nothing_until_it_is_persisted() {
    let harness = Harness::with_daemon("unsaved_binding", command_mock).await;
    let mut task = accepted_twin();
    task.status = RemoteTaskStatus::Pending;
    harness.state.lock().await.remote_tasks.push(task);
    seed_daemon_tasks(&harness, vec![local_task("local-1", 2)]);
    // 状态文件的位置被目录占住：原子改名必然失败。
    let state_path = harness.dir.join("agent-state.json");
    tokio::fs::remove_file(&state_path)
        .await
        .expect("remove state file");
    tokio::fs::create_dir(&state_path)
        .await
        .expect("block state file");
    let epoch = harness.service.cloud.request_epoch();
    let saved = harness
        .service
        .set_binding("r1", "local-1", epoch)
        .await
        .expect("bind");
    assert!(!saved);
    harness
        .service
        .report_local_progress()
        .await
        .expect("report while unsaved");
    assert!(harness.mock.statuses.lock().await.is_empty());

    tokio::fs::remove_dir(&state_path)
        .await
        .expect("unblock state file");
    harness.service.accept_pending_dispatches().await;
    harness
        .service
        .report_local_progress()
        .await
        .expect("report after saving");
    let statuses = harness.mock.statuses.lock().await.clone();
    assert_eq!(statuses.len(), 1);
    assert_eq!(statuses[0].1["status"], "paused");
    harness.finish().await;
}

#[tokio::test]
async fn a_persisted_binding_prevents_accepting_the_same_task_twice() {
    let harness = Harness::new("binding", command_mock).await;
    let task = remote_task(json!({
        "id": "r1", "toDevice": "device-1", "fromDevice": "device-2",
        "url": "https://example.com/a.bin", "status": "pending"
    }));
    {
        let mut state = harness.state.lock().await;
        state.remote_tasks.push(task);
        state
            .remote_bindings
            .insert("r1".to_owned(), "local-1".to_owned());
    }
    harness.service.accept_pending_dispatches().await;
    assert!(
        harness.mock.statuses.lock().await.is_empty(),
        "an already accepted task must not be created or reported again"
    );
    harness.finish().await;
}

#[tokio::test]
async fn cloud_dispatch_delivers_filename_intent_without_pinning_legacy_tasks() {
    let harness = Harness::with_daemon("dispatch_name_intent", |router| {
        router.route(
            "/api/v1/tasks/dispatch",
            post(|axum::Json(body): axum::Json<Value>| async move {
                let mut task = json!({
                    "id": "queued",
                    "fromDevice": body["deviceId"],
                    "toDevice": body["toDevice"],
                    "url": body["url"],
                    "fileName": body["fileName"],
                    "status": "pending",
                });
                // The older contract only forwards the fields above.
                if body["toDevice"] != "legacy"
                    && let Some(name) = body.get("fileNameHint")
                {
                    task["fileNameHint"] = name.clone();
                }
                axum::Json(json!({"task": task}))
            }),
        )
    })
    .await;
    let epoch = harness.service.cloud.request_epoch();
    for (device, name, is_hint) in [
        ("modern", "browser.zip", true),
        ("modern", "CON.zip", true),
        ("legacy", "browser.zip", true),
        ("legacy", "chosen.zip", false),
    ] {
        let mut may_have_sent = false;
        let dispatched = harness
            .service
            .dispatch_with_delivery(
                RemoteDispatchParams {
                    to_device: device.to_owned(),
                    url: "https://example.com/link".to_owned(),
                    file_name: Some(name.to_owned()),
                    name_is_hint: is_hint,
                    save_dir: None,
                },
                Some(&mut may_have_sent),
            )
            .await
            .expect("dispatch download");
        assert!(may_have_sent, "{device}: the cloud received the task POST");
        // The recording daemon replies without a task ID after capturing create parameters.
        assert!(matches!(
            harness
                .service
                .create_local_task(&dispatched.task, None, epoch, || {})
                .await,
            Err(CreateFailure::Uncertain)
        ));
    }
    let calls = harness.daemon_calls.lock().await;
    let names = calls
        .iter()
        .filter(|(method, _)| method == fluxdown_protocol::method::DAEMON_TASK_CREATE)
        .map(|(_, params)| {
            let params = params.as_ref().expect("create request");
            (
                params["request"]["fileName"].as_str().unwrap_or_default(),
                params["nameIsHint"].as_bool().unwrap_or_default(),
            )
        });
    assert!(names.eq([
        ("browser.zip", true),
        ("", false),
        ("", false),
        ("chosen.zip", false)
    ]));
    drop(calls);
    harness.finish().await;
}

#[tokio::test]
async fn dispatch_rejects_the_local_device_and_foreign_style_directories_before_calling_the_cloud()
{
    let harness = Harness::new("dispatch", command_mock).await;
    let to_self = harness
        .service
        .dispatch(RemoteDispatchParams {
            to_device: "device-1".to_owned(),
            url: "https://example.com/a".to_owned(),
            file_name: None,
            name_is_hint: false,
            save_dir: None,
        })
        .await;
    assert!(matches!(
        to_self,
        Err(RemoteError::InvalidArgument {
            field: "toDevice",
            ..
        })
    ));

    harness
        .service
        .events
        .publish(fluxdown_protocol::AgentEvent::CloudDevicesChanged(vec![
            device(json!({"id": "1", "deviceId": "win", "platform": "windows"})),
        ]));
    let wrong_style = harness
        .service
        .dispatch(RemoteDispatchParams {
            to_device: "win".to_owned(),
            url: "https://example.com/a".to_owned(),
            file_name: None,
            name_is_hint: false,
            save_dir: Some("/mnt/data".to_owned()),
        })
        .await;
    assert!(matches!(
        wrong_style,
        Err(RemoteError::InvalidArgument {
            field: "saveDir",
            reason: Some(_),
            ..
        })
    ));
    harness.finish().await;
}

#[tokio::test]
async fn cloud_dispatch_distinguishes_rejection_from_unverified_delivery() {
    use fluxdown_protocol::ErrorReason;

    let posts = Arc::new(AtomicUsize::new(0));
    let request_count = posts.clone();
    let refreshes = Arc::new(AtomicUsize::new(0));
    let refresh_count = refreshes.clone();
    let harness = Harness::new("dispatch_receipt", move |router| {
        router
            .route(
                "/api/v1/tasks/dispatch",
                post(move |axum::Json(body): axum::Json<Value>| {
                    let request_count = request_count.clone();
                    async move {
                        request_count.fetch_add(1, Ordering::Relaxed);
                        let status = match body["toDevice"].as_str().expect("target") {
                            "offline" => {
                                return (
                                    StatusCode::CONFLICT,
                                    axum::Json(json!({"code": "target_device_offline"})),
                                );
                            }
                            "rejected" => {
                                return (
                                    StatusCode::FORBIDDEN,
                                    axum::Json(json!({"code": "task_device_mismatch"})),
                                );
                            }
                            "proxy-forbidden" => StatusCode::FORBIDDEN,
                            "proxy-unauthorized" => StatusCode::UNAUTHORIZED,
                            "timeout" => StatusCode::REQUEST_TIMEOUT,
                            "gateway" => StatusCode::BAD_GATEWAY,
                            "missing-id" => StatusCode::OK,
                            "wrong-device" | "confirmed" => {
                                let to_device = if body["toDevice"] == "confirmed" {
                                    "confirmed"
                                } else {
                                    "different-device"
                                };
                                return (
                                    StatusCode::OK,
                                    axum::Json(json!({"task": {
                                        "id": "dispatched",
                                        "fromDevice": body["deviceId"],
                                        "toDevice": to_device,
                                    }})),
                                );
                            }
                            other => panic!("unexpected dispatch target: {other}"),
                        };
                        (status, axum::Json(json!({"task": {"id": ""}})))
                    }
                }),
            )
            .route(
                "/api/v1/auth/refresh",
                post(move || async move {
                    refresh_count.fetch_add(1, Ordering::Relaxed);
                    StatusCode::UNAUTHORIZED
                }),
            )
    })
    .await;

    for (target, expected) in [
        ("rejected", ErrorReason::TaskDeviceMismatch),
        ("offline", ErrorReason::TargetDeviceOffline),
        ("proxy-forbidden", ErrorReason::DispatchDeliveryUncertain),
        ("proxy-unauthorized", ErrorReason::DispatchDeliveryUncertain),
        ("timeout", ErrorReason::DispatchDeliveryUncertain),
        ("gateway", ErrorReason::DispatchDeliveryUncertain),
        ("missing-id", ErrorReason::DispatchDeliveryUncertain),
        ("wrong-device", ErrorReason::DispatchDeliveryUncertain),
    ] {
        let mut may_have_sent = false;
        let error = harness
            .service
            .dispatch_with_delivery(
                RemoteDispatchParams {
                    to_device: target.to_owned(),
                    url: "https://example.test/file".to_owned(),
                    file_name: None,
                    name_is_hint: false,
                    save_dir: None,
                },
                Some(&mut may_have_sent),
            )
            .await
            .expect_err("no verified receipt");
        let data = error.into_dispatch_rpc_error();
        let uncertain = expected == ErrorReason::DispatchDeliveryUncertain;
        assert_eq!(data.reason, Some(expected), "{target}");
        assert_eq!(data.dispatch_not_delivered, !uncertain, "{target}");
        assert_eq!(may_have_sent, uncertain, "{target}");
    }
    assert!(harness.service.tasks().await.is_empty());
    let confirmed = harness
        .service
        .dispatch(RemoteDispatchParams {
            to_device: "confirmed".to_owned(),
            url: "https://example.test/file".to_owned(),
            file_name: None,
            name_is_hint: false,
            save_dir: None,
        })
        .await
        .expect("matching receipt");
    assert_eq!(confirmed.task.id, "dispatched");
    assert_eq!(posts.load(Ordering::Relaxed), 9);
    assert_eq!(refreshes.load(Ordering::Relaxed), 0);
    harness.finish().await;
}

#[tokio::test]
async fn slow_daemon_response_does_not_block_logout_or_commit_to_replacement() {
    let harness = Harness::with_daemon("slow_daemon_epoch", |router| router).await;
    let epoch = harness.service.cloud.request_epoch();
    let replacement = harness.state.lock().await.credentials.clone();
    harness
        .state
        .lock()
        .await
        .remote_bindings
        .insert("a-task".to_owned(), "local-a".to_owned());
    // The recording daemon must acquire this mutex before replying.
    let response_barrier = harness.daemon_calls.lock().await;
    {
        let command = harness.service.execute_local_command(
            IncomingCommand {
                task_id: "a-task".to_owned(),
                action: RemoteCommandAction::Pause,
                command_id: "a-command".to_owned(),
                delete_files: false,
            },
            epoch,
        );
        tokio::pin!(command);
        assert!(futures_util::poll!(&mut command).is_pending());
        tokio::time::timeout(
            std::time::Duration::from_secs(1),
            harness.service.cloud.clear_session(),
        )
        .await
        .expect("logout must not wait for daemon response")
        .expect("logout");
        {
            let mut state = harness.state.lock().await;
            state.credentials = replacement;
            state
                .remote_bindings
                .insert("b-task".to_owned(), "local-b".to_owned());
        }
        drop(response_barrier);
        assert!(
            command.await.is_err(),
            "old completion cannot commit command dedup"
        );
    }
    assert!(
        !harness
            .service
            .runtime
            .lock()
            .await
            .confirmed_commands
            .contains("a-command")
    );
    assert!(
        harness
            .state
            .lock()
            .await
            .remote_bindings
            .contains_key("b-task")
    );
    assert_eq!(
        harness.daemon_calls.lock().await.len(),
        1,
        "already-issued local command may finish"
    );
    harness.finish().await;
}

#[tokio::test]
async fn stale_scope_rejects_both_streams_before_http() {
    let harness = Harness::new("stale_stream_http", |router| {
        router
            .route("/api/v1/tasks/events", get(live_events))
            .route("/api/v1/sync/events", get(live_events))
    })
    .await;
    let epoch = harness.service.cloud.request_epoch();
    let replacement = harness.state.lock().await.credentials.clone();
    harness
        .service
        .cloud
        .clear_session()
        .await
        .expect("logout A");
    harness.state.lock().await.credentials = replacement;
    let old = harness.service.cloud.at_epoch(epoch);
    assert!(old.remote_events("device-1").await.is_err());
    assert!(old.sync_events("device-1").await.is_err());
    assert_eq!(harness.mock.events.load(Ordering::SeqCst), 0);
    harness.finish().await;
}

#[tokio::test]
async fn stale_business_scope_and_post_commit_children_cannot_touch_replacement() {
    let harness = Harness::with_daemon("stale_business", |router| {
        router
            .route("/api/v1/tasks/remote", get(mock_remote_snapshot))
            .route("/api/v1/devices", get(online_roster))
            .route("/api/v1/tasks/{id}/status", post(mock_status))
    })
    .await;
    let epoch = harness.service.cloud.request_epoch();
    let replacement = harness.state.lock().await.credentials.clone();
    harness
        .service
        .cloud
        .clear_session()
        .await
        .expect("logout A");
    let pending = remote_task(json!({
        "id":"b-pending", "toDevice":"device-1", "status":"pending",
        "url":"https://example.com/b", "fileName":"b.bin"
    }));
    {
        let mut state = harness.state.lock().await;
        state.credentials = replacement;
        state.remote_tasks = vec![pending.clone()];
        state
            .remote_bindings
            .insert("b-bound".to_owned(), "local-b".to_owned());
    }
    let (_sender, lines) = tokio::sync::mpsc::channel(1);
    let roster = tokio::sync::Notify::new();
    let presence_ready = tokio::sync::Notify::new();
    presence_ready.notify_one();
    let transport_alive = std::sync::atomic::AtomicBool::new(true);
    let business =
        harness
            .service
            .business_loop(lines, &roster, &presence_ready, epoch, &transport_alive);
    // Exercise the stale worker itself, not its outer select/cancellation guard.
    match tokio::time::timeout(std::time::Duration::from_millis(500), business).await {
        Ok(Err(_)) | Err(_) => {}
        Ok(Ok(end)) => panic!("unexpected business exit: {end:?}"),
    }
    harness.service.accept_pending_dispatches_epoch(epoch).await;
    harness
        .service
        .resolve_status_conflict_epoch("b-bound", epoch)
        .await;
    harness
        .service
        .discard_local_task_epoch("b-bound", epoch, super::Discard::Explicit)
        .await;
    assert!(
        harness
            .service
            .create_local_task(&pending, None, epoch, || {})
            .await
            .is_err()
    );
    assert!(
        harness
            .service
            .report_local_progress_epoch(epoch)
            .await
            .is_err()
            || harness.mock.statuses.lock().await.is_empty()
    );
    assert_eq!(harness.mock.rosters.load(Ordering::SeqCst), 0);
    assert_eq!(harness.mock.snapshots.load(Ordering::SeqCst), 0);
    assert!(harness.mock.statuses.lock().await.is_empty());
    assert!(harness.daemon_calls.lock().await.is_empty());
    assert_ne!(
        connection_state(&harness.service).state,
        fluxdown_protocol::CloudConnectionState::Connected
    );
    let state = harness.state.lock().await;
    assert_eq!(state.remote_tasks[0].id, "b-pending");
    assert_eq!(
        state.remote_bindings.get("b-bound").map(String::as_str),
        Some("local-b")
    );
    drop(state);
    harness.finish().await;
}
