use std::sync::Arc;
use std::time::Duration;

use axum::http::{HeaderMap, HeaderValue, header};
use fluxdown_protocol::{AgentSnapshot, ApplicationErrorCode, RequestId, RpcRequest, RpcResponse};
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;

use super::{
    GatewayService, GatewayShell, Lane, ensure_exposed_auth_token, lane_for, load_or_create_bearer,
};

#[test]
fn subscription_parameters_require_named_fields_and_an_authorized_host() {
    use super::{method, subscription_params};
    for name in [
        method::DAEMON_RSS_VALIDATE,
        method::DAEMON_RSS_CREATE_SOURCE,
        method::DAEMON_RSS_UPDATE_SOURCE,
    ] {
        let mut array = serde_json::json!(["fluxdown.ftp", "ftp://example.test/"]);
        assert!(subscription_params(&mut array, name, true, false).is_err());
        for provider in [
            "fluxdown.ftp",
            "fluxdown.folder",
            "fluxdown.sftp",
            "fluxdown.dav",
            "fluxdown.ftps",
        ] {
            let mut params = serde_json::json!({"providerId": provider, "_subscriptionSession":"fake", "_remoteSession":"fake"});
            assert!(subscription_params(&mut params, name, false, false).is_err());
            assert!(subscription_params(&mut params, name, false, true).is_ok());
            assert_eq!(params, serde_json::json!({"providerId":provider}));
        }
    }
    let mut feed = serde_json::json!({"url":"https://example.test/rss", "discover":true});
    assert!(subscription_params(&mut feed, method::DAEMON_RSS_VALIDATE, false, false).is_ok());
    assert!(feed.get("discover").is_none());
    assert!(
        subscription_params(&mut feed, method::AGENT_SUBSCRIPTION_AUTHORIZE, false, true).is_err()
    );
}

#[tokio::test]
async fn service_bearer_is_exact_stable_and_private() {
    let dir = std::env::temp_dir().join(format!(
        "fluxdown_agent_token_{}_{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    tokio::fs::create_dir_all(&dir)
        .await
        .expect("create token dir");
    let first = load_or_create_bearer(&dir, None)
        .await
        .expect("create token");
    let second = load_or_create_bearer(&dir, None)
        .await
        .expect("reload token");
    assert_eq!(first, second);
    assert!(!first.is_empty());
    assert_eq!(first, first.trim());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.join("agent.token"))
            .expect("metadata")
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
    if let Err(error) = std::fs::remove_dir_all(&dir) {
        tracing::warn!(path = %dir.display(), %error, "bearer test cleanup failed");
    }
}

struct GatewayTestDirectory(std::path::PathBuf);

impl Drop for GatewayTestDirectory {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0)
            && error.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(path = %self.0.display(), %error, "gateway test cleanup failed");
        }
    }
}

struct TestGateway {
    service: Arc<GatewayService>,
    state: Arc<tokio::sync::Mutex<crate::state::AgentState>>,
    store: Arc<crate::state::StateStore>,
    api_token: fluxdown_api::auth::TokenCell,
    dir: std::path::PathBuf,
    endpoint_dir: std::path::PathBuf,
    bound_ip: std::net::IpAddr,
    cancel: tokio_util::sync::CancellationToken,
    server_task: tokio::task::JoinHandle<Result<(), std::io::Error>>,
    cleanup: GatewayTestDirectory,
}

#[derive(Default)]
struct GatewayTestExtras {
    tray_receipts: bool,
    daemon: Option<crate::daemon_client::DaemonClient>,
    daemon_config: Option<crate::daemon_client::DaemonClientConfig>,
}

#[tokio::test]
async fn refused_capture_confirmation_remains_retryable_on_the_same_connection() {
    use fluxdown_protocol::method;
    use serde_json::json;

    let gateway = TestGateway::new("capture_not_delivered").await;
    let receipt = gateway
        .service
        .capture
        .submit(
            serde_json::from_value(json!({
                "url": "https://example.test/file.zip", "saveDir": "/chosen"
            }))
            .unwrap(),
            crate::capture::CaptureOrigin::Prompt,
        )
        .await
        .unwrap();
    let id = &receipt["transactionIds"][0];
    // The gateway is live but its test daemon cannot accept the creation.
    let error = gateway
        .service
        .dispatch_local(
            method::AGENT_CAPTURE_RESOLVE,
            json!({"transactionId": id, "accepted": true}),
        )
        .await
        .unwrap_err();
    assert_eq!(error.code, ApplicationErrorCode::Conflict);
    assert!(!error.retryable);
    assert!(error.dispatch_not_delivered);
    let pending = gateway
        .service
        .dispatch_local(method::AGENT_CAPTURE_LIST, json!({}))
        .await
        .unwrap();
    assert_eq!(&pending[0]["transactionId"], id);
    gateway.finish().await;
}

#[tokio::test]
async fn cloud_dispatch_distinguishes_refusal_from_an_uncertain_write() {
    use axum::{Json, http::StatusCode, routing::post};
    use serde_json::{Value, json};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let app = axum::Router::new().route(
        "/api/v1/tasks/dispatch",
        post(|Json(body): Json<Value>| async move {
            if body["toDevice"] == "offline" {
                (
                    StatusCode::CONFLICT,
                    Json(json!({"code": "target_device_offline"})),
                )
            } else {
                (
                    StatusCode::NOT_FOUND,
                    Json(json!({"message": "proxy returned no upstream route"})),
                )
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });
    let gateway = TestGateway::new("cloud_dispatch_uncertainty").await;
    gateway
        .service
        .cloud
        .set_endpoint(&format!("http://{address}"))
        .await
        .unwrap();
    gateway.state.lock().await.credentials = Some(crate::state::CloudCredentials {
        access_token: "access".into(),
        refresh_token: "refresh".into(),
        expires_at_unix: i64::MAX,
        session: None,
        issuer: String::new(),
    });

    for (params, expected_code, reason, not_delivered) in [
        (
            json!({"toDevice": "other", "url": "https://example.test/file"}),
            ApplicationErrorCode::Unavailable,
            Some(fluxdown_protocol::ErrorReason::DispatchDeliveryUncertain),
            false,
        ),
        (
            json!({"toDevice": "offline", "url": "https://example.test/file"}),
            ApplicationErrorCode::Unavailable,
            Some(fluxdown_protocol::ErrorReason::TargetDeviceOffline),
            true,
        ),
    ] {
        let error = gateway
            .service
            .dispatch_local(fluxdown_protocol::method::AGENT_REMOTE_DISPATCH, params)
            .await
            .unwrap_err();
        assert_eq!(error.code, expected_code);
        assert_eq!(error.reason, reason);
        assert_eq!(error.dispatch_not_delivered, not_delivered);
    }
    gateway.finish().await;
    server.abort();
}

/// 云端先推送 `session.revoked`、后答 204：注销仍算成功，本机记录照样排队删除；云端拒绝时什么都不删。
#[tokio::test]
async fn deleting_an_account_survives_the_revocation_push_arriving_first() {
    use axum::http::StatusCode;
    use axum::routing::post;
    use serde_json::json;

    for (answer, deleted) in [
        (StatusCode::NO_CONTENT, true),
        (StatusCode::BAD_REQUEST, false),
    ] {
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let (entered, go) = (started.clone(), release.clone());
        let app = axum::Router::new()
            .route("/api/v1/me/delete", post(move || {
                let (entered, go) = (entered.clone(), go.clone());
                async move {
                    entered.notify_one();
                    go.notified().await;
                    answer
                }
            }))
            .route("/api/v1/auth/login", post(|| async {
                axum::Json(json!({
                    "accessToken": "access", "refreshToken": "refresh", "expiresIn": 3600,
                    "user": {"id": "A", "email": "", "nickname": "", "plan": "free", "status": "active", "createdAt": ""},
                    "entitlements": {},
                    "device": {"id": "row", "deviceId": "device", "name": "", "createdAt": "", "lastSeenAt": ""}
                }))
            }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("address");
        let server = tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
        let gateway = TestGateway::new("delete_account_push").await;
        let service = &gateway.service;
        service
            .cloud
            .set_endpoint(&format!("http://{address}"))
            .await
            .expect("endpoint");
        service
            .auth
            .login(&json!({"account": "A"}))
            .await
            .expect("login");
        let epoch = service.cloud.request_epoch();
        let push = async {
            started.notified().await;
            service
                .cloud
                .revoke_session_epoch(fluxdown_protocol::ErrorReason::SessionExpired, epoch)
                .await
                .expect("revoked by the push");
            release.notify_one();
        };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(service.delete_account(json!({})), push)
        })
        .await
        .expect("deletion answers");
        assert_eq!(result.is_ok(), deleted);
        assert_eq!(
            gateway.state.lock().await.community.forgotten.contains("A"),
            deleted
        );
        gateway.finish().await;
        server.abort();
    }
}

#[tokio::test]
async fn independent_connections_discard_profile_and_dispatch_from_previous_account() {
    use axum::routing::{get, post};
    use serde_json::json;

    for profile in [true, false] {
        let started = Arc::new(tokio::sync::Notify::new());
        let release = Arc::new(tokio::sync::Notify::new());
        let delayed = {
            let started = started.clone();
            let release = release.clone();
            move || {
                let started = started.clone();
                let release = release.clone();
                async move {
                    started.notify_one();
                    release.notified().await;
                    axum::Json(if profile {
                        json!({"id": "A", "email": "", "nickname": "", "plan": "free", "status": "active", "createdAt": "", "entitlements": {}})
                    } else {
                        json!({"task": {"id": "A-task"}})
                    })
                }
            }
        };
        let app = axum::Router::new()
                .route("/api/v1/me", get(delayed.clone()))
                .route("/api/v1/tasks/dispatch", post(delayed))
                .route("/api/v1/auth/logout", post(|| async { axum::http::StatusCode::NO_CONTENT }))
                .route("/api/v1/auth/login", post(|axum::Json(body): axum::Json<serde_json::Value>| async move {
                    let account = body["account"].as_str().expect("account");
                    axum::Json(json!({
                        "accessToken": format!("access-{account}"),
                        "refreshToken": format!("refresh-{account}"),
                        "expiresIn": 3600,
                        "user": {"id": account, "email": "", "nickname": "", "plan": "free", "status": "active", "createdAt": ""},
                        "entitlements": {},
                        "device": {"id": "row", "deviceId": "device", "name": "", "createdAt": "", "lastSeenAt": ""}
                    }))
                }));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("address");
        let server = tokio::spawn(async move { axum::serve(listener, app).await.expect("serve") });
        let gateway = TestGateway::new("account_response_epoch").await;
        gateway
            .service
            .cloud
            .set_endpoint(&format!("http://{address}"))
            .await
            .expect("endpoint");
        gateway
            .service
            .auth
            .login(&json!({"account": "A"}))
            .await
            .expect("login A");
        let response_epoch = gateway.service.cloud.request_epoch();
        let already_decoded_profile = {
            let state = gateway.state.lock().await;
            let session = state
                .credentials
                .as_ref()
                .expect("A credentials")
                .session
                .as_ref()
                .expect("A session");
            serde_json::to_value(fluxdown_protocol::CloudProfile {
                user: session.user.clone(),
                entitlements: session.entitlements.clone(),
                current_plan: session.current_plan.clone(),
                purchase_credit_minor: 0,
                active_subscription: session.active_subscription.clone(),
            })
            .expect("decoded profile fixture")
        };
        // Two independent WS connections have independent lanes. Invoke their
        // shared service concurrently, without an artificial global lane lock.
        let old_connection = async {
            if profile {
                gateway
                    .service
                    .profile_request(reqwest::Method::GET, "", None, true)
                    .await
                    .is_err()
            } else {
                gateway
                    .service
                    .remote
                    .dispatch(
                        serde_json::from_value(json!({
                            "toDevice": "other", "url": "https://example.test/file"
                        }))
                        .expect("dispatch params"),
                    )
                    .await
                    .is_err()
            }
        };
        let new_connection = async {
            started.notified().await;
            gateway.service.auth.logout().await.expect("logout A");
            gateway
                .service
                .auth
                .login(&json!({"account": "B"}))
                .await
                .expect("login B");
            release.notify_one();
        };
        let (rejected, ()) = tokio::time::timeout(Duration::from_secs(5), async {
            tokio::join!(old_connection, new_connection)
        })
        .await
        .expect("independent connections complete");
        assert!(rejected);
        // Also exercise the final commit boundary: transport may already
        // have accepted A's response before B logs in. A transport-only
        // epoch check cannot protect this separate state-lock acquisition.
        let stale_error = gateway
            .service
            .cloud
            .persist_profile(response_epoch, already_decoded_profile)
            .await
            .expect_err("decoded A profile cannot commit to B");
        assert_eq!(stale_error.code.as_deref(), Some("session_changed"));
        let state = gateway.state.lock().await;
        assert_eq!(
            state
                .credentials
                .as_ref()
                .expect("B credentials")
                .session
                .as_ref()
                .expect("B session")
                .user
                .id,
            "B"
        );
        assert!(state.remote_tasks.is_empty());
        drop(state);
        let snapshot = super::agent_snapshot(&gateway.service.events).expect("snapshot");
        assert_eq!(snapshot.session.expect("projected B").user.id, "B");
        assert!(snapshot.remote_tasks.is_empty());
        assert!(
            gateway
                .store
                .load()
                .await
                .expect("reload")
                .remote_tasks
                .is_empty()
        );
        server.abort();
    }
}

impl TestGateway {
    async fn new(label: &str) -> Self {
        Self::new_mode(label, false).await
    }

    async fn new_mode(label: &str, server_mode: bool) -> Self {
        Self::new_server_mode(label, server_mode, false).await
    }

    async fn new_server_mode(label: &str, server_mode: bool, allow_local_platform: bool) -> Self {
        Self::new_bound_opts(label, server_mode, allow_local_platform, "127.0.0.1:0").await
    }

    async fn new_bound(label: &str, server_mode: bool, address: &str) -> Self {
        Self::new_bound_opts(label, server_mode, false, address).await
    }

    async fn new_bound_opts(
        label: &str,
        server_mode: bool,
        allow_local_platform: bool,
        address: &str,
    ) -> Self {
        Self::new_bound_link(
            label,
            server_mode,
            allow_local_platform,
            address,
            true,
            false,
            GatewayTestExtras::default(),
        )
        .await
    }

    /// 不装配直连服务的网关（精简宿主）：不下发 `agent.deviceLink` 能力。
    async fn new_without_link(label: &str) -> Self {
        Self::new_bound_link(
            label,
            false,
            false,
            "127.0.0.1:0",
            false,
            false,
            GatewayTestExtras::default(),
        )
        .await
    }

    async fn new_with_logging(label: &str) -> Self {
        Self::new_bound_link(
            label,
            false,
            false,
            "127.0.0.1:0",
            true,
            true,
            GatewayTestExtras::default(),
        )
        .await
    }

    async fn new_bound_link(
        label: &str,
        server_mode: bool,
        allow_local_platform: bool,
        address: &str,
        attach_link: bool,
        attach_logging: bool,
        extras: GatewayTestExtras,
    ) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "fluxdown_agent_{label}_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let cleanup = GatewayTestDirectory(dir.clone());
        let store = Arc::new(
            crate::state::StateStore::open(dir.clone())
                .await
                .expect("open agent test store"),
        );
        let listener = tokio::net::TcpListener::bind(address)
            .await
            .expect("bind real test gateway");
        let bound = listener.local_addr().expect("test gateway address");
        let mut initial = crate::state::AgentState::default();
        initial.gateway.port = bound.port();
        initial.gateway.lan_enabled = !bound.ip().is_loopback();
        initial.gateway.lan_active = !bound.ip().is_loopback();
        store.save(&initial).await.expect("save initial gateway");
        let endpoint_dir = dir.join("bearer-location");
        store
            .save_gateway_endpoint(&endpoint_dir, bound)
            .await
            .expect("publish initial endpoint");
        let events = crate::event_hub::AgentEventHub::new(AgentSnapshot {
            gateway: initial.gateway.clone(),
            ..AgentSnapshot::default()
        });
        let state = Arc::new(tokio::sync::Mutex::new(initial));
        let daemon = Arc::new(
            extras
                .daemon
                .unwrap_or_else(crate::daemon_client::DaemonClient::disconnected),
        );
        let cloud_client = crate::cloud::CloudClient::new(
            "http://127.0.0.1:9".to_owned(),
            state.clone(),
            store.clone(),
        )
        .expect("build agent test cloud client")
        .with_events(events.clone());
        let cloud_api = crate::cloud::CloudApi::new(cloud_client.clone());
        let auth = Arc::new(crate::cloud::CloudAuthService::new(
            cloud_client,
            events.clone(),
        ));
        let sync = Arc::new(crate::sync::SyncService::new(
            cloud_api.clone(),
            daemon.clone(),
            events.clone(),
            state.clone(),
            store.clone(),
        ));
        let remote = Arc::new(crate::remote::RemoteTaskService::new(
            cloud_api.clone(),
            daemon.clone(),
            events.clone(),
            state.clone(),
            store.clone(),
        ));
        let notify = Arc::new(crate::cloud_notify::CloudNotifyService::new(
            cloud_api.clone(),
            events.clone(),
            state.clone(),
            store.clone(),
            tokio_util::sync::CancellationToken::new(),
        ));
        let shell = crate::shell::ShellState::new(
            if extras.tray_receipts {
                crate::shell::TrayAvailability::Available
            } else {
                crate::shell::TrayAvailability::Unavailable(
                    fluxdown_protocol::TrayUnavailableReason::NotBuilt,
                )
            },
            daemon.clone(),
            events.clone(),
        );
        let capture = Arc::new(crate::capture::CaptureService::new(
            daemon.clone(),
            events.clone(),
            shell.clone(),
        ));
        let local = GatewayShell {
            shell,
            power: Arc::new(crate::power::PowerService::new(events.clone())),
            game_mode: Arc::new(crate::game_mode::GameModeService::disabled(events.clone())),
            lifecycle: Arc::new(crate::lifecycle::Lifecycle::new(
                tokio_util::sync::CancellationToken::new(),
                daemon.clone(),
                Arc::new(crate::supervisor::DaemonSupervisor::new(Some(
                    "127.0.0.1:9".parse().expect("test daemon address"),
                ))),
                dir.clone(),
                events.clone(),
            )),
            notifier: Arc::new(crate::notification::Notifier::new(dir.clone())),
        };
        let daemon_config = extras.daemon_config.unwrap_or_else(|| {
            crate::daemon_client::DaemonClientConfig::new("ws://127.0.0.1:9/rpc", String::new())
        });
        let blobs =
            Arc::new(crate::capture::DaemonBlobClient::new(&daemon_config).expect("blob client"));
        let api_switches = Arc::new(fluxdown_api::server::ApiRuntimeSwitches::new(
            false, false, false, false, false,
        ));
        let api_token = fluxdown_api::auth::TokenCell::new("");
        let diagnostics = Arc::new(crate::diagnostics::DiagnosticsService::new(
            daemon.clone(),
            daemon_config.clone(),
            events.clone(),
            state.clone(),
            store.clone(),
            api_switches.clone(),
            api_token.clone(),
        ));
        let update = Arc::new(crate::update::UpdateService::unsupported(
            events.clone(),
            dir.join("update-data"),
            crate::egress::Egress::system_default(),
        ));
        let link = crate::link::LinkService::new(crate::link::LinkServiceParts {
            events: events.clone(),
            state: state.clone(),
            store: store.clone(),
            tasks: Arc::new(crate::link::DaemonTaskCreator::new(daemon.clone())),
            bound,
            server_mode,
            network: crate::link::LinkNetworkOptions {
                mdns: false,
                advertise: Vec::new(),
            },
        });
        let api_host = Arc::new(crate::api_host::AgentApiHost::new(
            daemon.clone(),
            events.clone(),
            capture.clone(),
            blobs.clone(),
            link.clone(),
            None,
            server_mode,
        ));
        let mut api_config = fluxdown_api::server::ApiServerConfig::from_config_map(
            &std::collections::HashMap::new(),
            fluxdown_protocol::APP_VERSION,
        )
        .with_runtime_switches(api_switches.clone());
        api_config.token = api_token.clone();
        api_config.lan_enabled = !bound.ip().is_loopback();
        api_config.enforce_loopback_host = bound.ip().is_loopback();
        let assistant = Arc::new(crate::assistant::AssistantService::new(
            cloud_api.clone(),
            events.clone(),
            tokio_util::sync::CancellationToken::new(),
        ));
        let offline = Arc::new(crate::offline::OfflineService::new(
            cloud_api.clone(),
            daemon.clone(),
            events.clone(),
            state.clone(),
            store.clone(),
        ));
        let community = Arc::new(crate::community::CommunityService::new(
            cloud_api.clone(),
            state.clone(),
            store.clone(),
        ));
        let sniff_base = cloud_api.clone();
        let sniff_rules = Arc::new(crate::sniff_rules::SniffRuleStore::new(
            dir.join("sniff-rules"),
            crate::egress::Egress::system_default(),
            Arc::new(move || sniff_base.endpoint().base_url),
        ));
        let mut gateway = GatewayService::new(
            daemon,
            events.clone(),
            auth,
            Arc::new(cloud_api),
            sync,
            remote,
            notify,
            capture,
            blobs.clone(),
            diagnostics.clone(),
            update,
            state.clone(),
            store.clone(),
            api_switches,
            api_token.clone(),
            local,
        )
        .with_server_mode(server_mode)
        .with_assistant(assistant)
        .with_offline(offline)
        .with_community(community)
        .with_sniff_rules(sniff_rules);
        if attach_link {
            gateway = gateway.with_link(link.clone());
        }
        if attach_logging {
            gateway = gateway.with_logging_dir(dir.join("engine-data"));
        }
        let service = Arc::new(gateway);
        let cancel = tokio_util::sync::CancellationToken::new();
        let server_handle = if server_mode {
            let (_ready_tx, ready_rx) = tokio::sync::watch::channel(true);
            Some(Arc::new(
                crate::server_mode::ServerHandle::new(crate::server_mode::ServerHandleParts {
                    token: api_token.clone(),
                    state: state.clone(),
                    store: store.clone(),
                    events: events.clone(),
                    ready: ready_rx,
                    blobs: blobs.clone(),
                    diagnostics: diagnostics.clone(),
                    daemon: daemon_config,
                    webroot: None,
                    demo: false,
                    allow_local_platform,
                    link: attach_link.then(|| link.clone()),
                    setup_gate: Arc::new(crate::server_mode::SetupGate::new(&dir)),
                })
                .expect("server handle"),
            ))
        } else {
            None
        };
        let server_task = tokio::spawn(super::serve(
            listener,
            None,
            service.clone(),
            api_host,
            api_config,
            "test-official-bearer".to_owned(),
            cancel.clone(),
            server_handle,
            Some(endpoint_dir.clone()),
        ));
        super::restart::probe(bound, "test-official-bearer")
            .await
            .expect("initial gateway readiness");
        Self {
            service,
            state,
            store,
            api_token,
            dir,
            endpoint_dir,
            bound_ip: bound.ip(),
            cancel,
            server_task,
            cleanup,
        }
    }

    async fn call(&self, method_name: &str, params: serde_json::Value) -> RpcResponse {
        self.service
            .call_with(
                &super::SessionContext::local(!self.service.server_mode),
                RpcRequest::new(RequestId::Integer(1), method_name, Some(params)),
            )
            .await
    }

    async fn finish(self) {
        let Self {
            service,
            state,
            store,
            api_token: _,
            dir: _,
            endpoint_dir: _,
            bound_ip: _,
            cancel,
            server_task,
            cleanup,
        } = self;
        cancel.cancel();
        server_task
            .await
            .expect("gateway owner join")
            .expect("gateway owner shutdown");
        drop(service);
        drop(state);
        drop(store);
        drop(cleanup);
    }

    async fn patch_log_level(&self, level: &str) -> RpcResponse {
        self.call(
            fluxdown_protocol::method::AGENT_PREFERENCES_PATCH,
            serde_json::json!({"values": {(crate::logging::LEVEL_PREF): level}}),
        )
        .await
    }

    async fn wire_snapshot(&self) -> serde_json::Value {
        let response = self
            .call(
                fluxdown_protocol::method::SYSTEM_SNAPSHOT,
                serde_json::json!({}),
            )
            .await;
        let RpcResponse::Success(snapshot) = response else {
            panic!("snapshot failed: {response:?}");
        };
        snapshot.result
    }

    async fn assert_log_level_rejected(
        &self,
        level: &str,
        code: ApplicationErrorCode,
        field: Option<&str>,
    ) {
        let before = self.wire_snapshot().await;
        let preferences = self.state.lock().await.preferences.clone();
        let response = self.patch_log_level(level).await;
        let RpcResponse::Failure(failure) = response else {
            panic!("log level patch unexpectedly succeeded: {response:?}");
        };
        let data = failure.error.data.expect("log level error data");
        assert_eq!(data.code, code);
        assert_eq!(data.field.as_deref(), field);
        assert!(!data.retryable);
        assert_eq!(self.state.lock().await.preferences, preferences);
        let after = self.wire_snapshot().await;
        assert_eq!(after["sequence"], before["sequence"]);
        assert_eq!(
            after["body"]["snapshot"]["preferences"],
            before["body"]["snapshot"]["preferences"]
        );
    }

    async fn patch_gateway(&self, params: serde_json::Value) -> serde_json::Value {
        let response = self
            .call(fluxdown_protocol::method::AGENT_GATEWAY_PATCH, params)
            .await;
        let RpcResponse::Success(success) = response else {
            panic!("gateway patch failed: {response:?}");
        };
        success.result
    }

    async fn user_token(&self) -> String {
        self.state.lock().await.gateway_user_token.clone()
    }

    async fn address(&self) -> std::net::SocketAddr {
        crate::state::gateway_client_address(std::net::SocketAddr::new(
            self.bound_ip,
            self.state.lock().await.gateway.port,
        ))
    }

    async fn endpoint_bytes(&self) -> Vec<u8> {
        tokio::fs::read(self.endpoint_dir.join("gateway-endpoint.json"))
            .await
            .expect("read published endpoint")
    }

    async fn assert_live(&self) {
        let address = self.address().await;
        super::restart::probe(address, "test-official-bearer")
            .await
            .expect("official API stays live");
        let response = reqwest::Client::builder()
            .no_proxy()
            .build()
            .expect("local HTTP client")
            .get(format!("http://{address}/ping"))
            .send()
            .await
            .expect("live /ping");
        assert_eq!(response.status(), axum::http::StatusCode::OK);
    }

    async fn assert_unchanged(
        &self,
        before: &fluxdown_protocol::GatewayStatusDto,
        endpoint: &[u8],
        sequence: u64,
    ) {
        self.assert_live().await;
        assert_eq!(&self.state.lock().await.gateway, before);
        assert_eq!(
            &self.store.load().await.expect("persisted rollback").gateway,
            before
        );
        assert_eq!(self.endpoint_bytes().await, endpoint);
        assert_eq!(self.user_token().await, "original-token");
        assert_eq!(&*self.api_token.get(), "original-token");
        assert_eq!(self.service.events.snapshot().sequence, sequence);
    }
}

#[tokio::test]
async fn log_level_preference_patch_persists_and_projects() {
    let harness = TestGateway::new_with_logging("log_level_persists").await;
    let response = harness.patch_log_level(" debug ").await;
    let RpcResponse::Success(success) = response else {
        panic!("log level patch failed: {response:?}");
    };
    assert_eq!(success.result["ok"], true);
    assert!(
        success.result["revision"]
            .as_u64()
            .is_some_and(|rev| rev > 0)
    );
    assert_eq!(
        fluxdown_logfile::startup::read_level(&harness.dir.join("engine-data"))
            .expect("read persisted log level"),
        Some(fluxdown_logfile::Level::Debug)
    );
    let snapshot = harness.wire_snapshot().await;
    let preferences = &snapshot["body"]["snapshot"]["preferences"];
    assert_eq!(preferences["values"][crate::logging::LEVEL_PREF], "debug");
    assert_eq!(preferences["revision"], success.result["revision"]);
    harness.finish().await;
}

#[tokio::test]
async fn log_level_preference_patch_rejects_invalid_value() {
    let harness = TestGateway::new_with_logging("log_level_invalid").await;
    harness
        .assert_log_level_rejected(
            "trace",
            ApplicationErrorCode::InvalidArgument,
            Some(crate::logging::LEVEL_PREF),
        )
        .await;
    assert!(!harness.dir.join("engine-data").exists());
    harness.finish().await;
}

#[tokio::test]
async fn server_system_open_batch_accepts_links_without_importing_local_paths() {
    use fluxdown_protocol::method::AGENT_CAPTURE_SUBMIT;
    use serde_json::json;

    let harness = TestGateway::new_mode("server-system-open-batch", true).await;
    let link = |name: &str| json!({ "request": { "url": format!("https://example.test/{name}"), "filename": name } });
    let response = harness
        .call(
            AGENT_CAPTURE_SUBMIT,
            json!({ "silent": true, "items": [link("first.zip"), link("second.zip")] }),
        )
        .await;
    let RpcResponse::Success(response) = response else {
        panic!("server should accept system-open links: {response:?}");
    };
    assert_eq!(response.result["rejected"], 0);
    let ids = response.result["transactionIds"]
        .as_array()
        .expect("capture IDs");
    let pending = harness.service.capture.list().await;
    assert_eq!(pending.len(), 2);
    assert_eq!(ids.len(), 2);
    for (name, id) in ["first.zip", "second.zip"].into_iter().zip(ids) {
        let captured = pending
            .iter()
            .find(|item| Some(item.transaction_id.as_str()) == id.as_str())
            .expect("queued link");
        assert_eq!(captured.url, format!("https://example.test/{name}"));
        assert_eq!(captured.file_name, name);
    }

    let response = harness
        .call(
            AGENT_CAPTURE_SUBMIT,
            json!({
                "silent": true,
                "items": [link("third.zip"), { "path": harness.dir.join("local.torrent") }],
            }),
        )
        .await;
    let RpcResponse::Success(response) = response else {
        panic!("a local path should not prevent other links from queuing: {response:?}");
    };
    assert_eq!(response.result["unreportedRejected"], 1);
    assert_eq!(
        response.result["transactionIds"]
            .as_array()
            .expect("capture IDs")
            .len(),
        1
    );
    let pending = harness.service.capture.list().await;
    assert_eq!(pending.len(), 3);
    assert!(
        pending
            .iter()
            .any(|item| item.url == "https://example.test/third.zip")
    );
    harness.finish().await;
}

#[tokio::test]
async fn system_open_batch_retains_device_routing_context() {
    use fluxdown_protocol::method;
    use serde_json::json;

    let harness = TestGateway::new("system-open-batch-routing-context").await;
    assert!(matches!(
        harness
            .call(
                method::AGENT_PREFERENCES_PATCH,
                json!({ "values": {
                        (crate::capture::SILENT_DOWNLOAD_PREF): true,
                        "download.capture_device_rules": "zip=link:unavailable",
                    } }),
            )
            .await,
        RpcResponse::Success(_)
    ));
    let response = harness
            .call(
                method::AGENT_CAPTURE_SUBMIT,
                json!({ "silent": true, "items": [
                    { "request": { "url": "https://example.test/deep-link.zip" }, "contextUnknown": true },
                    { "request": { "url": "https://example.test/direct.zip" } },
                ] }),
            )
            .await;
    let RpcResponse::Success(response) = response else {
        panic!("expected a routing receipt: {response:?}");
    };
    let pending = harness.service.capture.list().await;
    assert_eq!(response.result["pendingCount"], 2);
    assert_eq!(response.result["rejected"], 0);
    assert_eq!(
        response.result["transactionIds"],
        json!([pending[0].transaction_id, pending[1].transaction_id])
    );
    assert_eq!(
        pending[0].routing_error.as_deref(),
        Some("captureRoutingContextRequired")
    );
    assert_eq!(pending[0].suggested_target, None);
    assert_eq!(
        pending[1].routing_error.as_deref(),
        Some("captureRoutingTargetUnavailable")
    );
    assert_eq!(
        pending[1].suggested_target.as_deref(),
        Some("link:unavailable")
    );
    harness.finish().await;
}

#[tokio::test]
async fn system_open_publishes_once_per_batch_and_admits_each_wrapper_atomically() {
    use fluxdown_protocol::{AgentEvent, ServiceEvent, method::AGENT_CAPTURE_SUBMIT};
    use serde_json::json;

    let harness = TestGateway::new("atomic-system-open-wrapper").await;
    let mut events = harness.service.events.subscribe();
    let original = crate::capture::CAPTURE_CAPACITY - 1;
    let urls = (1..original)
        .map(|index| format!("https://example.test/{index}\n"))
        .collect::<String>();
    let submit = |urls: Vec<String>| {
        let items = urls
            .into_iter()
            .map(|url| json!({ "request": { "url": url } }))
            .collect::<Vec<_>>();
        harness.call(
            AGENT_CAPTURE_SUBMIT,
            json!({ "silent": true, "items": items }),
        )
    };
    let response = submit(vec!["https://example.test/0".into(), urls]).await;
    let RpcResponse::Success(response) = response else {
        panic!("the batch must return a capture receipt: {response:?}");
    };
    assert_eq!(
        response.result["transactionIds"].as_array().map(Vec::len),
        Some(original)
    );
    assert_eq!(response.result["unreportedRejected"], 0);
    assert!(matches!(
        &events.try_recv().expect("capture queue update").event,
        ServiceEvent::Agent(AgentEvent::PendingCapturesChanged(queued)) if queued.len() == original
    ));
    assert!(matches!(
        events.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));

    let response = submit(vec![
        "https://example.test/a\nhttps://example.test/b".into(),
    ])
    .await;
    let RpcResponse::Success(response) = response else {
        panic!("an overflowing wrapper must return a batch receipt: {response:?}");
    };
    assert_eq!(response.result["transactionIds"], json!([]));
    assert_eq!(response.result["unreportedRejected"], 2);
    assert_eq!(harness.service.capture.list().await.len(), original);

    let response = harness
        .call(
            AGENT_CAPTURE_SUBMIT,
            json!({ "silent": true, "items": [{ "request": {
                    "url": "https://example.test/a\n\nhttps://example.test/b",
                    "filename": false
                }}] }),
        )
        .await;
    let RpcResponse::Success(response) = response else {
        panic!("a malformed wrapper must return a batch receipt: {response:?}");
    };
    assert_eq!(response.result["transactionIds"], json!([]));
    assert_eq!(response.result["unreportedRejected"], 2);
    assert_eq!(harness.service.capture.list().await.len(), original);
    assert!(matches!(
        events.try_recv(),
        Err(tokio::sync::broadcast::error::TryRecvError::Empty)
    ));

    let response = submit(vec!["https://example.test/tail".into()]).await;
    let RpcResponse::Success(response) = response else {
        panic!("a singleton tail must return a batch receipt: {response:?}");
    };
    assert_eq!(
        response.result["transactionIds"].as_array().map(Vec::len),
        Some(1)
    );
    assert_eq!(response.result["unreportedRejected"], 0);
    harness.finish().await;
}

#[tokio::test]
async fn system_open_rejects_cumulative_expansion_before_dispatch() {
    use fluxdown_protocol::method::{AGENT_CAPTURE_SUBMIT, AGENT_PREFERENCES_PATCH};
    use serde_json::json;

    let harness = TestGateway::new("expanded-system-open-limit").await;
    let expanded = |count| {
        (0..count)
            .map(|index| format!("https://example.test/{index}\n \n"))
            .collect::<String>()
    };
    for silent_download in [true, false] {
        assert!(matches!(
            harness
                .call(
                    AGENT_PREFERENCES_PATCH,
                    json!({
                        "values": {
                            (crate::capture::SILENT_DOWNLOAD_PREF): silent_download,
                        },
                    }),
                )
                .await,
            RpcResponse::Success(_)
        ));
        for (field, params) in [
            (
                "items",
                json!({ "silent": true, "items": [
                        { "url": "https://example.test/first" },
                        { "request": { "url": expanded(super::SYSTEM_OPEN_BATCH_LIMIT - 1) } },
                        { "path": harness.dir.join("not-imported.torrent") },
                    ] }),
            ),
            (
                "request",
                json!({
                    "silent": true,
                    "request": { "url": expanded(super::SYSTEM_OPEN_BATCH_LIMIT + 1) },
                }),
            ),
        ] {
            let response = harness.call(AGENT_CAPTURE_SUBMIT, params).await;
            let RpcResponse::Failure(response) = response else {
                panic!("oversized expansion was admitted: {response:?}");
            };
            let error = response.error.data.expect("invalid capture field");
            assert_eq!(error.code, ApplicationErrorCode::InvalidArgument);
            assert_eq!(error.field.as_deref(), Some(field));
            assert!(harness.service.capture.list().await.is_empty());
        }
    }

    let response = harness
        .call(
            AGENT_CAPTURE_SUBMIT,
            json!({ "silent": true, "items": [
                    { "url": "https://example.test/first" },
                    { "request": { "url": expanded(super::SYSTEM_OPEN_BATCH_LIMIT - 1) } },
                ] }),
        )
        .await;
    let RpcResponse::Success(response) = response else {
        panic!("expansion at the limit was rejected: {response:?}");
    };
    let ids = response.result["transactionIds"]
        .as_array()
        .expect("capture IDs");
    assert_eq!(ids.len(), super::SYSTEM_OPEN_BATCH_LIMIT);
    harness.finish().await;
}

#[tokio::test]
async fn silent_batch_distinguishes_lost_daemon_reply_on_live_desktop_connection() {
    use crate::capture::tests::{
        authenticate_test_daemon, socket_request as daemon_request,
        socket_response as daemon_response,
    };
    use crate::daemon_client::{DaemonClient, DaemonClientConfig, DaemonClientEvent};
    use fluxdown_protocol::{RpcErrorData, RpcErrorObject, method};
    use serde_json::{Value, json};

    const TOKEN: &str = "gateway-batch-daemon-test";
    tokio::time::timeout(Duration::from_secs(5), async {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
                .await
                .expect("bind daemon");
            let address = listener.local_addr().expect("daemon address");
            let mock_daemon = tokio::spawn(async move {
                let (stream, _) = listener.accept().await.expect("accept daemon client");
                let mut socket = tokio_tungstenite::accept_async(stream)
                    .await
                    .expect("daemon WS");
                authenticate_test_daemon(&mut socket, TOKEN).await;

                let rejected = daemon_request(&mut socket).await;
                assert_eq!(rejected.method, method::DAEMON_TASK_CREATE);
                assert_eq!(
                    rejected.params.expect("params")["request"]["url"],
                    "https://example.test/rejected"
                );
                daemon_response(
                    &mut socket,
                    RpcResponse::failure(
                        rejected.id,
                        RpcErrorObject::application(
                            "invalid download request",
                            RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false),
                        ),
                    ),
                )
                .await;

                let confirmed = daemon_request(&mut socket).await;
                assert_eq!(confirmed.method, method::DAEMON_TASK_CREATE);
                assert_eq!(
                    confirmed.params.expect("params")["request"]["url"],
                    "https://example.test/confirmed"
                );
                daemon_response(
                    &mut socket,
                    RpcResponse::success(confirmed.id, json!({"taskId": "confirmed", "created": true})),
                )
                .await;

                let lost = daemon_request(&mut socket).await;
                assert_eq!(lost.method, method::DAEMON_TASK_CREATE);
                assert_eq!(
                    lost.params.expect("params")["request"]["url"],
                    "https://example.test/lost"
                );
                // The daemon consumed the request; its reply is lost before the gateway sees it.
                drop(socket);

                let (stream, _) = listener.accept().await.expect("reconnect daemon client");
                let mut socket = tokio_tungstenite::accept_async(stream)
                    .await
                    .expect("daemon WS");
                authenticate_test_daemon(&mut socket, TOKEN).await;
                let next = daemon_request(&mut socket).await;
                assert_eq!(
                    next.method,
                    method::SYSTEM_PING,
                    "neither the lost create nor unattempted URLs should be sent after reconnect"
                );
                daemon_response(
                    &mut socket,
                    RpcResponse::success(next.id, json!({"ok": true})),
                )
                .await;
            });
            let cancel = tokio_util::sync::CancellationToken::new();
            let (daemon, mut events) = DaemonClient::start(
                DaemonClientConfig::new(format!("ws://{address}/rpc"), TOKEN),
                Arc::new(crate::supervisor::DaemonSupervisor::new(Some(address))),
                cancel.clone(),
            )
            .expect("daemon client");
            let harness = TestGateway::new_bound_link(
                "silent-batch-lost-daemon-reply",
                false,
                false,
                "127.0.0.1:0",
                false,
                false,
                GatewayTestExtras {
                    daemon: Some(daemon.clone()),
                    ..Default::default()
                },
            )
            .await;
            assert!(matches!(
                events.recv().await,
                Some(DaemonClientEvent::Snapshot(_))
            ));
            assert!(matches!(
                harness
                    .call(
                        method::AGENT_PREFERENCES_PATCH,
                        json!({
                            "values": { (crate::capture::SILENT_DOWNLOAD_PREF): true },
                        })
                    )
                    .await,
                RpcResponse::Success(_)
            ));
            let mut desktop = connect_rpc(harness.address().await, "test-official-bearer")
                .await
                .expect("desktop connection");
            rpc_hello(&mut desktop, 1).await;
            let response = socket_request(
                &mut desktop,
                2,
                method::AGENT_CAPTURE_SUBMIT,
                json!({ "silent": true, "items": [
                    { "request": { "url": "https://example.test/rejected" } },
                    { "request": { "url": concat!(
                        "https://example.test/confirmed\n",
                        "https://example.test/lost\n",
                        "https://example.test/skipped-one\n",
                        "https://example.test/skipped-two",
                    ) } },
                    { "request": { "url": "https://example.test/later-one\nhttps://example.test/later-two" } },
                    { "path": "never-open.torrent" },
                    {},
                ] }),
            )
            .await;
            let RpcResponse::Success(response) = response else {
                panic!("desktop should receive a batch receipt: {response:?}");
            };
            assert_eq!(response.result["taskIds"], json!(["confirmed"]));
            assert_eq!(response.result["rejected"], 1);
            assert_eq!(response.result["unreportedRejected"], 1);
            assert_eq!(response.result["unknown"], 1);
            assert_eq!(response.result["unattempted"], 6);
            assert_eq!(response.result["unreportedUnattempted"], 6);
            assert_rpc_alive(&mut desktop, 3).await;

            assert!(matches!(
                events.recv().await,
                Some(DaemonClientEvent::Stale)
            ));
            assert!(matches!(
                events.recv().await,
                Some(DaemonClientEvent::Snapshot(_))
            ));
            let result = daemon
                .call::<Value, Value>(method::SYSTEM_PING, None)
                .await
                .expect("reconnected daemon responds");
            assert_eq!(result["ok"], true);
            mock_daemon.await.expect("daemon fixture");
            cancel.cancel();
            desktop.close(None).await.expect("close desktop");
            harness.finish().await;
        })
        .await
        .expect("silent batch lost reply deadline");
}

#[tokio::test]
async fn system_open_stops_after_unknown_torrent_and_queues_only_preceding_links() {
    use axum::{Router, routing::post};
    use fluxdown_protocol::{ErrorReason, RpcErrorData, RpcErrorObject, method};
    use serde_json::json;
    use tokio::net::TcpListener;

    use crate::daemon_client::{DaemonClient, DaemonClientConfig, DaemonHttpAccess};

    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("blob listener");
    let rpc_url = format!("ws://{}/rpc", listener.local_addr().expect("blob address"));
    let config = DaemonClientConfig::new(rpc_url.clone(), "test-torrent-daemon");
    config.http_session().install(
        DaemonHttpAccess::from_rpc_url(&rpc_url, "test-session".to_owned())
            .expect("daemon blob access"),
    );
    let blobs = tokio::spawn(async move {
        let app = Router::new().route(
            "/blobs/torrents",
            post(|| async { axum::Json(json!({ "blobId": "torrent-1" })) }),
        );
        axum::serve(listener, app).await.expect("serve test blobs");
    });
    let daemon = DaemonClient::answering(|method_name| {
        assert_eq!(method_name, method::DAEMON_TASK_CREATE);
        Err(RpcErrorObject::application(
            "torrent creation reply lost",
            RpcErrorData::new(ApplicationErrorCode::Unavailable, true)
                .with_reason(ErrorReason::RpcReplyLost),
        ))
    });
    let harness = TestGateway::new_bound_link(
        "unknown-torrent-stops-system-open",
        false,
        false,
        "127.0.0.1:0",
        false,
        false,
        GatewayTestExtras {
            daemon: Some(daemon),
            daemon_config: Some(config),
            ..Default::default()
        },
    )
    .await;
    let torrent = harness.dir.join("example.torrent");
    tokio::fs::write(&torrent, b"fixture")
        .await
        .expect("torrent file");
    let response = harness
        .call(
            method::AGENT_CAPTURE_SUBMIT,
            json!({"silent": true, "items": [
                {"url": "https://example.test/before"},
                {"path": torrent},
                {"url": "https://example.test/after"},
            ]}),
        )
        .await;
    let RpcResponse::Success(response) = response else {
        panic!("expected a receipt after the torrent reply loss: {response:?}");
    };
    assert_eq!(response.result["rejected"], 0);
    assert_eq!(response.result["unknown"], 1);
    assert_eq!(response.result["unreportedUnattempted"], 1);
    let pending = harness.service.capture.list().await;
    assert_eq!(
        pending
            .iter()
            .map(|item| item.url.as_str())
            .collect::<Vec<_>>(),
        ["https://example.test/before"]
    );
    assert_eq!(
        response.result["transactionIds"],
        json!([pending[0].transaction_id])
    );
    harness.finish().await;
    blobs.abort();
}

#[tokio::test]
async fn http_capture_batch_preserves_partial_outcomes_without_replay() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use axum::http::StatusCode;
    use fluxdown_protocol::{ErrorReason, RpcErrorData, RpcErrorObject, method};
    use serde_json::{Value, json};

    use crate::daemon_client::DaemonClient;

    let daemon = DaemonClient::answering({
        let calls = AtomicUsize::new(0);
        move |method_name| {
            assert_eq!(method_name, method::DAEMON_TASK_CREATE);
            let unavailable = RpcErrorData::new(ApplicationErrorCode::Unavailable, true);
            let data = match calls.fetch_add(1, Ordering::Relaxed) {
                0 | 2 => unavailable.with_reason(ErrorReason::RpcRequestNotSubmitted),
                1 => return Ok(json!({ "taskId": "accepted", "created": true })),
                3 => unavailable.with_reason(ErrorReason::RpcReplyLost),
                _ => panic!("unexpected task creation"),
            };
            Err(RpcErrorObject::application("daemon unavailable", data))
        }
    });
    let harness = TestGateway::new_bound_link(
        "partial-http-capture",
        false,
        false,
        "127.0.0.1:0",
        false,
        false,
        GatewayTestExtras {
            daemon: Some(daemon),
            ..Default::default()
        },
    )
    .await;
    harness
        .patch_gateway(json!({ "takeoverEnabled": true }))
        .await;
    assert!(matches!(
        harness
            .call(
                method::AGENT_PREFERENCES_PATCH,
                json!({ "values": { (crate::capture::SILENT_DOWNLOAD_PREF): true } }),
            )
            .await,
        RpcResponse::Success(_)
    ));
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(2))
        .build()
        .expect("HTTP test client");
    let url = format!("http://{}/download/batch", harness.address().await);
    for (accepted, rejected, unknown) in [(0, 1, 0), (1, 1, 0), (0, 0, 1)] {
        let response = client
                .post(&url)
                .header("X-FluxDown-Client", "extension")
                .json(&json!({
                    "urls": ["https://example.test/one", "https://example.test/two", "https://example.test/three"],
                }))
                .send()
                .await
                .expect("batch HTTP response");
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body: Value = response.json().await.expect("batch HTTP body");
        assert_eq!(body["success"], false);
        assert_eq!(
            body["data"]["outcomeUnknown"].as_bool(),
            (unknown != 0).then_some(true)
        );
        assert_eq!(
            body["data"]["unsafeToReplay"].as_bool(),
            (accepted != 0 || unknown != 0).then_some(true)
        );
        assert_eq!(body["data"]["createdCount"], accepted);
        assert_eq!(body["data"]["accepted"], accepted);
        assert_eq!(body["data"]["rejected"], rejected);
        assert_eq!(body["data"]["unknown"], unknown);
        assert_eq!(
            body["data"]["unattempted"],
            3 - accepted - rejected - unknown
        );
        if accepted != 0 {
            assert_eq!(body["data"]["taskIds"], json!(["accepted", null, null]));
        }
    }
    harness.finish().await;
}

#[cfg(feature = "desktop")]
#[tokio::test]
async fn silent_batch_receipt_counts_rejected_and_unattempted_expanded_urls() {
    use crate::capture::tests::{
        authenticate_test_daemon, socket_request as daemon_request,
        socket_response as daemon_response,
    };
    use crate::daemon_client::{DaemonClient, DaemonClientConfig, DaemonClientEvent};
    use fluxdown_protocol::{
        RpcErrorData, RpcErrorObject, capture_link::normalize_capture_url, method,
    };
    use serde_json::json;

    const TOKEN: &str = "gateway-expanded-batch-test";
    tokio::time::timeout(Duration::from_secs(5), async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind daemon");
        let address = listener.local_addr().expect("daemon address");
        let cancel = tokio_util::sync::CancellationToken::new();
        let mock_daemon = tokio::spawn({
            let cancel = cancel.clone();
            async move {
                let (stream, _) = listener.accept().await.expect("accept daemon client");
                let mut socket = tokio_tungstenite::accept_async(stream)
                    .await
                    .expect("daemon WS");
                authenticate_test_daemon(&mut socket, TOKEN).await;
                for (name, created) in [
                    ("first", Some(true)),
                    ("second", Some(true)),
                    ("reused", Some(false)),
                    ("rejected", None),
                    ("plain", Some(true)),
                ] {
                    let request = daemon_request(&mut socket).await;
                    assert_eq!(request.method, method::DAEMON_TASK_CREATE);
                    assert_eq!(
                        request.params.expect("create params")["request"]["url"],
                        format!("https://example.test/{name}")
                    );
                    let response = match created {
                        Some(created) => RpcResponse::success(
                            request.id,
                            json!({ "taskId": name, "created": created }),
                        ),
                        None => RpcResponse::failure(
                            request.id,
                            RpcErrorObject::application(
                                "invalid URL",
                                RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false),
                            ),
                        ),
                    };
                    daemon_response(&mut socket, response).await;
                }
                cancel.cancelled().await;
            }
        });
        let (daemon, mut events) = DaemonClient::start(
            DaemonClientConfig::new(format!("ws://{address}/rpc"), TOKEN),
            Arc::new(crate::supervisor::DaemonSupervisor::new(Some(address))),
            cancel.clone(),
        )
        .expect("daemon client");
        let harness = TestGateway::new_bound_link(
            "silent-batch-expanded-links",
            false,
            false,
            "127.0.0.1:0",
            false,
            false,
            GatewayTestExtras {
                daemon: Some(daemon),
                tray_receipts: true,
                ..Default::default()
            },
        )
        .await;
        assert!(matches!(
            events.recv().await,
            Some(DaemonClientEvent::Snapshot(_))
        ));
        assert!(matches!(
            harness
                .call(
                    method::AGENT_PREFERENCES_PATCH,
                    json!({
                        "values": {
                            (crate::capture::SILENT_DOWNLOAD_PREF): true,
                            "close_to_tray": true,
                        },
                    }),
                )
                .await,
            RpcResponse::Success(_)
        ));
        let expanded = normalize_capture_url(concat!(
            "fluxdown://download?url=https%3A%2F%2Fexample.test%2Ffirst",
            "%0Ahttps%3A%2F%2Fexample.test%2Fsecond",
            "%0Ahttps%3A%2F%2Fexample.test%2Freused",
            "%0Ahttps%3A%2F%2Fexample.test%2Frejected",
            "%0Ahttps%3A%2F%2Fexample.test%2Fskipped-one",
            "%0Ahttps%3A%2F%2Fexample.test%2Fskipped-two",
        ));
        let response = harness
            .call(
                method::AGENT_CAPTURE_SUBMIT,
                json!({ "silent": true, "items": [
                        { "request": { "url": expanded } },
                        { "request": { "url": "https://example.test/plain" } },
                    ] }),
            )
            .await;
        let RpcResponse::Success(response) = response else {
            panic!("expected a system-open receipt: {response:?}");
        };
        assert_eq!(
            response.result["taskIds"],
            json!(["first", "second", "reused", "plain"])
        );
        assert_eq!(response.result["rejected"], 1);
        assert_eq!(response.result["unreportedRejected"], 0);
        assert_eq!(response.result["unknown"], 0);
        assert_eq!(response.result["unattempted"], 2);
        assert_eq!(response.result["unreportedUnattempted"], 0);
        assert_eq!(response.result["quiet"], true);
        let receipt = harness
            .service
            .local
            .shell
            .quiet_batches()
            .expect("tray receipts")
            .next()
            .await;
        assert_eq!(
            receipt.label(|key, count| format!("{key}: {count}")),
            "quietBatchAdded: 3 · quietBatchNotAdded: 4"
        );
        cancel.cancel();
        mock_daemon.await.expect("daemon fixture");
        harness.finish().await;
    })
    .await
    .expect("expanded batch receipt deadline");
}

#[cfg(feature = "desktop")]
#[tokio::test]
async fn system_open_torrent_failures_require_silent_intake_and_visible_tray_for_receipt() {
    use fluxdown_protocol::method::{AGENT_CAPTURE_SUBMIT, AGENT_PREFERENCES_PATCH};
    use serde_json::json;

    let harness = TestGateway::new_bound_link(
        "torrent-failure-receipts",
        false,
        false,
        "127.0.0.1:0",
        false,
        false,
        GatewayTestExtras {
            tray_receipts: true,
            ..Default::default()
        },
    )
    .await;
    for (silent, close_to_tray) in [(false, true), (true, false), (true, true)] {
        assert!(matches!(
            harness
                .call(
                    AGENT_PREFERENCES_PATCH,
                    json!({
                        "values": {
                            (crate::capture::SILENT_DOWNLOAD_PREF): silent,
                            "close_to_tray": close_to_tray,
                        },
                    })
                )
                .await,
            RpcResponse::Success(_)
        ));
        let response = harness
            .call(
                AGENT_CAPTURE_SUBMIT,
                json!({
                    "silent": true,
                    "items": [
                        { "path": harness.dir.join("missing-one.torrent") },
                        { "path": harness.dir.join("missing-two.torrent") },
                    ],
                }),
            )
            .await;
        let RpcResponse::Success(response) = response else {
            panic!("failed torrent files should produce a batch receipt: {response:?}");
        };
        assert_eq!(response.result["rejected"], 2);
        let recorded = silent && close_to_tray;
        assert_eq!(response.result["quiet"], recorded);
        assert_eq!(
            response.result["unreportedRejected"],
            if recorded { 0 } else { 2 }
        );
    }
    harness.finish().await;
}

#[tokio::test]
async fn log_level_preference_patch_requires_logging_dir() {
    let harness = TestGateway::new("log_level_unsupported").await;
    harness
        .assert_log_level_rejected("debug", ApplicationErrorCode::Unsupported, None)
        .await;
    harness.finish().await;
}

#[tokio::test]
async fn log_level_preference_patch_does_not_publish_on_write_failure() {
    let harness = TestGateway::new_with_logging("log_level_write_failure").await;
    // A file cannot replace this directory, even with elevated permissions.
    tokio::fs::create_dir_all(
        harness
            .dir
            .join("engine-data")
            .join(fluxdown_logfile::startup::FILE_NAME),
    )
    .await
    .expect("obstruct log level file");
    harness
        .assert_log_level_rejected("debug", ApplicationErrorCode::Internal, None)
        .await;
    harness.finish().await;
}

#[tokio::test]
async fn plugin_images_require_header_auth_and_recheck_rotated_access_keys() {
    let client = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .unwrap();
    for server_mode in [false, true] {
        let gateway = TestGateway::new_mode("plugin-image-auth", server_mode).await;
        let address = gateway.address().await;
        let url = format!("http://{address}/api/web/plugin-images/session/id");
        for request in [
            client.get(&url),
            client.get(format!("{url}?token=test-official-bearer")),
            client.get(&url).header(
                "Sec-WebSocket-Protocol",
                "fluxdown.rpc.v1, fluxdown.token.test-official-bearer",
            ),
            client.get(&url).bearer_auth("wrong"),
            client
                .get(&url)
                .bearer_auth("test-official-bearer")
                .header("Origin", "https://untrusted.example"),
        ] {
            assert_eq!(
                request.send().await.unwrap().status(),
                axum::http::StatusCode::UNAUTHORIZED
            );
        }
        // Valid auth reaches the unavailable daemon; it is not rejected by the gateway.
        assert_eq!(
            client
                .get(&url)
                .bearer_auth("test-official-bearer")
                .send()
                .await
                .unwrap()
                .status(),
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
        );
        // 两种形态都认访问密钥；改密钥后旧密钥立即失效。
        gateway
            .patch_gateway(serde_json::json!({ "userToken": "images2026old" }))
            .await;
        assert_eq!(
            client
                .get(&url)
                .bearer_auth("images2026old")
                .send()
                .await
                .unwrap()
                .status(),
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
        );
        gateway
            .patch_gateway(serde_json::json!({ "userToken": "images2026new" }))
            .await;
        assert_eq!(
            client
                .get(&url)
                .bearer_auth("images2026old")
                .send()
                .await
                .unwrap()
                .status(),
            axum::http::StatusCode::UNAUTHORIZED,
        );
        assert_eq!(
            client
                .get(&url)
                .bearer_auth("images2026new")
                .send()
                .await
                .unwrap()
                .status(),
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
        );
        gateway.finish().await;
    }
}

#[tokio::test]
async fn gateway_port_switch_preserves_wildcard_and_ipv6_listener_addresses() {
    for address in ["0.0.0.0:0", "[::1]:0"] {
        let reservation = match tokio::net::TcpListener::bind(address).await {
            Ok(listener) => listener,
            Err(error)
                if address.starts_with('[')
                    && matches!(
                        error.kind(),
                        std::io::ErrorKind::AddrNotAvailable | std::io::ErrorKind::Unsupported
                    ) =>
            {
                continue;
            }
            Err(error) => panic!("reserve interface {address}: {error}"),
        };
        let port = reservation.local_addr().expect("interface port").port();
        let harness = TestGateway::new_bound("gateway_interface_rebind", false, address).await;
        drop(reservation);
        let previous = harness.address().await;
        harness
            .patch_gateway(serde_json::json!({ "port": port }))
            .await;
        harness.assert_live().await;
        assert!(
            tokio::net::TcpStream::connect(previous).await.is_err(),
            "old interface listener must close"
        );
        let endpoint: serde_json::Value =
            serde_json::from_slice(&harness.endpoint_bytes().await).expect("interface endpoint");
        assert_eq!(
            endpoint["rpcUrl"],
            format!("ws://{}/rpc", harness.address().await)
        );
        harness.finish().await;
    }
}

type TestSocket =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn reserve_port() -> (tokio::net::TcpListener, u16) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("reserve test port");
    let port = listener.local_addr().expect("reserved address").port();
    (listener, port)
}

async fn socket_response(socket: &mut TestSocket, id: i64) -> RpcResponse {
    tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let message = socket
                .next()
                .await
                .expect("RPC response frame")
                .expect("RPC socket read");
            let value: serde_json::Value =
                serde_json::from_str(message.to_text().expect("RPC text")).expect("RPC JSON");
            if value.get("method").and_then(serde_json::Value::as_str)
                == Some(fluxdown_protocol::method::SERVICE_EVENT)
            {
                continue;
            }
            let response: RpcResponse = serde_json::from_value(value).expect("RPC response");
            let response_id = match &response {
                RpcResponse::Success(response) => Some(&response.id),
                RpcResponse::Failure(response) => response.id.as_ref(),
            };
            assert_eq!(response_id, Some(&RequestId::Integer(id)));
            return response;
        }
    })
    .await
    .expect("bounded RPC response")
}

async fn socket_request(
    socket: &mut TestSocket,
    id: i64,
    method: &str,
    params: serde_json::Value,
) -> RpcResponse {
    let request = RpcRequest::new(RequestId::Integer(id), method, Some(params));
    socket
        .send(tokio_tungstenite::tungstenite::Message::Text(
            serde_json::to_string(&request)
                .expect("serialize request")
                .into(),
        ))
        .await
        .expect("send RPC request");
    socket_response(socket, id).await
}

#[tokio::test]
async fn gateway_port_patch_rebinds_immediately_and_returns_over_the_old_socket() {
    let harness = TestGateway::new("gateway_port_rebind").await;
    let previous = harness.address().await;
    let (reserved, port) = reserve_port().await;
    drop(reserved);
    let mut request = format!("ws://{previous}/rpc")
        .into_client_request()
        .expect("old RPC URL");
    request.headers_mut().insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer test-official-bearer"),
    );
    let (mut socket, _) = tokio_tungstenite::connect_async(request)
        .await
        .expect("old official socket");
    let hello = socket_request(
        &mut socket,
        1,
        fluxdown_protocol::method::SYSTEM_HELLO,
        serde_json::json!({
            "clientName": "port-regression", "clientVersion": fluxdown_protocol::APP_VERSION,
            "minProtocolVersion": fluxdown_protocol::MIN_PROTOCOL_VERSION,
            "maxProtocolVersion": fluxdown_protocol::PROTOCOL_VERSION,
            "requestedRole": "agent", "capabilities": []
        }),
    )
    .await;
    assert!(matches!(hello, RpcResponse::Success(_)));
    let response = socket_request(
        &mut socket,
        2,
        fluxdown_protocol::method::AGENT_GATEWAY_PATCH,
        serde_json::json!({ "port": port, "userToken": "new-token" }),
    )
    .await;
    let RpcResponse::Success(success) = response else {
        panic!("rebind must return over old WS: {response:?}");
    };
    assert_eq!(success.result["port"], port);
    harness.assert_live().await;
    assert!(
        tokio::net::TcpStream::connect(previous).await.is_err(),
        "old acceptor must already be closed"
    );
    let persisted = harness.store.load().await.expect("rebound persisted state");
    assert_eq!(persisted.gateway.port, port);
    assert_eq!(persisted.gateway_user_token, "new-token");
    assert_eq!(
        super::agent_snapshot(&harness.service.events)
            .expect("published snapshot")
            .gateway
            .port,
        port
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&harness.endpoint_bytes().await)
            .expect("endpoint JSON")["rpcUrl"],
        format!("ws://127.0.0.1:{port}/rpc")
    );
    let ping = socket_request(
        &mut socket,
        3,
        fluxdown_protocol::method::SYSTEM_PING,
        serde_json::json!({}),
    )
    .await;
    assert!(matches!(ping, RpcResponse::Success(response) if response.result["ok"] == true));
    socket.close(None).await.expect("close old official socket");
    harness.finish().await;
}

/// 慢消费者（握手后不读套接字）在进度风暴下不被 4009 断开：转发器及时接收广播并合并，
/// 恢复读取后收到的帧链按 `judge_frame` 无缺口地追到最后一帧。
#[tokio::test]
async fn stalled_websocket_consumer_gets_a_coalesced_gapless_chain() {
    use fluxdown_protocol::{DaemonEvent, FrameVerdict, ServiceEvent, WsServerMsg, judge_frame};

    let harness = TestGateway::new("gateway_storm").await;
    let address = harness.address().await;
    let mut request = format!("ws://{address}/rpc")
        .into_client_request()
        .expect("RPC URL");
    request.headers_mut().insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer test-official-bearer"),
    );
    let (mut socket, _) = tokio_tungstenite::connect_async(request)
        .await
        .expect("official socket");
    let hello = socket_request(
        &mut socket,
        1,
        fluxdown_protocol::method::SYSTEM_HELLO,
        serde_json::json!({
            "clientName": "storm-test", "clientVersion": fluxdown_protocol::APP_VERSION,
            "minProtocolVersion": fluxdown_protocol::MIN_PROTOCOL_VERSION,
            "maxProtocolVersion": fluxdown_protocol::PROTOCOL_VERSION,
            "requestedRole": "agent", "capabilities": []
        }),
    )
    .await;
    assert!(matches!(hello, RpcResponse::Success(_)));

    // 起点 = 订阅时的游标；之后一帧都不读，数据量远超套接字缓冲，写端必然被卡住。
    let start = harness.service.events.snapshot();
    let epoch = start.epoch.clone();
    let mut cursor = start.sequence;
    let mut last = cursor;
    for step in 0..80_000_usize {
        let progress = DaemonEvent::Engine(WsServerMsg::TaskProgress {
            task_id: format!("task-{}", step % 50),
            status: 1,
            downloaded_bytes: i64::try_from(step).expect("step"),
            total_bytes: 1 << 40,
            speed: 1,
            file_name: String::new(),
            save_dir: String::new(),
            upload_speed: 0,
            url: String::new(),
            error_message: String::new(),
            uploaded_bytes: 0,
            seeding_status: 0,
            seeding_message: String::new(),
            seeding_time_secs: 0,
        });
        last = harness.service.events.apply_daemon_event(progress).sequence;
        if step % 64 == 0 {
            tokio::task::yield_now().await;
        }
    }

    let mut received = 0_usize;
    tokio::time::timeout(Duration::from_secs(60), async {
        while cursor < last {
            let message = socket
                .next()
                .await
                .expect("event frame")
                .expect("event socket read");
            let value: serde_json::Value =
                serde_json::from_str(message.to_text().expect("event text")).expect("event JSON");
            assert_eq!(
                value["method"],
                fluxdown_protocol::method::SERVICE_EVENT,
                "slow consumer was disconnected: {message:?}"
            );
            let frame: fluxdown_protocol::EventFrame =
                serde_json::from_value(value["params"].clone()).expect("event frame");
            assert!(matches!(frame.event, ServiceEvent::Agent(_)));
            assert_eq!(
                judge_frame(&epoch, cursor, &frame),
                FrameVerdict::Accept,
                "gap after sequence {cursor}: previous {:?}",
                frame.previous
            );
            cursor = frame.sequence;
            received += 1;
        }
    })
    .await
    .expect("storm must drain");
    assert!(
        received < 80_000,
        "{received} frames: backlog must be coalesced"
    );
    socket.close(None).await.expect("close official socket");
    harness.finish().await;
}

/// 线上快照只带头，任务表经 `system.taskPage` 分页；整表替换的广播帧同样只是头 / 重载宣告，
/// 任何一帧都不随任务数增长。
#[tokio::test]
async fn snapshot_is_a_header_and_tables_page_over_the_socket() {
    use fluxdown_protocol::{
        DaemonEvent, DaemonSnapshot, TABLE_INLINE_LIMIT, TaskDto, WsServerMsg,
    };

    fn task(index: usize) -> TaskDto {
        serde_json::from_value(serde_json::json!({
            "taskId": format!("t{index:05}"), "url": "https://example.com/f",
            "fileName": "f", "saveDir": "/tmp", "status": 2, "downloadedBytes": 0,
            "totalBytes": 0, "createdAt": "1"
        }))
        .expect("task fixture")
    }

    let harness = TestGateway::new("gateway_task_pages").await;
    let total = 2_500_usize;
    harness
        .service
        .events
        .replace_daemon_snapshot(DaemonSnapshot {
            tasks: (0..total).map(task).collect(),
            ..DaemonSnapshot::default()
        });
    let address = harness.address().await;
    let mut request = format!("ws://{address}/rpc")
        .into_client_request()
        .expect("RPC URL");
    request.headers_mut().insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer test-official-bearer"),
    );
    let (mut socket, _) = tokio_tungstenite::connect_async(request)
        .await
        .expect("official socket");
    let hello = socket_request(
        &mut socket,
        1,
        fluxdown_protocol::method::SYSTEM_HELLO,
        serde_json::json!({
            "clientName": "paging-test", "clientVersion": fluxdown_protocol::APP_VERSION,
            "minProtocolVersion": fluxdown_protocol::MIN_PROTOCOL_VERSION,
            "maxProtocolVersion": fluxdown_protocol::PROTOCOL_VERSION,
            "requestedRole": "agent", "capabilities": []
        }),
    )
    .await;
    assert!(matches!(hello, RpcResponse::Success(_)));

    let RpcResponse::Success(snapshot) = socket_request(
        &mut socket,
        2,
        fluxdown_protocol::method::SYSTEM_SNAPSHOT,
        serde_json::json!({}),
    )
    .await
    else {
        panic!("snapshot");
    };
    let daemon = &snapshot.result["body"]["snapshot"]["daemon"];
    assert_eq!(daemon["tasks"], serde_json::json!([]));
    assert_eq!(daemon["taskTotal"], total);
    assert!(
        snapshot.result.to_string().len() < 64 * 1024,
        "the snapshot never grows with the task count"
    );

    let mut seen = Vec::new();
    let mut cursor: Option<String> = None;
    let mut id = 10;
    loop {
        let RpcResponse::Success(page) = socket_request(
            &mut socket,
            id,
            fluxdown_protocol::method::SYSTEM_TASK_PAGE,
            serde_json::json!({ "section": "tasks", "cursor": cursor, "limit": 1000 }),
        )
        .await
        else {
            panic!("task page");
        };
        id += 1;
        assert_eq!(page.result["epoch"], snapshot.result["epoch"]);
        assert_eq!(page.result["total"], total);
        let rows = page.result["tasks"].as_array().expect("rows");
        assert!(rows.len() <= 1000);
        seen.extend(
            rows.iter()
                .map(|row| row["taskId"].as_str().expect("task id").to_owned()),
        );
        cursor = page.result["nextCursor"].as_str().map(str::to_owned);
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(seen.len(), total);
    assert!(
        seen.windows(2).all(|pair| pair[0] < pair[1]),
        "ascending, no duplicates"
    );

    // 非法游标是参数错误，不是内部错误。
    let refused = socket_request(
        &mut socket,
        id,
        fluxdown_protocol::method::SYSTEM_TASK_PAGE,
        serde_json::json!({ "section": "queue", "cursor": "not-a-number" }),
    )
    .await;
    assert!(matches!(refused, RpcResponse::Failure(_)));

    // 超过内联上限的整表事件广播成重载宣告。
    harness
        .service
        .events
        .apply_daemon_event(DaemonEvent::Engine(WsServerMsg::TasksSnapshot {
            tasks: (0..=TABLE_INLINE_LIMIT).map(task).collect(),
        }));
    let notice = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let message = socket.next().await.expect("frame").expect("socket read");
            let value: serde_json::Value =
                serde_json::from_str(message.to_text().expect("text")).expect("json");
            if value["method"] == fluxdown_protocol::method::SERVICE_EVENT {
                return value["params"]["event"]["event"]["data"].clone();
            }
        }
    })
    .await
    .expect("reload notice");
    assert_eq!(notice["type"], "tablesReloading");
    assert_eq!(notice["data"]["tasks"], TABLE_INLINE_LIMIT + 1);
    socket.close(None).await.expect("close official socket");
    harness.finish().await;
}

#[tokio::test]
async fn invalid_gateway_ports_reject_the_entire_patch() {
    let harness = TestGateway::new("gateway_port_invalid").await;
    harness
        .patch_gateway(serde_json::json!({ "userToken": "original-token" }))
        .await;
    let before = harness.state.lock().await.gateway.clone();
    let sequence = harness.service.events.snapshot().sequence;
    for port in [0, 1023] {
        let response = harness
            .call(
                fluxdown_protocol::method::AGENT_GATEWAY_PATCH,
                serde_json::json!({
                    "port": port,
                    "apiEnabled": true,
                    "corsEnabled": true,
                    "userToken": "must-not-apply"
                }),
            )
            .await;
        let RpcResponse::Failure(failure) = response else {
            panic!("invalid port {port} must reject the whole patch");
        };
        let data = failure.error.data.expect("port error data");
        assert_eq!(data.code, ApplicationErrorCode::InvalidArgument);
        assert_eq!(data.field.as_deref(), Some("port"));
        assert_eq!(harness.state.lock().await.gateway, before);
        assert_eq!(harness.user_token().await, "original-token");
        assert_eq!(&*harness.api_token.get(), "original-token");
        assert_eq!(harness.service.events.snapshot().sequence, sequence);
        let persisted = harness.store.load().await.expect("reload rejected patch");
        assert_eq!(persisted.gateway, before);
        assert_eq!(persisted.gateway_user_token, "original-token");
    }
    harness.finish().await;
}

#[tokio::test]
async fn fixed_gateway_ports_reject_the_entire_patch() {
    for server_mode in [false, true] {
        let harness = TestGateway::new_mode("gateway_port_fixed", server_mode).await;
        harness
            .patch_gateway(serde_json::json!({ "userToken": "original-token1" }))
            .await;
        // 环境固定模式依据启动时发布的 port_editable；server 模式还独立防御。
        harness.state.lock().await.gateway.port_editable = server_mode;
        let before = harness.state.lock().await.gateway.clone();
        let sequence = harness.service.events.snapshot().sequence;
        let response = harness
            .call(
                fluxdown_protocol::method::AGENT_GATEWAY_PATCH,
                serde_json::json!({
                    "port": 18080,
                    "jsonrpcEnabled": true,
                    "userToken": "MustNotApply123"
                }),
            )
            .await;
        let RpcResponse::Failure(failure) = response else {
            panic!("fixed listener must reject a port patch");
        };
        let data = failure.error.data.expect("fixed port error data");
        assert_eq!(data.code, ApplicationErrorCode::InvalidArgument);
        assert_eq!(data.field.as_deref(), Some("port"));
        assert_eq!(harness.state.lock().await.gateway, before);
        assert_eq!(harness.user_token().await, "original-token1");
        assert_eq!(&*harness.api_token.get(), "original-token1");
        assert_eq!(harness.service.events.snapshot().sequence, sequence);
        harness.finish().await;
    }
}

#[tokio::test]
async fn failed_gateway_port_save_rolls_back_without_publishing_success() {
    let harness = TestGateway::new("gateway_port_save_failure").await;
    harness
        .patch_gateway(serde_json::json!({ "userToken": "original-token" }))
        .await;
    let before = harness.state.lock().await.gateway.clone();
    let sequence = harness.service.events.snapshot().sequence;
    let endpoint = harness.endpoint_bytes().await;
    let (reserved, port) = reserve_port().await;
    drop(reserved);
    let path = harness.dir.join("agent-state.json");
    let backup = harness.dir.join("saved-state.json");
    tokio::fs::rename(&path, &backup)
        .await
        .expect("back up state");
    tokio::fs::create_dir(&path)
        .await
        .expect("block atomic rename");
    let response = harness
        .call(
            fluxdown_protocol::method::AGENT_GATEWAY_PATCH,
            serde_json::json!({
                "port": port,
                "apiEnabled": true,
                "userToken": "must-not-apply"
            }),
        )
        .await;
    let RpcResponse::Failure(failure) = response else {
        panic!("failed persistence must not return success");
    };
    assert_eq!(
        failure.error.data.expect("save error data").reason,
        Some(fluxdown_protocol::ErrorReason::GatewayRestartFailed)
    );
    assert_eq!(harness.state.lock().await.gateway, before);
    assert_eq!(harness.user_token().await, "original-token");
    assert_eq!(&*harness.api_token.get(), "original-token");
    assert_eq!(harness.service.events.snapshot().sequence, sequence);
    tokio::fs::remove_dir(&path)
        .await
        .expect("unblock state path");
    tokio::fs::rename(&backup, &path)
        .await
        .expect("restore saved state");
    let persisted = harness.store.load().await.expect("reload original state");
    assert_eq!(persisted.gateway, before);
    assert_eq!(persisted.gateway_user_token, "original-token");
    harness.assert_unchanged(&before, &endpoint, sequence).await;
    assert!(
        tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_err(),
        "failed replacement must close"
    );
    harness.finish().await;
}

#[tokio::test]
async fn occupied_gateway_port_keeps_the_old_authenticated_service_and_token() {
    let harness = TestGateway::new("gateway_port_occupied").await;
    harness
        .patch_gateway(serde_json::json!({ "userToken": "original-token" }))
        .await;
    let before = harness.state.lock().await.gateway.clone();
    let endpoint = harness.endpoint_bytes().await;
    let sequence = harness.service.events.snapshot().sequence;
    let (occupied, port) = reserve_port().await;
    let response = harness
        .call(
            fluxdown_protocol::method::AGENT_GATEWAY_PATCH,
            serde_json::json!({ "port": port, "apiEnabled": true, "userToken": "must-not-apply" }),
        )
        .await;
    let RpcResponse::Failure(failure) = response else {
        panic!("occupied port must fail");
    };
    assert_eq!(
        failure.error.data.expect("occupied port reason").reason,
        Some(fluxdown_protocol::ErrorReason::GatewayPortInUse)
    );
    harness.assert_unchanged(&before, &endpoint, sequence).await;
    drop(occupied);
    harness.finish().await;
}

#[tokio::test]
async fn rejected_authenticated_readiness_rolls_back_the_replacement() {
    let harness = TestGateway::new("gateway_probe_failure").await;
    harness
        .patch_gateway(serde_json::json!({ "userToken": "original-token" }))
        .await;
    let before = harness.state.lock().await.gateway.clone();
    let endpoint = harness.endpoint_bytes().await;
    let sequence = harness.service.events.snapshot().sequence;
    let (reserved, port) = reserve_port().await;
    drop(reserved);
    harness.service.listener_control.reject_next_readiness();
    let response = harness
        .call(
            fluxdown_protocol::method::AGENT_GATEWAY_PATCH,
            serde_json::json!({ "port": port, "corsEnabled": true, "userToken": "must-not-apply" }),
        )
        .await;
    let RpcResponse::Failure(failure) = response else {
        panic!("failed real authenticated probe must fail patch");
    };
    assert_eq!(
        failure.error.data.expect("readiness reason").reason,
        Some(fluxdown_protocol::ErrorReason::GatewayRestartFailed)
    );
    harness.assert_unchanged(&before, &endpoint, sequence).await;
    assert!(
        tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_err(),
        "rejected listener must close"
    );
    harness.finish().await;
}

#[tokio::test]
async fn endpoint_publication_failure_preserves_the_running_gateway() {
    let harness = TestGateway::new("gateway_endpoint_failure").await;
    harness
        .patch_gateway(serde_json::json!({ "userToken": "original-token" }))
        .await;
    let before = harness.state.lock().await.gateway.clone();
    let endpoint = harness.endpoint_bytes().await;
    let sequence = harness.service.events.snapshot().sequence;
    let path = harness.endpoint_dir.join("gateway-endpoint.json");
    let backup = harness.endpoint_dir.join("saved-endpoint.json");
    tokio::fs::rename(&path, &backup)
        .await
        .expect("back up endpoint");
    tokio::fs::create_dir(&path)
        .await
        .expect("block endpoint publication");
    let (reserved, port) = reserve_port().await;
    drop(reserved);
    let response = harness
        .call(
            fluxdown_protocol::method::AGENT_GATEWAY_PATCH,
            serde_json::json!({ "port": port, "apiEnabled": true, "userToken": "must-not-apply" }),
        )
        .await;
    tokio::fs::remove_dir(&path)
        .await
        .expect("unblock endpoint publication");
    tokio::fs::rename(&backup, &path)
        .await
        .expect("restore endpoint");
    let RpcResponse::Failure(failure) = response else {
        panic!("endpoint persistence failure must reject patch");
    };
    assert_eq!(
        failure.error.data.expect("endpoint failure reason").reason,
        Some(fluxdown_protocol::ErrorReason::GatewayRestartFailed)
    );
    harness.assert_unchanged(&before, &endpoint, sequence).await;
    assert!(
        tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_err(),
        "unpublished listener must close"
    );
    harness.finish().await;
}

#[cfg(unix)]
#[tokio::test]
async fn state_write_failure_restores_an_already_published_endpoint() {
    use std::os::unix::fs::PermissionsExt;
    let harness = TestGateway::new("gateway_transaction_rollback").await;
    harness
        .patch_gateway(serde_json::json!({ "userToken": "original-token" }))
        .await;
    let before = harness.state.lock().await.gateway.clone();
    let endpoint = harness.endpoint_bytes().await;
    let sequence = harness.service.events.snapshot().sequence;
    let permissions = tokio::fs::metadata(&harness.dir)
        .await
        .expect("state directory mode")
        .permissions();
    tokio::fs::set_permissions(&harness.dir, std::fs::Permissions::from_mode(0o500))
        .await
        .expect("deny state writes");
    // A root-run suite cannot induce this ACL failure; do not rely on root respecting chmod.
    let canary = harness.dir.join("permission-canary");
    match tokio::fs::write(&canary, b"").await {
        Ok(()) => {
            tokio::fs::remove_file(&canary)
                .await
                .expect("remove root permission canary");
            tokio::fs::set_permissions(&harness.dir, permissions)
                .await
                .expect("restore directory mode");
            harness.finish().await;
            return;
        }
        Err(error) if error.kind() == std::io::ErrorKind::PermissionDenied => {}
        Err(error) => {
            tokio::fs::set_permissions(&harness.dir, permissions)
                .await
                .expect("restore directory mode");
            panic!("unexpected write-denial setup error: {error}");
        }
    }
    let (reserved, port) = reserve_port().await;
    drop(reserved);
    let response = harness
        .call(
            fluxdown_protocol::method::AGENT_GATEWAY_PATCH,
            serde_json::json!({ "port": port, "apiEnabled": true, "userToken": "must-not-apply" }),
        )
        .await;
    tokio::fs::set_permissions(&harness.dir, permissions)
        .await
        .expect("restore state write permissions");
    let RpcResponse::Failure(failure) = response else {
        panic!("state persistence failure must reject patch");
    };
    assert_eq!(
        failure.error.data.expect("state failure reason").reason,
        Some(fluxdown_protocol::ErrorReason::GatewayRestartFailed)
    );
    harness.assert_unchanged(&before, &endpoint, sequence).await;
    assert!(
        tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_err(),
        "rolled-back listener must close"
    );
    harness.finish().await;
}

#[tokio::test]
async fn concurrent_port_and_token_patches_commit_in_order_without_mixing_state() {
    let harness = TestGateway::new("gateway_patch_serialization").await;
    let (reserved, port) = reserve_port().await;
    drop(reserved);
    let (port_response, token_response) = tokio::join!(
        harness.call(
            fluxdown_protocol::method::AGENT_GATEWAY_PATCH,
            serde_json::json!({ "port": port, "userToken": "port-token" })
        ),
        harness.call(
            fluxdown_protocol::method::AGENT_GATEWAY_PATCH,
            serde_json::json!({ "userToken": "final-token" })
        ),
    );
    assert!(matches!(port_response, RpcResponse::Success(_)));
    assert!(matches!(token_response, RpcResponse::Success(_)));
    harness.assert_live().await;
    let state = harness
        .store
        .load()
        .await
        .expect("serialized final gateway");
    assert_eq!(state.gateway.port, port);
    assert_eq!(state.gateway_user_token, "final-token");
    assert_eq!(&*harness.api_token.get(), "final-token");
    assert_eq!(
        super::agent_snapshot(&harness.service.events)
            .expect("final snapshot")
            .gateway
            .port,
        port
    );
    harness.finish().await;
}

#[tokio::test]
async fn remote_reconnect_requires_login_and_only_acknowledges_the_request() {
    let harness = TestGateway::new("remote_reconnect").await;
    let method = fluxdown_protocol::method::AGENT_REMOTE_RECONNECT;
    let response = harness.call(method, serde_json::json!({})).await;
    assert!(matches!(response, RpcResponse::Failure(_)));
    harness.state.lock().await.credentials = Some(crate::state::CloudCredentials {
        access_token: "access".to_owned(),
        refresh_token: "refresh".to_owned(),
        expires_at_unix: i64::MAX,
        session: None,
        issuer: String::new(),
    });
    let response = tokio::time::timeout(
        Duration::from_secs(1),
        harness.call(method, serde_json::json!({})),
    )
    .await
    .expect("immediate acknowledgement");
    let RpcResponse::Success(success) = response else {
        panic!("reconnect failed: {response:?}");
    };
    assert_eq!(success.result, serde_json::json!({"accepted": true}));
    let fluxdown_protocol::SnapshotBody::Agent(snapshot) = harness.service.events.snapshot().body
    else {
        panic!("agent snapshot");
    };
    assert_eq!(
        snapshot.cloud_connection.state,
        fluxdown_protocol::CloudConnectionState::Disconnected
    );
    harness.finish().await;
}

#[tokio::test]
async fn gateway_patch_persists_lan_flag_and_regenerates_token() {
    let harness = TestGateway::new("gateway_patch").await;
    let response = harness
        .call(
            fluxdown_protocol::method::AGENT_GATEWAY_PATCH,
            serde_json::json!({ "lanEnabled": true, "regenerateUserToken": true }),
        )
        .await;
    let RpcResponse::Success(success) = response else {
        panic!("gateway patch failed: {response:?}");
    };
    assert_eq!(success.result["lanEnabled"], serde_json::json!(true));
    assert_eq!(
        success.result["userTokenConfigured"],
        serde_json::json!(true)
    );
    assert!(success.result.get("userToken").is_none());

    let first_token = harness.state.lock().await.gateway_user_token.clone();
    assert_eq!(first_token.len(), 64);
    assert!(first_token.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let persisted = harness.store.load().await.expect("reload state");
    assert!(persisted.gateway.lan_enabled);
    assert_eq!(persisted.gateway_user_token, first_token);

    let response = harness
        .call(
            fluxdown_protocol::method::AGENT_GATEWAY_PATCH,
            serde_json::json!({ "regenerateUserToken": true, "userToken": "ignored" }),
        )
        .await;
    assert!(matches!(response, RpcResponse::Success(_)));
    let second_token = harness.state.lock().await.gateway_user_token.clone();
    assert_ne!(second_token, first_token);
    assert_ne!(second_token, "ignored");

    let response = harness
        .call(
            fluxdown_protocol::method::AGENT_GATEWAY_PATCH,
            serde_json::json!({ "userToken": "", "lanEnabled": false }),
        )
        .await;
    let RpcResponse::Success(success) = response else {
        panic!("gateway patch failed: {response:?}");
    };
    assert_eq!(
        success.result["userTokenConfigured"],
        serde_json::json!(false)
    );
    assert_eq!(success.result["lanEnabled"], serde_json::json!(false));
    harness.finish().await;
}

#[tokio::test]
async fn enabling_forced_auth_switch_fills_only_a_missing_token() {
    let harness = TestGateway::new("gateway_forced_auth").await;

    let result = harness
        .patch_gateway(serde_json::json!({ "apiEnabled": true }))
        .await;
    assert_eq!(result["userTokenConfigured"], serde_json::json!(true));
    assert!(result.get("userToken").is_none());
    let generated = harness.user_token().await;
    assert_eq!(generated.len(), 64);
    assert!(generated.bytes().all(|byte| byte.is_ascii_hexdigit()));
    assert_eq!(&*harness.api_token.get(), generated);
    let persisted = harness.store.load().await.expect("reload state");
    assert_eq!(persisted.gateway_user_token, generated);

    // 已有 token：开启另一个强制鉴权开关不得覆盖。
    harness
        .patch_gateway(serde_json::json!({ "mcpEnabled": true }))
        .await;
    assert_eq!(harness.user_token().await, generated);

    // 开关已开时显式清空 token：管理 API 与 MCP 随之关闭，不回填 token。
    let result = harness
        .patch_gateway(serde_json::json!({ "userToken": "" }))
        .await;
    assert_eq!(result["userTokenConfigured"], serde_json::json!(false));
    assert_eq!(result["apiEnabled"], serde_json::json!(false));
    assert_eq!(result["mcpEnabled"], serde_json::json!(false));
    assert!(harness.user_token().await.is_empty());
    assert!(harness.api_token.is_empty());
    let persisted = harness.store.load().await.expect("reload state");
    assert!(!persisted.gateway.api_enabled);
    assert!(!persisted.gateway.mcp_enabled);

    // 管理 API 由关转开且 token 为空 → 重新生成。
    harness
        .patch_gateway(serde_json::json!({ "apiEnabled": true }))
        .await;
    let regenerated = harness.user_token().await;
    assert_eq!(regenerated.len(), 64);
    assert_ne!(regenerated, generated);

    // 同一请求里显式给出的 token 优先。
    harness
        .patch_gateway(serde_json::json!({ "apiEnabled": false, "mcpEnabled": false }))
        .await;
    harness
        .patch_gateway(serde_json::json!({ "apiEnabled": true, "userToken": "custom-token" }))
        .await;
    assert_eq!(harness.user_token().await, "custom-token");
    assert_eq!(&*harness.api_token.get(), "custom-token");

    // 非强制鉴权开关不生成 token。
    harness
        .patch_gateway(serde_json::json!({ "apiEnabled": false, "userToken": "" }))
        .await;
    let result = harness
        .patch_gateway(serde_json::json!({ "takeoverEnabled": true, "jsonrpcEnabled": true }))
        .await;
    assert_eq!(result["userTokenConfigured"], serde_json::json!(false));
    assert!(harness.user_token().await.is_empty());
    harness.finish().await;
}

#[tokio::test]
async fn diagnostics_enable_service_fills_missing_token() {
    let harness = TestGateway::new("diagnostics_enable_service").await;
    let response = harness
        .call(
            fluxdown_protocol::method::AGENT_DIAGNOSTICS_REPAIR,
            serde_json::json!({ "action": crate::diagnostics::ACTION_ENABLE_SERVICE }),
        )
        .await;
    assert!(matches!(response, RpcResponse::Success(_)), "{response:?}");
    let state = harness.state.lock().await.clone();
    assert!(state.gateway.api_enabled);
    assert!(state.gateway.user_token_configured);
    assert_eq!(state.gateway_user_token.len(), 64);
    assert_eq!(&*harness.api_token.get(), state.gateway_user_token);
    let persisted = harness.store.load().await.expect("reload state");
    assert_eq!(persisted.gateway_user_token, state.gateway_user_token);
    harness.finish().await;
}

#[tokio::test]
async fn exposing_compat_endpoints_to_lan_requires_a_token_but_cors_does_not() {
    let harness = TestGateway::new("gateway_exposed_token").await;

    // 只开局域网、兼容端点全关：不必有 token。
    let result = harness
        .patch_gateway(serde_json::json!({
            "takeoverEnabled": false,
            "jsonrpcEnabled": false,
            "lanEnabled": true
        }))
        .await;
    assert_eq!(result["userTokenConfigured"], serde_json::json!(false));
    assert!(harness.user_token().await.is_empty());

    // 兼容端点在局域网下开启：补 token 并同步到运行期。
    let result = harness
        .patch_gateway(serde_json::json!({ "jsonrpcEnabled": true }))
        .await;
    assert_eq!(result["userTokenConfigured"], serde_json::json!(true));
    let generated = harness.user_token().await;
    assert_eq!(generated.len(), 64);
    assert_eq!(&*harness.api_token.get(), generated);
    let persisted = harness.store.load().await.expect("reload state");
    assert_eq!(persisted.gateway_user_token, generated);

    // 暴露面仍在时显式清空 token：重新补一个，不会回到匿名开放。
    harness
        .patch_gateway(serde_json::json!({ "userToken": "" }))
        .await;
    let refilled = harness.user_token().await;
    assert_eq!(refilled.len(), 64);
    assert_ne!(refilled, generated);

    // 同一请求关掉暴露面并清空 token：尊重清空。
    let result = harness
        .patch_gateway(serde_json::json!({ "lanEnabled": false, "userToken": "" }))
        .await;
    assert_eq!(result["userTokenConfigured"], serde_json::json!(false));
    assert!(harness.user_token().await.is_empty());

    // CORS 放开不强制 token：允许空 token 开启。
    let result = harness
        .patch_gateway(serde_json::json!({ "corsEnabled": true }))
        .await;
    assert_eq!(result["userTokenConfigured"], serde_json::json!(false));
    assert!(harness.user_token().await.is_empty());
    harness.finish().await;
}

#[test]
fn exposed_token_is_only_generated_for_exposed_compat_endpoints() {
    let mut state = crate::state::AgentState::default();
    state.gateway.lan_enabled = true;
    state.gateway.takeover_enabled = false;
    state.gateway.jsonrpc_enabled = false;
    assert!(!ensure_exposed_auth_token(&mut state));
    state.gateway.takeover_enabled = true;
    assert!(ensure_exposed_auth_token(&mut state));
    let token = state.gateway_user_token.clone();
    assert_eq!(token.len(), 64);
    assert!(state.gateway.user_token_configured);
    assert!(!ensure_exposed_auth_token(&mut state));
    assert_eq!(state.gateway_user_token, token);
}

#[tokio::test]
async fn file_backed_methods_reject_missing_or_non_regular_paths() {
    let harness = TestGateway::new("file_paths").await;
    for method_name in [
        fluxdown_protocol::method::AGENT_PLUGIN_INSTALL_FILE,
        fluxdown_protocol::method::AGENT_CAPTURE_SUBMIT_TORRENT_FILE,
    ] {
        for path in [
            harness.dir.join("missing.bin").display().to_string(),
            harness.dir.display().to_string(),
        ] {
            let response = harness
                .call(method_name, serde_json::json!({ "path": path }))
                .await;
            let RpcResponse::Failure(failure) = response else {
                panic!("{method_name} accepted {path}");
            };
            let data = failure.error.data.expect("error data");
            assert_eq!(data.code, ApplicationErrorCode::InvalidArgument);
            assert_eq!(data.field.as_deref(), Some("path"));
        }
    }
    harness.finish().await;
}

#[tokio::test]
async fn every_canonical_agent_method_reaches_a_real_dispatch_branch() {
    let harness = TestGateway::new("dispatch").await;
    // An accepting loopback server avoids platform-dependent refused-connect latency.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind cloud fixture");
    let address = listener.local_addr().expect("cloud fixture address");
    let cloud_base = format!("http://{address}");
    let shutdown = tokio_util::sync::CancellationToken::new();
    let stop = shutdown.clone();
    let cloud_server = tokio::spawn(async move {
        axum::serve(listener, axum::Router::new())
            .with_graceful_shutdown(stop.cancelled_owned())
            .await
            .expect("serve cloud fixture");
    });
    harness
        .service
        .cloud
        .set_endpoint(&cloud_base)
        .await
        .expect("set cloud fixture endpoint");
    let service = &harness.service;

    for (index, method_name) in fluxdown_protocol::method::ALL_METHODS
        .iter()
        .copied()
        .filter(|name| name.starts_with("agent."))
        .enumerate()
    {
        // 订阅分支先校验具名参数，再检查宿主支持；用数组区分平台限制与分发缺失。
        let subscription = method_name.starts_with("agent.subscription.");
        let params = if subscription {
            serde_json::json!([])
        } else if method_name == fluxdown_protocol::method::AGENT_UPDATE_CHECK {
            // 版本检查会真的访问官方站点；用非法渠道让它在触网前返回 InvalidArgument。
            serde_json::json!({ "channel": "offline-test" })
        } else if method_name == fluxdown_protocol::method::AGENT_CLOUD_ENDPOINT_SET {
            serde_json::json!({ "baseUrl": &cloud_base })
        } else {
            serde_json::json!({})
        };
        let response = tokio::time::timeout(
            Duration::from_secs(2),
            service.call_with(
                &super::SessionContext::local(!service.server_mode),
                RpcRequest::new(
                    RequestId::Integer(i64::try_from(index).unwrap_or(i64::MAX)),
                    method_name,
                    Some(params),
                ),
            ),
        )
        .await
        .unwrap_or_else(|_| panic!("{method_name} dispatch timed out"));
        if subscription {
            let RpcResponse::Failure(failure) = response else {
                panic!("{method_name} accepted positional parameters");
            };
            let data = failure.error.data.expect("subscription error data");
            assert_eq!(
                data.code,
                ApplicationErrorCode::InvalidArgument,
                "{method_name}"
            );
            assert_eq!(data.field.as_deref(), Some("params"), "{method_name}");
        } else if let RpcResponse::Failure(failure) = response
            && failure.error.data.as_ref().map(|data| data.code)
                == Some(ApplicationErrorCode::Unsupported)
        {
            panic!("{method_name} fell through agent dispatch");
        }
    }
    harness.finish().await;
    shutdown.cancel();
    cloud_server.await.expect("join cloud fixture");
}

#[tokio::test]
async fn assistant_measurement_uses_only_the_typed_internal_route() {
    use crate::daemon_client::DaemonClient;
    use fluxdown_protocol::{NetMeasureParams, NetMeasureResultDto, method};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let calls = Arc::new(AtomicUsize::new(0));
    let daemon = DaemonClient::answering({
        let calls = calls.clone();
        move |name| {
            assert_eq!(name, method::DAEMON_NET_MEASURE_ROUTES);
            calls.fetch_add(1, Ordering::Relaxed);
            Ok(serde_json::to_value(NetMeasureResultDto::default()).expect("serialize fixture"))
        }
    });
    let harness = TestGateway::new_bound_link(
        "assistant-measurement-internal",
        false,
        false,
        "127.0.0.1:0",
        false,
        false,
        GatewayTestExtras {
            daemon: Some(daemon),
            ..Default::default()
        },
    )
    .await;
    let params = NetMeasureParams {
        task_id: Some("task-1".to_owned()),
        ..Default::default()
    };
    let error = harness
        .service
        .dispatch_local(
            method::DAEMON_NET_MEASURE_ROUTES,
            serde_json::to_value(&params).expect("serialize measurement"),
        )
        .await
        .expect_err("direct RPC remains forbidden");
    assert_eq!(error.code, ApplicationErrorCode::Unsupported);
    assert_eq!(calls.load(Ordering::Relaxed), 0);
    let result = harness
        .service
        .measure_routes_for_assistant(params)
        .await
        .expect("typed assistant route");
    assert_eq!(result, NetMeasureResultDto::default());
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    harness.finish().await;
}

/// `daemon.bt.guard.cloud.apply` 携带「agent 已验签」的云名单、`daemon.bt.guard.evidence.drain` 弹出
/// 待上报证据、`daemon.plugin.{installPrivate,revokePrivate}` 只接受 agent 校验过的 FluxCloud 私有包 /
/// 撤回清单，`daemon.task.browserComplete` 会搬走参数给出的任意路径：它们只有 agent 自己的模块
/// 调用，经 Gateway 的任何会话（本机 UI、访问密钥、配对设备）一律拒绝；其余 `daemon.bt.guard.*`
/// 照常透传给 daemon。
#[tokio::test]
async fn internal_daemon_methods_are_denied_to_every_session_kind() {
    use super::session_auth::RpcCredential;
    use fluxdown_protocol::method;

    let internal = [
        method::DAEMON_BT_GUARD_CLOUD_APPLY,
        method::DAEMON_BT_GUARD_EVIDENCE_DRAIN,
        method::DAEMON_PLUGIN_INSTALL_PRIVATE,
        method::DAEMON_PLUGIN_REVOKE_PRIVATE,
        method::DAEMON_TASK_RENEW_OFFLINE,
        method::DAEMON_TASK_OFFLINE_RENEWAL_TARGET,
        method::DAEMON_TASK_BROWSER_START,
        method::DAEMON_TASK_BROWSER_PROGRESS,
        method::DAEMON_TASK_BROWSER_COMPLETE,
        method::DAEMON_TASK_BROWSER_FAIL,
        method::DAEMON_MIGRATION_LINK_EXPORT,
        method::DAEMON_MIGRATION_LINK_ACK,
        method::DAEMON_MIGRATION_GATEWAY_EXPORT,
        method::DAEMON_MIGRATION_GATEWAY_ACK,
        method::DAEMON_CDN_REPORTS_PEEK,
        method::DAEMON_CDN_REPORTS_ACK,
        method::DAEMON_CDN_CONFIG_APPLY,
        method::DAEMON_COMMUNITY_CONFIGURE,
        method::DAEMON_COMMUNITY_CALLS,
        method::DAEMON_COMMUNITY_ANSWER,
        method::DAEMON_DIAGNOSTICS_PROBE,
        method::DAEMON_DIAGNOSTICS_FIX_COMPONENT,
        method::DAEMON_THROTTLE_SET,
        method::DAEMON_RSS_CATEGORY_ROUTE,
        method::DAEMON_NET_MEASURE_ROUTES,
        method::DAEMON_DIAGNOSTICS_DIRECTORY,
    ];
    let forwarded = [
        method::DAEMON_BT_GUARD_STATE,
        method::DAEMON_BT_GUARD_ENTRIES_LIST,
        method::DAEMON_BT_GUARD_ENTRIES_ADD,
        method::DAEMON_BT_GUARD_ENTRIES_REMOVE,
        method::DAEMON_BT_GUARD_EVENTS_LIST,
        method::DAEMON_BT_GUARD_EXPORT,
        method::DAEMON_BT_GUARD_FILTER_SOURCES_REFRESH,
    ];
    for server_mode in [false, true] {
        let harness = TestGateway::new_mode("bt_guard_internal", server_mode).await;
        let sessions = [
            ("local agent", super::SessionContext::local(true)),
            (
                "access key",
                super::SessionContext::new(false, RpcCredential::AccessKey("key".to_owned())),
            ),
            (
                "paired device",
                super::SessionContext::new(
                    false,
                    RpcCredential::Device {
                        token: "token".to_owned(),
                        fingerprint: "fingerprint".to_owned(),
                    },
                ),
            ),
        ];
        for (label, session) in &sessions {
            for method_name in internal.iter().chain(forwarded.iter()).copied() {
                let response = harness
                    .service
                    .call_with(
                        session,
                        RpcRequest::new(
                            RequestId::Integer(1),
                            method_name,
                            Some(serde_json::json!({})),
                        ),
                    )
                    .await;
                let RpcResponse::Failure(failure) = response else {
                    panic!("{method_name} must fail against the disconnected test daemon");
                };
                let data = failure.error.data.expect("application error data");
                let expected = if internal.contains(&method_name) {
                    // 网关直接拒绝，根本不会触达 daemon。
                    ApplicationErrorCode::Unsupported
                } else {
                    // 透传给（未连接的）daemon：失败原因是 daemon 不可用，而不是被网关拒绝。
                    ApplicationErrorCode::Unavailable
                };
                assert_eq!(
                    data.code, expected,
                    "{method_name} for {label} (server mode: {server_mode})"
                );
            }
        }
        harness.finish().await;
    }
}

/// 文件管理器命令是会在本机启动的程序：只有桌面宿主的本机会话能写，写入后不带状态的入口从磁盘
/// 读到同一值。server 模式下即使连接获准打开 / 定位任务产物也不能写。
#[tokio::test]
async fn only_local_desktop_sessions_may_set_the_file_manager_command() {
    use super::session_auth::RpcCredential;

    let key = crate::platform::file_manager::REVEAL_FILE_CMD_PREF;
    for (server_mode, local, allowed) in [
        (false, true, true),
        (false, false, false),
        (true, true, false),
        (true, false, false),
    ] {
        let harness = TestGateway::new_mode("file_manager_command", server_mode).await;
        let session = super::SessionContext::new(local, RpcCredential::AccessKey("key".to_owned()));
        let request = RpcRequest::new(
            RequestId::Integer(1),
            fluxdown_protocol::method::AGENT_PREFERENCES_PATCH,
            Some(serde_json::json!({ "values": { key: "fm {path}" }, "sync": false })),
        );
        let response = harness.service.call_with(&session, request).await;
        assert_eq!(matches!(response, RpcResponse::Success(_)), allowed);
        let saved = crate::state::persisted_text_preference(harness.store.data_dir(), key);
        assert_eq!(saved.as_deref(), allowed.then_some("fm {path}"));
        harness.finish().await;
    }
}

#[tokio::test]
async fn server_mode_rejects_host_diagnostics_and_keeps_web_repairs() {
    let harness = TestGateway::new_mode("server_diagnostics", true).await;
    let repair = fluxdown_protocol::method::AGENT_DIAGNOSTICS_REPAIR;
    let target = harness.dir.join("chosen.zip");
    tokio::fs::write(&target, b"existing archive")
        .await
        .expect("create protected archive");
    let mut denied_repairs = vec![
        serde_json::json!({
            "action": crate::diagnostics::ACTION_OPEN_LOG_DIR,
            "target": harness.dir.display().to_string(),
        }),
        serde_json::json!({ "action": crate::diagnostics::ACTION_REREGISTER }),
        serde_json::json!({ "action": crate::diagnostics::ACTION_USE_THIS_INSTALL }),
        serde_json::json!({ "action": crate::diagnostics::ACTION_FIX_COMSPEC }),
    ];
    for association in ["fluxdown", "magnet", "ed2k", "torrent"] {
        denied_repairs.push(serde_json::json!({
            "action": crate::diagnostics::ACTION_REGISTER,
            "target": association,
        }));
    }
    for params in denied_repairs {
        let response = harness.call(repair, params.clone()).await;
        let RpcResponse::Failure(failure) = response else {
            panic!("host repair must be rejected: {params}");
        };
        assert_eq!(
            failure.error.data.map(|data| (data.code, data.retryable)),
            Some((ApplicationErrorCode::Unsupported, false)),
            "{params}"
        );
    }
    for params in [
        serde_json::json!({ "targetPath": target.display().to_string() }),
        serde_json::json!({}),
    ] {
        let response = harness
            .call(
                fluxdown_protocol::method::AGENT_DIAGNOSTICS_EXPORT_LOGS,
                params,
            )
            .await;
        let RpcResponse::Failure(failure) = response else {
            panic!("host log export must be rejected");
        };
        assert_eq!(
            failure.error.data.map(|data| (data.code, data.retryable)),
            Some((ApplicationErrorCode::Unsupported, false))
        );
    }
    assert_eq!(
        tokio::fs::read(&target)
            .await
            .expect("read protected archive"),
        b"existing archive"
    );
    for action in [
        crate::diagnostics::ACTION_REFRESH_TRACKERS,
        crate::diagnostics::ACTION_REFRESH_ED2K_SERVERS,
    ] {
        let response = harness
            .call(repair, serde_json::json!({ "action": action }))
            .await;
        let RpcResponse::Failure(failure) = response else {
            panic!("disconnected daemon must report unavailable");
        };
        assert_eq!(
            failure.error.data.map(|data| (data.code, data.retryable)),
            Some((ApplicationErrorCode::Unavailable, true)),
            "{action}"
        );
    }
    let enabled = harness
        .call(
            repair,
            serde_json::json!({ "action": crate::diagnostics::ACTION_ENABLE_SERVICE }),
        )
        .await;
    assert!(matches!(enabled, RpcResponse::Success(_)), "{enabled:?}");
    assert!(
        harness
            .store
            .load()
            .await
            .expect("reload state")
            .gateway
            .api_enabled
    );
    harness.finish().await;
}

#[tokio::test]
async fn desktop_diagnostics_rejects_non_directory_open_targets() {
    let harness = TestGateway::new("desktop_diagnostics").await;
    let logs = harness.dir.join("logs");
    let nested = logs.join("nested");
    tokio::fs::create_dir_all(&nested)
        .await
        .expect("create log directories");
    let file = logs.join("downloaded-program");
    tokio::fs::write(&file, b"program")
        .await
        .expect("create file in logs");
    for target in [file, nested, std::env::temp_dir(), logs.join("missing")] {
        let response = harness
            .call(
                fluxdown_protocol::method::AGENT_DIAGNOSTICS_REPAIR,
                serde_json::json!({
                    "action": crate::diagnostics::ACTION_OPEN_LOG_DIR,
                    "target": target.display().to_string(),
                }),
            )
            .await;
        let RpcResponse::Failure(failure) = response else {
            panic!(
                "non-log-directory target must be rejected: {}",
                target.display()
            );
        };
        assert_eq!(
            failure.error.data.map(|data| data.code),
            Some(ApplicationErrorCode::Internal),
            "{}",
            target.display()
        );
    }
    harness.finish().await;
}

#[tokio::test]
async fn modern_readiness_restores_typed_launches_until_the_reply_is_written() {
    use axum::extract::ws::Message;
    use fluxdown_protocol::{DaemonEvent, DaemonSnapshot, TaskDto};
    use serde_json::json;

    use super::{EventPump, run_writer, send_ui_ready};
    use crate::daemon_client::DaemonClient;
    use crate::event_hub::AgentEventHub;
    use crate::shell::{ShellState, TrayAvailability};

    let task = |status| -> TaskDto {
        serde_json::from_value(json!({
            "taskId": "resumed", "url": "https://example.test/task",
            "fileName": "task", "saveDir": "/tmp", "status": status,
            "downloadedBytes": 0, "totalBytes": 1, "createdAt": "1",
        }))
        .expect("task fixture")
    };
    let hub = AgentEventHub::new(AgentSnapshot {
        daemon: DaemonSnapshot {
            tasks: vec![task(2)],
            ..Default::default()
        },
        ..Default::default()
    });
    let shell = ShellState::new(
        TrayAvailability::Available,
        Arc::new(DaemonClient::disconnected()),
        hub.clone(),
    );
    shell.ui_connected().await;
    let before = hub.cursor();
    hub.apply_daemon_event(DaemonEvent::TaskChanged(task(1)));
    hub.apply_daemon_event(DaemonEvent::TaskChanged(task(3)));
    shell.announce_task_window("created".to_owned(), false);
    shell.announce_task_window_since("resumed".to_owned(), true, Some(before));

    // Stop once while the reply is queued, then fail the socket write.
    // Only the third connection successfully delivers the claimed batch.
    for (id, write_succeeds) in [
        (1, None),
        (2, Some(false)),
        (3, Some(true)),
        (4, Some(true)),
    ] {
        let mut owner = None;
        let pump = EventPump::new();
        let (out, outbox) = tokio::sync::mpsc::channel(1);
        send_ui_ready(
            out.try_reserve().expect("reserve readiness reply"),
            &shell,
            RequestId::Integer(id),
            &mut owner,
            pump.desktop_launch_gate(),
        )
        .expect("readiness");
        drop(out);
        let Some(write_succeeds) = write_succeeds else {
            drop(outbox);
            continue;
        };
        let mut written = Vec::new();
        let sink = futures_util::sink::unfold(&mut written, |written, frame: Message| {
            std::future::ready(if write_succeeds {
                written.push(frame);
                Ok(written)
            } else {
                Err(())
            })
        });
        tokio::time::timeout(
            Duration::from_secs(2),
            run_writer(sink, outbox, pump.reader()),
        )
        .await
        .expect("readiness writer finished");
        if !write_succeeds {
            assert!(written.is_empty());
            continue;
        }
        let [Message::Text(text)] = written.as_slice() else {
            panic!("expected one readiness reply");
        };
        let RpcResponse::Success(reply) = serde_json::from_str(text).expect("readiness JSON")
        else {
            panic!("expected successful readiness");
        };
        if id == 3 {
            assert_eq!(reply.result["taskWindowIds"], json!(["created", "resumed"]));
            assert_eq!(
                reply.result["taskWindowLaunches"],
                json!([
                    {"kind": "started", "taskId": "created"},
                    {"kind": "resumed", "taskId": "resumed"},
                ])
            );
            let proofs = reply.result["completedTaskWindowResumes"]
                .as_array()
                .expect("resumed completion proof");
            assert_eq!(proofs.len(), 1);
            assert_eq!(proofs[0]["taskId"], "resumed");
            assert!(proofs[0]["runId"].as_str().is_some());
            assert_eq!(proofs[0]["sequence"], hub.cursor());
            let fluxdown_protocol::SnapshotBody::Agent(header) = hub.wire_snapshot().body else {
                panic!("agent snapshot header");
            };
            assert_eq!(
                header
                    .task_window_completed_runs
                    .get("resumed")
                    .map(String::as_str),
                proofs[0]["runId"].as_str(),
            );
        } else {
            assert_eq!(reply.result["taskWindowIds"], json!([]));
        }
    }
    shell.ui_disconnected().await;
}

#[tokio::test]
async fn negotiated_desktop_owns_queued_launches_only_through_readiness() {
    use fluxdown_protocol::{
        APP_VERSION, AgentEvent, DaemonEvent, EventFrame, MIN_PROTOCOL_VERSION, PROTOCOL_VERSION,
        RpcNotification, ServiceEvent, TaskDto, method,
    };
    use serde_json::json;

    async fn read_resumes_through(socket: &mut TestSocket, through: u64) -> Vec<String> {
        tokio::time::timeout(Duration::from_secs(2), async {
            let mut resumes = Vec::new();
            loop {
                let frame = socket
                    .next()
                    .await
                    .expect("event frame")
                    .expect("socket event");
                let message: RpcNotification =
                    serde_json::from_str(frame.to_text().expect("event text")).expect("event JSON");
                assert_eq!(message.method, method::SERVICE_EVENT);
                let event: EventFrame =
                    serde_json::from_value(message.params.expect("params")).expect("event params");
                if let ServiceEvent::Agent(AgentEvent::CaptureTasksResumed(ids)) = event.event {
                    resumes.extend(ids);
                }
                if event.sequence >= through {
                    assert_eq!(event.sequence, through);
                    return resumes;
                }
            }
        })
        .await
        .expect("events reach the peer")
    }

    let harness = TestGateway::new_bound_link(
        "bootstrap_launch_ownership",
        false,
        false,
        "127.0.0.1:0",
        false,
        false,
        GatewayTestExtras {
            tray_receipts: true,
            ..Default::default()
        },
    )
    .await;
    let hub = &harness.service.events;
    let shell = &harness.service.local.shell;
    let task = |id, status| -> TaskDto {
        serde_json::from_value(json!({
            "taskId": id, "url": "https://example.test/task",
            "fileName": "task", "saveDir": "/tmp", "status": status,
            "downloadedBytes": 0, "totalBytes": 1, "createdAt": "1",
        }))
        .expect("task fixture")
    };
    hub.apply_daemon_event(DaemonEvent::TasksChanged(vec![
        task("a", 2),
        task("resumed", 2),
    ]));
    let address = harness.address().await;
    let mut modern = connect_rpc(address, "test-official-bearer")
        .await
        .expect("desktop");
    let mut observer = connect_rpc(address, "test-official-bearer")
        .await
        .expect("observer");
    let _ = rpc_hello(&mut observer, 1).await;
    let RpcResponse::Success(hello) = socket_request(
            &mut modern,
            1,
            method::SYSTEM_HELLO,
            json!({
                "clientName": "fluxdown-desktop", "clientVersion": APP_VERSION,
                "minProtocolVersion": MIN_PROTOCOL_VERSION, "maxProtocolVersion": PROTOCOL_VERSION,
                "requestedRole": "agent",
                "capabilities": [method::CAPABILITY_CLIENT_SELECTIONS, method::CAPABILITY_CLIENT_UI_READY],
            }),
        )
        .await
        else {
            panic!("desktop hello");
        };
    assert!(
        hello.result["capabilities"]
            .as_array()
            .expect("capabilities")
            .iter()
            .any(|capability| capability == method::CAPABILITY_CLIENT_UI_READY)
    );
    assert!(matches!(
        socket_request(&mut modern, 2, method::SYSTEM_SNAPSHOT, json!({})).await,
        RpcResponse::Success(_)
    ));
    let RpcResponse::Success(page) = socket_request(
        &mut modern,
        3,
        method::SYSTEM_TASK_PAGE,
        json!({"section": "tasks", "limit": 1}),
    )
    .await
    else {
        panic!("first task page");
    };

    let before = hub.cursor();
    hub.apply_daemon_event(DaemonEvent::TaskChanged(task("resumed", 1)));
    shell.announce_task_window_since("resumed".to_owned(), true, Some(before));
    let completion = hub.apply_daemon_event(DaemonEvent::TaskChanged(task("resumed", 3)));
    assert!(
        read_resumes_through(&mut modern, completion.sequence)
            .await
            .is_empty()
    );
    assert_eq!(
        read_resumes_through(&mut observer, completion.sequence).await,
        ["resumed"],
        "unnegotiated peers still see the original broadcast"
    );
    assert!(matches!(
        socket_request(
            &mut modern,
            4,
            method::SYSTEM_TASK_PAGE,
            json!({"section": "tasks", "cursor": page.result["nextCursor"]}),
        )
        .await,
        RpcResponse::Success(_)
    ));
    let RpcResponse::Success(ready) = socket_request(
        &mut modern,
        5,
        method::SYSTEM_PING,
        json!({"uiReady": true}),
    )
    .await
    else {
        panic!("readiness delivery");
    };
    assert_eq!(ready.result["taskWindowIds"], json!(["resumed"]));
    assert_eq!(
        ready.result["completedTaskWindowResumes"][0]["taskId"],
        "resumed"
    );

    shell.announce_task_window("after-claim".to_owned(), true);
    assert_eq!(
        read_resumes_through(&mut modern, hub.cursor()).await,
        ["after-claim"],
        "launches after claiming remain live"
    );
    let RpcResponse::Success(repeated) = socket_request(
        &mut modern,
        6,
        method::SYSTEM_PING,
        json!({"uiReady": true}),
    )
    .await
    else {
        panic!("repeated readiness");
    };
    assert_eq!(repeated.result["taskWindowIds"], json!([]));
    modern.close(None).await.expect("close desktop");
    observer.close(None).await.expect("close observer");
    harness.finish().await;
}

#[tokio::test]
async fn torrent_import_hello_follows_the_compatible_daemon_across_reconnects() {
    use crate::capture::tests::{
        prove_test_daemon, send_test_daemon_hello, send_test_daemon_snapshot,
        socket_request as daemon_request, socket_response as daemon_response,
    };
    use crate::daemon_client::{DaemonClient, DaemonClientConfig, DaemonClientEvent};
    use fluxdown_protocol::{
        APP_VERSION, CLOSE_REASON_CAPABILITIES_CHANGED, DaemonSnapshot, PROTOCOL_VERSION,
        QueuePositionDto, RpcErrorData, RpcErrorObject, ServiceHello, TABLE_INLINE_LIMIT, TaskDto,
        method,
    };
    use serde_json::json;
    use tokio_tungstenite::tungstenite::Message;
    use tokio_util::sync::CancellationToken;

    async fn selection_ui_hello(
        socket: &mut TestSocket,
        client_name: &str,
        acknowledges_bootstrap: bool,
    ) -> ServiceHello {
        let mut capabilities = vec![method::CAPABILITY_CLIENT_SELECTIONS];
        if acknowledges_bootstrap {
            capabilities.push(method::CAPABILITY_CLIENT_UI_READY);
        }
        let RpcResponse::Success(hello) = socket_request(
            socket,
            1,
            method::SYSTEM_HELLO,
            json!({
                "clientName": client_name, "clientVersion": APP_VERSION,
                "minProtocolVersion": PROTOCOL_VERSION, "maxProtocolVersion": PROTOCOL_VERSION,
                "requestedRole": "agent", "capabilities": capabilities,
            }),
        )
        .await
        else {
            panic!("selection UI hello failed");
        };
        let hello: ServiceHello = serde_json::from_value(hello.result).expect("selection UI hello");
        assert_eq!(
            hello
                .capabilities
                .iter()
                .any(|item| item == method::CAPABILITY_CLIENT_UI_READY),
            acknowledges_bootstrap,
        );
        hello
    }

    async fn acknowledge_bootstrap(socket: &mut TestSocket, id: i64) -> serde_json::Value {
        let RpcResponse::Success(ready) =
            socket_request(socket, id, method::SYSTEM_PING, json!({"uiReady": true})).await
        else {
            panic!("UI readiness failed");
        };
        ready.result
    }

    async fn read_task_page(
        socket: &mut TestSocket,
        id: i64,
        limit: usize,
        cursor: serde_json::Value,
    ) -> serde_json::Value {
        let RpcResponse::Success(page) = socket_request(
            socket,
            id,
            method::SYSTEM_TASK_PAGE,
            json!({"section": "tasks", "limit": limit, "cursor": cursor}),
        )
        .await
        else {
            panic!("UI task page failed");
        };
        page.result["nextCursor"].clone()
    }

    async fn read_task_pages(socket: &mut TestSocket, mut id: i64) -> i64 {
        let mut cursor = serde_json::Value::Null;
        loop {
            cursor = read_task_page(socket, id, TABLE_INLINE_LIMIT, cursor).await;
            id += 1;
            if cursor.is_null() {
                return id;
            }
        }
    }

    async fn next_event(socket: &mut TestSocket) -> fluxdown_protocol::EventFrame {
        let Some(Ok(Message::Text(text))) = socket.next().await else {
            panic!("expected a sequenced event");
        };
        let event: fluxdown_protocol::RpcNotification =
            serde_json::from_str(&text).expect("event notification");
        assert_eq!(event.method, method::SERVICE_EVENT);
        serde_json::from_value(event.params.expect("event parameters")).expect("event frame")
    }

    async fn read_through_event(socket: &mut TestSocket, sequence: u64) {
        loop {
            let frame = next_event(socket).await;
            if frame.sequence >= sequence {
                assert_eq!(frame.sequence, sequence);
                assert!(frame.event.reloads_tables());
                return;
            }
        }
    }

    async fn read_capture_launch(socket: &mut TestSocket) -> fluxdown_protocol::TaskWindowLaunch {
        use fluxdown_protocol::{AgentEvent, ServiceEvent, TaskWindowLaunch};
        loop {
            match next_event(socket).await.event {
                ServiceEvent::Agent(AgentEvent::CaptureTasksStarted(mut ids)) if ids.len() == 1 => {
                    return TaskWindowLaunch::Started(ids.pop().expect("single captured task"));
                }
                ServiceEvent::Agent(AgentEvent::CaptureTasksResumed(mut ids)) if ids.len() == 1 => {
                    return TaskWindowLaunch::Resumed(ids.pop().expect("single resumed task"));
                }
                _ => {}
            }
        }
    }

    async fn capability_close(socket: &mut TestSocket) {
        loop {
            match socket.next().await {
                Some(Ok(Message::Close(Some(close)))) => {
                    assert_eq!(close.reason.as_str(), CLOSE_REASON_CAPABILITIES_CHANGED);
                    return;
                }
                Some(Ok(Message::Text(text))) => {
                    let event: fluxdown_protocol::RpcNotification =
                        serde_json::from_str(&text).expect("only events may precede close");
                    assert_eq!(event.method, method::SERVICE_EVENT);
                }
                _ => panic!("connection did not renegotiate capabilities"),
            }
        }
    }

    async fn send_drain_request(
        socket: &mut TestSocket,
        id: i64,
        name: &str,
        params: Option<serde_json::Value>,
    ) {
        let request = RpcRequest::new(RequestId::Integer(id), name, params);
        socket
            .send(Message::Text(
                serde_json::to_string(&request)
                    .expect("drain request")
                    .into(),
            ))
            .await
            .expect("send drain request");
    }

    async fn wait_for_drain_reader(socket: &mut TestSocket) {
        // The pong follows the client frames in socket read order, so the
        // admission checks ran while the earlier mutation was still held.
        socket
            .send(Message::Ping(Vec::new().into()))
            .await
            .expect("send drain barrier ping");
        loop {
            match socket.next().await {
                Some(Ok(Message::Pong(_))) => return,
                Some(Ok(Message::Text(text))) => {
                    let event: fluxdown_protocol::RpcNotification =
                        serde_json::from_str(&text).expect("no rejection before admitted reply");
                    assert_eq!(event.method, method::SERVICE_EVENT);
                }
                _ => panic!("connection closed with an admitted reply outstanding"),
            }
        }
    }

    async fn answer_ui_subscriptions(
        daemon: &mut crate::capture::tests::TestSocket,
        mut done: tokio::sync::oneshot::Receiver<()>,
    ) {
        loop {
            tokio::select! {
                released = &mut done => {
                    released.expect("release daemon");
                    return;
                }
                request = daemon_request(daemon) => {
                    assert!(matches!(request.method.as_str(),
                        method::DAEMON_SELECTION_SUBSCRIBE | method::DAEMON_SELECTION_UNSUBSCRIBE
                    ));
                    daemon_response(daemon, RpcResponse::success(request.id, json!({}))).await;
                }
            }
        }
    }

    const TOKEN: &str = "gateway-test-torrent-capability";
    const LEGACY_VERSION: &str = "0.0.0";
    let capability = method::CAPABILITY_DAEMON_CREATE_FROM_TORRENT;
    tokio::time::timeout(Duration::from_secs(5), async {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind daemon");
        let address = listener.local_addr().expect("daemon address");
        let (drop_legacy, legacy_done) = tokio::sync::oneshot::channel();
        let (drop_current, current_done) = tokio::sync::oneshot::channel();
        let fixture = tokio::spawn(async move {
            let accept = async || {
                let (stream, _) = listener.accept().await.expect("daemon connection");
                let mut socket = tokio_tungstenite::accept_async(stream)
                    .await
                    .expect("daemon WS");
                prove_test_daemon(&mut socket, TOKEN).await;
                socket
            };
            if fluxdown_protocol::is_older_app_version(LEGACY_VERSION, APP_VERSION) {
                let mut old = accept().await;
                send_test_daemon_hello(&mut old, LEGACY_VERSION, Vec::new()).await;
                drop(old);
                let mut shutdown = accept().await;
                let request = daemon_request(&mut shutdown).await;
                assert_eq!(request.method, method::SYSTEM_SHUTDOWN);
                daemon_response(
                    &mut shutdown,
                    RpcResponse::failure(
                        request.id,
                        RpcErrorObject::application(
                            "refusing shutdown",
                            RpcErrorData::new(ApplicationErrorCode::Unsupported, false),
                        ),
                    ),
                )
                .await;
            }
            let mut old = accept().await;
            send_test_daemon_hello(&mut old, LEGACY_VERSION, Vec::new()).await;
            send_test_daemon_snapshot(&mut old).await;
            answer_ui_subscriptions(&mut old, legacy_done).await;
            drop(old);

            let mut current = accept().await;
            send_test_daemon_hello(&mut current, APP_VERSION, vec![capability.to_owned()]).await;
            send_test_daemon_snapshot(&mut current).await;
            answer_ui_subscriptions(&mut current, current_done).await;
        });
        let cancel = CancellationToken::new();
        let supervisor = Arc::new(crate::supervisor::DaemonSupervisor::new(None));
        supervisor.stop();
        let (daemon, mut events) = DaemonClient::start_scoped(
            DaemonClientConfig::new(format!("ws://{address}/rpc"), TOKEN),
            supervisor,
            cancel.clone(),
        )
        .expect("daemon client");
        let harness = TestGateway::new_bound_link(
            "torrent-import-capability",
            false,
            false,
            "127.0.0.1:0",
            false,
            false,
            GatewayTestExtras {
                daemon: Some(daemon),
                tray_receipts: true,
                ..Default::default()
            },
        )
        .await;
        harness
            .patch_gateway(json!({"userToken": "flux2026abc"}))
            .await;
        let gateway_address = harness.address().await;
        let connect_local = || {
            harness.service.connect_local(
                RpcRequest::new(
                    RequestId::Integer(1),
                    method::SYSTEM_HELLO,
                    Some(json!({
                        "clientName": "fluxdown-android",
                        "clientVersion": APP_VERSION,
                        "minProtocolVersion": PROTOCOL_VERSION,
                        "maxProtocolVersion": PROTOCOL_VERSION,
                        "requestedRole": "agent",
                        "capabilities": [method::CAPABILITY_CLIENT_SELECTIONS],
                    })),
                ),
                harness.cancel.clone(),
            )
        };
        assert!(matches!(
            events.recv().await,
            Some(DaemonClientEvent::Snapshot(_))
        ));
        harness
            .service
            .events
            .replace_daemon_snapshot(DaemonSnapshot {
                tasks: (0..=TABLE_INLINE_LIMIT)
                    .map(|index| -> TaskDto {
                        serde_json::from_value(json!({
                            "taskId": format!("t{index:05}"), "url": "https://example.com/f",
                            "fileName": "f", "saveDir": "/tmp", "status": 2, "downloadedBytes": 0,
                            "totalBytes": 0, "createdAt": "1",
                        }))
                        .expect("task fixture")
                    })
                    .collect(),
                queue_positions: vec![QueuePositionDto {
                    task_id: "t00000".to_owned(),
                    position: 1,
                    order: 1,
                }],
                ..DaemonSnapshot::default()
            });
        let mut old = connect_rpc(gateway_address, "test-official-bearer")
            .await
            .expect("old daemon session");
        assert!(
            !rpc_hello(&mut old, 1)
                .await
                .iter()
                .any(|item| item == capability)
        );
        let shell = &harness.service.local.shell;
        let legacy_ui_left = shell.ui_left_generation();
        let mut legacy = connect_rpc(gateway_address, "test-official-bearer")
            .await
            .expect("legacy desktop able to complete paging");
        selection_ui_hello(&mut legacy, "fluxdown-desktop", false).await;
        shell.announce_task_window("completed-legacy-paging".to_owned(), false);
        let RpcResponse::Success(snapshot) =
            socket_request(&mut legacy, 2, method::SYSTEM_SNAPSHOT, json!({})).await
        else {
            panic!("legacy desktop snapshot failed");
        };
        let snapshot_sequence = snapshot.result["sequence"]
            .as_u64()
            .expect("snapshot cursor");
        let page_id = read_task_pages(&mut legacy, 3).await;
        assert!(matches!(
            socket_request(
                &mut legacy,
                page_id,
                method::SYSTEM_TASK_PAGE,
                json!({"section": "queue"})
            )
            .await,
            RpcResponse::Success(_)
        ));
        loop {
            let Some(Ok(Message::Text(text))) = legacy.next().await else {
                panic!("a compatible legacy client must receive its replay after the final page");
            };
            let notification: fluxdown_protocol::RpcNotification =
                serde_json::from_str(&text).expect("legacy launch notification");
            let frame: fluxdown_protocol::EventFrame =
                serde_json::from_value(notification.params.expect("legacy event params"))
                    .expect("legacy event frame");
            if frame.sequence > snapshot_sequence
                && matches!(frame.event,
                        fluxdown_protocol::ServiceEvent::Agent(
                            fluxdown_protocol::AgentEvent::CaptureTasksStarted(ids)
                        ) if ids == ["completed-legacy-paging"])
            {
                break;
            }
        }
        let hub = &harness.service.events;
        let reload = hub.replace_daemon_snapshot(hub.inspect(|snapshot| snapshot.daemon.clone()));
        read_through_event(&mut legacy, reload.sequence).await;
        shell.announce_task_window("handled-during-legacy-reload".to_owned(), false);
        assert_eq!(
            read_capture_launch(&mut legacy).await.task_id(),
            "handled-during-legacy-reload"
        );
        let last_page = read_task_pages(&mut legacy, page_id + 1).await;
        assert!(matches!(
            socket_request(
                &mut legacy,
                last_page,
                method::SYSTEM_TASK_PAGE,
                json!({"section": "queue"})
            )
            .await,
            RpcResponse::Success(_)
        ));
        shell.announce_task_window("handled-after-legacy-reload".to_owned(), false);
        assert_eq!(
            read_capture_launch(&mut legacy).await.task_id(),
            "handled-after-legacy-reload"
        );
        legacy
            .close(None)
            .await
            .expect("close completed legacy desktop");
        shell.wait_ui_left_after(legacy_ui_left).await;

        let local = connect_local().await.expect("embedded hello");
        assert!(
            !local
                .hello()
                .capabilities
                .iter()
                .any(|item| item == capability)
        );
        let mut stale_ui = connect_rpc(gateway_address, "test-official-bearer")
            .await
            .expect("UI waiting for its first snapshot");
        let hello = selection_ui_hello(&mut stale_ui, "fluxdown-desktop", false).await;
        assert!(!hello.capabilities.iter().any(|item| item == capability));
        harness
            .service
            .local
            .shell
            .announce_task_window("pending-window".to_owned(), false);
        let mut paging_ui = connect_rpc(gateway_address, "test-official-bearer")
            .await
            .expect("UI waiting for more task pages");
        let hello = selection_ui_hello(&mut paging_ui, "fluxdown-desktop", true).await;
        assert!(!hello.capabilities.iter().any(|item| item == capability));
        let RpcResponse::Success(snapshot) =
            socket_request(&mut paging_ui, 2, method::SYSTEM_SNAPSHOT, json!({})).await
        else {
            panic!("paging UI snapshot failed");
        };
        assert!(snapshot.result["body"]["snapshot"]["daemon"]["taskTotal"].is_number());
        assert!(
            read_task_page(&mut paging_ui, 3, 1, serde_json::Value::Null)
                .await
                .is_string()
        );

        let mut mobile = connect_rpc(gateway_address, "flux2026abc")
            .await
            .expect("remote mobile session");
        selection_ui_hello(&mut mobile, "fluxdown-android", false).await;
        assert!(matches!(
            socket_request(&mut mobile, 2, method::SYSTEM_SNAPSHOT, json!({})).await,
            RpcResponse::Success(_)
        ));
        let mut local_mobile = connect_rpc(gateway_address, "test-official-bearer")
            .await
            .expect("selection-only mobile session with local platform permission");
        selection_ui_hello(&mut local_mobile, "fluxdown-android", false).await;
        assert!(matches!(
            socket_request(&mut local_mobile, 2, method::SYSTEM_SNAPSHOT, json!({})).await,
            RpcResponse::Success(_)
        ));
        assert_rpc_alive(&mut local_mobile, 3).await;
        assert_rpc_alive(&mut mobile, 3).await;
        harness
            .service
            .local
            .shell
            .announce_task_window("window-after-mobile-snapshot".to_owned(), false);

        let mut busy = connect_rpc(gateway_address, "test-official-bearer")
            .await
            .expect("legacy desktop paging its initial snapshot");
        selection_ui_hello(&mut busy, "fluxdown-desktop", false).await;
        let RpcResponse::Success(snapshot) =
            socket_request(&mut busy, 2, method::SYSTEM_SNAPSHOT, json!({})).await
        else {
            panic!("legacy desktop snapshot failed");
        };
        assert_eq!(
            snapshot.result["body"]["snapshot"]["daemon"]["queueTotal"],
            1
        );
        // The legacy desktop cannot apply launch events until the queue page arrives.
        let patch_id = read_task_pages(&mut busy, 3).await;
        let lock = harness.service.gateway_patch_lock.lock().await;
        let patch = RpcRequest::new(
            RequestId::Integer(patch_id),
            method::AGENT_GATEWAY_PATCH,
            Some(json!({ "corsEnabled": false })),
        );
        let text = serde_json::to_string(&patch).expect("encode gateway patch");
        busy.send(Message::Text(text.into()))
            .await
            .expect("send gateway patch");
        // A different lane can respond only after the reader accepted the patch.
        assert!(matches!(
            socket_request(
                &mut busy,
                patch_id + 1,
                method::AGENT_DIAGNOSTICS_REPAIR,
                json!({})
            )
            .await,
            RpcResponse::Failure(_)
        ));

        let mut reloading = connect_rpc(gateway_address, "test-official-bearer")
            .await
            .expect("legacy desktop with follow-on table reloads");
        selection_ui_hello(&mut reloading, "fluxdown-desktop", false).await;
        assert!(matches!(
            socket_request(&mut reloading, 2, method::SYSTEM_SNAPSHOT, json!({})).await,
            RpcResponse::Success(_)
        ));
        let queue_page_id = read_task_pages(&mut reloading, 3).await;
        let hub = &harness.service.events;
        let tables = hub.inspect(|snapshot| snapshot.daemon.clone());
        let reload = hub.replace_daemon_snapshot(tables.clone());
        // The older client has already buffered the reload before receiving its last
        // initial page. It will start another load immediately after that reply.
        read_through_event(&mut reloading, reload.sequence).await;
        assert!(matches!(
            socket_request(
                &mut reloading,
                queue_page_id,
                method::SYSTEM_TASK_PAGE,
                json!({"section": "queue"})
            )
            .await,
            RpcResponse::Success(_)
        ));
        for task in ["pending-window", "window-after-mobile-snapshot"] {
            assert_eq!(read_capture_launch(&mut reloading).await.task_id(), task);
        }
        let cursor = read_task_page(
            &mut reloading,
            queue_page_id + 1,
            1,
            serde_json::Value::Null,
        )
        .await;
        assert!(cursor.is_string());
        let reload = hub.replace_daemon_snapshot(tables);
        read_through_event(&mut reloading, reload.sequence).await;
        shell.announce_task_window("live-during-legacy-reload".to_owned(), true);
        assert_eq!(
            read_capture_launch(&mut reloading).await,
            fluxdown_protocol::TaskWindowLaunch::Resumed("live-during-legacy-reload".to_owned())
        );
        // Complete the first follow-on load. It must retire the older starts,
        // but not the resume buffered behind the next already-written reload.
        assert!(
            read_task_page(
                &mut reloading,
                queue_page_id + 2,
                TABLE_INLINE_LIMIT,
                cursor
            )
            .await
            .is_null()
        );
        assert!(matches!(
            socket_request(
                &mut reloading,
                queue_page_id + 3,
                method::SYSTEM_TASK_PAGE,
                json!({"section": "queue"})
            )
            .await,
            RpcResponse::Success(_)
        ));
        let legacy_patch_id = queue_page_id + 4;
        // Keep this already-ready legacy socket open after retirement.
        send_drain_request(
            &mut reloading,
            legacy_patch_id,
            method::AGENT_GATEWAY_PATCH,
            Some(json!({"corsEnabled": false})),
        )
        .await;
        // Use a different RPC lane while the gateway patch holds this one.
        assert!(matches!(
            socket_request(
                &mut reloading,
                legacy_patch_id + 1,
                method::AGENT_DIAGNOSTICS_REPAIR,
                json!({})
            )
            .await,
            RpcResponse::Failure(_)
        ));

        drop_legacy.send(()).expect("drop old daemon");
        assert!(matches!(
            events.recv().await,
            Some(DaemonClientEvent::Stale)
        ));
        assert!(matches!(
            events.recv().await,
            Some(DaemonClientEvent::Snapshot(_))
        ));
        capability_close(&mut old).await;
        send_drain_request(
            &mut busy,
            patch_id + 2,
            method::SYSTEM_TASK_PAGE,
            Some(json!({"section": "queue"})),
        )
        .await;
        send_drain_request(
            &mut busy,
            patch_id + 3,
            method::DAEMON_TASK_CREATE_FROM_TORRENT,
            Some(json!({"taskId": "not-submitted"})),
        )
        .await;
        send_drain_request(&mut busy, patch_id + 4, method::AGENT_LINK_DISPATCH, None).await;
        wait_for_drain_reader(&mut busy).await;
        wait_for_drain_reader(&mut reloading).await;
        let mut captures = hub.subscribe();
        let task = "queued-after-legacy-retirement";
        shell.announce_task_window(task.to_owned(), false);
        let launch_sequence = loop {
            let frame = captures.try_recv().expect("captured task published");
            if matches!(&frame.event,
                fluxdown_protocol::ServiceEvent::Agent(
                    fluxdown_protocol::AgentEvent::CaptureTasksStarted(ids)
                ) if ids == &[task]
            ) {
                break frame.sequence;
            }
        };
        loop {
            let frame = next_event(&mut reloading).await;
            if frame.sequence < launch_sequence {
                continue;
            }
            assert_eq!(frame.sequence, launch_sequence);
            assert!(matches!(frame.event,
                fluxdown_protocol::ServiceEvent::Agent(
                    fluxdown_protocol::AgentEvent::CaptureTasksStarted(ids)
                ) if ids.is_empty()
            ));
            break;
        }
        drop(lock);
        assert!(
            matches!(
                socket_response(&mut busy, patch_id).await,
                RpcResponse::Success(_)
            ),
            "the admitted reply must precede the failure that disconnects an older desktop"
        );
        let RpcResponse::Failure(page) = socket_response(&mut busy, patch_id + 2).await else {
            panic!("unfinished legacy paging must be rejected on refresh");
        };
        assert_eq!(
            page.error.data.and_then(|data| data.reason),
            Some(fluxdown_protocol::ErrorReason::RpcCapabilitiesRefreshing)
        );
        for (id, is_dispatch) in [(patch_id + 3, false), (patch_id + 4, true)] {
            let response = socket_response(&mut busy, id).await;
            let RpcResponse::Failure(response) = response else {
                panic!("the draining gateway admitted a new submission: {response:?}");
            };
            let data = response.error.data.expect("explicit admission rejection");
            assert_eq!(data.code, ApplicationErrorCode::Unavailable);
            assert!(data.retryable);
            assert_eq!(
                data.reason,
                Some(fluxdown_protocol::ErrorReason::RpcCapabilitiesRefreshing)
            );
            assert_eq!(data.dispatch_not_delivered, is_dispatch);
        }
        assert!(matches!(
            socket_request(&mut stale_ui, 2, method::SYSTEM_SNAPSHOT, json!({})).await,
            RpcResponse::Success(_)
        ));
        capability_close(&mut stale_ui).await;
        capability_close(&mut paging_ui).await;
        capability_close(&mut mobile).await;
        capability_close(&mut local_mobile).await;
        assert!(matches!(
            socket_response(&mut reloading, legacy_patch_id).await,
            RpcResponse::Success(_)
        ));
        capability_close(&mut reloading).await;
        capability_close(&mut busy).await;
        assert!(matches!(
            local
                .call(RpcRequest::new(
                    RequestId::Integer(2),
                    method::SYSTEM_SNAPSHOT,
                    None
                ))
                .await,
            RpcResponse::Success(_)
        ));
        assert!(matches!(
            local.next_event().await,
            Err(super::LocalEventError::CapabilitiesChanged)
        ));
        local.close().await;
        let mut current = connect_rpc(gateway_address, "test-official-bearer")
            .await
            .expect("new daemon session");
        let hello = selection_ui_hello(&mut current, "fluxdown-desktop", true).await;
        assert!(hello.capabilities.iter().any(|item| item == capability));
        assert!(matches!(
            socket_request(&mut current, 2, method::SYSTEM_SNAPSHOT, json!({})).await,
            RpcResponse::Success(_)
        ));
        let mut id = read_task_pages(&mut current, 3).await;
        assert!(matches!(
            socket_request(
                &mut current,
                id,
                method::SYSTEM_TASK_PAGE,
                json!({"section": "queue"})
            )
            .await,
            RpcResponse::Success(_)
        ));
        id += 1;
        let ready = acknowledge_bootstrap(&mut current, id).await;
        assert_eq!(
            ready["taskWindowIds"],
            json!([
                "live-during-legacy-reload",
                "queued-after-legacy-retirement"
            ])
        );
        assert_eq!(
            ready["taskWindowLaunches"],
            json!([
                {"kind": "resumed", "taskId": "live-during-legacy-reload"},
                {"kind": "started", "taskId": "queued-after-legacy-retirement"}
            ]),
            "interrupted reload and post-retirement launches replay once"
        );
        assert_eq!(
            acknowledge_bootstrap(&mut current, id + 1).await["taskWindowIds"],
            json!([])
        );
        let local = connect_local().await.expect("embedded hello");
        assert!(
            local
                .hello()
                .capabilities
                .iter()
                .any(|item| item == capability)
        );

        let lock = harness.service.gateway_patch_lock.lock().await;
        let patch = RpcRequest::new(
            RequestId::Integer(id + 2),
            method::AGENT_GATEWAY_PATCH,
            Some(json!({ "corsEnabled": false })),
        );
        current
            .send(Message::Text(
                serde_json::to_string(&patch).expect("patch JSON").into(),
            ))
            .await
            .expect("send patch to hold the ready desktop in drain");
        assert!(matches!(
            socket_request(
                &mut current,
                id + 3,
                method::AGENT_DIAGNOSTICS_REPAIR,
                json!({})
            )
            .await,
            RpcResponse::Failure(_)
        ));
        harness
            .service
            .local
            .shell
            .announce_task_window("window-before-drain".to_owned(), false);

        drop_current.send(()).expect("drop current daemon");
        assert!(matches!(
            events.recv().await,
            Some(DaemonClientEvent::Stale)
        ));
        let max_deferred = i64::try_from(super::OUTBOX_CAPACITY).expect("rejection limit");
        let first_rejected = id + 4;
        send_drain_request(
            &mut current,
            first_rejected,
            method::SYSTEM_PING,
            Some(json!({"uiReady": true})),
        )
        .await;
        assert_eq!(
            read_capture_launch(&mut current).await.task_id(),
            "window-before-drain"
        );
        // The patch remains held while the rejection buffer fills and overflows.
        let first_heartbeat = first_rejected + max_deferred + 3;
        for rejected_id in first_rejected + 1..first_heartbeat {
            send_drain_request(
                &mut current,
                rejected_id,
                method::SYSTEM_TASK_PAGE,
                Some(json!({"section": "queue"})),
            )
            .await;
        }
        for (offset, params) in [(0, None), (1, Some(json!({})))] {
            let heartbeat = first_heartbeat + offset;
            send_drain_request(&mut current, heartbeat, method::SYSTEM_PING, params).await;
            let RpcResponse::Success(ping) = socket_response(&mut current, heartbeat).await else {
                panic!("plain heartbeat must respond before the held patch completes");
            };
            assert_eq!(ping.result, json!({"ok": true}));
        }
        harness
            .service
            .local
            .shell
            .announce_task_window("window-during-drain".to_owned(), false);
        drop(lock);
        assert!(matches!(
            socket_response(&mut current, id + 2).await,
            RpcResponse::Success(_)
        ));
        for rejected_id in first_rejected..first_rejected + max_deferred {
            let RpcResponse::Failure(rejection) = socket_response(&mut current, rejected_id).await
            else {
                panic!("readiness and page requests must not be admitted during drain");
            };
            assert_eq!(
                rejection.error.data.and_then(|data| data.reason),
                Some(fluxdown_protocol::ErrorReason::RpcCapabilitiesRefreshing)
            );
        }
        capability_close(&mut current).await;
        assert!(matches!(
            local.next_event().await,
            Err(super::LocalEventError::CapabilitiesChanged)
        ));
        local.close().await;
        let mut disconnected = connect_rpc(gateway_address, "test-official-bearer")
            .await
            .expect("disconnected daemon session");
        let hello = selection_ui_hello(&mut disconnected, "fluxdown-desktop", true).await;
        assert!(!hello.capabilities.iter().any(|item| item == capability));
        assert!(matches!(
            socket_request(&mut disconnected, 2, method::SYSTEM_SNAPSHOT, json!({})).await,
            RpcResponse::Success(_)
        ));
        assert_eq!(
            acknowledge_bootstrap(&mut disconnected, 3).await["taskWindowIds"],
            json!(["window-during-drain"]),
            "the draining socket cannot consume a new launch or replay a delivered one",
        );
        disconnected
            .close(None)
            .await
            .expect("close disconnected session");
        fixture.await.expect("daemon fixture");
        cancel.cancel();
        harness.finish().await;
    })
    .await
    .expect("capability negotiation deadline");
}

#[tokio::test]
async fn hello_advertises_the_device_link_capability_only_with_a_link_service() {
    let device_link = fluxdown_protocol::method::CAPABILITY_AGENT_DEVICE_LINK;
    let with_link = TestGateway::new("hello-with-link").await;
    assert!(
        with_link
            .service
            .hello
            .capabilities
            .iter()
            .any(|capability| capability == device_link)
    );
    with_link.finish().await;

    // 没有装配直连服务（精简宿主）：不宣告能力，客户端据此隐藏直连入口；RPC 也明确报不支持。
    let without_link = TestGateway::new_without_link("hello-without-link").await;
    let capabilities = &without_link.service.hello.capabilities;
    assert!(
        !capabilities
            .iter()
            .any(|capability| capability == device_link)
    );
    assert!(
        capabilities.iter().any(|capability| {
            capability == fluxdown_protocol::method::CAPABILITY_AGENT_GATEWAY
        })
    );
    let response = without_link
        .call(
            fluxdown_protocol::method::AGENT_LINK_PAIRING_CODE,
            serde_json::json!({}),
        )
        .await;
    let RpcResponse::Failure(failure) = response else {
        panic!("link RPC must fail without a link service: {response:?}");
    };
    assert_eq!(
        failure.error.data.map(|data| data.code),
        Some(ApplicationErrorCode::Unsupported)
    );
    without_link.finish().await;
}

#[tokio::test]
async fn gateway_status_distinguishes_the_configured_lan_flag_from_the_actual_binding() {
    // 只监听回环：持久化的 `lanEnabled` 已开（下次启动才生效），但本次运行并不可被局域网访问。
    let loopback = TestGateway::new("lan-active-loopback").await;
    let status = loopback
        .patch_gateway(serde_json::json!({ "lanEnabled": true }))
        .await;
    assert_eq!(status["lanEnabled"], true);
    assert_eq!(status["lanActive"], false);
    loopback.finish().await;

    // 实际监听非回环地址：`lanActive` 为真，且随网关事件 / 状态一起下发。
    let lan = TestGateway::new_bound("lan-active-lan", false, "0.0.0.0:0").await;
    let status = lan
        .patch_gateway(serde_json::json!({ "corsEnabled": false }))
        .await;
    assert_eq!(status["lanActive"], true);
    let published = lan
        .service
        .events
        .inspect(|snapshot| snapshot.gateway.clone());
    assert!(published.lan_active);
    lan.finish().await;
}

#[tokio::test]
async fn a_saturated_torrent_submission_lane_rejects_without_requesting_reconnect() {
    let harness = TestGateway::new("torrent-lane-full").await;
    let (responses, mut receiver) = tokio::sync::mpsc::channel(1);
    let session = super::SessionContext::local(true);
    let lanes = super::RequestLanes::spawn(&harness.service, responses, &session);
    let permits = lanes
        .daemon_slow
        .try_reserve_many(super::LANE_QUEUE)
        .expect("fill lane");
    let create = || {
        RpcRequest::new(
            RequestId::Integer(1),
            super::method::DAEMON_TASK_CREATE_FROM_TORRENT,
            Some(serde_json::json!({ "taskId": "completed-torrent" })),
        )
    };
    let Some(RpcResponse::Failure(rejection)) = lanes.submit(create()) else {
        panic!("saturated create must be rejected before dispatch");
    };
    let data = rejection.error.data.expect("application error");
    assert_eq!(data.code, ApplicationErrorCode::Unavailable);
    assert!(data.retryable);
    assert_eq!(
        data.reason,
        Some(fluxdown_protocol::ErrorReason::RpcRequestNotSubmitted)
    );
    drop(permits);

    assert!(lanes.submit(create()).is_none());
    let reply = tokio::time::timeout(Duration::from_secs(2), receiver.recv())
        .await
        .expect("same session should still process requests");
    assert!(reply.is_some());
    lanes.shutdown().await;
    harness.finish().await;
}

#[test]
fn full_request_lane_proves_capture_and_dispatch_were_not_submitted() {
    use fluxdown_protocol::{ErrorReason, method};

    let (sender, _receiver) = tokio::sync::mpsc::channel(1);
    let lanes = super::RequestLanes {
        diagnostics: Default::default(),
        cloud: sender.clone(),
        daemon: sender.clone(),
        daemon_slow: sender.clone(),
        local: sender.clone(),
        icon: sender.clone(),
        slow: sender.clone(),
        repair: sender,
        tasks: tokio::task::JoinSet::new(),
    };
    let request = |id, method| RpcRequest::new(RequestId::Integer(id), method, None);
    assert!(lanes.submit(request(1, method::SYSTEM_PING)).is_none());
    for (id, name) in [
        (2, method::AGENT_CAPTURE_SUBMIT),
        (3, method::AGENT_LINK_DISPATCH),
    ] {
        let Some(RpcResponse::Failure(reply)) = lanes.submit(request(id, name)) else {
            panic!("full lane must reject {name}");
        };
        assert_eq!(reply.id, Some(RequestId::Integer(id)));
        let error = reply.error.data.expect("application error");
        assert_eq!(error.reason, Some(ErrorReason::RpcRequestNotSubmitted));
        if name == method::AGENT_LINK_DISPATCH {
            assert!(!error.is_dispatch_delivery_uncertain());
        }
    }
}

#[test]
fn slow_network_methods_do_not_share_the_local_lane() {
    assert!(matches!(lane_for("agent.link.pairFinish"), Lane::Slow));
    assert!(matches!(
        lane_for(fluxdown_protocol::method::AGENT_LINK_CONTROL_CREDENTIAL),
        Lane::Slow
    ));
    assert!(matches!(lane_for("agent.diagnostics.run"), Lane::Slow));
    assert!(matches!(
        lane_for("agent.downloadDiagnostics.plan"),
        Lane::Slow
    ));
    assert!(matches!(
        lane_for("agent.downloadDiagnostics.run"),
        Lane::Slow
    ));
    assert!(matches!(
        lane_for("agent.downloadDiagnostics.cancel"),
        Lane::Local
    ));
    assert!(matches!(lane_for("system.ping"), Lane::Local));
    assert!(matches!(
        lane_for(fluxdown_protocol::method::AGENT_SOUND_PREVIEW),
        Lane::Slow
    ));
    assert!(matches!(lane_for("agent.remote.reconnect"), Lane::Local));
    // 助手的取消 / 确认要能越过在途的提问：并发通道，不与串行的 Local / Cloud 共道。
    for name in [
        fluxdown_protocol::method::AGENT_ASSISTANT_ASK,
        fluxdown_protocol::method::AGENT_ASSISTANT_CANCEL,
        fluxdown_protocol::method::AGENT_ASSISTANT_CONFIRM,
        fluxdown_protocol::method::AGENT_ASSISTANT_RENAME_SESSION,
        fluxdown_protocol::method::AGENT_ASSISTANT_EXPORT_SESSION,
        fluxdown_protocol::method::AGENT_ASSISTANT_ATTACHMENT,
    ] {
        assert!(matches!(lane_for(name), Lane::DaemonSlow), "{name}");
    }
    for name in [
        fluxdown_protocol::method::AGENT_PLUGIN_FAVORITE_LIST,
        fluxdown_protocol::method::AGENT_PLUGIN_FAVORITE_SET,
        fluxdown_protocol::method::AGENT_PRIVATE_PLUGIN_LIST,
        fluxdown_protocol::method::AGENT_CLOUD_THEME_LIST,
        fluxdown_protocol::method::AGENT_CLOUD_THEME_GET,
        fluxdown_protocol::method::AGENT_CLOUD_THEME_SHARE,
        fluxdown_protocol::method::AGENT_CLOUD_THEME_MINE,
    ] {
        assert!(matches!(lane_for(name), Lane::Cloud), "{name}");
    }
    // 分钟级的私有包安装不占用串行的 Cloud 通道。
    assert!(matches!(
        lane_for(fluxdown_protocol::method::AGENT_PRIVATE_PLUGIN_INSTALL),
        Lane::DaemonSlow
    ));
    // 取同步闸门的同步方法可能排在分钟级的集合对账之后:不占用串行的 Cloud 通道;只读 / 开关方法仍走 Cloud。
    for name in [
        fluxdown_protocol::method::AGENT_SYNC_NOW,
        fluxdown_protocol::method::AGENT_SYNC_SET_LOCAL_ONLY,
        fluxdown_protocol::method::AGENT_SYNC_ACCEPT_PENDING,
        fluxdown_protocol::method::AGENT_SYNC_DISMISS_PENDING,
        fluxdown_protocol::method::AGENT_SYNC_OVERWRITE_CLOUD,
        fluxdown_protocol::method::AGENT_SYNC_RESTORE_FROM_CLOUD,
        fluxdown_protocol::method::AGENT_SYNC_REVERT,
    ] {
        assert!(matches!(lane_for(name), Lane::DaemonSlow), "{name}");
    }
    for name in [
        fluxdown_protocol::method::AGENT_SYNC_GET,
        fluxdown_protocol::method::AGENT_SYNC_ENABLE,
        fluxdown_protocol::method::AGENT_SYNC_DISABLE,
        fluxdown_protocol::method::AGENT_SYNC_SCOPE,
        fluxdown_protocol::method::AGENT_SYNC_SET_COLLECTION_POLICY,
        fluxdown_protocol::method::AGENT_SYNC_PENDING,
        fluxdown_protocol::method::AGENT_SYNC_HISTORY,
    ] {
        assert!(matches!(lane_for(name), Lane::Cloud), "{name}");
    }
    // 关联开关阻塞到用户在系统确认框作答，不堵住打开文件等本机操作。
    for name in [
        fluxdown_protocol::method::AGENT_PLATFORM_SET_FILE_ASSOCIATION,
        fluxdown_protocol::method::AGENT_PLATFORM_SET_URL_PROTOCOL,
    ] {
        assert!(matches!(lane_for(name), Lane::Repair), "{name}");
    }
}

#[tokio::test]
async fn reconnect_lane_bypasses_an_inflight_cloud_request() {
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("listener");
    let address = listener.local_addr().expect("address");
    let app = axum::Router::new().route(
        "/api/v1/tasks/remote",
        axum::routing::get({
            let entered = entered.clone();
            let release = release.clone();
            move || {
                let entered = entered.clone();
                let release = release.clone();
                async move {
                    entered.notify_one();
                    release.notified().await;
                    axum::Json(serde_json::json!({"tasks":[]}))
                }
            }
        }),
    );
    let server = tokio::spawn(async move { axum::serve(listener, app).await });
    let harness = TestGateway::new("reconnect_lane").await;
    harness
        .service
        .cloud
        .set_endpoint(&format!("http://{address}"))
        .await
        .expect("endpoint");
    harness.state.lock().await.credentials = Some(crate::state::CloudCredentials {
        access_token: "access".to_owned(),
        refresh_token: "refresh".to_owned(),
        expires_at_unix: i64::MAX,
        session: None,
        issuer: String::new(),
    });
    let service = Arc::new(harness.service);
    let (responses, mut receiver) = tokio::sync::mpsc::channel(4);
    let lanes = super::RequestLanes::spawn(
        &service,
        responses,
        &super::SessionContext::local(!service.server_mode),
    );
    assert!(
        lanes
            .submit(RpcRequest::new(
                RequestId::Integer(1),
                "agent.remote.list",
                None,
            ))
            .is_none()
    );
    tokio::time::timeout(Duration::from_secs(2), entered.notified())
        .await
        .expect("cloud request blocked");
    assert!(
        lanes
            .submit(RpcRequest::new(
                RequestId::Integer(2),
                "agent.remote.reconnect",
                None,
            ))
            .is_none()
    );
    let response = tokio::time::timeout(Duration::from_secs(1), receiver.recv())
        .await
        .expect("reconnect is not queued behind cloud")
        .expect("response");
    let RpcResponse::Success(response) = response else {
        panic!("reconnect failed")
    };
    assert_eq!(response.id, RequestId::Integer(2));
    assert_eq!(response.result, serde_json::json!({"accepted":true}));
    release.notify_one();
    tokio::time::timeout(Duration::from_secs(2), receiver.recv())
        .await
        .expect("cloud unblocked")
        .expect("cloud response");
    drop(lanes);
    drop(service);
    server.abort();
    assert!(
        server
            .await
            .expect_err("stopped mock server")
            .is_cancelled()
    );
    drop(harness.state);
    drop(harness.store);
    tokio::fs::remove_dir_all(harness.dir)
        .await
        .expect("cleanup");
}

#[test]
fn slow_daemon_methods_leave_the_ordered_daemon_lane() {
    assert!(matches!(
        lane_for(fluxdown_protocol::method::DAEMON_RSS_ITEM_ACTION),
        Lane::DaemonSlow
    ));
    for name in fluxdown_protocol::method::SLOW_DAEMON_METHODS {
        assert!(matches!(lane_for(name), Lane::DaemonSlow), "{name}");
    }
    for name in [
        fluxdown_protocol::method::DAEMON_TASK_PAUSE,
        fluxdown_protocol::method::DAEMON_TASK_RESUME,
        fluxdown_protocol::method::DAEMON_TASK_CREATE,
        fluxdown_protocol::method::DAEMON_TASK_CREATE_MANY,
        fluxdown_protocol::method::DAEMON_CONFIG_PATCH,
    ] {
        assert!(matches!(lane_for(name), Lane::Daemon), "{name}");
    }
}

#[tokio::test]
async fn server_mode_disables_platform_methods_and_guards_the_access_key() {
    let harness = TestGateway::new_mode("server_mode", true).await;

    for method_name in [
        fluxdown_protocol::method::AGENT_PLATFORM_OPEN_TASK,
        fluxdown_protocol::method::AGENT_PLATFORM_INTEGRATION_GET,
        fluxdown_protocol::method::AGENT_PLATFORM_SET_AUTOSTART,
        fluxdown_protocol::method::AGENT_SOUND_PREVIEW,
        fluxdown_protocol::method::AGENT_PLATFORM_BROWSER_EXTENSION_STATUS,
        fluxdown_protocol::method::AGENT_PLATFORM_INSTALL_BROWSER_EXTENSION,
    ] {
        let response = harness.call(method_name, serde_json::json!({})).await;
        let RpcResponse::Failure(failure) = response else {
            panic!("{method_name} must be rejected in server mode");
        };
        assert_eq!(
            failure.error.data.map(|data| data.code),
            Some(ApplicationErrorCode::Unsupported),
            "{method_name}"
        );
    }

    // 清空 / 不合规的密钥会重新打开匿名 setup 或让 Web 登录页拒绝自己：一律拒绝。
    for token in ["", "short", "letters-only-key"] {
        let response = harness
            .call(
                fluxdown_protocol::method::AGENT_GATEWAY_PATCH,
                serde_json::json!({ "userToken": token }),
            )
            .await;
        assert!(
            matches!(response, RpcResponse::Failure(_)),
            "{token:?} must be rejected"
        );
    }
    assert_eq!(harness.user_token().await, "");

    let accepted = harness
        .patch_gateway(serde_json::json!({ "userToken": "flux2026abc" }))
        .await;
    assert_eq!(accepted["userTokenConfigured"], true);
    assert_eq!(harness.user_token().await, "flux2026abc");
    harness.finish().await;
}

#[tokio::test]
async fn server_mode_lanes_gate_task_file_actions_by_connection_origin() {
    let harness = TestGateway::new_mode("server_mode_local_platform", true).await;
    let method = |name: &str, id: i64| RpcRequest::new(RequestId::Integer(id), name, None);

    for local in [true, false] {
        let (responses, mut receiver) = tokio::sync::mpsc::channel(8);
        let lanes = super::RequestLanes::spawn(
            &harness.service,
            responses,
            &super::SessionContext::local(local),
        );
        let requests = [
            fluxdown_protocol::method::AGENT_PLATFORM_OPEN_TASK,
            fluxdown_protocol::method::AGENT_PLATFORM_REVEAL_TASK,
            fluxdown_protocol::method::AGENT_PLATFORM_COPY_TASK_FILES,
            fluxdown_protocol::method::AGENT_PLATFORM_OPEN_PATH,
            fluxdown_protocol::method::AGENT_PLATFORM_INTEGRATION_GET,
            fluxdown_protocol::method::AGENT_PLATFORM_SET_AUTOSTART,
        ];
        for (id, name) in (1..).zip(requests) {
            assert!(lanes.submit(method(name, id)).is_none(), "{name}");
        }
        let mut codes = std::collections::HashMap::new();
        for _ in requests {
            let response = tokio::time::timeout(Duration::from_secs(2), receiver.recv())
                .await
                .expect("platform response")
                .expect("lane open");
            let RpcResponse::Failure(failure) = response else {
                panic!("platform call without params must fail: {response:?}");
            };
            codes.insert(
                failure.id.expect("response id"),
                failure.error.data.map(|data| data.code),
            );
        }
        // 本机来源：打开 / 定位 / 复制任务产物进入参数校验（缺 taskId / taskIds）；远程来源一律 Unsupported。
        let task_files = if local {
            ApplicationErrorCode::InvalidArgument
        } else {
            ApplicationErrorCode::Unsupported
        };
        for (id, name) in (1..).zip(requests) {
            let expected = if id <= 3 {
                task_files
            } else {
                ApplicationErrorCode::Unsupported
            };
            assert_eq!(
                codes.get(&RequestId::Integer(id)).copied().flatten(),
                Some(expected),
                "{name} local={local}"
            );
        }
        lanes.shutdown().await;
    }
    let remote_hello = harness.service.session_hello(false, false);
    for capability in [
        fluxdown_protocol::method::CAPABILITY_AGENT_OPEN_TASK_FILES,
        fluxdown_protocol::method::CAPABILITY_AGENT_COPY_TASK_FILES,
    ] {
        assert!(
            !remote_hello
                .capabilities
                .iter()
                .any(|item| item == capability),
            "remote connections must not advertise {capability}"
        );
    }
    harness.finish().await;
}

#[tokio::test]
async fn disconnected_daemon_edit_reports_not_dispatched_over_gateway_socket() {
    let harness = TestGateway::new("disconnected_daemon_edit").await;
    let mut socket = connect_rpc(harness.address().await, "test-official-bearer")
        .await
        .expect("official socket");
    let _capabilities = rpc_hello(&mut socket, 1).await;
    let response = socket_request(
        &mut socket,
        2,
        fluxdown_protocol::method::DAEMON_TASK_EDIT,
        serde_json::json!({
            "taskId": "completed",
            "expectedRevision": "revision",
            "saveDir": "/destination",
        }),
    )
    .await;
    let RpcResponse::Failure(failure) = response else {
        panic!("disconnected daemon must reject edit: {response:?}");
    };
    assert_eq!(
        failure.error.data,
        Some(fluxdown_protocol::RpcErrorData::not_dispatched())
    );
    socket.close(None).await.expect("close socket");
    harness.finish().await;
}

/// 协议版本不同的手机应用只握手、不取快照，靠推送显示主机的更新进度（`native/mobile` 的
/// `HostUpdateLink`）。若改成取快照后才下发事件，旧主机就无法从手机更新。
#[tokio::test]
async fn update_status_reaches_a_client_that_never_takes_a_snapshot() {
    use fluxdown_protocol::{AgentEvent, ServiceEvent, UpdatePhase, UpdateStatusDto};

    let harness = TestGateway::new_server_mode("update_only_client", true, false).await;
    let mut socket = connect_rpc(harness.address().await, "test-official-bearer")
        .await
        .expect("official socket");
    rpc_hello(&mut socket, 1).await;
    let expected = UpdateStatusDto {
        phase: UpdatePhase::Downloading,
        downloaded_bytes: 7,
        ..UpdateStatusDto::default()
    };
    harness
        .service
        .events
        .publish(AgentEvent::UpdateChanged(expected.clone()));

    let received = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let Some(Ok(tokio_tungstenite::tungstenite::Message::Text(text))) = socket.next().await
            else {
                panic!("the gateway closed an update-only client");
            };
            let notification: fluxdown_protocol::RpcNotification =
                serde_json::from_str(&text).expect("event notification");
            let frame: fluxdown_protocol::EventFrame =
                serde_json::from_value(notification.params.expect("event parameters"))
                    .expect("event frame");
            if let ServiceEvent::Agent(AgentEvent::UpdateChanged(status)) = frame.event {
                return status;
            }
        }
    })
    .await
    .expect("the update status must be pushed");
    assert_eq!(received, expected);
    harness.finish().await;
}

#[tokio::test]
async fn desktop_hello_advertises_task_file_actions_per_connection() {
    let harness = TestGateway::new("desktop_task_files_hello").await;
    let mut request = format!("ws://{}/rpc", harness.address().await)
        .into_client_request()
        .expect("RPC URL");
    request.headers_mut().insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer test-official-bearer"),
    );
    let (mut socket, _) = tokio_tungstenite::connect_async(request)
        .await
        .expect("official socket");
    let hello = socket_request(
        &mut socket,
        1,
        fluxdown_protocol::method::SYSTEM_HELLO,
        serde_json::json!({
            "clientName": "task-files", "clientVersion": fluxdown_protocol::APP_VERSION,
            "minProtocolVersion": fluxdown_protocol::MIN_PROTOCOL_VERSION,
            "maxProtocolVersion": fluxdown_protocol::PROTOCOL_VERSION,
            "requestedRole": "agent", "capabilities": []
        }),
    )
    .await;
    let RpcResponse::Success(hello) = hello else {
        panic!("hello failed: {hello:?}");
    };
    let advertises = |name: &str| {
        hello.result["capabilities"]
            .as_array()
            .expect("capabilities")
            .iter()
            .any(|capability| capability == name)
    };
    assert!(advertises(
        fluxdown_protocol::method::CAPABILITY_AGENT_SYSTEM_OPEN_BATCH
    ));
    assert_eq!(
        advertises(fluxdown_protocol::method::CAPABILITY_AGENT_OPEN_TASK_FILES),
        crate::platform::LAUNCHES_PATHS
    );
    assert_eq!(
        advertises(fluxdown_protocol::method::CAPABILITY_AGENT_COPY_TASK_FILES),
        crate::platform::copies_files_to_clipboard()
    );
    assert!(
        !harness
            .service
            .hello
            .capabilities
            .iter()
            .any(|capability| capability
                == fluxdown_protocol::method::CAPABILITY_AGENT_OPEN_TASK_FILES),
        "the shared service hello stays connection-independent"
    );
    socket.close(None).await.expect("close socket");
    harness.finish().await;
}

#[tokio::test]
async fn server_mode_hello_advertises_task_file_actions_by_request_host() {
    let harness = TestGateway::new_mode("server_task_files_host", true).await;
    let addr = harness.address().await;

    for (host_hdr, expect_local) in [("example.com", false), ("localhost", true)] {
        let mut request = format!("ws://{addr}/rpc")
            .into_client_request()
            .expect("RPC URL");
        request.headers_mut().insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer test-official-bearer"),
        );
        request
            .headers_mut()
            .insert(header::HOST, HeaderValue::from_static(host_hdr));
        let (mut socket, _) = tokio_tungstenite::connect_async(request)
            .await
            .expect("socket connect");
        let hello = socket_request(
            &mut socket,
            1,
            fluxdown_protocol::method::SYSTEM_HELLO,
            serde_json::json!({
                "clientName": "server-host-test",
                "clientVersion": fluxdown_protocol::APP_VERSION,
                "minProtocolVersion": fluxdown_protocol::MIN_PROTOCOL_VERSION,
                "maxProtocolVersion": fluxdown_protocol::PROTOCOL_VERSION,
                "requestedRole": "agent",
                "capabilities": []
            }),
        )
        .await;
        let RpcResponse::Success(hello) = hello else {
            panic!("hello failed for {host_hdr}: {hello:?}");
        };
        let advertised = hello.result["capabilities"]
            .as_array()
            .expect("capabilities array")
            .iter()
            .any(|capability| {
                capability == fluxdown_protocol::method::CAPABILITY_AGENT_OPEN_TASK_FILES
            });
        // 在 LAUNCHES_PATHS 为 false 的平台（如移动端/无桌面 runner），系统不支持打开外部路径，
        // 故能力恒不下发；仅当支持路径打开且属于本机 Host 时才宣告。
        let expected = expect_local && crate::platform::LAUNCHES_PATHS;
        assert_eq!(
            advertised, expected,
            "host {host_hdr} must have open task capability={expected}"
        );
        socket.close(None).await.expect("close socket");
    }

    harness.finish().await;
}

#[tokio::test]
async fn server_mode_hello_advertises_task_file_actions_when_flag_enabled() {
    let harness = TestGateway::new_server_mode("server_task_files_flag", true, true).await;
    let addr = harness.address().await;

    let mut request = format!("ws://{addr}/rpc")
        .into_client_request()
        .expect("RPC URL");
    request.headers_mut().insert(
        header::AUTHORIZATION,
        HeaderValue::from_static("Bearer test-official-bearer"),
    );
    request
        .headers_mut()
        .insert(header::HOST, HeaderValue::from_static("example.com"));
    let (mut socket, _) = tokio_tungstenite::connect_async(request)
        .await
        .expect("socket connect");
    let hello = socket_request(
        &mut socket,
        1,
        fluxdown_protocol::method::SYSTEM_HELLO,
        serde_json::json!({
            "clientName": "server-flag-test",
            "clientVersion": fluxdown_protocol::APP_VERSION,
            "minProtocolVersion": fluxdown_protocol::MIN_PROTOCOL_VERSION,
            "maxProtocolVersion": fluxdown_protocol::PROTOCOL_VERSION,
            "requestedRole": "agent",
            "capabilities": []
        }),
    )
    .await;
    let RpcResponse::Success(hello) = hello else {
        panic!("hello failed: {hello:?}");
    };
    let advertised = hello.result["capabilities"]
        .as_array()
        .expect("capabilities array")
        .iter()
        .any(|capability| {
            capability == fluxdown_protocol::method::CAPABILITY_AGENT_OPEN_TASK_FILES
        });
    // 当显式开启 allow_local_platform 时，即使 Host 是公网域名，只要平台支持 LAUNCHES_PATHS，
    // 也会宣告 CAPABILITY_AGENT_OPEN_TASK_FILES。
    let expected = crate::platform::LAUNCHES_PATHS;
    assert_eq!(
        advertised, expected,
        "when allow_local_platform is enabled, public host must have open task capability={expected}"
    );
    socket.close(None).await.expect("close socket");
    harness.finish().await;
}

// ── 局域网配对即授权：设备控制凭据端到端 ────────────────────────────────

/// 手机：独立状态目录与身份、只出站的互联服务（与嵌入式移动宿主的装配一致）。
struct Phone {
    link: Arc<crate::link::LinkService>,
    state: Arc<tokio::sync::Mutex<crate::state::AgentState>>,
    store: Arc<crate::state::StateStore>,
    dir: std::path::PathBuf,
}

impl Drop for Phone {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.dir) {
            tracing::warn!(path = %self.dir.display(), %error, "phone test cleanup failed");
        }
    }
}

impl Phone {
    async fn start(label: &str) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "fluxdown_agent_phone_{label}_{}_{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let store = Arc::new(
            crate::state::StateStore::open(dir.clone())
                .await
                .expect("open phone store"),
        );
        let state = Arc::new(tokio::sync::Mutex::new(crate::state::AgentState {
            device_name: label.to_owned(),
            ..crate::state::AgentState::default()
        }));
        let events = crate::event_hub::AgentEventHub::new(AgentSnapshot::default());
        let daemon = Arc::new(crate::daemon_client::DaemonClient::disconnected());
        let link = crate::link::LinkService::new(crate::link::LinkServiceParts {
            events,
            state: state.clone(),
            store: store.clone(),
            tasks: Arc::new(crate::link::DaemonTaskCreator::new(daemon)),
            bound: "127.0.0.1:0".parse().expect("phone bound address"),
            server_mode: false,
            network: crate::link::LinkNetworkOptions {
                mdns: false,
                advertise: Vec::new(),
            },
        });
        link.start().await.expect("start phone link");
        Self {
            link,
            state,
            store,
            dir,
        }
    }

    fn fingerprint(&self) -> String {
        self.link
            .api_ping_info()
            .expect("phone link ready")
            .fingerprint
    }

    /// 手机名册里主机的链路密钥（手工拼凭据用）。
    async fn link_secret_of(&self, host_fp: &str) -> Vec<u8> {
        use fluxdown_link::LinkStorage;
        crate::link::AgentLinkStorage::new(self.state.clone(), self.store.clone())
            .get(host_fp)
            .await
            .expect("read phone roster")
            .expect("host in the phone roster")
            .link_secret
    }
}

async fn start_host_link(host: &TestGateway) -> Arc<crate::link::LinkService> {
    let link = host.service.link.clone().expect("host link attached");
    link.start().await.expect("start host link");
    link
}

fn fingerprint_of(link: &crate::link::LinkService) -> String {
    link.api_ping_info().expect("link ready").fingerprint
}

async fn wait_until<T>(what: &str, mut probe: impl FnMut() -> Option<T>) -> T {
    for _ in 0..250 {
        if let Some(value) = probe() {
            return value;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    panic!("timed out waiting for {what}");
}

/// 配对两端谁先确认。
#[derive(Clone, Copy, PartialEq, Eq)]
enum ConfirmOrder {
    HostFirst,
    PhoneFirst,
}

/// 主机展示配对码 → 手机 `pairBegin` → 主机批准 → 手机 `pairFinish`。
async fn pair_phone(
    host: &TestGateway,
    host_link: &Arc<crate::link::LinkService>,
    phone: &Phone,
    request_control: bool,
) {
    pair_phone_in_order(
        host,
        host_link,
        phone,
        request_control,
        ConfirmOrder::HostFirst,
    )
    .await;
}

async fn pair_phone_in_order(
    host: &TestGateway,
    host_link: &Arc<crate::link::LinkService>,
    phone: &Phone,
    request_control: bool,
    order: ConfirmOrder,
) {
    let code = host_link.pairing_code().await.expect("pairing code");
    let address = host.address().await.to_string();
    let begin = phone
        .link
        .pair_begin(&address, &code.code, request_control)
        .await
        .expect("pairBegin");
    let request = wait_until("incoming pairing request", || {
        host.service
            .events
            .inspect(|snapshot| snapshot.link_pairing_requests.first().cloned())
    })
    .await;
    assert_eq!(request.requests_control, request_control);
    if order == ConfirmOrder::HostFirst {
        host_link
            .approve(&request.session_id, true)
            .expect("host approves");
    }
    let finisher = {
        let link = phone.link.clone();
        let token = begin.token.clone();
        tokio::spawn(async move { link.pair_finish(&token, true).await })
    };
    if order == ConfirmOrder::PhoneFirst {
        // 手机的确认请求已经在主机上等待决定：此时任何一端都不得出现已配对记录。
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert!(!finisher.is_finished(), "pairFinish must wait for the host");
        assert!(
            host.service
                .events
                .inspect(|snapshot| snapshot.linked_devices.is_empty())
        );
        host_link
            .approve(&request.session_id, true)
            .expect("host approves");
    }
    finisher
        .await
        .expect("pairFinish task")
        .expect("pairFinish")
        .expect("paired");
    let phone_fp = phone.fingerprint();
    wait_until("host roster entry", || {
        host.service.events.inspect(|snapshot| {
            snapshot
                .linked_devices
                .iter()
                .any(|device| device.fingerprint == phone_fp)
                .then_some(())
        })
    })
    .await;
}

async fn connect_rpc(
    address: std::net::SocketAddr,
    bearer: &str,
) -> Result<TestSocket, tokio_tungstenite::tungstenite::Error> {
    let mut request = format!("ws://{address}/rpc")
        .into_client_request()
        .expect("RPC URL");
    request.headers_mut().insert(
        header::AUTHORIZATION,
        HeaderValue::from_str(&format!("Bearer {bearer}")).expect("bearer header"),
    );
    tokio_tungstenite::connect_async(request)
        .await
        .map(|(socket, _)| socket)
}

fn rejected_with(error: &tokio_tungstenite::tungstenite::Error, status: u16) -> bool {
    matches!(
        error,
        tokio_tungstenite::tungstenite::Error::Http(response)
            if response.status().as_u16() == status
    )
}

/// `system.hello` 并返回应答里的能力表。
async fn rpc_hello(socket: &mut TestSocket, id: i64) -> Vec<String> {
    let response = socket_request(
        socket,
        id,
        fluxdown_protocol::method::SYSTEM_HELLO,
        serde_json::json!({
            "clientName": "device-credential-test",
            "clientVersion": fluxdown_protocol::APP_VERSION,
            "minProtocolVersion": fluxdown_protocol::MIN_PROTOCOL_VERSION,
            "maxProtocolVersion": fluxdown_protocol::PROTOCOL_VERSION,
            "requestedRole": "agent",
            "capabilities": []
        }),
    )
    .await;
    let RpcResponse::Success(hello) = response else {
        panic!("hello failed: {response:?}");
    };
    hello.result["capabilities"]
        .as_array()
        .expect("capabilities array")
        .iter()
        .filter_map(|capability| capability.as_str().map(str::to_owned))
        .collect()
}

async fn assert_rpc_alive(socket: &mut TestSocket, id: i64) {
    let response = socket_request(
        socket,
        id,
        fluxdown_protocol::method::SYSTEM_PING,
        serde_json::json!({}),
    )
    .await;
    assert!(matches!(response, RpcResponse::Success(_)), "{response:?}");
}

/// 服务端以「凭据已撤销」关闭连接：关闭码 1008、原因 `credential-revoked`。
async fn expect_revoked_close(socket: &mut TestSocket) {
    let closed = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match socket.next().await {
                Some(Ok(tokio_tungstenite::tungstenite::Message::Close(frame))) => {
                    return frame;
                }
                Some(Ok(_)) => {}
                Some(Err(_)) | None => return None,
            }
        }
    })
    .await
    .expect("the session must be closed after the revocation");
    let frame = closed.expect("a close frame with the revocation reason");
    assert_eq!(u16::from(frame.code), 1008);
    assert_eq!(&*frame.reason, "credential-revoked");
}

async fn web_status(address: std::net::SocketAddr, bearer: Option<&str>) -> u16 {
    let client = reqwest::Client::builder()
        .no_proxy()
        .build()
        .expect("HTTP client");
    let mut request = client.get(format!("http://{address}/api/web/logs/export"));
    if let Some(bearer) = bearer {
        request = request.bearer_auth(bearer);
    }
    request
        .send()
        .await
        .expect("web route response")
        .status()
        .as_u16()
}

/// 手机先确认、主机稍后才允许时，手机同样得到可用的控制凭据，且只有一条记录。
#[tokio::test]
async fn pairing_confirmed_on_the_phone_first_still_grants_control() {
    let host = TestGateway::new_server_mode("pair_phone_first", true, false).await;
    let host_link = start_host_link(&host).await;
    let phone = Phone::start("phone").await;
    let address = host.address().await;

    pair_phone_in_order(&host, &host_link, &phone, true, ConfirmOrder::PhoneFirst).await;
    let credential = phone
        .link
        .control_credential(&fingerprint_of(&host_link), None)
        .await
        .expect("controlCredential")
        .token;
    let mut device = connect_rpc(address, &credential)
        .await
        .expect("the device credential opens /rpc");
    rpc_hello(&mut device, 1).await;
    assert_eq!(
        host.service
            .events
            .inspect(|snapshot| snapshot.linked_devices.len()),
        1
    );

    host.finish().await;
}

#[tokio::test]
async fn lan_pairing_grants_a_device_session_that_ends_when_the_host_unpairs() {
    let host = TestGateway::new_server_mode("pair_control_e2e", true, false).await;
    let host_link = start_host_link(&host).await;
    host.patch_gateway(serde_json::json!({ "userToken": "flux2026abc" }))
        .await;
    let phone = Phone::start("phone").await;
    let address = host.address().await;

    pair_phone(&host, &host_link, &phone, true).await;
    let credential = phone
        .link
        .control_credential(&fingerprint_of(&host_link), None)
        .await
        .expect("controlCredential")
        .token;

    // 设备凭据建 /rpc 会话并拿到快照；设备会话不是本机来源，不下发打开文件的能力。
    let mut device = connect_rpc(address, &credential)
        .await
        .expect("the device credential opens /rpc");
    let capabilities = rpc_hello(&mut device, 1).await;
    assert!(!capabilities.iter().any(
        |capability| capability == fluxdown_protocol::method::CAPABILITY_AGENT_OPEN_TASK_FILES
    ));
    let snapshot = socket_request(
        &mut device,
        2,
        fluxdown_protocol::method::SYSTEM_SNAPSHOT,
        serde_json::json!({}),
    )
    .await;
    assert!(matches!(snapshot, RpcResponse::Success(_)), "{snapshot:?}");
    // 同一凭据也能用于 `/api/web/*` 文件面（与 /rpc 同一校验）；没有凭据仍是 401。
    assert_ne!(web_status(address, Some(&credential)).await, 401);
    assert_eq!(web_status(address, None).await, 401);
    // 对照：访问密钥会话不受名册变化影响。
    let mut keyed = connect_rpc(address, "flux2026abc")
        .await
        .expect("the access key opens /rpc");
    rpc_hello(&mut keyed, 1).await;

    // 主机侧解除配对：已建立的设备会话被断开，重连与文件面都是 401。
    host_link
        .remove(&phone.fingerprint())
        .await
        .expect("unpair on the host");
    expect_revoked_close(&mut device).await;
    let error = connect_rpc(address, &credential)
        .await
        .expect_err("a revoked device must not reconnect");
    assert!(rejected_with(&error, 401), "{error:?}");
    assert_eq!(web_status(address, Some(&credential)).await, 401);
    assert_rpc_alive(&mut keyed, 2).await;

    host.finish().await;
}

#[tokio::test]
async fn repairing_without_control_cuts_the_old_device_session() {
    let host = TestGateway::new_server_mode("pair_control_repair", true, false).await;
    let host_link = start_host_link(&host).await;
    let phone = Phone::start("phone").await;
    let address = host.address().await;

    pair_phone(&host, &host_link, &phone, true).await;
    let credential = phone
        .link
        .control_credential(&fingerprint_of(&host_link), None)
        .await
        .expect("controlCredential")
        .token;
    let mut device = connect_rpc(address, &credential)
        .await
        .expect("device session");
    rpc_hello(&mut device, 1).await;

    // 同一手机重新配对且这次没有请求控制：授权随新记录消失（link_secret 也变了）。
    pair_phone(&host, &host_link, &phone, false).await;
    expect_revoked_close(&mut device).await;
    let error = connect_rpc(address, &credential)
        .await
        .expect_err("the old credential is dead");
    assert!(rejected_with(&error, 401), "{error:?}");
    assert!(matches!(
        phone
            .link
            .control_credential(&fingerprint_of(&host_link), None)
            .await,
        Err(crate::link::LinkOpError::Link(
            fluxdown_link::LinkError::NotPaired
        ))
    ));

    host.finish().await;
}

#[tokio::test]
async fn plain_pairing_yields_no_usable_rpc_credential() {
    let host = TestGateway::new_server_mode("pair_plain", true, false).await;
    let host_link = start_host_link(&host).await;
    let phone = Phone::start("phone").await;
    let address = host.address().await;
    let host_fp = fingerprint_of(&host_link);

    pair_phone(&host, &host_link, &phone, false).await;
    // 手机没有可签发的凭据；就算它用共享的链路密钥手工拼一个，主机也不认（未授权控制）。
    assert!(matches!(
        phone.link.control_credential(&host_fp, None).await,
        Err(crate::link::LinkOpError::Link(
            fluxdown_link::LinkError::NotPaired
        ))
    ));
    let hand_made = fluxdown_link::crypto::control_credential(
        &phone.link_secret_of(&host_fp).await,
        &phone.fingerprint(),
        &host_fp,
    )
    .expect("hand-made credential");
    let error = connect_rpc(address, &hand_made)
        .await
        .expect_err("an ungranted device must be rejected");
    assert!(rejected_with(&error, 401), "{error:?}");
    assert_eq!(web_status(address, Some(&hand_made)).await, 401);
    // 格式错误 / 凭空编造的凭据同样是 401。
    for forged in ["fdl1.nope.nope", "not-a-credential"] {
        let error = connect_rpc(address, forged).await.expect_err("forged");
        assert!(rejected_with(&error, 401), "{forged}: {error:?}");
    }

    host.finish().await;
}

/// 网关先于互联服务开始监听（要等 daemon 就绪）。这段时间里设备凭据无从判断，答 503 让手机继续重连；
/// 答 401 会被当成控制权限已撤销，要求重新配对。
#[tokio::test]
async fn device_credentials_are_not_refused_before_the_link_service_starts() {
    for server_mode in [false, true] {
        let host = TestGateway::new_mode("device_early", server_mode).await;
        let address = host.address().await;
        let credential = format!("fdl1.{}.{}", "a".repeat(64), "A".repeat(43));
        let status =
            |attempt: Result<TestSocket, tokio_tungstenite::tungstenite::Error>| match attempt {
                Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
                    Some(response.status().as_u16())
                }
                _ => None,
            };

        assert_eq!(
            status(connect_rpc(address, &credential).await),
            Some(503),
            "server_mode={server_mode}"
        );
        // 不是设备凭据的照常拒绝并计入节流，不给猜访问密钥留空子。
        assert_eq!(
            status(connect_rpc(address, "wrong-key").await),
            Some(401),
            "server_mode={server_mode}"
        );

        start_host_link(&host).await;
        assert_eq!(
            status(connect_rpc(address, &credential).await),
            Some(401),
            "server_mode={server_mode}"
        );
        host.finish().await;
    }
}

#[tokio::test]
async fn desktop_host_accepts_device_credentials_but_denies_platform_methods() {
    let host = TestGateway::new("pair_control_desktop").await;
    let host_link = start_host_link(&host).await;
    let phone = Phone::start("phone").await;
    let address = host.address().await;

    pair_phone(&host, &host_link, &phone, true).await;
    let credential = phone
        .link
        .control_credential(&fingerprint_of(&host_link), None)
        .await
        .expect("controlCredential")
        .token;

    let mut device = connect_rpc(address, &credential)
        .await
        .expect("desktop mode accepts the device credential");
    let capabilities = rpc_hello(&mut device, 1).await;
    assert!(!capabilities.iter().any(
        |capability| capability == fluxdown_protocol::method::CAPABILITY_AGENT_OPEN_TASK_FILES
    ));
    let denied = socket_request(
        &mut device,
        2,
        fluxdown_protocol::method::AGENT_PLATFORM_OPEN_TASK,
        serde_json::json!({}),
    )
    .await;
    let RpcResponse::Failure(denied) = denied else {
        panic!("platform methods must be denied for device sessions");
    };
    assert_eq!(
        denied.error.data.map(|data| data.code),
        Some(ApplicationErrorCode::Unsupported)
    );
    // 本机 `agent.token` 会话照常进入参数校验。
    let mut local = connect_rpc(address, "test-official-bearer")
        .await
        .expect("agent token session");
    rpc_hello(&mut local, 1).await;
    let accepted = socket_request(
        &mut local,
        2,
        fluxdown_protocol::method::AGENT_PLATFORM_OPEN_TASK,
        serde_json::json!({}),
    )
    .await;
    let RpcResponse::Failure(accepted) = accepted else {
        panic!("an empty openTask call must fail validation");
    };
    assert_eq!(
        accepted.error.data.map(|data| data.code),
        Some(ApplicationErrorCode::InvalidArgument)
    );

    // 解除配对：设备会话断开且不能重连；`agent.token` 会话不受影响。
    host_link
        .remove(&phone.fingerprint())
        .await
        .expect("unpair on the host");
    expect_revoked_close(&mut device).await;
    let error = connect_rpc(address, &credential)
        .await
        .expect_err("revoked");
    assert!(rejected_with(&error, 401), "{error:?}");
    assert_rpc_alive(&mut local, 3).await;

    host.finish().await;
}

#[tokio::test]
async fn desktop_host_accepts_the_access_key_as_a_remote_session() {
    let host = TestGateway::new("access_key_desktop").await;
    host.patch_gateway(serde_json::json!({ "userToken": "flux2026abc" }))
        .await;
    let address = host.address().await;

    // 原生移动端「访问密钥」模式：Bearer 携带访问密钥连开启局域网访问的桌面主机。
    let mut keyed = connect_rpc(address, "flux2026abc")
        .await
        .expect("desktop mode accepts the access key");
    let capabilities = rpc_hello(&mut keyed, 1).await;
    assert!(!capabilities.iter().any(
        |capability| capability == fluxdown_protocol::method::CAPABILITY_AGENT_OPEN_TASK_FILES
    ));
    let denied = socket_request(
        &mut keyed,
        2,
        fluxdown_protocol::method::AGENT_PLATFORM_OPEN_TASK,
        serde_json::json!({}),
    )
    .await;
    let RpcResponse::Failure(denied) = denied else {
        panic!("platform methods must be denied for access-key sessions");
    };
    assert_eq!(
        denied.error.data.map(|data| data.code),
        Some(ApplicationErrorCode::Unsupported)
    );
    for wrong in ["flux2026abd", ""] {
        let error = connect_rpc(address, wrong).await.expect_err("wrong key");
        assert!(rejected_with(&error, 401), "{wrong:?}: {error:?}");
    }

    // 改密钥：旧密钥会话断开、旧密钥不能重连，新密钥可连。
    host.patch_gateway(serde_json::json!({ "userToken": "rotated2026key" }))
        .await;
    expect_revoked_close(&mut keyed).await;
    let error = connect_rpc(address, "flux2026abc")
        .await
        .expect_err("old key");
    assert!(rejected_with(&error, 401), "{error:?}");
    let mut rotated = connect_rpc(address, "rotated2026key")
        .await
        .expect("new key");
    rpc_hello(&mut rotated, 1).await;

    host.finish().await;
}

#[tokio::test]
async fn desktop_rpc_locks_a_remote_source_after_repeated_failures() {
    use axum::http::StatusCode;

    let host = TestGateway::new("access_key_desktop_throttle").await;
    host.patch_gateway(serde_json::json!({ "userToken": "flux2026abc" }))
        .await;
    let throttle = crate::server_mode::AuthThrottle::default();
    let bearer = |value: &str| {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {value}")).expect("bearer header"),
        );
        headers
    };
    let authorize = |peer: &str, value: &str| {
        let peer: std::net::IpAddr = peer.parse().expect("peer address");
        let headers = bearer(value);
        let service = host.service.clone();
        let throttle = &throttle;
        async move {
            super::authorize_desktop_rpc(&service, throttle, "test-official-bearer", peer, &headers)
                .await
        }
    };
    for _ in 0..crate::server_mode::THROTTLE_MAX_FAILURES {
        assert_eq!(
            authorize("203.0.113.9", "guess2026key").await,
            Err(StatusCode::UNAUTHORIZED)
        );
    }
    // 锁定期内连正确的访问密钥也不受理；其它来源与本机回环不受影响。
    assert_eq!(
        authorize("203.0.113.9", "flux2026abc").await,
        Err(StatusCode::TOO_MANY_REQUESTS)
    );
    assert_eq!(
        authorize("203.0.113.10", "flux2026abc").await,
        Ok(super::RpcCredential::AccessKey("flux2026abc".to_owned()))
    );
    assert_eq!(
        authorize("127.0.0.1", "test-official-bearer").await,
        Ok(super::RpcCredential::Agent)
    );

    host.finish().await;
}

#[tokio::test]
async fn changing_the_access_key_disconnects_old_key_sessions_except_the_changer() {
    let host = TestGateway::new_server_mode("access_key_revocation", true, false).await;
    host.patch_gateway(serde_json::json!({ "userToken": "flux2026abc" }))
        .await;
    let address = host.address().await;

    let mut other = connect_rpc(address, "flux2026abc")
        .await
        .expect("other tab");
    rpc_hello(&mut other, 1).await;
    let mut changer = connect_rpc(address, "flux2026abc")
        .await
        .expect("changer tab");
    rpc_hello(&mut changer, 1).await;
    let mut service = connect_rpc(address, "test-official-bearer")
        .await
        .expect("agent token session");
    rpc_hello(&mut service, 1).await;

    // 改密钥：用旧密钥认证的其它会话断开，发起者（Web 设置页）和 agent.token 会话不受影响。
    let patched = socket_request(
        &mut changer,
        2,
        fluxdown_protocol::method::AGENT_GATEWAY_PATCH,
        serde_json::json!({ "userToken": "rotated2026key" }),
    )
    .await;
    assert!(matches!(patched, RpcResponse::Success(_)), "{patched:?}");
    expect_revoked_close(&mut other).await;
    assert_rpc_alive(&mut changer, 3).await;
    assert_rpc_alive(&mut service, 2).await;
    let error = connect_rpc(address, "flux2026abc")
        .await
        .expect_err("old key");
    assert!(rejected_with(&error, 401), "{error:?}");
    let mut rotated = connect_rpc(address, "rotated2026key")
        .await
        .expect("new key");
    rpc_hello(&mut rotated, 1).await;

    // 重新生成：发起者记住的值再次跟随，其它新密钥会话断开。
    let regenerated = socket_request(
        &mut changer,
        4,
        fluxdown_protocol::method::AGENT_GATEWAY_PATCH,
        serde_json::json!({ "regenerateUserToken": true }),
    )
    .await;
    assert!(
        matches!(regenerated, RpcResponse::Success(_)),
        "{regenerated:?}"
    );
    expect_revoked_close(&mut rotated).await;
    assert_rpc_alive(&mut changer, 5).await;
    let new_key = host.user_token().await;
    assert_ne!(new_key, "rotated2026key");
    let mut fresh = connect_rpc(address, &new_key)
        .await
        .expect("regenerated key");
    rpc_hello(&mut fresh, 1).await;

    // 设置同一个密钥不是改动：任何会话都不被踢。
    let unchanged = socket_request(
        &mut changer,
        6,
        fluxdown_protocol::method::AGENT_GATEWAY_PATCH,
        serde_json::json!({ "userToken": new_key }),
    )
    .await;
    assert!(
        matches!(unchanged, RpcResponse::Success(_)),
        "{unchanged:?}"
    );
    assert_rpc_alive(&mut fresh, 2).await;

    host.finish().await;
}
