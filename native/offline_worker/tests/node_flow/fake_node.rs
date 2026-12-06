//! 假的 FluxCloud 节点 API + 元数据服务 + 对象存储 PUT 端点 + 本地来源站，全部挂在同一个回环端口上。
//!
//! 节点路由与生产一致地挂在 `.nest("/api/v1", …)` 下：axum 的 `nest` 会剥掉前缀，处理函数里的
//! `uri.path()` 只剩 `/offline-node/…`，验签必须取 [`OriginalUri`]（完整路径）。worker 若按
//! 剥掉前缀的路径签名，这里验签就会失败，流程走不通。
//!
//! 节点请求的签名按契约逐项验证（头、时间窗、nonce 唯一、`verify_strict`）：流程能走通就说明 worker 的签名与服务端一致。
//! 时间窗超出时按契约返回带 `Date` 头的 401 `node_clock_skew`（假服务端时钟可用 `clock_offset` 偏移）。
#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use axum::body::{Body, Bytes};
use axum::extract::{OriginalUri, Path, State};
use axum::http::header::{
    ACCEPT_RANGES, CONTENT_RANGE, CONTENT_TYPE, DATE, ETAG, HeaderName, IF_RANGE, LOCATION, RANGE,
    RETRY_AFTER, SET_COOKIE,
};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};
use axum::routing::{any, get, put};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ed25519_dalek::{Signature, VerifyingKey};
use fluxdown_offline_worker::sign;
use futures_util::stream;
use serde_json::{Value, json};
use tokio::net::TcpListener;

pub const INSTANCE_ID: &str = "i-test-0001";
pub const JOIN_TOKEN: &str = "join-token-1";

pub struct Inner {
    pub base: String,
    pub source: Vec<u8>,
    /// 分轨任务的音频来源字节（`/src/audio.bin`、`/audio/file.bin`）。
    pub audio: Vec<u8>,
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
    pub source_gets: AtomicU32,
    pub puts: Mutex<BTreeMap<(u32, u32), Vec<u8>>>,
    pub sign_requests: Mutex<Vec<Value>>,
    pub progress: Mutex<Vec<Value>>,
    pub completes: Mutex<Vec<Value>>,
    pub fails: Mutex<Vec<Value>>,
    pub heartbeat_bodies: Mutex<Vec<Value>>,
    pub probe_results: Mutex<Vec<Value>>,
    /// 每个已验签请求的（处理函数看到的路径，原始完整路径）。
    pub seen_paths: Mutex<Vec<(String, String)>>,
    /// 假服务端时钟相对真实时钟的偏移（秒）：模拟节点与服务端时钟不同步。
    pub clock_offset: AtomicI64,
    pub skew_rejections: AtomicU32,
    /// `complete` 的应答状态：202 = 已受理；其余模拟服务端拒绝。
    pub complete_status: AtomicU32,
    /// 来源站收到的全部请求（`/src/*`），按到达顺序。
    pub source_log: Mutex<Vec<SourceRequest>>,
    /// `/src/ranged.bin` 的行为（`QUIRK_*`）。
    pub quirk: AtomicU32,
    /// `/src/ranged.bin` 已收到的请求数。
    pub ranged_requests: AtomicU32,
    /// 对象存储 PUT 处理前的人为延迟（毫秒），让窗口里的分片多停一会儿。
    pub put_delay_ms: AtomicU64,
    /// 在 `parts/sign` 时破坏本地暂存文件（模拟本地盘损坏）。
    pub corruption: Mutex<Option<Corruption>>,
    /// 假服务端的文件表（真服务端的 `offline_task_files`）：登记的文件、已登记的分片、首次登记的源校验值。
    pub files: Mutex<BTreeMap<(String, u32), FileRow>>,
    /// 每个任务当前的租约 epoch（`lease` 下发时记下）；请求带的 epoch 对不上就 409 `lease_lost`。
    pub epochs: Mutex<BTreeMap<String, i64>>,
    /// 假服务端算分片大小的下限（worker 一侧的下限由 `Tuning` 给，生产里两边恒为 16 MiB）。
    pub part_floor: AtomicU64,
    /// 为真时任务级端点（sign / progress / complete / fail）一律回 409 `lease_lost`：模拟租约被收回。
    pub revoke_lease: AtomicBool,
    /// 为真时 `progress` 回 `canceled: true`：模拟用户取消了任务。
    pub cancel_task: AtomicBool,
    /// 节点收到的全部 `lease` 请求体。
    pub lease_requests: Mutex<Vec<Value>>,
    /// 节点收到的任务级 `probe-result`（域名探测的结果另记在 `probe_results`）。
    pub task_probe_results: Mutex<Vec<Value>>,
    /// `/src/once.bin` 已收到的请求数。
    pub once_requests: AtomicU32,
    /// 并进每个 `progress` 应答的内容匹配字段（`files` 指令清单、`pollMs`）；空对象 = 不下发任何指令。
    pub directives: Mutex<Value>,
    /// 按序消费的 `progress` 应答指令（每个 `progress` 弹出一条，用尽后回落到 `directives`）：
    /// 模拟服务端「登记 -> sample -> skip」这样随回报推进的指令序列。
    pub directive_script: Mutex<VecDeque<Value>>,
    /// 签分片时回 409 `file_done` 的文件序号（服务端在这一刻已把该文件落定）。
    pub done_on_sign: Mutex<HashSet<u32>>,
    /// 本地 BT tracker（`/announce`）收到过的对端端口（全部在 127.0.0.1）：每次 announce 都把它们全部回给请求方。
    pub bt_peers: Mutex<BTreeSet<u16>>,
    /// 租约带 `partialFiles` 的任务：租约里那几个已落定的文件行不算已登记，首次带 `files` 的 `progress` 照常登记。
    pub partial_tasks: Mutex<HashSet<String>>,
}

/// 假服务端里一个已登记的文件。
#[derive(Clone, Debug)]
pub struct FileRow {
    pub size: u64,
    /// 已落定：不再接受签名 / 分片，`complete` 也不必列出。
    pub done: bool,
    /// 已登记的分片：`number -> size`。
    pub parts: BTreeMap<u32, u64>,
    /// 首次登记时记下的源校验值（之后不改）。
    pub validator: Option<String>,
}

pub type Shared = Arc<Inner>;

pub struct FakeNode {
    pub inner: Shared,
}

impl FakeNode {
    pub async fn start(source: Vec<u8>) -> Self {
        Self::start_with_audio(source, Vec::new()).await
    }

    pub async fn start_with_audio(source: Vec<u8>, audio: Vec<u8>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let inner = Arc::new(Inner {
            base: format!("http://{addr}"),
            source,
            audio,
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
            source_gets: AtomicU32::new(0),
            puts: Mutex::new(BTreeMap::new()),
            sign_requests: Mutex::new(Vec::new()),
            progress: Mutex::new(Vec::new()),
            completes: Mutex::new(Vec::new()),
            fails: Mutex::new(Vec::new()),
            heartbeat_bodies: Mutex::new(Vec::new()),
            probe_results: Mutex::new(Vec::new()),
            seen_paths: Mutex::new(Vec::new()),
            clock_offset: AtomicI64::new(0),
            skew_rejections: AtomicU32::new(0),
            complete_status: AtomicU32::new(202),
            source_log: Mutex::new(Vec::new()),
            quirk: AtomicU32::new(QUIRK_NONE),
            directives: Mutex::new(json!({})),
            directive_script: Mutex::new(VecDeque::new()),
            done_on_sign: Mutex::new(HashSet::new()),
            bt_peers: Mutex::new(BTreeSet::new()),
            partial_tasks: Mutex::new(HashSet::new()),
            ranged_requests: AtomicU32::new(0),
            put_delay_ms: AtomicU64::new(0),
            corruption: Mutex::new(None),
            files: Mutex::new(BTreeMap::new()),
            epochs: Mutex::new(BTreeMap::new()),
            part_floor: AtomicU64::new(SERVER_MIN_PART_BYTES),
            revoke_lease: AtomicBool::new(false),
            cancel_task: AtomicBool::new(false),
            lease_requests: Mutex::new(Vec::new()),
            task_probe_results: Mutex::new(Vec::new()),
            once_requests: AtomicU32::new(0),
        });
        let node_routes = Router::new().route("/offline-node/{*endpoint}", any(node_api));
        let app = Router::new()
            .route("/meta/instance-id", get(|| async { INSTANCE_ID }))
            .nest("/api/v1", node_routes)
            .route("/put/{idx}/{number}", put(put_part))
            .route("/src/file.bin", get(serve_source))
            .route("/src/ranged.bin", get(serve_ranged))
            .route("/src/audio.bin", get(serve_audio))
            .route("/src/digest.bin", get(serve_digest))
            .route("/src/digest-no206.bin", get(serve_digest_no206))
            .route("/audio/file.bin", get(serve_audio_same_name))
            .route("/src/manifest.bin", get(serve_manifest))
            .route("/src/plain.bin", get(serve_plain))
            .route("/src/chunked.bin", get(serve_chunked))
            .route("/bin/worker", get(serve_binary))
            .route("/probe/{kind}", get(serve_probe))
            .route("/src/echo.bin", get(serve_echo))
            .route("/src/once.bin", get(serve_once))
            .route("/src/once-etag.bin", get(serve_once_expiring))
            .route("/src/once-busy.bin", get(serve_once_busy))
            .route("/src/gate.bin", get(serve_gate))
            .route("/src/form.bin", any(serve_form))
            .route("/announce", get(serve_announce))
            .route("/", any(serve_root))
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

    /// 来源站的某个路径：`ranged.bin`（Range + 强 ETag）、`plain.bin`（不支持 Range）、`chunked.bin`（无长度）。
    pub fn source_url_of(&self, name: &str) -> String {
        format!("{}/src/{name}", self.inner.base)
    }

    pub fn probe_url(&self, kind: &str) -> String {
        format!("{}/probe/{kind}", self.inner.base)
    }

    /// 本地 BT tracker 的 announce 地址。
    pub fn tracker_url(&self) -> String {
        format!("{}/announce", self.inner.base)
    }

    /// 排一个 BT fetch 租约：`source` 是 `{"kind": "torrent", "torrentBase64": …}` 或 `{"kind": "magnet", "url": …}`。
    pub fn queue_bt(&self, task_id: &str, source: Value) {
        self.queue_lease(json!({
            "taskId": task_id,
            "leaseEpoch": 1,
            "leaseSecs": 90,
            "mode": "fetch",
            "name": "pack",
            "source": source,
            "files": [],
        }));
    }

    pub fn queue_fetch(&self, task_id: &str, url: &str) {
        self.queue_lease(json!({
            "taskId": task_id,
            "leaseEpoch": 1,
            "leaseSecs": 90,
            "mode": "fetch",
            "name": "file.bin",
            "source": {"kind": "http", "url": url},
            "files": [],
        }));
    }

    /// 排一个租约。租约的形状必须与真服务端一致：被取走的文件 `done` 时带全部分片号（空文件也是 `[1]`）；
    /// 内容匹配（跨来源秒传）落定的文件没有分片，`done` 且不带 `doneParts`，这两种都是真服务端会下发的状态。
    pub fn queue_lease(&self, lease: Value) {
        for file in lease["files"].as_array().into_iter().flatten() {
            let done = file["done"].as_bool().unwrap_or(false);
            let has_parts = file["doneParts"]
                .as_array()
                .is_some_and(|parts| !parts.is_empty());
            let matched = file["matched"].as_bool().unwrap_or(false);
            assert!(
                !done || has_parts || matched,
                "真服务端下发的 done 文件要么带全部分片号、要么是内容匹配落定的(测试用 matched 标注): {file}"
            );
        }
        self.inner.leases.lock().unwrap().push_back(lease);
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

fn real_now() -> i64 {
    i64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs(),
    )
    .unwrap()
}

/// 假服务端自己认为的当前时间。
fn server_now(state: &Inner) -> i64 {
    real_now() + state.clock_offset.load(Ordering::SeqCst)
}

/// IMF-fixdate：`Sun, 06 Nov 1994 08:49:37 GMT`。
fn http_date(unix: i64) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let days = unix.div_euclid(86_400);
    let secs = unix.rem_euclid(86_400);
    // 自 1970-01-01（周四）起的天数 -> 公历日期（Howard Hinnant 的 civil_from_days）。
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{}, {day:02} {} {year} {:02}:{:02}:{:02} GMT",
        DAYS[usize::try_from(days.rem_euclid(7)).unwrap()],
        MONTHS[usize::try_from(month - 1).unwrap()],
        secs / 3600,
        secs % 3600 / 60,
        secs % 60,
    )
}

enum Verdict {
    Ok,
    /// 签名有效但时间戳超出窗口。
    Skewed,
    Bad,
}

/// 校验节点请求的全部签名条件；非时钟原因的失败计入 `bad_signatures`。
fn verify(state: &Inner, method: &Method, path: &str, headers: &HeaderMap, body: &[u8]) -> Verdict {
    let Some(pubkey) = *state.pubkey.lock().unwrap() else {
        return Verdict::Bad;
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
    let fresh = (server_now(state) - ts).abs() <= 60;
    let unique = state.nonces.lock().unwrap().insert(nonce.clone());
    let signature = STANDARD
        .decode(get(sign::HEADER_SIG))
        .ok()
        .and_then(|raw| <[u8; 64]>::try_from(raw).ok())
        .map(|raw| Signature::from_bytes(&raw));
    let text = sign::sign_string(method.as_str(), path, ts, &nonce, body);
    let valid = signature
        .is_some_and(|signature| pubkey.verify_strict(text.as_bytes(), &signature).is_ok());
    let node_ok = get(sign::HEADER_NODE) == "node-1";
    if !(nonce_ok && unique && valid && node_ok) {
        state.bad_signatures.fetch_add(1, Ordering::SeqCst);
        return Verdict::Bad;
    }
    if fresh { Verdict::Ok } else { Verdict::Skewed }
}

fn error_response(status: StatusCode, code: &str) -> Response {
    (
        status,
        [(axum::http::header::CONTENT_TYPE, "application/json")],
        json!({"code": code}).to_string(),
    )
        .into_response()
}

/// 请求被拒的应答；装箱是因为 `Response` 很大（`Result` 的 `Err` 变体不宜过大）。
type Rejection = Box<Response>;

/// 422 `validation`：请求本身不被接受（真服务端的 `TaskError::validation`）。
fn validation(message: &str) -> Rejection {
    Box::new(
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            [(axum::http::header::CONTENT_TYPE, "application/json")],
            json!({"code": "validation", "message": message}).to_string(),
        )
            .into_response(),
    )
}

const SERVER_MIN_PART_BYTES: u64 = 16 * 1024 * 1024;
const SERVER_MAX_PARTS: u64 = 10_000;
const MIB_BYTES: u64 = 1024 * 1024;

/// FluxCloud `part_bytes`：`max(floor, ceil(size / 10000) 向上取整到 MiB)`。
fn server_part_bytes(size: u64, floor: u64) -> u64 {
    size.div_ceil(SERVER_MAX_PARTS)
        .div_ceil(MIB_BYTES)
        .saturating_mul(MIB_BYTES)
        .max(floor)
}

/// FluxCloud `part_count`：空文件也算 1 片。
fn server_part_count(size: u64, floor: u64) -> u64 {
    size.div_ceil(server_part_bytes(size, floor)).max(1)
}

/// FluxCloud `expected_part_size`：第 `number` 片（从 1 起）应有的字节数。
fn expected_part_size(size: u64, number: u32, floor: u64) -> Option<u64> {
    let count = server_part_count(size, floor);
    let each = server_part_bytes(size, floor);
    let number = u64::from(number);
    if number == 0 || number > count {
        return None;
    }
    Some(if number < count {
        each
    } else {
        size - (count - 1) * each
    })
}

fn as_u32(value: &Value) -> Option<u32> {
    value.as_u64().and_then(|number| u32::try_from(number).ok())
}

/// 任务级请求的围栏：租约 epoch 必须是 `lease` 下发的那个，且没被「收回」；否则 409 `lease_lost`。
fn fence(state: &Inner, request: &Value) -> Result<(), Rejection> {
    let task = request["taskId"].as_str().unwrap_or_default();
    let held = state.epochs.lock().unwrap().get(task).copied();
    if state.revoke_lease.load(Ordering::SeqCst)
        || held.is_none()
        || held != request["leaseEpoch"].as_i64()
    {
        return Err(Box::new(error_response(StatusCode::CONFLICT, "lease_lost")));
    }
    Ok(())
}

/// 下发租约：记下 epoch 与（续租时）已登记的文件行；文件缺 `partBytes` 时按服务端公式补上，与真服务端一致。
fn issue_lease(state: &Inner, mut lease: Value) -> Value {
    let task = lease["taskId"].as_str().unwrap_or_default().to_owned();
    state
        .epochs
        .lock()
        .unwrap()
        .insert(task.clone(), lease["leaseEpoch"].as_i64().unwrap_or(1));
    if lease["partialFiles"].as_bool().unwrap_or(false) {
        state.partial_tasks.lock().unwrap().insert(task.clone());
    }
    let floor = state.part_floor.load(Ordering::SeqCst);
    let mut rows = state.files.lock().unwrap();
    for file in lease["files"].as_array_mut().into_iter().flatten() {
        let idx = as_u32(&file["idx"]).unwrap();
        let size = file["size"].as_u64().unwrap();
        if file.get("partBytes").is_none() {
            file["partBytes"] = json!(server_part_bytes(size, floor));
        }
        let parts = file["doneParts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(as_u32)
            .map(|number| (number, expected_part_size(size, number, floor).unwrap()))
            .collect();
        rows.entry((task.clone(), idx)).or_insert_with(|| FileRow {
            size,
            done: file["done"].as_bool().unwrap_or(false),
            parts,
            validator: file["validator"].as_str().map(str::to_owned),
        });
    }
    drop(rows);
    lease
}

/// 首次登记文件清单（真服务端的 `validate_files`）；源校验值只是续传提示，不合规就当没有。
fn register_files(
    rows: &mut BTreeMap<(String, u32), FileRow>,
    task: &str,
    reports: &[Value],
) -> Result<(), Rejection> {
    if reports.is_empty() {
        return Err(validation("文件清单为空"));
    }
    let mut seen = HashSet::new();
    let mut staged = Vec::with_capacity(reports.len());
    for report in reports {
        let idx = as_u32(&report["idx"]).ok_or_else(|| validation("文件序号无效"))?;
        if !seen.insert(idx) {
            return Err(validation("文件序号无效或重复"));
        }
        let path = report["path"].as_str().unwrap_or_default();
        if path.is_empty()
            || path.starts_with('/')
            || path.contains('\0')
            || path
                .split('/')
                .any(|part| part.is_empty() || part == "." || part == "..")
        {
            return Err(validation("文件路径无效"));
        }
        let size = report["size"]
            .as_u64()
            .filter(|size| *size <= 1 << 40)
            .ok_or_else(|| validation("文件体积无效"))?;
        let validator = report["validator"]
            .as_str()
            .filter(|value| {
                !value.is_empty()
                    && value.chars().count() <= 256
                    && !value.chars().any(char::is_control)
            })
            .map(str::to_owned);
        staged.push((
            idx,
            FileRow {
                size,
                done: false,
                parts: BTreeMap::new(),
                validator,
            },
        ));
    }
    for (idx, row) in staged {
        // `partialFiles` 租约里服务端已匹配的文件：假服务端登记后直接保持落定（真服务端登记时批量落定，落定不了的
        // 由收尾回队重租；节点侧语义一样：不取、不进 `complete`）。
        let key = (task.to_owned(), idx);
        if rows.get(&key).is_some_and(|existing| existing.done) {
            continue;
        }
        rows.insert(key, row);
    }
    Ok(())
}

/// `progress`：首次带 `files` 时登记清单，`parts` 逐片按对齐规则校验后合并（真服务端的 `record_parts`）。
fn record_progress(state: &Inner, request: &Value) -> Result<(), Rejection> {
    let task = request["taskId"].as_str().unwrap_or_default();
    let floor = state.part_floor.load(Ordering::SeqCst);
    let mut rows = state.files.lock().unwrap();
    let partial = state.partial_tasks.lock().unwrap().contains(task);
    let registered = !partial && rows.keys().any(|(owner, _)| owner == task);
    if !registered && let Some(reports) = request["files"].as_array() {
        register_files(&mut rows, task, reports)?;
        state.partial_tasks.lock().unwrap().remove(task);
    }
    let mut accepted = Vec::new();
    for part in request["parts"].as_array().into_iter().flatten() {
        let idx = as_u32(&part["idx"]).ok_or_else(|| validation("分片对应的文件尚未登记"))?;
        let file = rows
            .get(&(task.to_owned(), idx))
            .ok_or_else(|| validation("分片对应的文件尚未登记"))?;
        if file.done {
            continue;
        }
        let number = as_u32(&part["number"]).unwrap_or(0);
        if file.size == 0 || number == 0 || u64::from(number) > server_part_count(file.size, floor)
        {
            return Err(validation("分片号超出文件范围"));
        }
        let size = part["size"].as_u64();
        if expected_part_size(file.size, number, floor) != size {
            return Err(validation("分片大小与对齐规则不符"));
        }
        let etag_ok = part["etag"].as_str().is_some_and(|etag| {
            !etag.is_empty()
                && etag.len() <= 256
                && etag.bytes().all(|byte| (0x21..=0x7E).contains(&byte))
        });
        if !etag_ok {
            return Err(validation("分片 ETag 无效"));
        }
        accepted.push((idx, number, size.unwrap_or(0)));
    }
    for (idx, number, size) in accepted {
        if let Some(file) = rows.get_mut(&(task.to_owned(), idx)) {
            file.parts.insert(number, size);
        }
    }
    Ok(())
}

/// `parts/sign`：文件必须已登记、未落定、非空，分片号在范围内（真服务端的 `sign_parts`）。
fn sign_parts(state: &Inner, request: &Value) -> Result<Value, Rejection> {
    let task = request["taskId"].as_str().unwrap_or_default();
    let idx = as_u32(&request["idx"]).unwrap_or(u32::MAX);
    let mut numbers: Vec<u32> = request["parts"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(as_u32)
        .collect();
    numbers.sort_unstable();
    numbers.dedup();
    if numbers.is_empty() || numbers.len() > 64 {
        return Err(validation("每次签发 1 到 64 个分片"));
    }
    {
        let floor = state.part_floor.load(Ordering::SeqCst);
        let rows = state.files.lock().unwrap();
        let file = rows
            .get(&(task.to_owned(), idx))
            .ok_or_else(|| validation("文件尚未登记"))?;
        if file.done {
            return Err(validation("文件已落定,无需再上传"));
        }
        if file.size == 0 {
            return Err(validation("空文件无需上传分片"));
        }
        let count = server_part_count(file.size, floor);
        if numbers
            .iter()
            .any(|number| *number == 0 || u64::from(*number) > count)
        {
            return Err(validation("分片号超出文件范围"));
        }
    }
    let urls: Vec<Value> = numbers
        .iter()
        .map(
            |number| json!({"number": number, "url": format!("{}/put/{idx}/{number}", state.base)}),
        )
        .collect();
    corrupt_staged(state, request);
    Ok(json!({"uploadId": "upload-1", "urls": urls}))
}

/// `complete`：必须逐一列出全部尚未落定的文件且体积与登记一致（真服务端的 `accept`）。
fn check_complete(state: &Inner, request: &Value) -> Result<(), Rejection> {
    let task = request["taskId"].as_str().unwrap_or_default().to_owned();
    let rows = state.files.lock().unwrap();
    let own: Vec<(u32, &FileRow)> = rows
        .range((task.clone(), 0)..=(task, u32::MAX))
        .map(|((_, idx), row)| (*idx, row))
        .collect();
    if own.is_empty() {
        return Err(validation("任务还没有登记文件"));
    }
    let mut reported: HashMap<u32, u64> = HashMap::new();
    for item in request["files"].as_array().into_iter().flatten() {
        let idx = as_u32(&item["idx"]).unwrap_or(u32::MAX);
        if !own.iter().any(|(owned, _)| *owned == idx) {
            return Err(validation("complete 含未登记的文件"));
        }
        if reported
            .insert(idx, item["size"].as_u64().unwrap_or(u64::MAX))
            .is_some()
        {
            return Err(validation("complete 含重复的文件"));
        }
    }
    for (idx, file) in own.iter().filter(|(_, file)| !file.done) {
        let size = reported
            .get(idx)
            .ok_or_else(|| validation("complete 必须列出全部尚未落定的文件"))?;
        if *size != file.size {
            return Err(validation("文件体积与登记不一致"));
        }
    }
    Ok(())
}

/// 服务端把文件落定（内容匹配命中 / `file_done`）：之后不再接受签名 / 分片，`complete` 也不必列出它。
fn settle(state: &Inner, request: &Value, idx: u32) {
    let task = request["taskId"].as_str().unwrap_or_default().to_owned();
    if let Some(row) = state.files.lock().unwrap().get_mut(&(task, idx)) {
        row.done = true;
    }
}

async fn node_api(
    State(state): State<Shared>,
    Path(endpoint): Path<String>,
    method: Method,
    uri: Uri,
    OriginalUri(original): OriginalUri,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    if endpoint == "join" {
        return join(&state, &body);
    }
    // 与生产一致：验签用完整原始路径；`uri.path()` 已被 nest 剥掉 `/api/v1`。
    match verify(&state, &method, original.path(), &headers, &body) {
        Verdict::Ok => {}
        Verdict::Skewed => {
            state.skew_rejections.fetch_add(1, Ordering::SeqCst);
            let mut response = error_response(StatusCode::UNAUTHORIZED, "node_clock_skew");
            response.headers_mut().insert(
                DATE,
                HeaderValue::from_str(&http_date(server_now(&state))).unwrap(),
            );
            return response;
        }
        Verdict::Bad => return error_response(StatusCode::UNAUTHORIZED, "unauthorized"),
    }
    state
        .seen_paths
        .lock()
        .unwrap()
        .push((uri.path().to_owned(), original.path().to_owned()));
    let request: Value = serde_json::from_slice(&body).unwrap_or(Value::Null);
    let reply = match endpoint.as_str() {
        "heartbeat" => {
            state.heartbeats.fetch_add(1, Ordering::SeqCst);
            state.heartbeat_bodies.lock().unwrap().push(request);
            state.heartbeat_reply.lock().unwrap().clone()
        }
        "lease" => {
            state.lease_calls.fetch_add(1, Ordering::SeqCst);
            state.lease_requests.lock().unwrap().push(request.clone());
            let task = state.leases.lock().unwrap().pop_front();
            let task = task.map(|task| issue_lease(&state, task));
            json!({ "tasks": task.into_iter().collect::<Vec<_>>() })
        }
        // 任务级端点先记下收到的请求（含随后被围栏拒掉的），再按真服务端的顺序：租约围栏 -> 业务校验。
        "parts/sign" => {
            state.sign_requests.lock().unwrap().push(request.clone());
            if let Err(response) = fence(&state, &request) {
                return *response;
            }
            let idx = as_u32(&request["idx"]).unwrap_or(u32::MAX);
            if state.done_on_sign.lock().unwrap().contains(&idx) {
                settle(&state, &request, idx);
                return error_response(StatusCode::CONFLICT, "file_done");
            }
            match sign_parts(&state, &request) {
                Ok(reply) => reply,
                Err(response) => return *response,
            }
        }
        "progress" => {
            state.progress.lock().unwrap().push(request.clone());
            if let Err(response) = fence(&state, &request) {
                return *response;
            }
            if state.cancel_task.load(Ordering::SeqCst) {
                json!({"canceled": true, "leaseSecs": 90})
            } else {
                if let Err(response) = record_progress(&state, &request) {
                    return *response;
                }
                let extra = state
                    .directive_script
                    .lock()
                    .unwrap()
                    .pop_front()
                    .unwrap_or_else(|| state.directives.lock().unwrap().clone());
                // 服务端下 `skip` 时文件已落定：之后不接受签名 / 分片，`complete` 也不必列出它。
                for directive in extra["files"].as_array().into_iter().flatten() {
                    if directive["action"] == "skip"
                        && let Some(idx) = as_u32(&directive["idx"])
                    {
                        settle(&state, &request, idx);
                    }
                }
                let mut reply = json!({"canceled": false, "leaseSecs": 90});
                if let (Some(extra), Some(map)) = (extra.as_object(), reply.as_object_mut()) {
                    map.extend(extra.clone());
                }
                reply
            }
        }
        "complete" => {
            state.completes.lock().unwrap().push(request.clone());
            if let Err(response) = fence(&state, &request) {
                return *response;
            }
            let status = state.complete_status.load(Ordering::SeqCst);
            if status != 202 {
                let status = StatusCode::from_u16(u16::try_from(status).unwrap()).unwrap();
                return error_response(status, "validation");
            }
            if let Err(response) = check_complete(&state, &request) {
                return *response;
            }
            return (StatusCode::ACCEPTED, axum::Json(json!({"accepted": true}))).into_response();
        }
        "fail" => {
            state.fails.lock().unwrap().push(request.clone());
            if let Err(response) = fence(&state, &request) {
                return *response;
            }
            json!({})
        }
        "probe-result" => {
            state.task_probe_results.lock().unwrap().push(request);
            json!({})
        }
        "domain-probe-result" => {
            state.probe_results.lock().unwrap().push(request);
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
        return error_response(code, "unauthorized");
    }
    let request: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    if request["token"] != JOIN_TOKEN || request["instanceId"] != INSTANCE_ID {
        return error_response(StatusCode::UNPROCESSABLE_ENTITY, "validation");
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
    let delay = state.put_delay_ms.load(Ordering::SeqCst);
    if delay > 0 {
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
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

/// 来源站收到的一个请求。
#[derive(Clone, Debug)]
pub struct SourceRequest {
    pub path: &'static str,
    pub method: String,
    pub range: Option<String>,
    pub if_range: Option<String>,
    /// 全部请求头（头名小写）。
    pub headers: BTreeMap<String, String>,
    pub body: Vec<u8>,
}

impl SourceRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name).map(String::as_str)
    }
}

/// `/src/ranged.bin` 正常：Range + 强 ETag `"v1"`。
pub const QUIRK_NONE: u32 = 0;
/// 第一个请求（探测）之后 ETag 变成 `"v2"`：带 `If-Range: "v1"` 的分片请求得到 200 全量。
pub const QUIRK_ETAG_FLIPS: u32 = 1;
/// 第一个请求之后的 206 应答 `Content-Range` 起点错位 1 字节。
pub const QUIRK_BAD_RANGE: u32 = 2;
/// 第二个请求回 503 + `Retry-After: 0`，其余正常。
pub const QUIRK_THROTTLE_ONCE: u32 = 3;
/// 第一个请求（探测）只回第 1 个 MiB（`Content-Range: bytes 0-1048575/总长`），之后的 206 同 [`QUIRK_BAD_RANGE`]：
/// 首连接通道覆盖不到整个文件，剩下的只能靠（坏掉的）Range 请求。
pub const QUIRK_SHORT_PROBE_BAD_RANGE: u32 = 4;
/// 第一个请求（探测）只回第 1 个 MiB，之后 ETag 变成 `"v2"`（同 [`QUIRK_ETAG_FLIPS`]）：首连接通道覆盖不到整个文件，
/// 剩下的分片请求都得到 200 全量，即来源内容真的变了、通道又救不了。
pub const QUIRK_SHORT_PROBE_ETAG_FLIPS: u32 = 5;

/// 本地暂存文件的破坏计划。
pub struct Corruption {
    pub tasks_dir: PathBuf,
    pub part: u32,
    /// 还能破坏几次；`None` = 每次都破坏。
    pub times: Option<u32>,
}

fn header_text(headers: &HeaderMap, name: HeaderName) -> Option<String> {
    headers
        .get(name)
        .and_then(|value| value.to_str().ok())
        .map(str::to_owned)
}

fn log_source(state: &Inner, path: &'static str, headers: &HeaderMap) {
    log_source_request(state, path, &Method::GET, headers, &[]);
}

fn log_source_request(
    state: &Inner,
    path: &'static str,
    method: &Method,
    headers: &HeaderMap,
    body: &[u8],
) {
    let all = headers
        .iter()
        .filter_map(|(name, value)| {
            Some((name.as_str().to_owned(), value.to_str().ok()?.to_owned()))
        })
        .collect();
    state.source_log.lock().unwrap().push(SourceRequest {
        path,
        method: method.to_string(),
        range: header_text(headers, RANGE),
        if_range: header_text(headers, IF_RANGE),
        headers: all,
        body: body.to_vec(),
    });
}

/// `Range: bytes=a-b` / `bytes=a-` -> 闭区间 `(from, to)`。
fn parse_range(headers: &HeaderMap, total: usize) -> Option<(usize, usize)> {
    headers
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
        })
}

fn tag(response: &mut Response, etag: Option<&str>) {
    if let Some(etag) = etag {
        response
            .headers_mut()
            .insert(ETAG, HeaderValue::from_str(etag).unwrap());
    }
}

fn partial(source: &[u8], from: usize, to: usize, etag: Option<&str>) -> Response {
    let mut response = (StatusCode::PARTIAL_CONTENT, source[from..=to].to_vec()).into_response();
    response.headers_mut().insert(
        CONTENT_RANGE,
        HeaderValue::from_str(&format!("bytes {from}-{to}/{}", source.len())).unwrap(),
    );
    tag(&mut response, etag);
    response
}

fn full(source: &[u8], etag: Option<&str>, accept_ranges: bool) -> Response {
    let mut response = source.to_vec().into_response();
    if accept_ranges {
        response
            .headers_mut()
            .insert(ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    }
    tag(&mut response, etag);
    response
}

/// 按 `Range` 回 206 / 200（无 ETag）。
fn serve_range(source: &[u8], headers: &HeaderMap) -> Response {
    serve_range_tagged(source, headers, None)
}

/// 按 `Range` 回 206 / 200，应答带给定的 ETag。
fn serve_range_tagged(source: &[u8], headers: &HeaderMap, etag: Option<&str>) -> Response {
    match parse_range(headers, source.len()) {
        Some((from, to)) => partial(source, from, to, etag),
        None => full(source, etag, true),
    }
}

/// 支持 `Range: bytes=a-b` 的来源站（没有 ETag）。
async fn serve_source(State(state): State<Shared>, headers: HeaderMap) -> Response {
    state.source_gets.fetch_add(1, Ordering::SeqCst);
    log_source(&state, "file.bin", &headers);
    serve_range(&state.source, &headers)
}

/// 同 `file.bin`，用来核对来源站收到的全部请求头（`source_log` 记着每个请求的头）。
async fn serve_echo(State(state): State<Shared>, headers: HeaderMap) -> Response {
    log_source(&state, "echo.bin", &headers);
    serve_range(&state.source, &headers)
}

/// 一次性链接：只有第一个请求有效（不论带不带 Range），之后一律 403。
async fn serve_once(State(state): State<Shared>, headers: HeaderMap) -> Response {
    log_source(&state, "once.bin", &headers);
    if state.once_requests.fetch_add(1, Ordering::SeqCst) > 0 {
        return StatusCode::FORBIDDEN.into_response();
    }
    serve_range(&state.source, &headers)
}

/// 一次性链接，且带强 ETag：第一个请求正常（206 + `ETag: "v1"`），之后一律 200 + 一页很短的「链接已失效」。
/// 来源回 200 而不是 Range 的 206：带 `If-Range` 的并发请求会被判成「来源内容已变」。
async fn serve_once_expiring(State(state): State<Shared>, headers: HeaderMap) -> Response {
    log_source(&state, "once-etag.bin", &headers);
    if state.once_requests.fetch_add(1, Ordering::SeqCst) > 0 {
        return (StatusCode::OK, "link expired").into_response();
    }
    serve_range_tagged(&state.source, &headers, Some("\"v1\""))
}

/// 一次性 / 限连接的链接，之后的请求一律 503 + `Retry-After: 0`（并发请求重试到耗尽也拿不到数据）。
async fn serve_once_busy(State(state): State<Shared>, headers: HeaderMap) -> Response {
    log_source(&state, "once-busy.bin", &headers);
    if state.once_requests.fetch_add(1, Ordering::SeqCst) > 0 {
        let mut response = StatusCode::SERVICE_UNAVAILABLE.into_response();
        response
            .headers_mut()
            .insert(RETRY_AFTER, HeaderValue::from_static("0"));
        return response;
    }
    serve_range(&state.source, &headers)
}

/// 302 + `Set-Cookie`，跳到 `echo.bin`：核对跳转链内下发的 Cookie 带到了下一跳。
async fn serve_gate(State(state): State<Shared>, headers: HeaderMap) -> Response {
    log_source(&state, "gate.bin", &headers);
    (
        StatusCode::FOUND,
        [
            (LOCATION, "/src/echo.bin"),
            (SET_COOKIE, "ticket=new; Path=/"),
        ],
    )
        .into_response()
}

/// 表单 POST 来源：只接受 POST，不支持 Range，应答 200 + `Content-Length`。
async fn serve_form(
    State(state): State<Shared>,
    method: Method,
    headers: HeaderMap,
    body: Bytes,
) -> Response {
    log_source_request(&state, "form.bin", &method, &headers, &body);
    if method != Method::POST {
        return StatusCode::METHOD_NOT_ALLOWED.into_response();
    }
    full(&state.source, None, false)
}

/// 源站根：可达探测只会 `HEAD` 这里；故意回 404，证明「任何 HTTP 应答都算可达」。
async fn serve_root(State(state): State<Shared>, method: Method, headers: HeaderMap) -> Response {
    log_source_request(&state, "/", &method, &headers, &[]);
    StatusCode::NOT_FOUND.into_response()
}

/// 支持 Range + 强 ETag + `If-Range` 的来源站，行为按 `quirk` 变化。
async fn serve_ranged(State(state): State<Shared>, headers: HeaderMap) -> Response {
    let n = state.ranged_requests.fetch_add(1, Ordering::SeqCst) + 1;
    log_source(&state, "ranged.bin", &headers);
    let quirk = state.quirk.load(Ordering::SeqCst);
    if quirk == QUIRK_THROTTLE_ONCE && n == 2 {
        let mut response = StatusCode::SERVICE_UNAVAILABLE.into_response();
        response
            .headers_mut()
            .insert(RETRY_AFTER, HeaderValue::from_static("0"));
        return response;
    }
    let etag = if matches!(quirk, QUIRK_ETAG_FLIPS | QUIRK_SHORT_PROBE_ETAG_FLIPS) && n > 1 {
        "\"v2\""
    } else {
        "\"v1\""
    };
    let total = state.source.len();
    let mut range = parse_range(&headers, total);
    // If-Range 校验器不匹配：按 RFC 9110 忽略 Range，回 200 全量。
    if header_text(&headers, IF_RANGE).is_some_and(|validator| validator != etag) {
        range = None;
    }
    if matches!(
        quirk,
        QUIRK_SHORT_PROBE_BAD_RANGE | QUIRK_SHORT_PROBE_ETAG_FLIPS
    ) && n == 1
    {
        let first_mib = usize::try_from(MIB_BYTES).unwrap() - 1;
        range = range.map(|(from, to)| (from, to.min(first_mib)));
    }
    let bad_range = matches!(quirk, QUIRK_BAD_RANGE | QUIRK_SHORT_PROBE_BAD_RANGE) && n > 1;
    match range {
        Some((from, to)) if bad_range => {
            let mut response = partial(&state.source, from, to, Some(etag));
            response.headers_mut().insert(
                CONTENT_RANGE,
                HeaderValue::from_str(&format!("bytes {}-{to}/{total}", from + 1)).unwrap(),
            );
            response
        }
        Some((from, to)) => partial(&state.source, from, to, Some(etag)),
        None => full(&state.source, Some(etag), true),
    }
}

/// 不支持 Range 的来源站：忽略 Range，永远 200 + Content-Length。
async fn serve_plain(State(state): State<Shared>, headers: HeaderMap) -> Response {
    log_source(&state, "plain.bin", &headers);
    full(&state.source, None, false)
}

/// 分轨任务的音频来源站：Range + 强 ETag。
async fn serve_audio(State(state): State<Shared>, headers: HeaderMap) -> Response {
    log_source(&state, "audio.bin", &headers);
    serve_range_tagged(&state.audio, &headers, Some("\"a1\""))
}

/// 与视频来源 `file.bin` 同文件名的音频来源（推导出的文件名相同）。
async fn serve_audio_same_name(State(state): State<Shared>, headers: HeaderMap) -> Response {
    log_source(&state, "audio/file.bin", &headers);
    serve_range_tagged(&state.audio, &headers, Some("\"a1\""))
}

/// 地址没有清单后缀、但 `Content-Type` 是 HLS 清单：证明按应答类型也能认出分段来源。
async fn serve_manifest(State(state): State<Shared>, headers: HeaderMap) -> Response {
    log_source(&state, "manifest.bin", &headers);
    (
        [(CONTENT_TYPE, "application/vnd.apple.mpegurl")],
        "#EXTM3U\n#EXT-X-ENDLIST\n",
    )
        .into_response()
}

/// 没有长度的来源站：分块传输、不带 Content-Length，也不支持 Range。
async fn serve_chunked(State(state): State<Shared>, headers: HeaderMap) -> Response {
    log_source(&state, "chunked.bin", &headers);
    let chunks: Vec<Result<Bytes, std::convert::Infallible>> = state
        .source
        .chunks(64 * 1024)
        .map(|chunk| Ok(Bytes::copy_from_slice(chunk)))
        .collect();
    Body::from_stream(stream::iter(chunks)).into_response()
}

/// 按计划破坏本地暂存文件的最后一个字节。在 `parts/sign` 时动手：此刻分片已经写完、上传还没开始读。
fn corrupt_staged(state: &Inner, request: &Value) {
    let mut guard = state.corruption.lock().unwrap();
    let Some(plan) = guard.as_mut() else {
        return;
    };
    let hit = request["parts"].as_array().is_some_and(|parts| {
        parts
            .iter()
            .any(|number| number.as_u64() == Some(u64::from(plan.part)))
    });
    if !hit || plan.times == Some(0) {
        return;
    }
    if let Some(times) = &mut plan.times {
        *times -= 1;
    }
    for task in std::fs::read_dir(&plan.tasks_dir).unwrap() {
        let path = task
            .unwrap()
            .path()
            .join("relay")
            .join("0")
            .join(plan.part.to_string());
        match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(&path)
        {
            Ok(mut file) => {
                let last = file.seek(SeekFrom::End(-1)).unwrap();
                let mut byte = [0u8];
                file.read_exact(&mut byte).unwrap();
                file.seek(SeekFrom::Start(last)).unwrap();
                file.write_all(&[byte[0] ^ 0xFF]).unwrap();
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => panic!("打开暂存文件失败: {error}"),
        }
    }
}

async fn serve_binary(State(state): State<Shared>) -> Response {
    state.binary_gets.fetch_add(1, Ordering::SeqCst);
    state.binary.lock().unwrap().clone().into_response()
}

/// 域名探测目标：`ok` 按 `Range: bytes=0-N` 回 N+1 字节，其余一律 404。
async fn serve_probe(Path(kind): Path<String>, headers: HeaderMap) -> Response {
    if kind != "ok" {
        return StatusCode::NOT_FOUND.into_response();
    }
    let last: usize = headers
        .get(RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(|text| text.strip_prefix("bytes=0-"))
        .and_then(|end| end.parse().ok())
        .unwrap_or(0);
    (StatusCode::PARTIAL_CONTENT, vec![7u8; last + 1]).into_response()
}

/// `Repr-Digest: sha-256=:<base64>:`（RFC 9530 字典格式）。
fn with_digest(mut response: Response, source: &[u8]) -> Response {
    use sha2::Digest as _;
    let value = format!(
        "sha-256=:{}:",
        STANDARD.encode(sha2::Sha256::digest(source))
    );
    response.headers_mut().insert(
        HeaderName::from_static("repr-digest"),
        HeaderValue::from_str(&value).unwrap(),
    );
    response
}

/// 带强 ETag 与 `Repr-Digest` 的来源站，支持 Range：登记带摘要证据，取样可用 `Range` + `If-Range`。
async fn serve_digest(State(state): State<Shared>, headers: HeaderMap) -> Response {
    log_source(&state, "digest.bin", &headers);
    let response = serve_range_tagged(&state.source, &headers, Some("\"d1\""));
    with_digest(response, &state.source)
}

/// 同 `digest.bin`，但很短的 `Range` 请求（取样）被中间层无视，回 200 完整正文；取整片的 `Range` 仍回 206。
async fn serve_digest_no206(State(state): State<Shared>, headers: HeaderMap) -> Response {
    log_source(&state, "digest-no206.bin", &headers);
    let sample =
        parse_range(&headers, state.source.len()).is_some_and(|(from, to)| to - from < 1024);
    let response = if sample {
        full(&state.source, Some("\"d1\""), true)
    } else {
        serve_range_tagged(&state.source, &headers, Some("\"d1\""))
    };
    with_digest(response, &state.source)
}

/// 本地 BT tracker：记下请求方宣告的端口（`event=stopped` 时移除），回全部已知对端（紧凑格式，都在 127.0.0.1）。
/// `info_hash` 是百分号编码的二进制，不经 serde 解码，直接扫原始查询串。
async fn serve_announce(State(state): State<Shared>, uri: Uri) -> Response {
    let query = uri.query().unwrap_or_default();
    let field = |name: &str| {
        query
            .split('&')
            .find_map(|pair| pair.strip_prefix(name)?.strip_prefix('='))
    };
    let port = field("port").and_then(|port| port.parse::<u16>().ok());
    let mut peers = state.bt_peers.lock().unwrap();
    if let Some(port) = port.filter(|port| *port != 0) {
        if field("event") == Some("stopped") {
            peers.remove(&port);
        } else {
            peers.insert(port);
        }
    }
    let mut compact = Vec::with_capacity(peers.len() * 6);
    for port in peers.iter() {
        compact.extend_from_slice(&[127, 0, 0, 1]);
        compact.extend_from_slice(&port.to_be_bytes());
    }
    drop(peers);
    let mut body = format!(
        "d8:completei1e10:incompletei0e8:intervali5e5:peers{}:",
        compact.len()
    )
    .into_bytes();
    body.extend_from_slice(&compact);
    body.push(b'e');
    body.into_response()
}
