//! 节点 API 客户端：签名、apiHosts 故障切换、错误归类。
//!
//! - 除 `join` 外所有请求都带 `x-fc-*` 签名头（见 [`crate::sign`]）。
//! - `apiHosts` 按顺序尝试（主 -> 备）：当前 host 上连续失败 3 次就切下一个；成功清零。
//! - 失败按契约 §2.2 归类：`unauthorized` / `lease_lost` / `validation` / `rate_limited` 不重试，
//!   5xx 与网络错误按指数退避重试。

use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::time::Duration;

use ed25519_dalek::SigningKey;
use serde::Serialize;
use serde::de::DeserializeOwned;

use crate::sign;
use crate::ssrf::{ControlResolver, Policy};
use crate::wire::NODE_API_PREFIX;

/// 单个 host 连续失败多少次后切换。
pub const FAILURES_BEFORE_SWITCH: u32 = 3;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_RETRY_AFTER: Duration = Duration::from_secs(60);

#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    /// 401：节点被服务端判为无效，重新 join 不可行。
    #[error("节点未授权（unauthorized）")]
    Unauthorized,
    /// 409 `lease_lost`：租约被收回 / epoch 不符。
    #[error("租约已丢失（lease_lost）")]
    LeaseLost,
    /// 422：请求本身不被接受，重试没有意义。
    #[error("请求被拒绝（validation）: {0}")]
    Validation(String),
    /// 429：按 `Retry-After` 后再试。
    #[error("请求过于频繁（rate_limited），{0:?} 后重试")]
    RateLimited(Duration),
    /// 5xx：服务端暂时不可用。
    #[error("服务端错误 HTTP {status} {code}: {message}")]
    Server {
        status: u16,
        code: String,
        message: String,
    },
    /// 其它不可重试的 4xx。
    #[error("请求被拒绝 HTTP {status} {code}: {message}")]
    Rejected {
        status: u16,
        code: String,
        message: String,
    },
    #[error("网络错误: {0}")]
    Transport(String),
    #[error("响应无法解析: {0}")]
    Decode(String),
    #[error("{0}")]
    Blocked(String),
}

impl ApiError {
    /// 重试可能成功（5xx / 网络错误 / 限流）。
    #[must_use]
    pub fn is_retryable(&self) -> bool {
        matches!(
            self,
            Self::Server { .. } | Self::Transport(_) | Self::RateLimited(_)
        )
    }

    /// 任务已不属于本节点（租约被收回或节点被判无效）：放弃任务、清本地文件，不再回报。
    #[must_use]
    pub fn is_task_gone(&self) -> bool {
        matches!(self, Self::LeaseLost | Self::Unauthorized)
    }
}

struct Hosts {
    bases: Vec<String>,
    current: usize,
    failures: u32,
}

impl Hosts {
    fn base(&self) -> &str {
        &self.bases[self.current]
    }

    fn record_success(&mut self) {
        self.failures = 0;
    }

    fn record_failure(&mut self) {
        self.failures += 1;
        if self.failures >= FAILURES_BEFORE_SWITCH && self.bases.len() > 1 {
            self.current = (self.current + 1) % self.bases.len();
            self.failures = 0;
            tracing::warn!(host = self.base(), "switching to next apiHost");
        }
    }
}

/// 把配置里的 host 规范成不带结尾 `/` 的 base URL。
#[must_use]
pub fn normalize_host(host: &str) -> Option<String> {
    let host = host.trim().trim_end_matches('/');
    if host.is_empty() {
        return None;
    }
    if host.contains("://") {
        Some(host.to_owned())
    } else {
        Some(format!("https://{host}"))
    }
}

/// 构造控制流量用的 HTTP 客户端：不走代理，DNS 解析结果经连接期校验（`allowPlatform` 例外）。
///
/// # Errors
/// 客户端构造失败。
pub fn control_client(
    policy: &Arc<Policy>,
    timeout: Duration,
) -> Result<reqwest::Client, reqwest::Error> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(Duration::from_secs(10))
        .timeout(timeout)
        .dns_resolver(Arc::new(ControlResolver::new(Arc::clone(policy))))
        .build()
}

/// 节点 API 客户端。
pub struct NodeClient {
    http: reqwest::Client,
    policy: Arc<Policy>,
    hosts: StdMutex<Hosts>,
    /// `None` = 未签名（仅 join）。
    signer: Option<(String, SigningKey)>,
}

impl NodeClient {
    /// # Errors
    /// `hosts` 里没有可用地址，或 HTTP 客户端构造失败。
    pub fn new(
        hosts: &[String],
        policy: Arc<Policy>,
        signer: Option<(String, SigningKey)>,
    ) -> Result<Self, ApiError> {
        let bases: Vec<String> = hosts
            .iter()
            .filter_map(|host| normalize_host(host))
            .collect();
        if bases.is_empty() {
            return Err(ApiError::Blocked("apiHosts 里没有可用地址".to_owned()));
        }
        let http = control_client(&policy, REQUEST_TIMEOUT)
            .map_err(|error| ApiError::Transport(error.to_string()))?;
        Ok(Self {
            http,
            policy,
            hosts: StdMutex::new(Hosts {
                bases,
                current: 0,
                failures: 0,
            }),
            signer,
        })
    }

    fn with_hosts<T>(&self, f: impl FnOnce(&mut Hosts) -> T) -> T {
        let mut hosts = self
            .hosts
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        f(&mut hosts)
    }

    /// 当前正在使用的 host（日志 / 测试用）。
    #[must_use]
    pub fn current_host(&self) -> String {
        self.with_hosts(|hosts| hosts.base().to_owned())
    }

    /// 一次请求，不重试。
    ///
    /// # Errors
    /// 见 [`ApiError`]。
    pub async fn post<B: Serialize + ?Sized, R: DeserializeOwned>(
        &self,
        endpoint: &str,
        body: &B,
    ) -> Result<R, ApiError> {
        let path = format!("{NODE_API_PREFIX}{endpoint}");
        let raw = serde_json::to_vec(body).map_err(|error| ApiError::Decode(error.to_string()))?;
        let base = self.with_hosts(|hosts| hosts.base().to_owned());
        let url = url::Url::parse(&format!("{base}{path}"))
            .map_err(|error| ApiError::Blocked(format!("apiHost 无效: {error}")))?;
        self.policy
            .check_control_url(&url)
            .map_err(|error| ApiError::Blocked(error.to_string()))?;

        let mut request = self
            .http
            .post(url)
            .header(reqwest::header::CONTENT_TYPE, "application/json");
        if let Some((node_id, key)) = &self.signer {
            let headers = sign::sign_request(
                key,
                node_id,
                "POST",
                &path,
                sign::unix_now(),
                &sign::new_nonce(),
                &raw,
            );
            request = request
                .header(sign::HEADER_NODE, headers.node)
                .header(sign::HEADER_TS, headers.ts.to_string())
                .header(sign::HEADER_NONCE, headers.nonce)
                .header(sign::HEADER_SIG, headers.signature);
        }
        let response = match request.body(raw).send().await {
            Ok(response) => response,
            Err(error) => {
                self.with_hosts(Hosts::record_failure);
                return Err(ApiError::Transport(error.to_string()));
            }
        };
        let status = response.status();
        let retry_after = response
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.trim().parse::<u64>().ok())
            .map_or(Duration::from_secs(5), Duration::from_secs)
            .min(MAX_RETRY_AFTER);
        let bytes = match response.bytes().await {
            Ok(bytes) => bytes,
            Err(error) => {
                self.with_hosts(Hosts::record_failure);
                return Err(ApiError::Transport(error.to_string()));
            }
        };

        if status.is_success() {
            self.with_hosts(Hosts::record_success);
            let payload: &[u8] = if bytes.is_empty() { b"{}" } else { &bytes };
            return serde_json::from_slice(payload)
                .map_err(|error| ApiError::Decode(error.to_string()));
        }
        let (code, message) = parse_error_body(&bytes);
        let error = classify(status.as_u16(), code, message, retry_after);
        if matches!(error, ApiError::Server { .. }) {
            self.with_hosts(Hosts::record_failure);
        } else {
            // 服务端明确答复了（哪怕是拒绝），说明这个 host 可达。
            self.with_hosts(Hosts::record_success);
        }
        Err(error)
    }

    /// 带指数退避的请求：只重试 [`ApiError::is_retryable`] 的错误，最多 `attempts` 次。
    ///
    /// # Errors
    /// 不可重试的错误立即返回；重试耗尽返回最后一次的错误。
    pub async fn post_retry<B: Serialize + ?Sized, R: DeserializeOwned>(
        &self,
        endpoint: &str,
        body: &B,
        attempts: u32,
    ) -> Result<R, ApiError> {
        let mut delay = Duration::from_secs(1);
        let mut attempt = 0;
        loop {
            attempt += 1;
            match self.post(endpoint, body).await {
                Ok(value) => return Ok(value),
                Err(error) if error.is_retryable() && attempt < attempts => {
                    let wait = match &error {
                        ApiError::RateLimited(after) => *after,
                        _ => delay,
                    };
                    tracing::warn!(endpoint, attempt, %error, "node api call failed, retrying");
                    tokio::time::sleep(wait).await;
                    delay = (delay * 2).min(Duration::from_secs(30));
                }
                Err(error) => return Err(error),
            }
        }
    }
}

#[derive(serde::Deserialize, Default)]
struct ErrorBody {
    #[serde(default)]
    code: String,
    #[serde(default)]
    message: String,
}

fn parse_error_body(bytes: &[u8]) -> (String, String) {
    match serde_json::from_slice::<ErrorBody>(bytes) {
        Ok(body) => (body.code, body.message),
        Err(_) => (
            String::new(),
            String::from_utf8_lossy(bytes).trim().to_owned(),
        ),
    }
}

fn classify(status: u16, code: String, message: String, retry_after: Duration) -> ApiError {
    match (status, code.as_str()) {
        (401, _) => ApiError::Unauthorized,
        (409, "lease_lost") => ApiError::LeaseLost,
        (422, _) => ApiError::Validation(message),
        (429, _) => ApiError::RateLimited(retry_after),
        (500..=599, _) => ApiError::Server {
            status,
            code,
            message,
        },
        _ => ApiError::Rejected {
            status,
            code,
            message,
        },
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};

    use axum::Router;
    use axum::extract::State;
    use axum::http::{HeaderMap, StatusCode};
    use axum::routing::post;
    use serde_json::{Value, json};

    use super::*;

    #[test]
    fn hosts_are_normalized_to_https_base_urls() {
        assert_eq!(
            normalize_host("api.example.com").as_deref(),
            Some("https://api.example.com")
        );
        assert_eq!(
            normalize_host("https://a.example/").as_deref(),
            Some("https://a.example")
        );
        assert_eq!(
            normalize_host("http://127.0.0.1:8080").as_deref(),
            Some("http://127.0.0.1:8080")
        );
        assert_eq!(normalize_host("  "), None);
    }

    #[test]
    fn status_codes_map_to_contract_errors() {
        let after = Duration::from_secs(7);
        assert!(matches!(
            classify(401, String::new(), String::new(), after),
            ApiError::Unauthorized
        ));
        assert!(matches!(
            classify(409, "lease_lost".into(), String::new(), after),
            ApiError::LeaseLost
        ));
        assert!(matches!(
            classify(409, "other".into(), String::new(), after),
            ApiError::Rejected { .. }
        ));
        assert!(
            matches!(classify(422, "validation".into(), "bad".into(), after), ApiError::Validation(m) if m == "bad")
        );
        assert!(
            matches!(classify(429, String::new(), String::new(), after), ApiError::RateLimited(d) if d == after)
        );
        assert!(classify(503, String::new(), String::new(), after).is_retryable());
        assert!(!classify(404, String::new(), String::new(), after).is_retryable());
        assert!(ApiError::LeaseLost.is_task_gone());
        assert!(!ApiError::Validation(String::new()).is_task_gone());
    }

    fn loopback_policy() -> Arc<Policy> {
        Arc::new(Policy::new(&[], &["127.0.0.0/8".to_owned()], Vec::new()).unwrap())
    }

    async fn spawn(app: Router) -> String {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            if let Err(error) = axum::serve(listener, app).await {
                tracing::warn!(%error, "test server stopped");
            }
        });
        format!("http://{addr}")
    }

    #[tokio::test]
    async fn signed_request_carries_verifiable_headers() {
        let key = SigningKey::from_bytes(&[7u8; 32]);
        let verifying = key.verifying_key();
        let app = Router::new().route(
            "/api/v1/offline-node/heartbeat",
            post(
                move |headers: HeaderMap, body: axum::body::Bytes| async move {
                    let get = |name: &str| {
                        headers
                            .get(name)
                            .and_then(|v| v.to_str().ok())
                            .unwrap_or("")
                            .to_owned()
                    };
                    let ts: i64 = get(sign::HEADER_TS).parse().unwrap_or(0);
                    let text = sign::sign_string(
                        "POST",
                        "/api/v1/offline-node/heartbeat",
                        ts,
                        &get(sign::HEADER_NONCE),
                        &body,
                    );
                    let raw = base64::Engine::decode(
                        &base64::engine::general_purpose::STANDARD,
                        get(sign::HEADER_SIG),
                    )
                    .unwrap_or_default();
                    let sig: Result<[u8; 64], _> = raw.try_into();
                    let ok = sig.is_ok_and(|sig| {
                        verifying
                            .verify_strict(
                                text.as_bytes(),
                                &ed25519_dalek::Signature::from_bytes(&sig),
                            )
                            .is_ok()
                    });
                    axum::Json(json!({"ok": ok, "node": get(sign::HEADER_NODE)}))
                },
            ),
        );
        let base = spawn(app).await;
        let client =
            NodeClient::new(&[base], loopback_policy(), Some(("node-1".to_owned(), key))).unwrap();
        let reply: Value = client
            .post("heartbeat", &json!({"activeTasks": 0}))
            .await
            .unwrap();
        assert_eq!(reply, json!({"ok": true, "node": "node-1"}));
    }

    #[tokio::test]
    async fn three_consecutive_failures_switch_to_the_backup_host() {
        let calls = Arc::new(AtomicU32::new(0));
        let primary = Router::new()
            .route(
                "/api/v1/offline-node/lease",
                post(|State(calls): State<Arc<AtomicU32>>| async move {
                    calls.fetch_add(1, Ordering::SeqCst);
                    StatusCode::BAD_GATEWAY
                }),
            )
            .with_state(calls.clone());
        let backup = Router::new().route(
            "/api/v1/offline-node/lease",
            post(|| async { axum::Json(json!({"tasks": []})) }),
        );
        let (primary, backup) = (spawn(primary).await, spawn(backup).await);
        let client =
            NodeClient::new(&[primary.clone(), backup.clone()], loopback_policy(), None).unwrap();

        for _ in 0..3 {
            let error = client
                .post::<_, Value>("lease", &json!({"free": 1}))
                .await
                .unwrap_err();
            assert!(matches!(error, ApiError::Server { status: 502, .. }));
        }
        assert_eq!(client.current_host(), backup);
        let reply: Value = client.post("lease", &json!({"free": 1})).await.unwrap();
        assert_eq!(reply, json!({"tasks": []}));
        assert_eq!(calls.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn contract_error_bodies_are_classified() {
        let app = Router::new().route(
            "/api/v1/offline-node/progress",
            post(|| async {
                (
                    StatusCode::CONFLICT,
                    axum::Json(json!({"code": "lease_lost", "message": "epoch"})),
                )
            }),
        );
        let base = spawn(app).await;
        let client = NodeClient::new(&[base], loopback_policy(), None).unwrap();
        let error = client
            .post::<_, Value>("progress", &json!({}))
            .await
            .unwrap_err();
        assert!(matches!(error, ApiError::LeaseLost));
        // 明确的业务拒绝不算 host 故障。
        assert_eq!(client.with_hosts(|hosts| hosts.failures), 0);
    }

    #[tokio::test]
    async fn literal_private_api_host_is_refused_before_any_request() {
        let policy = Arc::new(Policy::new(&[], &[], Vec::new()).unwrap());
        let client = NodeClient::new(&["http://169.254.169.254".to_owned()], policy, None).unwrap();
        let error = client
            .post::<_, Value>("heartbeat", &json!({}))
            .await
            .unwrap_err();
        assert!(matches!(error, ApiError::Blocked(_)));
    }
}
