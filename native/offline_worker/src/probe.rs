//! 探测任务（`mode = "probe"`，设计 §5.1）：判断源站从本节点所在区域取回的速度，结果写 `probe-result`。
//!
//! - HTTP：Range `0-8MiB`，总共 10s；经本机 SOCKS5 出口，连接期校验与真实取源一致。
//! - BT：用内嵌引擎起一个任务，最多 30s；30s 内收到数据即视为可连通，速度取窗口平均值。

use std::time::{Duration, Instant};

use futures_util::StreamExt as _;

use crate::fetch::{TaskEnv, cleanup, prepare};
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
    pub error: Option<String>,
}

impl ProbeOutcome {
    fn failed(error: impl Into<String>) -> Self {
        Self {
            ok: false,
            mbps: None,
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
        error: None,
    }
}

/// BT 探测：起一个引擎任务，窗口内有数据到达即成功。
async fn probe_bt(env: &TaskEnv, leased: &LeasedTask) -> ProbeOutcome {
    let save_dir = env.host.task_dir(&leased.task_id);
    let prepared = match prepare(leased, &save_dir) {
        Ok(prepared) => prepared,
        Err(reason) => return ProbeOutcome::failed(reason),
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
        error: None,
    }
}

/// 运行一个探测任务并回报结果。
pub async fn run_probe(env: TaskEnv, leased: LeasedTask) {
    let outcome = match leased.source.kind {
        SourceKind::Http => match prepare(&leased, std::path::Path::new("")) {
            Ok(prepared) => probe_http(&prepared.spec.url, &env.socks.proxy_url()).await,
            Err(reason) => ProbeOutcome::failed(reason),
        },
        SourceKind::Magnet | SourceKind::Torrent => probe_bt(&env, &leased).await,
    };
    tracing::info!(task = %leased.task_id, ok = outcome.ok, mbps = ?outcome.mbps, "probe finished");
    let request = ProbeResultRequest {
        task_id: &leased.task_id,
        lease_epoch: leased.lease_epoch,
        ok: outcome.ok,
        mbps: outcome.mbps,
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
