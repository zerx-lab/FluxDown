//! 探测任务（`mode = "probe"`，设计 §5.1）：判断源站从本节点所在区域取回的速度，结果写 `probe-result`。
//!
//! - HTTP 吞吐探测：Range `0-8MiB`，总共 10s；经本机 SOCKS5 出口，连接期校验与真实取源一致。
//! - HTTP 可达探测（租约 `probe = "reach"`）：只对来源**源站根**（`{scheme}://{host}[:port]/`）发一个 `HEAD`，
//!   不带路径、查询，更不带任何请求上下文（Cookie / 头 / 请求体）：它只回答「这个区域的出口连不连得上源站」，
//!   凭据不该经过探测路径。经本机 SOCKS5 出口、不跟随重定向、总共 10s；收到任何 HTTP 应答即可达，
//!   上报从发出请求到收到响应头的 `rttMs`，不报速度。
//! - BT：经节点共享的 BT 会话加一个只取开头几个 piece 的窗口种子（磁力先解析元数据），最多 30s；30s 内收到数据
//!   即视为可连通，速度取平均值。

use std::time::{Duration, Instant};

use futures_util::StreamExt as _;
use reqwest::Url;

use crate::fetch::{Prepared, TaskEnv, cleanup, prepare};
use crate::http_source::transport_text;
use crate::wire::{Empty, LeasedTask, ProbeResultRequest};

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
        // reqwest 默认把上一跳完整地址写进 Referer：签名会交给第三方，防盗链 CDN 还会回 403（#1532）。
        .referer(false)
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

/// BT 探测：探测目录与租约任务同名，结束后整个删掉。
async fn probe_bt(env: &TaskEnv, task_id: &str, input: crate::bt_relay::BtInput) -> ProbeOutcome {
    let root = env.task_dir(task_id);
    let start = Instant::now();
    let deadline = tokio::time::Instant::now() + BT_PROBE_TIMEOUT;
    let outcome = crate::bt_relay::probe(env, input, &root, HTTP_PROBE_BYTES, deadline).await;
    cleanup(&root).await;
    match outcome {
        Ok(0) => ProbeOutcome::failed("30 秒内没有收到任何数据"),
        Ok(received) => ProbeOutcome {
            ok: true,
            mbps: Some(mbps(received, start.elapsed())),
            rtt_ms: None,
            error: None,
        },
        Err(error) => ProbeOutcome::failed(error),
    }
}

/// 运行一个探测任务并回报结果。
pub async fn run_probe(env: TaskEnv, leased: LeasedTask) {
    let outcome = match prepare(&leased) {
        Ok(Prepared::Http { url, .. }) if leased.is_reach_probe() => {
            reach_probe(&url, &env.socks.proxy_url()).await
        }
        Ok(Prepared::Http { url, .. }) => probe_http(&url, &env.socks.proxy_url()).await,
        Ok(Prepared::Bt(input)) => probe_bt(&env, &leased.task_id, input).await,
        Err(reason) => ProbeOutcome::failed(reason.to_string()),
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
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    use tokio::net::{TcpListener, TcpStream};

    use super::*;

    /// 应答一条 SOCKS5 隧道：`openlist.test` 302 到 `cdn.example`，后者像防盗链 CDN 一样拒绝任何 Referer。
    /// 返回 `(目标主机, 小写的请求头)`。
    async fn answer_tunnel(mut stream: TcpStream) -> (String, String) {
        let mut greeting = [0u8; 2];
        stream.read_exact(&mut greeting).await.unwrap();
        let mut methods = vec![0u8; usize::from(greeting[1])];
        stream.read_exact(&mut methods).await.unwrap();
        stream.write_all(&[5, 0]).await.unwrap();

        // VER CMD RSV ATYP LEN，`socks5h` 的目标是域名（ATYP = 3）；域名后跟 2 字节端口。
        let mut connect = [0u8; 5];
        stream.read_exact(&mut connect).await.unwrap();
        assert_eq!(connect[3], 3);
        let mut target = vec![0u8; usize::from(connect[4]) + 2];
        stream.read_exact(&mut target).await.unwrap();
        target.truncate(usize::from(connect[4]));
        let host = String::from_utf8(target).unwrap();
        stream
            .write_all(&[5, 0, 0, 1, 0, 0, 0, 0, 0, 0])
            .await
            .unwrap();

        let mut head = Vec::new();
        while !head.ends_with(b"\r\n\r\n") {
            head.push(stream.read_u8().await.unwrap());
        }
        let head = String::from_utf8(head).unwrap().to_ascii_lowercase();
        let response = if host == "openlist.test" {
            "HTTP/1.1 302 Found\r\nLocation: http://cdn.example/file\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        } else if head.contains("\r\nreferer:") {
            "HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        } else {
            "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes 0-3/4\r\nContent-Length: 4\r\nConnection: close\r\n\r\ndata"
        };
        stream.write_all(response.as_bytes()).await.unwrap();
        (host, head)
    }

    #[tokio::test]
    async fn http_probe_sends_no_referer_across_a_cross_site_redirect() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_url = format!("socks5h://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        let server = tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                let request = answer_tunnel(stream).await;
                log.lock().unwrap().push(request);
            }
        });

        let outcome = probe_http("http://openlist.test/d/file?sign=secret", &proxy_url).await;
        server.abort();

        assert!(outcome.ok, "{outcome:?}");
        let seen = seen.lock().unwrap();
        let hosts: Vec<_> = seen.iter().map(|(host, _)| host.as_str()).collect();
        assert_eq!(hosts, ["openlist.test", "cdn.example"]);
        assert!(!seen[1].1.contains("\r\nreferer:"), "{}", seen[1].1);
    }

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
