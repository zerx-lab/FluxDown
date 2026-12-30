//! HTTP 客户端的构造：代理、UA、TLS、网卡绑定与超时。

use crate::error::DownloadError;
use crate::logger::log_info;
use crate::logger::log_warn;
use crate::proxy_config::CONNECTIVITY_CHECK_URLS;
use crate::proxy_config::PROXY_TLS_ENDPOINT_HINT;
use crate::proxy_config::ProxyConfig;
use crate::proxy_config::ProxyMode;
use crate::proxy_config::ProxyType;
use crate::proxy_config::is_proxy_tls_handshake_failure;
use crate::tls::HttpVersion;
use reqwest::Client;
use reqwest::ClientBuilder;
use reqwest::cookie::{CookieStore, Jar};
use reqwest::header::HeaderValue;
use std::net::IpAddr;
use std::net::Ipv4Addr;
use std::net::Ipv6Addr;
use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::LazyLock;
use std::time::Duration;

/// Default User-Agent for HTTP requests.
///
/// Uses a neutral download-manager identifier instead of a browser UA.
///
/// **Why not Chrome UA?**  Cloudflare's Bot Management compares the TLS
/// fingerprint (JA3/JA4) against the declared User-Agent.  rustls produces a
/// JA3 fingerprint that does not match Chrome's.  When a non-browser TLS
/// fingerprint is paired with a Chrome UA, Cloudflare flags the request as
/// bot traffic and returns 403/404 — this breaks downloads from any CDN
/// behind Cloudflare (e.g. JetBrains' `download-cdn.clf.jetbrains.com.cn`).
///
/// When the browser extension captures a download it passes the real browser
/// UA via `extra_headers`.  That UA is applied on the first attempt; when the
/// probe hits a bot challenge (`cf-mitigated: challenge`, which Cloudflare may
/// send as 403 *or* 404) the retry explicitly sends `DEFAULT_UA`, overriding
/// both the extension UA and any browser-like task/queue/global UA (see
/// [`resolve_file_info`]).
///
/// **Version rule（同 aria2 的 `aria2/<版本>`）**：release 构建为
/// `FluxDown/<产品版本>`（build.rs 注入 `FLUXDOWN_APP_VERSION`，缺省 crate 版本），
/// debug 构建固定 `FluxDown/1.0`。
pub(crate) const DEFAULT_UA: &str = if cfg!(debug_assertions) {
    "FluxDown/1.0"
} else {
    concat!("FluxDown/", env!("FLUXDOWN_APP_VERSION"))
};

/// Build a properly configured HTTP client with strict TLS certificate validation.
///
/// When `proxy_config` specifies a proxy, it is injected into the client builder.
/// - `ProxyMode::None`   → explicit `no_proxy()` to disable env-var proxies
/// - `ProxyMode::System`  → auto-detect from Windows registry / environment
/// - `ProxyMode::Manual`  → user-specified proxy URL (HTTP/HTTPS/SOCKS4/SOCKS5)
///
/// A nonblank `user_agent` overrides the built-in download manager UA.
pub fn build_client(
    proxy_config: &crate::proxy_config::ProxyConfig,
    user_agent: &str,
) -> Result<Client, DownloadError> {
    build_client_with_tls_policy(proxy_config, user_agent, false)
}

/// 构建【钉定 IP】的下载 client：与 [`build_client_with_tls_policy`] 完全同参
/// 装配（代理/UA/TLS 语义逐项继承），仅额外把 `host` 的 DNS 解析钉定到
/// `ip`（reqwest `.resolve()`）。SNI 与 Host 头保持域名不变，TLS 证书照常
/// 严格校验——伪造节点拿不到该域名的有效证书，这是多节点完整性的锚。
/// 重定向到【其他 host】时钉定不生效（按系统 DNS 解析），行为与现状一致。
///
/// `SocketAddr` 的端口传 0：DNS 覆盖没有端口概念，实际端口取自请求 URL
/// （reqwest 文档明确忽略此处端口）。
pub fn build_pinned_client(
    proxy_config: &crate::proxy_config::ProxyConfig,
    user_agent: &str,
    ignore_tls_errors: bool,
    host: &str,
    ip: std::net::IpAddr,
) -> Result<Client, DownloadError> {
    build_client_inner(
        proxy_config,
        user_agent,
        ignore_tls_errors,
        ClientRoute::Pinned { host, ip },
        HttpVersion::Http1,
    )
}

/// 构建出口绑定到指定网卡的直连下载 client（多网卡聚合的额外链路）。与
/// [`build_client_with_tls_policy`] 同参装配（UA/TLS/池参数逐项一致、恒不走
/// 代理），仅追加出口绑定与按链路地址族过滤的 DNS 解析，见
/// [`crate::multi_nic`]「出口绑定」。
pub fn build_link_client(
    user_agent: &str,
    ignore_tls_errors: bool,
    link: &LinkBinding,
) -> Result<Client, DownloadError> {
    build_client_inner(
        &crate::proxy_config::ProxyConfig::default(),
        user_agent,
        ignore_tls_errors,
        ClientRoute::Link(link),
        HttpVersion::Http1,
    )
}

/// Build a download client with an explicit per-task TLS certificate policy.
///
/// `ignore_tls_errors` must only come from an explicit user choice for the
/// current task. The secure default is enforced by [`build_client`].
pub fn build_client_with_tls_policy(
    proxy_config: &crate::proxy_config::ProxyConfig,
    user_agent: &str,
    ignore_tls_errors: bool,
) -> Result<Client, DownloadError> {
    build_client_inner(
        proxy_config,
        user_agent,
        ignore_tls_errors,
        ClientRoute::Default,
        HttpVersion::Http1,
    )
}

/// 与 [`build_client_with_tls_policy`] 同参装配，但 ALPN 同时提供 `h2` 与 `http/1.1`、
/// 由服务端选择。供 HLS 这类「浏览器经 HTTP/2 拉取大量小分片」的下载使用：带浏览器 UA
/// 却只说 HTTP/1.1 的客户端会被 Cloudflare 等反爬判为机器人直接 403。
pub(crate) fn build_http2_client(
    proxy_config: &crate::proxy_config::ProxyConfig,
    user_agent: &str,
    ignore_tls_errors: bool,
) -> Result<Client, DownloadError> {
    build_client_inner(
        proxy_config,
        user_agent,
        ignore_tls_errors,
        ClientRoute::Default,
        HttpVersion::Any,
    )
}

/// client 的出口/解析定制（除此之外所有构建产物逐字节相同）。
pub(crate) enum ClientRoute<'a> {
    /// 系统 DNS + 系统路由。
    Default,
    /// DNS 钉定到 `ip`（多 CDN 节点池的 pinned client）。
    Pinned { host: &'a str, ip: std::net::IpAddr },
    /// 出口绑定到指定网卡（多网卡聚合的额外链路）。
    Link(&'a LinkBinding),
}

/// 共享装配核心：[`build_client_with_tls_policy`]、[`build_http2_client`]、
/// [`build_pinned_client`] 与 [`build_link_client`] 的唯一实现体。`route` 只追加 DNS
/// 钉定或出口绑定、`http` 只决定 ALPN 与 hyper 协议，其余配置逐字节相同
/// （代理/UA/TLS/池参数绝不允许分叉）。
pub(crate) fn build_client_inner(
    proxy_config: &crate::proxy_config::ProxyConfig,
    user_agent: &str,
    ignore_tls_errors: bool,
    route: ClientRoute<'_>,
    http: HttpVersion,
) -> Result<Client, DownloadError> {
    // 下载 client 关闭 reqwest 自动跟随、挂共享 cookie jar：重定向由
    // `http_request::HttpRequest::send` 逐跳按凭据作用域重建请求头。
    let mut builder = configure_download_client(
        client_builder_for(proxy_config, user_agent, ignore_tls_errors, http)?,
        ignore_tls_errors,
    );
    if !ignore_tls_errors && http == HttpVersion::Http1 {
        builder = builder.fluxdown_legacy_tls();
    }

    // --- DNS 钉定（多 CDN 节点池）/ 出口绑定（多网卡聚合）---
    match route {
        ClientRoute::Default => {}
        ClientRoute::Pinned { host, ip } => {
            builder = builder.resolve(host, std::net::SocketAddr::new(ip, 0));
        }
        ClientRoute::Link(link) => {
            builder = bind_to_link(builder, link);
        }
    }

    Ok(builder.build()?)
}

/// 引擎对外 HTTPS client 的起点：显式选 rustls 后端，挂上进程共享的 TLS 配置
/// （[`crate::tls`]：根证书库全进程一份，不再每建一个 client 读一次系统钥匙串）。
///
/// 不能依赖 reqwest 的默认后端：Windows 桌面包把 agent（reqwest 默认 features 含
/// native-tls）与 daemon 同一次编译，feature 合并后默认后端是 schannel，ClientHello
/// 不带 `status_request` 与 ALPN，部分 Cloudflare WAF 直接 403（#1072）。rustls 恒带
/// `status_request`，ALPN 按 `http` 设置（[`HttpVersion::Http1`] 时为 `http/1.1`）。
///
/// `http` 同时决定 hyper 协议与 ALPN，调用方不得再自行 `http1_only()`；共享配置里已含证书
/// 校验档位，`danger_accept_invalid_certs` 对它无效——`ignore_tls_errors` 只能来自用户对
/// 单个任务的显式选择。
pub(crate) fn client_builder(http: HttpVersion, ignore_tls_errors: bool) -> reqwest::ClientBuilder {
    let builder = match http {
        HttpVersion::Http1 => Client::builder().http1_only(),
        HttpVersion::Any => Client::builder(),
    };
    match crate::tls::client_config(http, ignore_tls_errors) {
        Ok(config) => builder.use_preconfigured_tls(config),
        Err(reason) => {
            // 系统根证书库损坏：交回 reqwest 自行装配，同样的错误在 `build()` 时如实返回。
            log_warn!("[tls] shared client config unavailable: {reason}");
            builder
                .use_rustls_tls()
                .danger_accept_invalid_certs(ignore_tls_errors)
        }
    }
}

/// 共享 HTTP 客户端装配；调用方可追加自己的超时与重定向守卫后再构建。
pub(crate) fn build_client_builder(
    proxy_config: &crate::proxy_config::ProxyConfig,
    user_agent: &str,
    ignore_tls_errors: bool,
) -> Result<reqwest::ClientBuilder, DownloadError> {
    client_builder_for(
        proxy_config,
        user_agent,
        ignore_tls_errors,
        HttpVersion::Http1,
    )
}

pub(crate) fn client_user_agent(configured: &str) -> &str {
    if configured.trim().is_empty() {
        DEFAULT_UA
    } else {
        configured
    }
}

pub(crate) fn client_builder_for(
    proxy_config: &crate::proxy_config::ProxyConfig,
    user_agent: &str,
    ignore_tls_errors: bool,
    http: HttpVersion,
) -> Result<reqwest::ClientBuilder, DownloadError> {
    use crate::proxy_config::{ProxyMode, detect_system_proxy};

    // TLS defaults to strict verification. Only a task whose confirmation dialog explicitly
    // enabled the insecure option reaches `true` here. This accepts expired/self-signed/
    // hostname-mismatched certificates and also permits undetectable HTTPS interception by
    // a MITM proxy.
    //
    // HTTP version — download clients default to HTTP/1.1:
    //  1. Range requests are reliable and well-tested on HTTP/1.1.
    //  2. Multi-segment downloads use separate TCP connections; HTTP/2
    //     multiplexing would force all segments onto one connection.
    //  3. Some servers advertise h2 via ALPN but have buggy HTTP/2
    //     implementations that close connections mid-response.
    // HLS opts into `HttpVersion::Any` (see `build_http2_client`).
    let mut builder = client_builder(http, ignore_tls_errors)
        .user_agent(client_user_agent(user_agent))
        // TCP tuning — disable Nagle's algorithm to eliminate up to 200 ms
        // latency on small writes (Range request headers, TLS handshake
        // messages).  All high-performance download managers (IDM, aria2)
        // set this.  Safe for bulk transfers because BufWriter already
        // coalesces writes into 256 KB chunks before hitting the socket.
        .tcp_nodelay(true)
        // TCP Keep-Alive — 60s 间隔比系统默认（通常 >2min）更激进，
        // 确保 NAT/防火墙不会因空闲超时而断开长时间下载的连接。
        // reqwest 底层设置 TCP_KEEPIDLE=60s（首次探测前等待时间）。
        .tcp_keepalive(Duration::from_secs(60))
        // Redirects — 宿主自身出口（egress）沿用 reqwest 跟随 30 跳；下载 client 在
        // `build_client_inner` 改为引擎逐跳跟随（见 `http_request`）。
        .redirect(reqwest::redirect::Policy::limited(30))
        // Timeouts — 15 s is sufficient for initial TCP+TLS handshake;
        // the stall detector (CHUNK_STALL_TIMEOUT) handles mid-transfer
        // hangs separately.  Shorter timeout lets failed segments retry
        // faster instead of blocking a worker for 30 s.
        .connect_timeout(Duration::from_secs(15))
        // No global timeout — downloads can be very long
        // Connection pool — keep enough idle connections to cover all
        // segments of a multi-segment download so workers reuse warm
        // keep-alive connections instead of paying TCP+TLS re-handshake
        // costs when finishing one segment and starting the next.
        // 64 == MAX_SEGMENTS (segment_advisor caps io_cap at cpu_cores*4,
        // which reaches 64 on 16+ logical-core machines downloading large
        // files).  The previous value of 16 (sized for a 4-core machine)
        // starved the idle pool on many-core hosts, forcing re-handshakes
        // for every segment beyond the 16th.  90 s idle timeout reclaims
        // the extra connections shortly after the download finishes.
        .pool_idle_timeout(Duration::from_secs(90))
        .pool_max_idle_per_host(64)
        // Cookies — 服务器下发的会话 Cookie（Set-Cookie）在后续请求自动带上；
        // 下载 client 换成全部下载共享的 jar（见 `http_request`）。
        .cookie_store(true)
        // Do NOT enable auto-decompression (.gzip/.brotli/.deflate).
        // A download manager must receive raw bytes so that:
        //  1. Content-Length matches the actual bytes written to disk.
        //  2. Range-based multi-segment downloads use correct byte offsets.
        //  3. The integrity check (file size vs Content-Length) works reliably.
        //
        // The gzip/brotli/deflate Cargo features are intentionally NOT enabled
        // to keep the binary small and avoid accidental decompression.
        // We explicitly set `Accept-Encoding: identity` so the server never
        // sends compressed content and Content-Length always equals raw bytes.
        .default_headers({
            let mut h = reqwest::header::HeaderMap::new();
            h.insert(
                reqwest::header::ACCEPT_ENCODING,
                HeaderValue::from_static("identity"),
            );
            h
        });

    // --- Proxy injection ---
    match proxy_config.mode {
        ProxyMode::None => {
            // Explicitly disable proxy so env vars (HTTP_PROXY etc.) are ignored.
            builder = builder.no_proxy();
        }
        ProxyMode::System => {
            // Read Windows registry / env vars for system proxy.
            match detect_system_proxy() {
                Ok(Some(sys_proxy)) => {
                    if let Some(url) = sys_proxy.to_proxy_url() {
                        log_info!(
                            "[build_client] system proxy detected: {}",
                            sys_proxy.log_endpoint()
                        );
                        let mut proxy = reqwest::Proxy::all(&url)?;
                        if !sys_proxy.username.is_empty() {
                            proxy = proxy.basic_auth(&sys_proxy.username, &sys_proxy.password);
                        }
                        proxy = proxy.no_proxy(reqwest::NoProxy::from_string(
                            &crate::proxy_config::proxy_bypass_list(&sys_proxy.no_proxy_list),
                        ));
                        builder = builder.proxy(proxy);
                    } else {
                        log_info!("[build_client] system proxy enabled but no URL resolved");
                    }
                }
                Ok(None) => {
                    log_info!("[build_client] system proxy: not configured");
                }
                Err(e) => {
                    log_info!("[build_client] system proxy detection error: {}", e);
                }
            }
        }
        ProxyMode::Manual => {
            if let Some(url) = proxy_config.to_proxy_url() {
                log_info!(
                    "[build_client] manual proxy configured: {}",
                    proxy_config.log_endpoint()
                );
                let mut proxy = reqwest::Proxy::all(&url)?;
                if !proxy_config.username.is_empty() {
                    proxy = proxy.basic_auth(&proxy_config.username, &proxy_config.password);
                }
                proxy = proxy.no_proxy(reqwest::NoProxy::from_string(
                    &crate::proxy_config::proxy_bypass_list(&proxy_config.no_proxy_list),
                ));
                builder = builder.proxy(proxy);
            } else {
                log_info!("[build_client] manual proxy: incomplete config, using direct");
                builder = builder.no_proxy();
            }
        }
        ProxyMode::Auto => {
            // Auto 的全局/兜底 client 恒为直连：具体代理只会由 auto_proxy
            // 决策路径以 Manual 配置显式构建（见 crate::auto_proxy 模块文档）。
            builder = builder.no_proxy();
        }
    }

    Ok(builder)
}

/// 针对反爬 / 防盗链拒绝（如 NVIDIA / Akamai 返回 403 Forbidden）时可采用的默认浏览器 UA。
/// 优先使用当前系统平台的典型 Chrome UA，确保指纹与操作系统一致。
pub const DEFAULT_BROWSER_UA: &str = if cfg!(target_os = "macos") {
    "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36"
} else if cfg!(target_os = "windows") {
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36"
} else if cfg!(target_os = "android") {
    "Mozilla/5.0 (Linux; Android 10; K) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Mobile Safari/537.36"
} else if cfg!(target_os = "ios") {
    "Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Mobile/15E148 Safari/604.1"
} else {
    "Mozilla/5.0 (X11; Linux x86_64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/145.0.0.0 Safari/537.36"
};

/// 下载 client 的 cookie jar：严格校验证书的 client 共用一份（探测、分段、钉定节点与
/// 备选路径看到同一份服务器下发的 Cookie）；忽略证书错误的 client 另用一份，可被中间人
/// 篡改的连接与已校验连接之间不互通 Cookie。jar 只由 reqwest 在请求未带手动 Cookie 头时
/// 自动附加，[`HttpRequest`] 自己从不读它：jar 跨任务、跨进程生命周期，读出的旧值会盖掉
/// 用户新捕获或插件刷新后的 Cookie。
pub(crate) static VERIFIED_COOKIE_JAR: LazyLock<Arc<DownloadJar>> = LazyLock::new(Default::default);
static INSECURE_COOKIE_JAR: LazyLock<Arc<DownloadJar>> = LazyLock::new(Default::default);

tokio::task_local! {
    // HLS 在 HttpRequest 内按任务及凭据代际管理 Cookie，不能再读写进程共享 jar。
    pub(crate) static LOCAL_COOKIES: ();
}

#[derive(Default)]
pub(crate) struct DownloadJar(Jar);

#[cfg(test)]
impl DownloadJar {
    pub(crate) fn add_cookie_str(&self, cookie: &str, url: &url::Url) {
        self.0.add_cookie_str(cookie, url);
    }
}

impl CookieStore for DownloadJar {
    fn cookies(&self, url: &url::Url) -> Option<reqwest::header::HeaderValue> {
        if LOCAL_COOKIES.try_with(|_| ()).is_ok() {
            return None;
        }
        self.0.cookies(url)
    }

    fn set_cookies(
        &self,
        headers: &mut dyn Iterator<Item = &reqwest::header::HeaderValue>,
        url: &url::Url,
    ) {
        if LOCAL_COOKIES.try_with(|_| ()).is_err() {
            self.0.set_cookies(headers, url);
        }
    }
}

/// 给下载 client 装上逐跳重定向所需的配置：关闭 reqwest 自动跟随、按证书策略挂 jar。
pub(crate) fn configure_download_client(
    builder: ClientBuilder,
    ignore_tls_errors: bool,
) -> ClientBuilder {
    let jar = if ignore_tls_errors {
        &INSECURE_COOKIE_JAR
    } else {
        &VERIFIED_COOKIE_JAR
    };
    builder
        .redirect(reqwest::redirect::Policy::none())
        .cookie_provider(Arc::clone(jar))
}

/// 一条额外链路的出口绑定。`v4`/`v6` 已按目标地址族过滤：只有目标同时
/// 具备该地址族时才会填入。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinkBinding {
    pub name: String,
    /// OS 接口索引（`RoutePath::Link` 的身份）。
    pub index: u32,
    pub v4: Option<Ipv4Addr>,
    pub v6: Option<Ipv6Addr>,
}

impl LinkBinding {
    /// 事件/日志中的节点标签（wire：`NIC:<网卡名>`）。
    #[must_use]
    pub fn label(&self) -> String {
        format!("NIC:{}", self.name)
    }

    /// 链路的本地出口地址（优先 IPv4，与 Windows 绑定选择一致）。
    #[must_use]
    pub fn local_ip(&self) -> Option<IpAddr> {
        self.v4.map(IpAddr::V4).or_else(|| self.v6.map(IpAddr::V6))
    }

    /// 近期失败记忆的键：名称 + 本地地址（换地址视为新链路）。
    pub(crate) fn health_key(&self) -> String {
        match self.local_ip() {
            Some(ip) => format!("{}|{ip}", self.name),
            None => self.name.clone(),
        }
    }
}

/// 只返回链路可达地址族的系统 DNS 解析器。
pub(crate) struct LinkResolver {
    v4: bool,
    v6: bool,
}

impl reqwest::dns::Resolve for LinkResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let (v4, v6) = (self.v4, self.v6);
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((name.as_str(), 0))
                .await?
                .filter(|addr| (addr.is_ipv4() && v4) || (addr.is_ipv6() && v6))
                .collect();
            if addrs.is_empty() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AddrNotAvailable,
                    "no address of the link's family",
                )
                .into());
            }
            let addrs: reqwest::dns::Addrs = Box::new(addrs.into_iter());
            Ok(addrs)
        })
    }
}

/// 把 client 出口绑定到 `link`（见模块文档「出口绑定」）。
pub(crate) fn bind_to_link(
    builder: reqwest::ClientBuilder,
    link: &LinkBinding,
) -> reqwest::ClientBuilder {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        builder
            .interface(&link.name)
            .dns_resolver(Arc::new(LinkResolver {
                v4: link.v4.is_some(),
                v6: link.v6.is_some(),
            }))
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        match link.local_ip() {
            Some(ip) => builder
                .local_address(ip)
                .dns_resolver(Arc::new(LinkResolver {
                    v4: ip.is_ipv4(),
                    v6: ip.is_ipv6(),
                })),
            None => builder,
        }
    }
}

/// 小请求(playlist / 密钥 / MPD)的整体超时:响应体只有几 KB~几 MB,30s 足够;
/// 段 body 不能用整体超时(单段可达 256MB),见 `SEGMENT_IDLE_TIMEOUT`。
pub(crate) const SMALL_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

/// 段请求等待响应头的上限。
pub(crate) const SEGMENT_HEADER_TIMEOUT: Duration = Duration::from_secs(30);

/// 段 body 逐 chunk 空闲上限:比 HTTP 路径的 5/10s 宽松,HLS 常见限速 CDN。
pub(crate) const SEGMENT_IDLE_TIMEOUT: Duration = Duration::from_secs(30);

/// Test proxy connectivity by sending HTTP requests through the proxy.
///
/// Tries multiple connectivity check endpoints (Microsoft, Cloudflare, Google)
/// in order — the first successful response determines the latency measurement.
/// This avoids false negatives when a specific provider is blocked.
///
/// Returns the latency in milliseconds on success, or a `DownloadError` on failure.
pub async fn test_proxy_connection(
    proxy_type: &str,
    proxy_host: &str,
    proxy_port: &str,
    proxy_username: &str,
    proxy_password: &str,
) -> Result<i64, DownloadError> {
    use std::time::Instant;

    // 类型无法识别时必须报错,不能悄悄按另一种协议去测:设置页那个「测试」
    // 按钮的全部价值就在于它测的是用户真正会用的那条链路,测出来的「通过」
    // 如果来自别的协议,比不测更有害。
    let proxy_type = ProxyType::parse_str(proxy_type)
        .ok_or_else(|| DownloadError::Other(format!("unsupported proxy type: {}", proxy_type)))?;
    let config = ProxyConfig {
        mode: ProxyMode::Manual,
        proxy_type,
        host: proxy_host.to_string(),
        port: proxy_port.parse::<u16>().unwrap_or(0),
        username: proxy_username.to_string(),
        password: proxy_password.to_string(),
        no_proxy_list: String::new(),
        rules: None,
    };

    let proxy_url = config.to_proxy_url().ok_or_else(|| {
        DownloadError::Other("incomplete proxy config (host or port missing)".to_string())
    })?;

    // 只记 scheme + host:port:`proxy_url` 的 userinfo 段带明文凭据,而日志
    // 是用户提 issue 时会整份贴出来的东西(`build_client_inner` 同理)。
    log_info!(
        "[proxy-test] testing proxy: {}://{}:{}",
        config.proxy_type.scheme(),
        config.host,
        config.port
    );

    let mut proxy = reqwest::Proxy::all(&proxy_url)
        .map_err(|e| DownloadError::Other(format!("invalid proxy URL: {}", e)))?;

    if !proxy_username.is_empty() {
        proxy = proxy.basic_auth(proxy_username, proxy_password);
    }

    let client = crate::http_client::client_builder(crate::tls::HttpVersion::Any, false)
        .proxy(proxy)
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|e| DownloadError::Other(format!("failed to build test client: {}", e)))?;

    let mut last_err = String::new();

    for url in CONNECTIVITY_CHECK_URLS {
        log_info!("[proxy-test] trying: {}", url);
        let start = Instant::now();

        match client.head(*url).send().await {
            Ok(resp) => {
                let latency = start.elapsed().as_millis() as i64;
                let status = resp.status();

                log_info!(
                    "[proxy-test] {} → status={}, latency={}ms",
                    url,
                    status,
                    latency,
                );

                // Any non-server-error response proves the proxy works.
                // 200, 204, 301/302 are all acceptable.
                if !status.is_server_error() {
                    return Ok(latency);
                }
                last_err = format!("{}: HTTP {}", url, status);
            }
            Err(e) => {
                log_info!("[proxy-test] {} → error: {}", url, e);
                // Chained sources carry the actual TLS error; `{}` alone would
                // only show reqwest's generic "error sending request" wrapper.
                let mut detail = e.to_string();
                let mut source = std::error::Error::source(&e);
                while let Some(inner) = source {
                    detail.push_str(": ");
                    detail.push_str(&inner.to_string());
                    source = inner.source();
                }
                last_err = format!("{}: {}", url, detail);
            }
        }
    }

    // A TLS failure against the endpoint itself means the type selector is
    // wrong, not that the proxy is down — say so instead of surfacing a raw
    // handshake error the user cannot act on.
    if is_proxy_tls_handshake_failure(&config.proxy_type, &last_err) {
        return Err(DownloadError::Other(PROXY_TLS_ENDPOINT_HINT.to_string()));
    }

    Err(DownloadError::Other(format!(
        "all connectivity checks failed, last: {}",
        last_err,
    )))
}
