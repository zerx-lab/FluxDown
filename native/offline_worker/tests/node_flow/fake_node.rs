//! 假的 FluxCloud 节点 API + 元数据服务 + 对象存储 PUT 端点 + 本地来源站，全部挂在同一个回环端口上。
//!
//! 节点请求的签名按契约逐项验证（头、时间窗、nonce 唯一、`verify_strict`）：流程能走通就说明 worker 的签名与服务端一致。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::header::{CONTENT_RANGE, ETAG, RANGE};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, put};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signature, VerifyingKey};
use fluxdown_offline_worker::sign;
use serde_json::{Value, json};
use tokio::net::TcpListener;

pub const INSTANCE_ID: &str = "i-test-0001";
pub const JOIN_TOKEN: &str = "join-token-1";

pub struct Inner {
    pub base: String,
    pub source: Vec<u8>,
    pub binary: Mutex<Vec<u8>>,
    pub leases: Mutex<VecDeque<Value>>,
    pub join_status: AtomicU32,
    pub heartbeat_reply: Mutex<Value>,
    pub pubkey: Mutex<Option<VerifyingKey>>,
    pub nonces: Mutex<HashSet<String>>,
    pub bad_signatures: AtomicU32,
    pub joins: AtomicU32,
    pub heartbeats: AtomicU32,
    pub lease_calls: AtomicU32,
    pub binary_gets: AtomicU32,
    pub puts: Mutex<BTreeMap<(u32, u32), Vec<u8>>>,
    pub progress: Mutex<Vec<Value>>,
    pub completes: Mutex<Vec<Value>>,
    pub fails: Mutex<Vec<Value>>,
}

pub type Shared = Arc<Inner>;

pub struct FakeNode {
    pub inner: Shared,
}

impl FakeNode {
    pub async fn start(source: Vec<u8>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let inner = Arc::new(Inner {
            base: format!("http://{addr}"),
            source,
            binary: Mutex::new(Vec::new()),
            leases: Mutex::new(VecDeque::new()),
            join_status: AtomicU32::new(200),
            heartbeat_reply: Mutex::new(json!({"state": "ready"})),
            pubkey: Mutex::new(None),
            nonces: Mutex::new(HashSet::new()),
            bad_signatures: AtomicU32::new(0),
            joins: AtomicU32::new(0),
            heartbeats: AtomicU32::new(0),
            lease_calls: AtomicU32::new(0),
            binary_gets: AtomicU32::new(0),
            puts: Mutex::new(BTreeMap::new()),
            progress: Mutex::new(Vec::new()),
            completes: Mutex::new(Vec::new()),
            fails: Mutex::new(Vec::new()),
        });
        let app = Router::new()
            .route("/meta/instance-id", get(|| async { INSTANCE_ID }))
            .route("/api/v1/offline-node/{*endpoint}", any(node_api))
            .route("/put/{idx}/{number}", put(put_part))
            .route("/src/file.bin", get(serve_source))
            .route("/bin/worker", get(serve_binary))
            .layer(axum::extract::DefaultBodyLimit::max(64 * 1024 * 1024))
            .with_state(Arc::clone(&inner));
        tokio::spawn(async move {
            axum::serve(listener, app).await.unwrap();
        });
        Self { inner }
    }

    pub fn source_url(&self) -> String {
        format!("{}/src/file.bin", self.inner.base)
    }

    pub fn queue_fetch(&self, task_id: &str, url: &str) {
        self.inner.leases.lock().unwrap().push_back(json!({
            "taskId": task_id,
            "leaseEpoch": 1,
            "leaseSecs": 90,
            "mode": "fetch",
            "name": "file.bin",
            "source": {"kind": "http", "url": url},
            "files": [],
        }));
    }

    pub fn set_heartbeat_reply(&self, reply: Value) {
        *self.inner.heartbeat_reply.lock().unwrap() = reply;
    }
}

/// 轮询等待条件成立，超时 panic。
pub async fn wait_until(what: &str, secs: u64, mut condition: impl FnMut() -> bool) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(secs);
    while !condition() {
        assert!(tokio::time::Instant::now() < deadline, "等待超时: {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

fn now() -> i64 {
    i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap()
}

/// 校验节点请求的全部签名条件；任何一项不满足计入 `bad_signatures` 并返回 401。
fn verify(state: &Inner, method: &Method, uri: &Uri, headers: &HeaderMap, body: &[u8]) -> bool {
    let Some(pubkey) = *state.pubkey.lock().unwrap() else {
        return false;
    };
    let get = |name: &str| {
        headers
            .get(name)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .to_owned()
    };
    let ts: i64 = get(sign::HEADER_TS).parse().unwrap_or(0);
    let nonce = get(sign::HEADER_NONCE);
    let nonce_ok = (16..=64).contains(&nonce.len())
        && nonce
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    let fresh = (now() - ts).abs() <= 60;
    let unique = state.nonces.lock().unwrap().insert(nonce.clone());
    let signature = STANDARD
        .decode(get(sign::HEADER_SIG))
        .ok()
        .and_then(|raw| <[u8; 64]>::try_from(raw).ok())
        .map(|raw| Signature::from_bytes(&raw));
    let text = sign::sign_string(method.as_str(), uri.path(), ts, &nonce, body);
    let valid = signature
        .is_some_and(|signature| pubkey.verify_strict(text.as_bytes(), &signature).is_ok());
    let node_ok = get(sign::HEADER_NODE) == "node-1";
    let ok = nonce_ok && fresh && unique && valid && node_ok;
    if !ok {
        state.bad_signatures.fetch_add(1, Ordering::SeqCst);
    }
    ok
}

async fn node_api(
    State(state): State<Shared>,
    Path(endpoint): Path<String>,
    method: Method,
    uri: Uri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if endpoint == "join" {
        return join(&state, &body);
    }
    if !verify(&state, &method, &uri, &headers, &body) {
        return (
            StatusCode::UNAUTHORIZED,
            json!({"code": "unauthorized"}).to_string(),
        )
            .into_response();
    }
    let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let reply = match endpoint.as_str() {
        "heartbeat" => {
            state.heartbeats.fetch_add(1, Ordering::SeqCst);
            state.heartbeat_reply.lock().unwrap().clone()
        }
        "lease" => {
            state.lease_calls.fetch_add(1, Ordering::SeqCst);
            let task = state.leases.lock().unwrap().pop_front();
            json!({ "tasks": task.into_iter().collect::<Vec<_>>() })
        }
        "parts/sign" => {
            let idx = request["idx"].as_u64().unwrap_or(0);
            let urls: Vec<Value> = request["parts"]
                .as_array()
                .cloned()
                .unwrap_or_default()
                .iter()
                .map(|number| {
                    json!({"number": number, "url": format!("{}/put/{idx}/{number}", state.base)})
                })
                .collect();
            json!({"uploadId": "upload-1", "urls": urls})
        }
        "progress" => {
            state.progress.lock().unwrap().push(request);
            json!({"canceled": false, "leaseSecs": 90})
        }
        "complete" => {
            state.completes.lock().unwrap().push(request);
            json!({})
        }
        "fail" => {
            state.fails.lock().unwrap().push(request);
            json!({})
        }
        _ => json!({}),
    };
    axum::Json(reply).into_response()
}

fn join(state: &Inner, body: &[u8]) -> Response {
    state.joins.fetch_add(1, Ordering::SeqCst);
    let status = state.join_status.load(Ordering::SeqCst);
    if status != 200 {
        let code = StatusCode::from_u16(u16::try_from(status).unwrap()).unwrap();
        return (code, json!({"code": "unauthorized"}).to_string()).into_response();
    }
    let request: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    if request["token"] != JOIN_TOKEN || request["instanceId"] != INSTANCE_ID {
        return (
            StatusCode::UNPROCESSABLE_ENTITY,
            json!({"code": "validation"}).to_string(),
        )
            .into_response();
    }
    let raw = STANDARD
        .decode(request["pubkey"].as_str().unwrap_or_default())
        .unwrap();
    let key = VerifyingKey::from_bytes(&<[u8; 32]>::try_from(raw).unwrap()).unwrap();
    *state.pubkey.lock().unwrap() = Some(key);
    axum::Json(json!({
        "nodeId": "node-1",
        "heartbeatSecs": 2,
        "apiHosts": [state.base],
        "profile": super::harness::profile_json(&state.base),
    }))
    .into_response()
}

async fn put_part(
    State(state): State<Shared>,
    Path((idx, number)): Path<(u32, u32)>,
    body: Bytes,
) -> Response {
    state
        .puts
        .lock()
        .unwrap()
        .insert((idx, number), body.to_vec());
    let mut response = StatusCode::OK.into_response();
    response.headers_mut().insert(
        ETAG,
        HeaderValue::from_str(&format!("\"etag-{idx}-{number}\"")).unwrap(),
    );
    response
}

/// 支持 `Range: bytes=a-b` 的来源站：引擎会走多段并发（乱序落盘）。
async fn serve_source(State(state): State<Shared>, headers: HeaderMap) -> Response {
    let total = state.source.len();
    let range = headers
        .get(RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(|text| text.strip_prefix("bytes="))
        .and_then(|spec| spec.split_once('-'))
        .and_then(|(from, to)| {
            let from: usize = from.parse().ok()?;
            let to = if to.is_empty() {
                total - 1
            } else {
                to.parse::<usize>().ok()?.min(total - 1)
            };
            (from <= to).then_some((from, to))
        });
    match range {
        Some((from, to)) => {
            let mut response = (
                StatusCode::PARTIAL_CONTENT,
                state.source[from..=to].to_vec(),
            )
                .into_response();
            response.headers_mut().insert(
                CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes {from}-{to}/{total}")).unwrap(),
            );
            response
        }
        None => {
            let mut response = state.source.clone().into_response();
            response
                .headers_mut()
                .insert("accept-ranges", HeaderValue::from_static("bytes"));
            response
        }
    }
}

async fn serve_binary(State(state): State<Shared>) -> Response {
    state.binary_gets.fetch_add(1, Ordering::SeqCst);
    state.binary.lock().unwrap().clone().into_response()
}
