//! 探测任务（`mode = "probe"`，设计 §5.1）：判断源站从本节点所在区域取回的速度，结果写 `probe-result`。
//!
//! - HTTP 吞吐探测：Range `0-8MiB`，总共 10s；经本机 SOCKS5 出口，连接期校验与真实取源一致。
//! - HTTP 可达探测（租约 `probe = "reach"`）：只对来源**源站根**（`{scheme}://{host}[:port]/`）发一个 `HEAD`，
//!   不带路径、查询，更不带任何请求上下文（Cookie / 头 / 请求体）：它只回答「这个区域的出口连不连得上源站」，
//!   凭据不该经过探测路径。经本机 SOCKS5 出口、不跟随重定向、总共 10s；收到任何 HTTP 应答即可达，
//!   上报从发出请求到收到响应头的 `rttMs`，不报速度。
//! - BT：用内嵌引擎起一个任务，最多 30s；30s 内收到数据即视为可连通，速度取窗口平均值。

use std::time::{Duration, Instant};

use futures_util::StreamExt as _;
use reqwest::Url;

use crate::fetch::{TaskEnv, cleanup, prepare};
use crate::http_source::transport_text;
use crate::wire::{Empty, LeasedTask, ProbeResultRequest, SourceKind};

pub const HTTP_PROBE_BYTES: u64 = 8 * 1024 * 1024;
pub const HTTP_PROBE_TIMEOUT: Duration = Duration::from_secs(10);
pub const BT_PROBE_TIMEOUT: Duration = Duration::from_secs(30);
const USER_AGENT: &str = concat!("FluxDown-OfflineWorker/", env!("CARGO_PKG_VERSION"));

/// 探测结论。
#[derive(Clone, Debug, PartialEq)]
pub struct ProbeOutcome {
    pub ok: bool,
    pub mbps: Option<f64>,
    /// 可达探测的往返时间（毫秒）；吞吐探测没有。
    pub rtt_ms: Option<u64>,
    pub error: Option<String>,
}

impl ProbeOutcome {
    fn failed(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            mbps: None,
            rtt_ms: None,
            error: Some(error.into()),
        }
    }
}

#[allow(clippy::cast_precision_loss)]
fn mbps(bytes: u64, elapsed: Duration) -> f64 {
    let seconds = elapsed.as_secs_f64().max(0.001);
    bytes as f64 * 8.0 / seconds / 1_000_000.0
}

/// HTTP Range 探测。`proxy_url` 是本机 SOCKS5 出口。
pub async fn probe_http(url: &str, proxy_url: &str) -> ProbeOutcome {
    let proxy = match reqwest::Proxy::all(proxy_url) {
        Ok(proxy) => proxy,
        Err(error) => return ProbeOutcome::failed(format!("代理配置无效: {error}")),
    };
    let client = match reqwest::Client::builder()
        .proxy(proxy)
        .redirect(reqwest::redirect::Policy::limited(5))
        .connect_timeout(HTTP_PROBE_TIMEOUT)
        .user_agent(USER_AGENT)
        .build()
    {
        Ok(client) => client,
        Err(error) => return ProbeOutcome::failed(format!("HTTP 客户端构造失败: {error}")),
    };
    let start = Instant::now();
    let deadline = tokio::time::Instant::now() + HTTP_PROBE_TIMEOUT;
    let range = format!("bytes=0-{}", HTTP_PROBE_BYTES - 1);
    let response = match tokio::time::timeout_at(
        deadline,
        client.get(url).header(reqwest::header::RANGE, range).send(),
    )
    .await
    {
        Ok(Ok(response)) => response,
        Ok(Err(error)) => return ProbeOutcome::failed(format!("请求失败: {error}")),
        Err(_) => return ProbeOutcome::failed("10 秒内没有收到响应头"),
    };
    if !response.status().is_success() {
        return ProbeOutcome::failed(format!("HTTP {}", response.status()));
    }
    let mut stream = response.bytes_stream();
    let mut received = 0u64;
    while received < HTTP_PROBE_BYTES {
        match tokio::time::timeout_at(deadline, stream.next()).await {
            Ok(Some(Ok(chunk))) => received += chunk.len() as u64,
            Ok(Some(Err(error))) => {
                if received == 0 {
                    return ProbeOutcome::failed(format!("读取响应失败: {error}"));
                }
                break;
            }
            Ok(None) | Err(_) => break,
        }
    }
    if received == 0 {
        return ProbeOutcome::failed("没有收到任何数据");
    }
    ProbeOutcome {
        ok: true,
        mbps: Some(mbps(received, start.elapsed())),
        rtt_ms: None,
        error: None,
    }
}

/// 来源地址的源站根：去掉用户信息、路径、查询与片段，只留 `{scheme}://{host}[:port]/`。
fn origin_root(url: &str) -> Result<Url, String> {
    let mut origin = Url::parse(url.trim()).map_err(|error| format!("来源地址无效: {error}"))?;
    if !matches!(origin.scheme(), "http" | "https") || origin.host().is_none() {
        return Err("HTTP 来源只接受带主机的 http(s) 地址".to_owned());
    }
    origin.set_path("/");
    origin.set_query(None);
    origin.set_fragment(None);
    origin
        .set_username("")
        .and_then(|()| origin.set_password(None))
        .map_err(|()| "来源地址无法去掉用户信息".to_owned())?;
    Ok(origin)
}

/// HTTP 可达探测：对源站根发 `HEAD`，任何 HTTP 应答都算可达。`proxy_url` 是本机 SOCKS5 出口。
pub async fn reach_probe(url: &str, proxy_url: &str) -> ProbeOutcome {
    let origin = match origin_root(url) {
        Ok(origin) => origin,
        Err(reason) => return ProbeOutcome::failed(reason),
    };
    let proxy = match reqwest::Proxy::all(proxy_url) {
        Ok(proxy) => proxy,
        Err(error) => return ProbeOutcome::failed(format!("代理配置无效: {error}")),
    };
    let client = match reqwest::Client::builder()
        .proxy(proxy)
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(HTTP_PROBE_TIMEOUT)
        .user_agent(USER_AGENT)
        .build()
    {
        Ok(client) => client,
        Err(error) => return ProbeOutcome::failed(format!("HTTP 客户端构造失败: {error}")),
    };
    let start = Instant::now();
    match tokio::time::timeout(HTTP_PROBE_TIMEOUT, client.head(origin).send()).await {
        Ok(Ok(_response)) => ProbeOutcome {
            ok: true,
            mbps: None,
            rtt_ms: Some(u64::try_from(start.elapsed().as_millis()).unwrap_or(u64::MAX)),
            error: None,
        },
        Ok(Err(error)) => ProbeOutcome::failed(format!("请求失败: {}", transport_text(error))),
        Err(_) => ProbeOutcome::failed("10 秒内没有收到响应"),
    }
}

/// BT 探测：起一个引擎任务，窗口内有数据到达即成功。
async fn probe_bt(env: &TaskEnv, leased: &LeasedTask) -> ProbeOutcome {
    let save_dir = env.host.task_dir(&leased.task_id);
    let prepared = match prepare(leased, &save_dir) {
        Ok(prepared) => prepared,
        Err(reason) => return ProbeOutcome::failed(reason.to_string()),
    };
    if let Err(error) = tokio::fs::create_dir_all(&save_dir).await {
        return ProbeOutcome::failed(format!("创建探测目录失败: {error}"));
    }
    let id = match env.host.create(prepared.spec).await {
        Ok(id) => id,
        Err(error) => return ProbeOutcome::failed(error.to_string()),
    };
    let outcome = watch_bt(env, &id).await;
    cleanup(env, Some(id), &save_dir).await;
    outcome
}

async fn watch_bt(env: &TaskEnv, id: &str) -> ProbeOutcome {
    let start = Instant::now();
    let mut downloaded = 0u64;
    let mut ticker = tokio::time::interval(Duration::from_millis(500));
    while start.elapsed() < BT_PROBE_TIMEOUT {
        tokio::select! {
            _ = ticker.tick() => {}
            () = env.cancel.cancelled() => return ProbeOutcome::failed("worker 正在退出"),
        }
        match env.host.db().load_task_by_id(id).await {
            Ok(Some(task)) => {
                if task.status == 4 {
                    return ProbeOutcome::failed(task.error_message);
                }
                downloaded = u64::try_from(task.downloaded_bytes).unwrap_or(0);
                if downloaded >= HTTP_PROBE_BYTES || task.status == 3 {
                    break;
                }
            }
            Ok(None) => return ProbeOutcome::failed("引擎里找不到探测任务"),
            Err(error) => tracing::warn!(%error, "probe snapshot failed"),
        }
    }
    if downloaded == 0 {
        return ProbeOutcome::failed("30 秒内没有收到任何数据");
    }
    ProbeOutcome {
        ok: true,
        mbps: Some(mbps(downloaded, start.elapsed())),
        rtt_ms: None,
        error: None,
    }
}

/// 运行一个探测任务并回报结果。
pub async fn run_probe(env: TaskEnv, leased: LeasedTask) {
    let outcome = match leased.source.kind {
        SourceKind::Http => match prepare(&leased, std::path::Path::new("")) {
            Ok(prepared) if leased.is_reach_probe() => {
                reach_probe(&prepared.spec.url, &env.socks.proxy_url()).await
            }
            Ok(prepared) => probe_http(&prepared.spec.url, &env.socks.proxy_url()).await,
            Err(reason) => ProbeOutcome::failed(reason.to_string()),
        },
        SourceKind::Magnet | SourceKind::Torrent => probe_bt(&env, &leased).await,
    };
    tracing::info!(task = %leased.task_id, ok = outcome.ok, mbps = ?outcome.mbps, rtt_ms = ?outcome.rtt_ms, "probe finished");
    let request = ProbeResultRequest {
        task_id: &leased.task_id,
        lease_epoch: leased.lease_epoch,
        ok: outcome.ok,
        mbps: outcome.mbps,
        rtt_ms: outcome.rtt_ms,
        error: outcome.error.as_deref(),
    };
    match env
        .client
        .post_retry::<_, Empty>("probe-result", &request, 5)
        .await
    {
        Ok(_) => {}
        Err(error) if error.is_task_gone() => {
            tracing::warn!(task = %leased.task_id, "probe result skipped: lease already gone");
        }
        Err(error) => tracing::warn!(task = %leased.task_id, %error, "probe result report failed"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origin_root_keeps_only_scheme_host_and_port() {
        let root =
            origin_root("https://user:pw@dl.example.com:8443/a/b.bin?token=SECRET#frag").unwrap();
        assert_eq!(root.as_str(), "https://dl.example.com:8443/");
        let plain = origin_root(" http://203.0.113.7/x ").unwrap();
        assert_eq!(plain.as_str(), "http://203.0.113.7/");
    }

    #[test]
    fn origin_root_rejects_non_http_sources() {
        assert!(origin_root("ftp://example.com/a").is_err());
        assert!(origin_root("magnet:?xt=urn:btih:abc").is_err());
        assert!(origin_root("not a url").is_err());
    }
}
