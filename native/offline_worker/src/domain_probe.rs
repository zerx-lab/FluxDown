//! 交付域名探测：服务端经心跳下发 `domainProbes`，worker 对每个 URL 发一次
//! `Range: bytes=0-(expectBytes-1)` 的 GET（不用 HEAD），记录状态码、首字节耗时与吞吐，
//! 再用 `domain-probe-result` 一次性回报。
//!
//! 探测流量属于 worker 自身流量（与分片上传同一套控制流量校验），所以交付域名解析到同区
//! 内网 VIP 时按 `allowPlatform` 放行；探测结果只描述「从这个节点的网络位置看，该域名是否可用」。

use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt as _;

use crate::api::NodeClient;
use crate::ssrf::Policy;
use crate::wire::{DomainProbeResult, DomainProbeResultRequest, DomainProbeTask, Empty};

/// 单个域名探测的总超时（含建连、首字节与读完约定字节数）。
pub const PROBE_TIMEOUT: Duration = Duration::from_secs(30);
/// 单个探测最多读取的字节数；服务端下发的 `expectBytes` 超过它按它算。
pub const MAX_PROBE_BYTES: u64 = 64 * 1024 * 1024;
/// 一轮最多探测的域名数（防止下发异常的清单让节点长时间占用带宽）。
pub const MAX_PROBES_PER_ROUND: usize = 16;
const USER_AGENT: &str = concat!("FluxDown-OfflineWorker/", env!("CARGO_PKG_VERSION"));

#[allow(clippy::cast_precision_loss)]
fn mbps(bytes: u64, elapsed: Duration) -> f64 {
    let seconds = elapsed.as_secs_f64().max(0.001);
    bytes as f64 * 8.0 / seconds / 1_000_000.0
}

fn millis(elapsed: Duration) -> u64 {
    u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX)
}

fn failure(
    domain_id: &str,
    status: Option<u16>,
    ttfb: Option<u64>,
    error: String,
) -> DomainProbeResult {
    DomainProbeResult {
        domain_id: domain_id.to_owned(),
        ok: false,
        status_code: status,
        ttfb_ms: ttfb,
        mbps: None,
        error: Some(error),
    }
}

/// 探测一个域名。任何失败都落成 `ok = false` 的结果，不向上抛错。
pub async fn probe_one(
    http: &reqwest::Client,
    policy: &Policy,
    task: &DomainProbeTask,
) -> DomainProbeResult {
    let id = task.domain_id.as_str();
    let url = match url::Url::parse(&task.url) {
        Ok(url) => url,
        Err(error) => return failure(id, None, None, format!("探测地址无效: {error}")),
    };
    if let Err(error) = policy.check_control_url(&url) {
        return failure(id, None, None, error.to_string());
    }
    let expect = task.expect_bytes.clamp(1, MAX_PROBE_BYTES);
    let started = Instant::now();
    let response = match http
        .get(url)
        .header(reqwest::header::RANGE, format!("bytes=0-{}", expect - 1))
        .header(reqwest::header::USER_AGENT, USER_AGENT)
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => return failure(id, None, None, format!("请求失败: {error}")),
    };
    let ttfb = started.elapsed();
    let status = response.status().as_u16();
    if !matches!(status, 200 | 206) {
        return failure(
            id,
            Some(status),
            Some(millis(ttfb)),
            format!("HTTP {status}"),
        );
    }
    let body_started = Instant::now();
    let mut received = 0u64;
    let mut stream = response.bytes_stream();
    while received < expect {
        match stream.next().await {
            Some(Ok(chunk)) => received = received.saturating_add(chunk.len() as u64),
            Some(Err(error)) => {
                return failure(
                    id,
                    Some(status),
                    Some(millis(ttfb)),
                    format!("读取响应失败（已收 {received} 字节）: {error}"),
                );
            }
            None => break,
        }
    }
    let received = received.min(expect);
    if received < expect {
        return failure(
            id,
            Some(status),
            Some(millis(ttfb)),
            format!("响应不完整：期望 {expect} 字节，实收 {received} 字节"),
        );
    }
    DomainProbeResult {
        domain_id: id.to_owned(),
        ok: true,
        status_code: Some(status),
        ttfb_ms: Some(millis(ttfb)),
        mbps: Some(mbps(received, body_started.elapsed())),
        error: None,
    }
}

/// 依次探测（不并发，免得互相抢带宽、扭曲吞吐），然后一次性回报。
pub async fn run(
    client: &NodeClient,
    http: &reqwest::Client,
    policy: &Arc<Policy>,
    tasks: Vec<DomainProbeTask>,
) {
    let mut results = Vec::with_capacity(tasks.len().min(MAX_PROBES_PER_ROUND));
    for task in tasks.iter().take(MAX_PROBES_PER_ROUND) {
        let result = probe_one(http, policy, task).await;
        tracing::debug!(domain = %task.domain_id, ok = result.ok, status = ?result.status_code, "domain probed");
        results.push(result);
    }
    if results.is_empty() {
        return;
    }
    let request = DomainProbeResultRequest { results: &results };
    match client
        .post_retry::<_, Empty>("domain-probe-result", &request, 3)
        .await
    {
        Ok(_) => tracing::info!(count = results.len(), "domain probe results reported"),
        Err(error) => tracing::warn!(%error, "domain probe report failed"),
    }
}

#[cfg(test)]
mod tests {
    use axum::Router;
    use axum::body::Body;
    use axum::http::{HeaderMap, StatusCode};
    use axum::response::{IntoResponse, Response};
    use axum::routing::get;

    use super::*;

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

    fn task(base: &str, path: &str, expect: u64) -> DomainProbeTask {
        DomainProbeTask {
            domain_id: "d1".to_owned(),
            url: format!("{base}{path}"),
            expect_bytes: expect,
        }
    }

    /// 按 `Range: bytes=0-N` 回 206 与恰好 N+1 字节。
    async fn ranged(headers: HeaderMap) -> Response {
        let end: usize = headers
            .get(reqwest::header::RANGE)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("bytes=0-"))
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        (StatusCode::PARTIAL_CONTENT, Body::from(vec![7u8; end + 1])).into_response()
    }

    #[tokio::test]
    async fn range_get_of_the_expected_size_is_ok_with_timings() {
        let base = spawn(Router::new().route("/canary", get(ranged))).await;
        let policy = loopback_policy();
        let http = crate::api::control_client(&policy, PROBE_TIMEOUT).unwrap();
        let result = probe_one(&http, &policy, &task(&base, "/canary", 4096)).await;
        assert!(result.ok, "{result:?}");
        assert_eq!(result.status_code, Some(206));
        assert!(result.ttfb_ms.is_some());
        assert!(result.mbps.is_some_and(|value| value > 0.0));
        assert_eq!(result.error, None);
    }

    #[tokio::test]
    async fn non_success_status_and_short_bodies_are_failures() {
        let app = Router::new()
            .route("/gone", get(|| async { StatusCode::FORBIDDEN }))
            .route(
                "/short",
                get(|| async { (StatusCode::PARTIAL_CONTENT, Body::from(vec![1u8; 10])) }),
            );
        let base = spawn(app).await;
        let policy = loopback_policy();
        let http = crate::api::control_client(&policy, PROBE_TIMEOUT).unwrap();

        let forbidden = probe_one(&http, &policy, &task(&base, "/gone", 100)).await;
        assert!(!forbidden.ok);
        assert_eq!(forbidden.status_code, Some(403));
        assert_eq!(forbidden.mbps, None);
        assert_eq!(forbidden.error.as_deref(), Some("HTTP 403"));

        let short = probe_one(&http, &policy, &task(&base, "/short", 100)).await;
        assert!(!short.ok);
        assert_eq!(short.status_code, Some(206));
        assert!(short.error.is_some_and(|text| text.contains("不完整")));
    }

    #[tokio::test]
    async fn forbidden_addresses_are_refused_before_any_request() {
        let policy = Arc::new(Policy::new(&[], &[], Vec::new()).unwrap());
        let http = crate::api::control_client(&policy, PROBE_TIMEOUT).unwrap();
        let result = probe_one(
            &http,
            &policy,
            &task("http://169.254.169.254", "/latest", 10),
        )
        .await;
        assert!(!result.ok);
        assert_eq!(result.status_code, None);
        let invalid = probe_one(&http, &policy, &task("not a url", "", 10)).await;
        assert!(!invalid.ok);
    }
}
