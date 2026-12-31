//! 下载请求的发送：引擎自己逐跳跟随重定向，每一跳按凭据作用域重建请求。
//!
//! reqwest 自动跟随重定向时，只要主机变化就无条件删除 `Cookie` / `Authorization`，
//! 并把 `Referer` 改写成上一跳 URL。扩展捕获的 Cookie 以普通请求头传入，于是
//! `www.tiktok.com/aweme/v1/play` → `v16-webapp-prime.tiktok.com` 这类同站跨子域跳转
//! 丢掉了浏览器本会携带的 `.tiktok.com` Cookie（目标回 403）；而同主机跳转时手动
//! Cookie 头又会挡住 cookie jar，302 响应里 `Set-Cookie` 下发的新值发不出去。
//!
//! 下载 client 因此一律 `redirect::Policy::none()`，由 [`HttpRequest::send`] 跟随：
//! - 每一跳按 [`crate::credential_scope`] 对锚点重新判定 Cookie / Authorization /
//!   Referer，按站点请求头（插件 `originHeaders`）按该跳 URL 重新匹配；没有原始
//!   Referer 时只在同站跳转以上一跳 URL 作 Referer，跨站不发；
//! - 普通请求仅合并当前跳转链内的新 Cookie；HLS 跨请求共享当前凭据代际的独立 Cookie，
//!   不能用进程 jar 的旧值覆盖捕获值；
//! - 方法与请求体按 Fetch 规范改写：301 / 302 的 POST 与 303 的非 HEAD 改为无体 GET，
//!   307 / 308 原样重放；
//! - 超过 [`MAX_REDIRECTS`] 跳或跳往非 http(s) 时报错；`Location` 缺失或无法解析时
//!   把该 3xx 原样交给调用方。

use std::borrow::Cow;
use std::net::SocketAddr;
use std::time::Duration;

use reqwest::header::{COOKIE, HeaderMap, HeaderValue, LOCATION, REFERER, SET_COOKIE, USER_AGENT};
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode, Url};
use tokio::time::Instant;

use crate::credential_scope;
use crate::error::DownloadError;
use crate::http_client::{DEFAULT_BROWSER_UA, DEFAULT_UA};
use crate::logger::log_info;
use crate::request_spec::{RequestBodyDecoded, RequestSpec};

/// 单个请求最多跟随的重定向跳数（与此前 reqwest `Policy::limited(30)` 一致）。
pub(crate) const MAX_REDIRECTS: usize = 30;

/// 请求过的一个地址与实际连接的对端。
pub(crate) type RequestHop = (Url, Option<SocketAddr>);

/// Observations for one request chain, including redirects back to the same URL.
#[derive(Default)]
pub(crate) struct RequestTrace {
    pub(crate) redirected: bool,
    pub(crate) site_ua: bool,
    pub(crate) non_neutral_site_ua: bool,
    pub(crate) last_site_browser_ua: bool,
    pub(crate) last_origin_user_agent: bool,
    pub(crate) last_has_referrer: bool,
    /// 依次请求过的地址与实际连接的对端；代理或测试替身可能给不出后者。
    pub(crate) hops: Vec<RequestHop>,
}

/// 一个待发送的下载请求。构造见 [`crate::http_exchange::build_request`]；`header` /
/// `timeout` 与 `reqwest::RequestBuilder` 同义，作用于每一跳。
pub(crate) struct HttpRequest<'s> {
    client: Client,
    url: String,
    method: Method,
    spec: &'s RequestSpec,
    user_agent_spec: Option<&'s RequestSpec>,
    anchor: Option<Anchor>,
    headers: Vec<(String, String)>,
    timeout: Option<Duration>,
}

enum Anchor {
    Credentials(String),
    CachedRedirect(String),
}

impl<'s> HttpRequest<'s> {
    pub(crate) fn new(client: &Client, url: &str, method: Method, spec: &'s RequestSpec) -> Self {
        Self {
            client: client.clone(),
            url: url.to_owned(),
            method,
            spec,
            user_agent_spec: None,
            anchor: None,
            headers: Vec::new(),
            timeout: None,
        }
    }

    /// 本请求专属的请求头（Range 等），每一跳都附加，覆盖同名的身份头。
    pub(crate) fn header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        let (name, value) = (name.into(), value.into());
        // Leave malformed values to reqwest so they still fail the request.
        if !is_not_user_agent(&name) && valid_header_bytes(&value) {
            if value.trim().is_empty() {
                return self;
            }
            if let Some(existing) = self
                .headers
                .iter_mut()
                .find(|(key, _)| !is_not_user_agent(key))
                && valid_header_bytes(&existing.1)
            {
                if ua_priority(&name) <= ua_priority(&existing.0) {
                    *existing = (name, value);
                }
                return self;
            }
        }
        self.headers.push((name, value));
        self
    }

    /// Use another request identity for UA selection only, keeping the original
    /// request's credential scope and other headers unchanged.
    pub(crate) fn with_user_agent_spec(mut self, spec: Option<&'s RequestSpec>) -> Self {
        self.user_agent_spec = spec;
        self
    }

    /// 整条跳转链（含最终响应体读取）的总时限，与 `RequestBuilder::timeout` 同义。
    pub(crate) fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    /// 凭据锚点：Cookie / Authorization 属于发往该 URL 的请求。请求 URL 不是凭据的
    /// 原始归属时设置（HLS / DASH 分片锚定用户清单）。
    pub(crate) fn anchor(mut self, anchor: impl Into<String>) -> Self {
        self.anchor = Some(Anchor::Credentials(anchor.into()));
        self
    }

    /// Bypass a learned redirect without changing the request's original track or credentials.
    pub(crate) fn cached_redirect_from(mut self, source: impl Into<String>) -> Self {
        self.anchor = Some(Anchor::CachedRedirect(source.into()));
        self
    }

    /// 凭据归属：请求级锚点优先，其次是整份身份的归属地址，最后才是请求自身的地址。
    fn credential_anchor(&self, url: &Url) -> Option<Url> {
        match (&self.anchor, &self.spec.credential_origin) {
            (Some(Anchor::Credentials(source)), _)
            | (_, Some(source))
            | (Some(Anchor::CachedRedirect(source)), None) => Url::parse(source).ok(),
            (None, None) => Some(url.clone()),
        }
    }

    /// 发送并跟随重定向，返回最后一跳的响应（`Response::url` 为最终 URL）。
    /// 超过 [`MAX_REDIRECTS`] 跳或跳往非 http(s) 地址时报错；`Location` 缺失或无法解析
    /// 时把该 3xx 原样返回（与 reqwest 一致）。
    pub(crate) async fn send(self) -> Result<Response, DownloadError> {
        self.send_inner(None).await
    }

    pub(crate) async fn send_tracked(
        self,
        trace: &mut RequestTrace,
    ) -> Result<Response, DownloadError> {
        self.send_inner(Some(trace)).await
    }

    async fn send_inner(
        self,
        mut trace: Option<&mut RequestTrace>,
    ) -> Result<Response, DownloadError> {
        let Ok(mut url) = Url::parse(&self.url) else {
            // 交给 reqwest 产出与直接发送一致的 URL 构建错误。
            return Ok(self
                .client
                .request(self.method.clone(), self.url.as_str())
                .send()
                .await?);
        };
        let anchor = self.credential_anchor(&url);
        let redirect_source = match &self.anchor {
            Some(Anchor::CachedRedirect(source)) => Url::parse(source).ok(),
            _ => Some(url.clone()),
        };
        let delivery = self.spec.offline_delivery.as_deref().and_then(|sources| {
            let issued = redirect_source.as_ref()?.as_str();
            sources.iter().find(|source| source.url == issued)
        });
        let delivery_url = delivery.and_then(|source| Url::parse(&source.url).ok());
        let delivery = delivery
            .map(|source| &source.headers)
            .zip(delivery_url.as_ref());
        let deadline = self.timeout.map(|timeout| Instant::now() + timeout);
        let mut method = self.method.clone();
        let mut keeps_body = true;
        let mut previous: Option<Url> = None;
        // 本条跳转链里服务器下发的 Cookie（下发方 URL, `name=value`）：只在本链内覆盖捕获值。
        let mut learned: Vec<(Url, String)> = Vec::new();
        let mut hops = 0;
        loop {
            let hop = Hop {
                url: &url,
                method: &method,
                keeps_body,
                anchor: anchor.as_ref(),
                delivery,
                previous: previous.as_ref(),
                learned: &learned,
                deadline,
            };
            // 站点代理规则：命中与发送方出口不同的规则时换用规则 client。重定向由本循环
            // 逐跳跟随（下载 client 用 `Policy::none()`），所以每一跳都经过这里。
            let routed = match &self.spec.egress {
                Some(router) => router.client_for(&url).await?,
                None => None,
            };
            let client = routed.as_ref().unwrap_or(&self.client);
            let request = self.hop(client, &hop, trace.as_deref_mut()).build()?;
            if let Some(trace) = trace.as_deref_mut() {
                trace.last_has_referrer = request.headers().contains_key(REFERER);
            }
            let resp = if let Some(cookies) = &self.spec.session_cookies {
                let response = crate::http_client::LOCAL_COOKIES
                    .scope((), async move { client.execute(request).await })
                    .await?;
                cookies.record(&response);
                response
            } else {
                client.execute(request).await?
            };
            if let Some(trace) = &mut trace {
                trace.hops.push((url.clone(), resp.remote_addr()));
            }
            let status = resp.status();
            if !is_redirect(status) {
                return Ok(resp);
            }
            let Some(next) = resp
                .headers()
                .get(LOCATION)
                .and_then(|location| redirect_target(&url, location))
            else {
                log_info!("[redirect] {} 没有可跟随的 Location，停止跟随", status);
                return Ok(resp);
            };
            // Both the initial URL and Location may carry signed credentials.
            if !matches!(next.scheme(), "http" | "https") {
                return Err(DownloadError::Other(format!(
                    "redirect to unsupported scheme `{}`",
                    next.scheme()
                )));
            }
            if hops == MAX_REDIRECTS {
                return Err(DownloadError::Other(format!(
                    "too many redirects (> {MAX_REDIRECTS})"
                )));
            }
            if let Some(trace) = &mut trace {
                trace.redirected = true;
            }
            hops += 1;
            if self.spec.session_cookies.is_none() {
                learned.extend(set_cookie_pairs(&resp).map(|pair| (url.clone(), pair)));
            }
            if rewrites_to_get(status, &method) {
                method = Method::GET;
                keeps_body = false;
            }
            drop(resp);
            previous = Some(std::mem::replace(&mut url, next));
        }
    }

    /// 测试用：首跳的完整请求（不发送）。
    #[cfg(test)]
    pub(crate) fn first_hop(&self) -> reqwest::Request {
        let url = Url::parse(&self.url).unwrap();
        let anchor = self.credential_anchor(&url);
        self.hop(
            &self.client,
            &Hop {
                url: &url,
                method: &self.method,
                keeps_body: true,
                anchor: anchor.as_ref(),
                delivery: None,
                previous: None,
                learned: &[],
                deadline: None,
            },
            None,
        )
        .build()
        .unwrap()
    }

    /// 构造一跳。
    fn hop(
        &self,
        client: &Client,
        hop: &Hop<'_>,
        trace: Option<&mut RequestTrace>,
    ) -> RequestBuilder {
        let Hop {
            url,
            method,
            keeps_body,
            anchor,
            delivery,
            previous,
            learned,
            deadline,
        } = *hop;
        let spec = self.spec;
        let mut req = client.request(method.clone(), url.clone());
        let headers = HopHeaders::new(spec, url);
        let request_ua = self
            .headers
            .iter()
            .any(|(name, _)| name.eq_ignore_ascii_case("user-agent"));
        let user_agent = match self.user_agent_spec {
            Some(spec) => HopHeaders::new(spec, url).user_agent(request_ua),
            None => headers.user_agent(request_ua),
        };
        if let Some(trace) = trace {
            trace.last_origin_user_agent = matches!(&user_agent, Some(UserAgent::OriginHeader(_)));
            trace.last_site_browser_ua = if let Some(UserAgent::SiteRule(value)) = &user_agent {
                trace.site_ua = true;
                trace.non_neutral_site_ua =
                    trace.non_neutral_site_ua || value.as_bytes() != DEFAULT_UA.as_bytes();
                value.as_bytes() == DEFAULT_BROWSER_UA.as_bytes()
            } else {
                false
            };
        }
        let defaults = headers.defaults;

        if let Some(defaults) = defaults {
            for (name, value) in defaults {
                let key = name.as_str();
                if name != REFERER
                    && name != USER_AGENT
                    && (keeps_body || !is_body_header(key))
                    && !spec
                        .extra_headers
                        .keys()
                        .any(|k| k.eq_ignore_ascii_case(key))
                    && !self
                        .headers
                        .iter()
                        .any(|(k, _)| k.eq_ignore_ascii_case(key))
                {
                    req = req.header(name.clone(), value.clone());
                }
            }
        }

        let captured = header_value(spec, "cookie").unwrap_or(&spec.cookies).trim();
        let applicable =
            !captured.is_empty() && anchor.is_some_and(|a| credential_scope::cookies_apply(a, url));
        if let Some(cookies) = &spec.session_cookies {
            // 先按当前跳选中站点专属凭据，再应用本次会话里的轮换和删除。
            let base = headers
                .origin_headers()
                .rev()
                .find_map(|rule| {
                    rule.iter().find_map(|(name, value)| {
                        name.eq_ignore_ascii_case("cookie").then_some(value.trim())
                    })
                })
                .unwrap_or(if applicable { captured } else { "" });
            let value = cookies.header(url, base, anchor.is_some_and(|a| a.scheme() == "http"));
            if !value.is_empty() {
                req = req.header(COOKIE, value.as_ref());
            }
        } else if applicable {
            // 手动 Cookie 头会让 reqwest 跳过 jar：并入本链内下发、作用于本跳的 Cookie。
            let fresh = learned
                .iter()
                .filter(|(setter, _)| credential_scope::cookies_apply(setter, url))
                .map(|(_, pair)| pair.as_str())
                .collect::<Vec<_>>()
                .join("; ");
            req = req.header(
                COOKIE,
                credential_scope::merge_cookies(captured, Some(&fresh)).as_ref(),
            );
        }

        let referer = header_value(spec, "referer").unwrap_or(&spec.referrer);
        if crate::request_spec::is_valid_referrer(referer) {
            if credential_scope::referer_applies(referer, url) {
                req = req.header(REFERER, referer.trim());
            }
        } else if let Some(value) = defaults.and_then(|headers| headers.get(REFERER)) {
            if value
                .to_str()
                .is_ok_and(|value| credential_scope::referer_applies(value, url))
            {
                req = req.header(REFERER, value.clone());
            }
        } else if let Some(previous) = previous
            && (delivery.is_none() || credential_scope::same_origin(previous, url))
            && let Some(referer) = credential_scope::redirect_referer(previous, url)
        {
            req = req.header(REFERER, referer.as_str());
        }

        if let Some(ua) = user_agent {
            req = req.header(USER_AGENT, ua.into_value());
        }

        let authorized = anchor.is_some_and(|a| credential_scope::authorization_applies(a, url));
        let form_encoded_body = keeps_body
            && *method != Method::GET
            && *method != Method::HEAD
            && matches!(
                spec.body,
                Some(RequestBodyDecoded::Form(_) | RequestBodyDecoded::Urlencoded(_))
            );
        req = crate::request_spec::apply_extra_headers_where(req, &spec.extra_headers, |name| {
            is_not_user_agent(name)
                && !name.eq_ignore_ascii_case("cookie")
                && !name.eq_ignore_ascii_case("referer")
                && (authorized || !credential_scope::is_authorization_header(name))
                && (keeps_body || !is_body_header(name))
                && (!form_encoded_body || !name.eq_ignore_ascii_case("content-type"))
        });
        for origin in headers.origin_headers() {
            req = crate::request_spec::apply_extra_headers_where(req, origin, |name| {
                is_not_user_agent(name)
                    && (spec.session_cookies.is_none() || !name.eq_ignore_ascii_case("cookie"))
            });
        }
        if let Some((headers, issued)) = delivery
            && credential_scope::same_origin(issued, url)
        {
            req = crate::request_spec::apply_extra_headers_where(req, headers, is_not_user_agent);
        }

        if keeps_body
            && *method != Method::GET
            && *method != Method::HEAD
            && let Some(body) = &spec.body
        {
            req = attach_body(req, body);
        }
        for (name, value) in &self.headers {
            req = req.header(name.as_str(), value.as_str());
        }
        if let Some(deadline) = deadline {
            req = req.timeout(deadline.saturating_duration_since(Instant::now()));
        }
        req
    }
}

/// 一跳的上下文（[`HttpRequest::hop`] 的入参）。
#[derive(Clone, Copy)]
struct Hop<'a> {
    url: &'a Url,
    method: &'a Method,
    keeps_body: bool,
    anchor: Option<&'a Url>,
    delivery: Option<(&'a std::collections::HashMap<String, String>, &'a Url)>,
    /// 上一跳 URL：无原始 Referer 且同站时作为 Referer。
    previous: Option<&'a Url>,
    /// 本链内服务器下发的 Cookie（下发方 URL, `name=value`）。
    learned: &'a [(Url, String)],
    deadline: Option<Instant>,
}

struct HopHeaders<'a> {
    spec: &'a RequestSpec,
    url: &'a Url,
    origin: Option<String>,
    defaults: Option<&'a HeaderMap>,
}

enum UserAgent<'a> {
    Header(HeaderValue),
    OriginHeader(HeaderValue),
    SiteRule(&'a HeaderValue),
    SiteDefault(&'a HeaderValue),
}

impl UserAgent<'_> {
    fn value(&self) -> &HeaderValue {
        match self {
            Self::Header(value) | Self::OriginHeader(value) => value,
            Self::SiteRule(value) | Self::SiteDefault(value) => value,
        }
    }

    fn into_value(self) -> HeaderValue {
        match self {
            Self::Header(value) | Self::OriginHeader(value) => value,
            Self::SiteRule(value) | Self::SiteDefault(value) => value.clone(),
        }
    }
}

impl<'a> HopHeaders<'a> {
    fn new(spec: &'a RequestSpec, url: &'a Url) -> Self {
        Self {
            spec,
            url,
            origin: if spec.origin_headers.is_empty() {
                None
            } else {
                crate::credential_scope::site_key_for_url(url)
            },
            defaults: spec
                .site_request_headers
                .as_ref()
                .and_then(|rules| rules.headers_for(url)),
        }
    }

    fn origin_headers(
        &self,
    ) -> impl DoubleEndedIterator<Item = &'a std::collections::HashMap<String, String>> {
        let origin = self.origin.as_deref();
        self.spec
            .origin_headers
            .iter()
            .filter(move |rule| Some(rule.origin.as_str()) == origin)
            .map(|rule| &rule.headers)
    }

    fn user_agent(&self, request_ua: bool) -> Option<UserAgent<'a>> {
        // originHeaders replace captured headers, and later matching rules replace earlier ones.
        if request_ua {
            return None;
        }
        for (headers, scoped) in self
            .origin_headers()
            .rev()
            .map(|headers| (headers, true))
            .chain([(&self.spec.extra_headers, false)])
        {
            if let Some(value) = selected_user_agent(headers)
                && let Ok(ua) = HeaderValue::from_str(value)
            {
                return Some(if scoped {
                    UserAgent::OriginHeader(ua)
                } else {
                    UserAgent::Header(ua)
                });
            }
        }
        // 首次捕获的 UA 同时是 client 默认值：插件移除它，或它被拒后交回站点设置时，
        // 不能再落到 client 默认值，否则会把刚去掉的捕获值重新发出去。
        let drops_captured_ua = self.spec.initial_captured_user_agent
            && (self.spec.pins.user_agent || !self.spec.explicit_user_agent);
        if self.spec.explicit_user_agent && !drops_captured_ua {
            return None;
        }
        // A site request header is scoped to one exact origin, so it outranks a domain rule.
        // A plugin pin (`removeHeaders: ["User-Agent"]`) never blocked it, only domain rules.
        if let Some(ua) = self.defaults.and_then(|headers| headers.get(USER_AGENT)) {
            return Some(UserAgent::SiteDefault(ua));
        }
        if !self.spec.pins.user_agent
            && let Some(ua) = self
                .spec
                .site_user_agent_rules
                .as_ref()
                .and_then(|rules| rules.for_url(self.url))
        {
            return Some(UserAgent::SiteRule(ua));
        }
        drops_captured_ua.then(|| {
            UserAgent::Header(
                self.spec
                    .initial_capture_fallback_ua
                    .as_deref()
                    .filter(|ua| !ua.trim().is_empty())
                    .and_then(|ua| HeaderValue::from_str(ua).ok())
                    .unwrap_or_else(|| HeaderValue::from_static(DEFAULT_UA)),
            )
        })
    }
}

// Match HeaderValue's allowed bytes without allocating a HeaderValue per candidate.
fn valid_header_bytes(value: &str) -> bool {
    value
        .bytes()
        .all(|b| b == b'\t' || (b >= b' ' && b != 0x7f))
}

fn ua_priority(name: &str) -> (bool, &str) {
    (name != "User-Agent", name)
}

fn valid_user_agent(value: &str) -> bool {
    !value.trim().is_empty() && valid_header_bytes(value)
}

/// Keep the winning captured key and value intact across storage and resume.
/// Returns whether this first download has only an extension-captured UA.
pub(crate) fn snapshot_task_user_agent(
    headers: &mut std::collections::HashMap<String, String>,
    explicit: &str,
) -> bool {
    let captured = headers
        .extract_if(|name, _| !is_not_user_agent(name))
        .filter(|(_, value)| valid_user_agent(value))
        .min_by(|(a, _), (b, _)| ua_priority(a).cmp(&ua_priority(b)));
    let initial_capture = captured.is_some() && !valid_user_agent(explicit);
    if let Some((name, value)) = captured {
        headers.insert(name, value);
    } else if valid_user_agent(explicit) {
        headers.insert("User-Agent".to_owned(), explicit.to_owned());
    }
    initial_capture
}

/// Prefer the canonical spelling, then lexical order, independent of HashMap iteration.
pub(crate) fn selected_user_agent(
    headers: &std::collections::HashMap<String, String>,
) -> Option<&str> {
    headers
        .iter()
        .filter(|(name, value)| !is_not_user_agent(name) && valid_user_agent(value))
        .min_by_key(|(name, _)| ua_priority(name))
        .map(|(_, value)| value.as_str())
}

// UA is installed separately so plugin snapshots and HTTP hops use the same precedence.
fn is_not_user_agent(name: &str) -> bool {
    !name.eq_ignore_ascii_case("user-agent")
}

pub(crate) fn snapshot_user_agent(spec: &RequestSpec, url: &str, client_ua: &str) -> String {
    if let Ok(url) = Url::parse(url)
        && let Some(ua) = HopHeaders::new(spec, &url).user_agent(false)
        && let Ok(text) = std::str::from_utf8(ua.value().as_bytes())
    {
        return text.to_owned();
    }
    client_ua.to_owned()
}

/// 响应 `Set-Cookie` 的 `name=value` 部分（属性丢弃；作用范围由下发方 URL 按站点判定）。
fn set_cookie_pairs(resp: &Response) -> impl Iterator<Item = String> + '_ {
    resp.headers()
        .get_all(SET_COOKIE)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .filter_map(|value| value.split(';').next())
        .map(str::trim)
        .filter(|pair| {
            pair.split_once('=')
                .is_some_and(|(name, _)| !name.trim().is_empty())
        })
        .map(str::to_owned)
}

/// `extra_headers` 里名为 `name`（不分大小写）的值：扩展捕获的同名头覆盖 spec 字段。
fn header_value<'a>(spec: &'a RequestSpec, name: &str) -> Option<&'a str> {
    spec.extra_headers
        .iter()
        .find(|(key, value)| key.eq_ignore_ascii_case(name) && !value.trim().is_empty())
        .map(|(_, value)| value.as_str())
}

/// 改为无体 GET 后不再适用的请求体描述头（Fetch 规范 request-body-header name）。
fn is_body_header(name: &str) -> bool {
    [
        "content-type",
        "content-language",
        "content-location",
        "content-encoding",
    ]
    .iter()
    .any(|body| name.eq_ignore_ascii_case(body))
}

pub(crate) fn is_redirect(status: StatusCode) -> bool {
    matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308)
}

/// Fetch 规范 HTTP-redirect fetch 第 12 步：301 / 302 的 POST、303 的非 GET/HEAD 改为 GET。
pub(crate) fn rewrites_to_get(status: StatusCode, method: &Method) -> bool {
    match status.as_u16() {
        301 | 302 => *method == Method::POST,
        303 => *method != Method::GET && *method != Method::HEAD,
        _ => false,
    }
}

/// 解析 `Location`（相对地址按当前 URL 解析）；只跟随 http(s)。非 UTF-8 的原始字节
/// （GBK 等未编码的文件名）逐字节百分号编码后再解析。scheme 由调用方判定。
pub(crate) fn redirect_target(current: &Url, location: &HeaderValue) -> Option<Url> {
    let raw = location.as_bytes();
    let text = match std::str::from_utf8(raw) {
        Ok(text) => Cow::Borrowed(text),
        Err(_) => Cow::Owned(percent_encode_high_bytes(raw)),
    };
    current.join(text.trim()).ok()
}

fn percent_encode_high_bytes(raw: &[u8]) -> String {
    fn hex(nibble: u8) -> char {
        char::from(if nibble < 10 {
            b'0' + nibble
        } else {
            b'A' + nibble - 10
        })
    }
    let mut out = String::with_capacity(raw.len() * 3);
    for &byte in raw {
        if byte.is_ascii() {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(hex(byte >> 4));
            out.push(hex(byte & 0x0F));
        }
    }
    out
}

fn attach_body(req: RequestBuilder, body: &RequestBodyDecoded) -> RequestBuilder {
    match body {
        RequestBodyDecoded::Form(pairs) => req.form(pairs),
        RequestBodyDecoded::Urlencoded(raw) => req
            .header(
                reqwest::header::CONTENT_TYPE,
                "application/x-www-form-urlencoded",
            )
            .body(raw.clone()),
        RequestBodyDecoded::Raw {
            bytes,
            content_type,
        } => {
            let req = match content_type {
                Some(ct) => req.header(reqwest::header::CONTENT_TYPE, ct),
                None => req,
            };
            req.body(bytes.clone())
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::net::SocketAddr;
    use std::sync::{Arc, Mutex};

    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::{MAX_REDIRECTS, Url, snapshot_task_user_agent};
    use crate::http_client::configure_download_client;
    use crate::http_exchange::build_request;
    use crate::{
        model::OfflineDeliverySource,
        request_spec::{RequestBodyDecoded, RequestSpec},
    };

    /// 服务端看到的一次请求（头名小写）。
    #[derive(Clone, Debug)]
    struct Seen {
        host: String,
        method: String,
        path: String,
        headers: HashMap<String, String>,
        body: String,
    }

    impl Seen {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers.get(name).map(String::as_str)
        }
    }

    type Log = Arc<Mutex<Vec<Seen>>>;

    /// 每个连接只处理一个请求（`Connection: close`）。`route` 返回完整的响应报文。
    async fn serve(route: impl Fn(&Seen, u16) -> String + Send + Sync + 'static) -> (u16, Log) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let log: Log = Arc::default();
        let seen_log = Arc::clone(&log);
        let route = Arc::new(route);
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let log = Arc::clone(&seen_log);
                let route = Arc::clone(&route);
                tokio::spawn(async move {
                    let mut raw = Vec::new();
                    let mut buf = [0u8; 4096];
                    let head_end = loop {
                        let n = stream.read(&mut buf).await.unwrap();
                        if n == 0 {
                            return;
                        }
                        raw.extend_from_slice(&buf[..n]);
                        if let Some(i) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                            break i;
                        }
                    };
                    let head = String::from_utf8(raw[..head_end].to_vec()).unwrap();
                    let mut lines = head.split("\r\n");
                    let mut start = lines.next().unwrap().split(' ');
                    let method = start.next().unwrap().to_string();
                    let path = start.next().unwrap().to_string();
                    let headers: HashMap<String, String> = lines
                        .filter_map(|l| l.split_once(':'))
                        .map(|(k, v)| (k.trim().to_ascii_lowercase(), v.trim().to_string()))
                        .collect();
                    let len: usize = headers
                        .get("content-length")
                        .map_or(0, |v| v.parse().unwrap());
                    let mut body = raw[head_end + 4..].to_vec();
                    while body.len() < len {
                        let n = stream.read(&mut buf).await.unwrap();
                        body.extend_from_slice(&buf[..n]);
                    }
                    let seen = Seen {
                        host: headers["host"].split(':').next().unwrap().to_string(),
                        method,
                        path,
                        headers,
                        body: String::from_utf8(body).unwrap(),
                    };
                    let response = route(&seen, port);
                    log.lock().unwrap().push(seen);
                    stream.write_all(response.as_bytes()).await.unwrap();
                    stream.shutdown().await.unwrap();
                });
            }
        });
        (port, log)
    }

    #[tokio::test]
    async fn offline_delivery_keys_are_scoped_to_the_issued_track_and_redirect_origin() {
        fn route(seen: &Seen, port: u16) -> String {
            match seen.path.as_str() {
                "/video?auth_key=signed" => redirect("302 Found", "/video-data", ""),
                "/video-data" => redirect(
                    "302 Found",
                    &format!("http://other.delivery.test:{port}/audio"),
                    "",
                ),
                _ => response("200 OK", "", ""),
            }
        }

        let (port, log) = serve(route).await;
        let client = client(port, &["video.delivery.test", "other.delivery.test"]);
        let video = format!("http://video.delivery.test:{port}/video?auth_key=signed");
        let audio = format!("http://other.delivery.test:{port}/audio");
        let spec = RequestSpec {
            offline_delivery: Some(Arc::from([
                OfflineDeliverySource {
                    url: video.clone(),
                    headers: HashMap::from([("X-Fd-Key".into(), "video-key".into())]),
                    domain: None,
                },
                OfflineDeliverySource {
                    url: audio.clone(),
                    headers: HashMap::from([("X-Fd-Key".into(), "audio-key".into())]),
                    domain: None,
                },
            ])),
            ..Default::default()
        };
        for url in [&video, &audio] {
            build_request(&client, url, reqwest::Method::GET, &spec)
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap();
        }
        build_request(&client, &audio, reqwest::Method::GET, &spec)
            .cached_redirect_from(&video)
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap();
        let seen = log.lock().unwrap();
        assert_eq!(seen[0].header("x-fd-key"), Some("video-key"));
        assert_eq!(seen[1].header("x-fd-key"), Some("video-key"));
        assert_eq!(seen[2].path, "/audio");
        assert_eq!(seen[2].header("x-fd-key"), None);
        assert_eq!(seen[2].header("referer"), None);
        assert_eq!(seen[3].header("x-fd-key"), Some("audio-key"));
        assert_eq!(seen[4].header("x-fd-key"), None);
    }

    #[tokio::test]
    async fn cached_same_origin_redirect_keeps_video_headers_at_the_audio_url() {
        fn route(seen: &Seen, _: u16) -> String {
            if seen.path == "/video" {
                return redirect("302 Found", "/media", "");
            }
            let body = match (seen.path.as_str(), seen.header("x-fd-key")) {
                ("/media", Some("video-key")) => "video",
                ("/media", Some("audio-key")) => "audio",
                _ => return response("403 Forbidden", "", ""),
            };
            response(
                "206 Partial Content",
                "Content-Range: bytes 0-4/5\r\n",
                body,
            )
        }

        let (port, log) = serve(route).await;
        let client = client(port, &["tracks.delivery.test"]);
        let video = format!("http://tracks.delivery.test:{port}/video");
        let audio = format!("http://tracks.delivery.test:{port}/media");
        let spec = RequestSpec {
            offline_delivery: Some(Arc::from([
                OfflineDeliverySource {
                    url: video.clone(),
                    headers: HashMap::from([("X-Fd-Key".into(), "video-key".into())]),
                    domain: None,
                },
                OfflineDeliverySource {
                    url: audio.clone(),
                    headers: HashMap::from([("X-Fd-Key".into(), "audio-key".into())]),
                    domain: None,
                },
            ])),
            ..Default::default()
        };
        let range_request = |url: &str| {
            build_request(&client, url, reqwest::Method::GET, &spec).header("Range", "bytes=0-4")
        };
        let first = range_request(&video).send().await.unwrap();
        let target = first.url().clone();
        assert_eq!(target.as_str(), audio);
        assert_eq!(first.text().await.unwrap(), "video");
        let cached = range_request(target.as_str())
            .cached_redirect_from(&video)
            .send()
            .await
            .unwrap();
        assert_eq!(cached.status(), reqwest::StatusCode::PARTIAL_CONTENT);
        assert_eq!(cached.text().await.unwrap(), "video");
        // 音轨身份的凭据归属画面地址，不改变缓存跳转所用的投递凭据。
        let anchored = RequestSpec {
            credential_origin: Some(audio.clone()),
            ..spec.clone()
        };
        let cached = build_request(&client, target.as_str(), reqwest::Method::GET, &anchored)
            .header("Range", "bytes=0-4")
            .cached_redirect_from(&video)
            .send()
            .await
            .unwrap();
        assert_eq!(cached.text().await.unwrap(), "video");
        let direct_audio = range_request(&audio).anchor(&video).send().await.unwrap();
        assert_eq!(direct_audio.text().await.unwrap(), "audio");
        assert_eq!(
            hops(&log)
                .iter()
                .map(|hop| hop.path.as_str())
                .collect::<Vec<_>>(),
            ["/video", "/media", "/media", "/media", "/media"]
        );
    }

    #[tokio::test]
    async fn site_request_headers_fill_missing_values_without_crossing_origins()
    -> anyhow::Result<()> {
        use crate::site_request_headers::SiteRequestHeaders;

        fn route(seen: &Seen, port: u16) -> String {
            if seen.path == "/redirect" {
                redirect(
                    "302 Found",
                    &format!("http://cdn.rules.test:{port}/file"),
                    "",
                )
            } else {
                response("200 OK", "", "")
            }
        }

        let (port, log) = serve(route).await;
        let client = client(port, &["files.rules.test", "cdn.rules.test"]);
        let origin = format!("http://files.rules.test:{port}");
        let raw = serde_json::json!([{
            "origin": origin,
            "headers": {"Referer": "http://source.rules.test/page", "X-Mode": "default"}
        }]);
        let rules =
            Arc::new(SiteRequestHeaders::parse(&raw.to_string()).map_err(anyhow::Error::msg)?);
        let mut spec = RequestSpec {
            site_request_headers: Some(rules),
            ..RequestSpec::empty_get()
        };
        for path in ["/first", "/redirect"] {
            build_request(
                &client,
                &format!("{origin}{path}"),
                reqwest::Method::GET,
                &spec,
            )
            .send()
            .await?
            .error_for_status()?;
        }
        spec.referrer = "http://source.rules.test/explicit".to_owned();
        spec.extra_headers
            .insert("x-MODE".to_owned(), "explicit".to_owned());
        build_request(
            &client,
            &format!("{origin}/explicit"),
            reqwest::Method::HEAD,
            &spec,
        )
        .send()
        .await?
        .error_for_status()?;

        let seen = hops(&log);
        for hop in &seen[..2] {
            assert_eq!(hop.header("referer"), Some("http://source.rules.test/page"));
            assert_eq!(hop.header("x-mode"), Some("default"));
        }
        assert_eq!(seen[2].host, "cdn.rules.test");
        assert_eq!(
            seen[2].header("referer"),
            Some(format!("{origin}/redirect").as_str())
        );
        assert_eq!(seen[2].header("x-mode"), None);
        assert_eq!(
            seen[3].header("referer"),
            Some("http://source.rules.test/explicit")
        );
        assert_eq!(seen[3].header("x-mode"), Some("explicit"));
        Ok(())
    }

    fn response(status: &str, extra: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn redirect(status: &str, location: &str, extra: &str) -> String {
        response(status, &format!("Location: {location}\r\n{extra}"), "")
    }

    /// 解析到本机测试服务器的下载 client（与生产同样关闭自动跟随、挂共享 jar）。
    fn client(port: u16, hosts: &[&str]) -> reqwest::Client {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        hosts
            .iter()
            .fold(
                configure_download_client(reqwest::Client::builder().no_proxy(), false),
                |builder, host| builder.resolve(host, addr),
            )
            .build()
            .unwrap()
    }

    fn hops(log: &Log) -> Vec<Seen> {
        log.lock().unwrap().clone()
    }

    #[test]
    fn user_agent_selection_skips_invalid_and_blank_candidates() {
        let mut headers = HashMap::from([
            ("User-Agent".into(), "bad\r\nInjected: value".into()),
            ("USER-AGENT".into(), " \t".into()),
            ("user-agent".into(), "lower".into()),
            ("User-agent".into(), "mixed".into()),
        ]);
        assert_eq!(super::selected_user_agent(&headers), Some("mixed"));
        headers.insert("User-Agent".into(), "canonical".into());
        assert_eq!(super::selected_user_agent(&headers), Some("canonical"));
    }

    #[test]
    fn request_user_agent_is_unique_and_blank_overrides_fall_through() {
        let client = reqwest::Client::new();
        let url = "https://example.test/file";
        let mut spec = RequestSpec {
            site_request_headers: Some(Arc::new(
                crate::site_request_headers::SiteRequestHeaders::parse(
                    r#"[{"origin":"https://example.test","headers":{"USER-AGENT":"  "}}]"#,
                )
                .unwrap(),
            )),
            site_user_agent_rules: crate::site_user_agent::Rules::parse(
                r#"[{"domain":"example.test","includeSubdomains":false,"userAgent":"Domain"}]"#,
            )
            .unwrap(),
            origin_headers: vec![crate::site_request_headers::OriginHeaders {
                origin: "https://example.test".into(),
                headers: HashMap::from([("User-Agent".into(), " \t".into())]),
            }],
            ..RequestSpec::empty_get()
        };
        spec.extra_headers.insert("user-agent".into(), " ".into());
        let request = build_request(&client, url, reqwest::Method::GET, &spec)
            .header("User-Agent", "  ")
            .first_hop();
        assert_eq!(request.headers()["user-agent"], "Domain");
        assert_eq!(super::snapshot_user_agent(&spec, url, "client"), "Domain");

        spec.extra_headers
            .insert("user-agent".into(), "task".into());
        let request = build_request(&client, url, reqwest::Method::GET, &spec)
            .header("user-agent", "lower")
            .header("User-Agent", "request")
            .header("USER-AGENT", "upper")
            .header("User-Agent", "\t")
            .first_hop();
        assert_eq!(request.headers().get_all("user-agent").iter().count(), 1);
        assert_eq!(request.headers()["user-agent"], "request");
    }

    #[test]
    fn plugin_snapshot_matches_http_user_agent_precedence() {
        let client = reqwest::Client::new();
        let meta = crate::intercept_port::RunMeta {
            user_agent: "Client-UA".into(),
            ..Default::default()
        };
        let mut spec = RequestSpec {
            site_user_agent_rules: crate::site_user_agent::Rules::parse(
                r#"[{"domain":"example.test","includeSubdomains":false,"userAgent":"Site-UA"}]"#,
            )
            .unwrap(),
            origin_headers: vec![crate::site_request_headers::OriginHeaders {
                origin: "https://example.test".into(),
                headers: HashMap::from([("uSeR-aGeNt".into(), "Plugin-UA".into())]),
            }],
            ..RequestSpec::empty_get()
        };
        let check = |spec: &RequestSpec, url, expected| {
            let actual = build_request(&client, url, reqwest::Method::GET, spec).first_hop();
            assert_eq!(
                actual
                    .headers()
                    .get(reqwest::header::USER_AGENT)
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or(&meta.user_agent),
                expected
            );
            let snapshot = crate::intercept::patch::request_snapshot(url, spec, &meta);
            assert_eq!(snapshot.user_agent, expected);
        };
        check(&spec, "https://example.test/file", "Plugin-UA");
        check(&spec, "http://example.test/file", "Site-UA");
        spec.extra_headers
            .insert("User-Agent".into(), "Captured-UA".into());
        check(&spec, "https://example.test/file", "Plugin-UA");
        check(&spec, "http://example.test/file", "Captured-UA");
        spec.extra_headers.clear();
        spec.explicit_user_agent = true;
        check(&spec, "http://example.test/file", "Client-UA");
        spec.explicit_user_agent = false;
        spec.pins.user_agent = true;
        check(&spec, "http://example.test/file", "Client-UA");
        let snapshot = crate::intercept::patch::request_snapshot(
            "http://example.test/file",
            &spec,
            &crate::intercept_port::RunMeta::default(),
        );
        assert_eq!(
            snapshot.user_agent,
            crate::http_client::client_user_agent("")
        );
    }

    #[tokio::test]
    async fn active_user_agent_overlay_does_not_replace_request_credentials() {
        use crate::http_exchange::{ActiveRequestIdentity, DownloadSpec};
        use crate::site_request_headers::OriginHeaders;

        fn route(seen: &Seen, _: u16) -> String {
            if seen.path == "/entry" {
                redirect("302 Found", "/file", "")
            } else {
                response("200 OK", "", "data")
            }
        }

        let (port, log) = serve(route).await;
        let url = format!("http://measure.ua.test:{port}/entry");
        let mut worker = RequestSpec {
            cookies: "sid=worker".into(),
            referrer: "http://measure.ua.test/private".into(),
            origin_headers: vec![OriginHeaders {
                origin: format!("http://measure.ua.test:{port}"),
                headers: HashMap::from([
                    ("User-Agent".into(), "Plugin-UA".into()),
                    ("Authorization".into(), "Bearer worker".into()),
                ]),
            }],
            ..RequestSpec::empty_get()
        };
        worker.pins.user_agent = true;
        let identity = Arc::new(ActiveRequestIdentity::new(
            &format!("http://measure.ua.test:{port}/worker"),
            "Queue-UA",
            &worker,
        ));
        let worker = DownloadSpec::new(worker).with_active_identity(Some(&identity));
        let (ua, client_ua) = identity.current_for(&Url::parse(&url).unwrap()).unwrap();
        assert!(Arc::ptr_eq(&ua, &worker.current()));
        assert_eq!(client_ua, "Queue-UA");
        let stored = RequestSpec {
            cookies: "sid=stored".into(),
            referrer: format!("http://measure.ua.test:{port}/public"),
            extra_headers: HashMap::from([("Authorization".into(), "Bearer stored".into())]),
            ..RequestSpec::empty_get()
        };

        build_request(
            &client(port, &["measure.ua.test"]),
            &url,
            reqwest::Method::GET,
            &stored,
        )
        .with_user_agent_spec(Some(&ua))
        .send()
        .await
        .unwrap();
        let seen = hops(&log);
        assert_eq!(seen.len(), 2);
        for hop in &seen {
            assert_eq!(hop.header("user-agent"), Some("Plugin-UA"));
            assert_eq!(hop.header("cookie"), Some("sid=stored"));
            assert_eq!(hop.header("authorization"), Some("Bearer stored"));
            assert_eq!(hop.header("referer"), Some(stored.referrer.as_str()));
        }
    }

    #[tokio::test]
    async fn site_user_agent_matches_each_hop_and_preserves_explicit_ua() {
        fn route(seen: &Seen, port: u16) -> String {
            let target = match seen.host.as_str() {
                "source.ua.test" => "cdn.ua.test",
                "cdn.ua.test" => "unmatched.test",
                _ => return response("200 OK", "", ""),
            };
            redirect("302 Found", &format!("http://{target}:{port}/payload"), "")
        }
        let (port, log) = serve(route).await;
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let client = configure_download_client(
            reqwest::Client::builder()
                .no_proxy()
                .user_agent("Queue-UA")
                .resolve("source.ua.test", addr)
                .resolve("cdn.ua.test", addr)
                .resolve("unmatched.test", addr),
            false,
        )
        .build()
        .unwrap();
        let url = format!("http://source.ua.test:{port}/payload");
        let spec = RequestSpec {
            site_request_headers: Some(std::sync::Arc::new(
                crate::site_request_headers::SiteRequestHeaders::parse(
                    &serde_json::json!([
                        {
                            "origin": format!("http://source.ua.test:{port}"),
                            "headers": {"User-Agent": "Origin-Default-UA"}
                        },
                        {
                            "origin": format!("http://unmatched.test:{port}"),
                            "headers": {"User-Agent": "Fallback-UA"}
                        }
                    ])
                    .to_string(),
                )
                .unwrap(),
            )),
            site_user_agent_rules: crate::site_user_agent::Rules::parse(
                r#"[{"domain":"source.ua.test","includeSubdomains":false,"userAgent":"Source-UA"},
                    {"domain":"cdn.ua.test","includeSubdomains":false,"userAgent":"CDN-UA"}]"#,
            )
            .unwrap(),
            ..RequestSpec::empty_get()
        };
        build_request(&client, &url, reqwest::Method::HEAD, &spec)
            .send()
            .await
            .unwrap();
        build_request(&client, &url, reqwest::Method::GET, &spec)
            .header("Range", "bytes=0-0")
            .send()
            .await
            .unwrap();

        let mut explicit = spec.clone();
        explicit
            .extra_headers
            .insert("uSeR-aGeNt".to_owned(), "Explicit-UA".to_owned());
        build_request(&client, &url, reqwest::Method::GET, &explicit)
            .send()
            .await
            .unwrap();
        let mut pinned = spec;
        pinned.pins.user_agent = true;
        build_request(&client, &url, reqwest::Method::GET, &pinned)
            .send()
            .await
            .unwrap();

        let seen = hops(&log);
        // The exact-origin site header wins over the source domain rule; the CDN hop has only a
        // domain rule, and the unmatched hop falls back to its exact-origin header.
        for triplet in [&seen[0..3], &seen[3..6]] {
            assert_eq!(
                triplet
                    .iter()
                    .map(|r| r.header("user-agent"))
                    .collect::<Vec<_>>(),
                [
                    Some("Origin-Default-UA"),
                    Some("CDN-UA"),
                    Some("Fallback-UA")
                ],
            );
        }
        assert!(seen[0..3].iter().all(|r| r.method == "HEAD"));
        assert!(
            seen[3..6]
                .iter()
                .all(|r| r.header("range") == Some("bytes=0-0"))
        );
        assert!(
            seen[6..9]
                .iter()
                .all(|r| r.header("user-agent") == Some("Explicit-UA"))
        );
        // A plugin pin keeps domain rules away but, as before them, not exact-origin site headers.
        assert_eq!(
            seen[9..12]
                .iter()
                .map(|r| r.header("user-agent"))
                .collect::<Vec<_>>(),
            [
                Some("Origin-Default-UA"),
                Some("Queue-UA"),
                Some("Fallback-UA")
            ],
        );
    }

    #[tokio::test]
    async fn site_user_agent_does_not_override_bot_challenge_retry() {
        fn route(seen: &Seen, port: u16) -> String {
            if seen.host == "source.ua.test" {
                return redirect(
                    "302 Found",
                    &format!("http://challenge.ua.test:{port}/payload"),
                    "",
                );
            }
            if seen.header("user-agent") == Some("Site-UA") {
                return response("403 Forbidden", "cf-mitigated: challenge\r\n", "");
            }
            response(
                "200 OK",
                "Content-Type: application/octet-stream\r\n",
                "data",
            )
        }
        let (port, log) = serve(route).await;
        let client = client(port, &["source.ua.test", "challenge.ua.test"]);
        let url = format!("http://source.ua.test:{port}/payload");
        let spec = RequestSpec {
            site_user_agent_rules: crate::site_user_agent::Rules::parse(
                r#"[{"domain":"challenge.ua.test","includeSubdomains":false,"userAgent":"Site-UA"}]"#,
            )
            .unwrap(),
            ..RequestSpec::empty_get()
        };
        let (info, adapted, _) = crate::downloader::resolve_file_info_held(&client, &url, &spec)
            .await
            .unwrap();
        assert_eq!(info.total_bytes, 4);
        let seen = hops(&log);
        assert_eq!(seen.len(), 4);
        assert_eq!(seen[1].header("user-agent"), Some("Site-UA"));
        assert!(
            seen[3]
                .header("user-agent")
                .is_some_and(|ua| ua.starts_with("FluxDown/"))
        );

        let db = crate::db::Db::connect("sqlite::memory:").await.unwrap();
        db.insert_task("t", &url, "f.bin", "", 1, 0, "", "", "", 1)
            .await
            .unwrap();
        let (_, _, original_headers) = db.load_task_request_context("t").await.unwrap().unwrap();
        let adapted = adapted.expect("held probe used the neutral UA");
        crate::http_exchange::persist_adapted_spec(&db, "t", &adapted).await;
        let (_, _, headers) = db.load_task_request_context("t").await.unwrap().unwrap();
        assert_eq!(headers, original_headers);

        let (_, adapted) =
            crate::downloader::resolve_file_info_with_ua_fallback(&client, &url, &spec)
                .await
                .unwrap();
        let adapted = adapted.expect("ranged probe used the neutral UA");
        crate::http_exchange::persist_adapted_spec(&db, "t", &adapted).await;
        let (_, _, headers) = db.load_task_request_context("t").await.unwrap().unwrap();
        assert_eq!(headers, original_headers);

        let run = crate::http_exchange::DownloadSpec::new(spec.clone());
        let mut trace = super::RequestTrace::default();
        let rejected = build_request(&client, &url, reqwest::Method::GET, &spec)
            .send_tracked(&mut trace)
            .await
            .unwrap();
        let neutral = run
            .escape_bot_challenge(&spec, &rejected, &trace, &db, "t")
            .await
            .expect("data request requires a neutral retry");
        let retried = build_request(&client, &url, reqwest::Method::GET, &neutral)
            .send()
            .await
            .unwrap();
        assert_eq!(retried.status(), reqwest::StatusCode::OK);
        let (_, _, headers) = db.load_task_request_context("t").await.unwrap().unwrap();
        assert_eq!(headers, original_headers);

        // The same UA string from captured headers still gets the normal persistent fallback.
        let mut captured = spec;
        captured
            .extra_headers
            .insert("User-Agent".into(), "Site-UA".into());
        db.set_task_request_context("t", "", "", r#"{"User-Agent":"Site-UA"}"#)
            .await
            .unwrap();
        let (_, adapted, _) = crate::downloader::resolve_file_info_held(&client, &url, &captured)
            .await
            .unwrap();
        let adapted = adapted.expect("captured UA also retried with a neutral UA");
        crate::http_exchange::persist_adapted_spec(&db, "t", &adapted).await;
        let (_, _, headers) = db.load_task_request_context("t").await.unwrap().unwrap();
        assert!(headers.contains(r#""User-Agent":"FluxDown/"#));

        captured.site_user_agent_rules = None;
        captured
            .extra_headers
            .insert("User-Agent".into(), "Captured-UA".into());
        captured
            .origin_headers
            .push(crate::site_request_headers::OriginHeaders {
                origin: format!("http://challenge.ua.test:{port}"),
                headers: [("User-Agent".into(), "Site-UA".into())].into(),
            });
        db.set_task_request_context("t", "", "", r#"{"User-Agent":"Captured-UA"}"#)
            .await
            .unwrap();
        let run = crate::http_exchange::DownloadSpec::new(captured.clone());
        let mut trace = super::RequestTrace::default();
        let rejected = build_request(&client, &url, reqwest::Method::GET, &captured)
            .send_tracked(&mut trace)
            .await
            .unwrap();
        assert_eq!(rejected.status(), reqwest::StatusCode::FORBIDDEN);
        assert!(
            run.escape_bot_challenge(&captured, &rejected, &trace, &db, "t")
                .await
                .is_none(),
            "an origin-scoped UA would mask the neutral retry"
        );
        let (_, _, headers) = db.load_task_request_context("t").await.unwrap().unwrap();
        assert_eq!(headers, r#"{"User-Agent":"Captured-UA"}"#);
    }

    #[tokio::test]
    async fn scoped_http_rejection_cannot_retry_with_https_referrer() -> anyhow::Result<()> {
        use crate::http_exchange::{ProbeRejections, resolve_file_info_held_once};

        let (port, log) = serve(|_, _| response("403 Forbidden", "", "")).await;
        let client = configure_download_client(
            reqwest::Client::builder()
                .no_proxy()
                .resolve("probe.ua.test", SocketAddr::from(([127, 0, 0, 1], port))),
            false,
        )
        .build()?;
        let origin = format!("http://probe.ua.test:{port}");
        let spec = RequestSpec {
            origin_headers: vec![crate::site_request_headers::OriginHeaders {
                origin: origin.clone(),
                headers: [("User-Agent".into(), "Scoped-UA".into())].into(),
            }],
            ..RequestSpec::empty_get()
        };
        // 直接发送降级后的无 Referer 一跳，用原始入口判断是否能改变线上请求。
        let mut rejected = ProbeRejections::default();
        assert!(
            resolve_file_info_held_once(&client, &format!("{origin}/file"), &spec, &mut rejected)
                .await
                .is_err()
        );
        assert!(
            rejected
                .scoped_retry(&spec, "https://entry.ua.test/start")
                .is_none()
        );
        assert!(
            rejected
                .scoped_retry(&spec, "http://entry.ua.test/start")
                .is_some()
        );
        let seen = hops(&log);
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].header("referer"), None);
        Ok(())
    }

    #[tokio::test]
    async fn scoped_probe_only_retries_for_a_missing_referrer() -> anyhow::Result<()> {
        fn route(seen: &Seen, port: u16) -> String {
            if seen.host == "entry.ua.test" {
                return redirect(
                    "302 Found",
                    &format!("http://probe.ua.test:{port}/target"),
                    "",
                );
            }
            if seen.path == "/needs-ref"
                && seen.header("referer") == Some(format!("http://probe.ua.test:{port}/").as_str())
            {
                return response(
                    "200 OK",
                    "Content-Type: application/octet-stream\r\n",
                    "data",
                );
            }
            response("403 Forbidden", "", "")
        }
        let (port, log) = serve(route).await;
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let client = configure_download_client(
            reqwest::Client::builder()
                .no_proxy()
                .resolve("probe.ua.test", addr)
                .resolve("entry.ua.test", addr),
            false,
        )
        .build()?;
        let mut spec = RequestSpec {
            origin_headers: vec![crate::site_request_headers::OriginHeaders {
                origin: format!("http://probe.ua.test:{port}"),
                headers: [("User-Agent".into(), "Scoped-UA".into())].into(),
            }],
            ..RequestSpec::empty_get()
        };
        let probe = |path: &str| format!("http://probe.ua.test:{port}/{path}");
        let (info, adapted, _) =
            crate::downloader::resolve_file_info_held(&client, &probe("needs-ref"), &spec).await?;
        assert_eq!(info.total_bytes, 4);
        assert!(adapted.unwrap().extra_headers.is_empty());
        let redirected = format!("http://entry.ua.test:{port}/entry");
        assert!(
            crate::downloader::resolve_file_info_held(&client, &redirected, &spec)
                .await
                .is_err()
        );
        spec.origin_headers[0]
            .headers
            .insert("Referer".into(), "https://ref.test/".into());
        assert!(
            crate::downloader::resolve_file_info_held(&client, &probe("fixed"), &spec)
                .await
                .is_err()
        );
        let seen = hops(&log);
        assert_eq!(
            seen.iter().map(|hop| hop.path.as_str()).collect::<Vec<_>>(),
            ["/needs-ref", "/needs-ref", "/entry", "/target", "/fixed"]
        );
        assert!(
            seen.iter()
                .filter(|hop| hop.host == "probe.ua.test")
                .all(|hop| hop.header("user-agent") == Some("Scoped-UA"))
        );
        Ok(())
    }

    #[tokio::test]
    async fn ordinary_refusals_override_the_captured_client_default() -> anyhow::Result<()> {
        use crate::http_client::{DEFAULT_BROWSER_UA, DEFAULT_UA};

        fn route(seen: &Seen, port: u16) -> String {
            if seen.header("user-agent") == Some(DEFAULT_UA)
                && seen.header("referer") == Some(format!("http://probe.ua.test:{port}/").as_str())
            {
                return response(
                    "200 OK",
                    "Content-Type: application/octet-stream\r\n",
                    "data",
                );
            }
            response(
                if seen.path == "/limited" {
                    "429 Too Many Requests"
                } else {
                    "403 Forbidden"
                },
                "",
                "",
            )
        }

        let (port, log) = serve(route).await;
        let client = configure_download_client(
            reqwest::Client::builder()
                .no_proxy()
                .user_agent(DEFAULT_BROWSER_UA)
                .resolve("probe.ua.test", SocketAddr::from(([127, 0, 0, 1], port))),
            false,
        )
        .build()?;
        let mut spec = RequestSpec {
            explicit_user_agent: true,
            extra_headers: [("User-Agent".into(), DEFAULT_BROWSER_UA.into())].into(),
            ..RequestSpec::empty_get()
        };
        for path in ["/forbidden", "/limited", "/replaced"] {
            if path == "/replaced" {
                spec.extra_headers.clear();
            }
            let url = format!("http://probe.ua.test:{port}{path}");
            let (info, adapted, _) =
                crate::downloader::resolve_file_info_held(&client, &url, &spec).await?;
            assert_eq!(info.total_bytes, 4);
            assert!(crate::http_exchange::has_neutral_ua(&adapted.unwrap()));
            assert_eq!(
                hops(&log)
                    .iter()
                    .filter(|hop| hop.path == path)
                    .map(|hop| hop.header("user-agent"))
                    .collect::<Vec<_>>(),
                [
                    Some(DEFAULT_BROWSER_UA),
                    Some(DEFAULT_BROWSER_UA),
                    Some(DEFAULT_UA)
                ],
            );
        }
        Ok(())
    }

    #[tokio::test]
    async fn explicit_browser_identity_is_preserved_when_only_referrer_is_missing()
    -> anyhow::Result<()> {
        use crate::http_client::DEFAULT_BROWSER_UA;
        fn route(seen: &Seen, port: u16) -> String {
            if seen.header("user-agent") == Some(DEFAULT_BROWSER_UA)
                && seen.header("referer") == Some(format!("http://probe.ua.test:{port}/").as_str())
            {
                return response(
                    "200 OK",
                    "Content-Type: application/octet-stream\r\n",
                    "data",
                );
            }
            response("403 Forbidden", "", "")
        }
        let (port, log) = serve(route).await;
        let client = configure_download_client(
            reqwest::Client::builder()
                .no_proxy()
                .user_agent(DEFAULT_BROWSER_UA)
                .resolve("probe.ua.test", SocketAddr::from(([127, 0, 0, 1], port))),
            false,
        )
        .build()?;
        for (path, headers) in [
            (
                "/captured",
                [("User-Agent".into(), DEFAULT_BROWSER_UA.into())]
                    .into_iter()
                    .collect(),
            ),
            ("/client", HashMap::new()),
        ] {
            let spec = RequestSpec {
                explicit_user_agent: true,
                extra_headers: headers,
                ..RequestSpec::empty_get()
            };
            let url = format!("http://probe.ua.test:{port}{path}");
            let (info, adapted, _) =
                crate::downloader::resolve_file_info_held(&client, &url, &spec).await?;
            assert_eq!(info.total_bytes, 4);
            let adapted = adapted.unwrap();
            assert_eq!(adapted.extra_headers, spec.extra_headers);
            assert!(!adapted.referrer.is_empty());
            let seen = hops(&log);
            assert_eq!(
                seen.iter()
                    .filter(|hop| hop.path == path)
                    .map(|hop| hop.header("user-agent"))
                    .collect::<Vec<_>>(),
                [Some(DEFAULT_BROWSER_UA), Some(DEFAULT_BROWSER_UA)]
            );
        }
        Ok(())
    }

    // Exercise the actual creation snapshot, which promotes the capture to
    // the client default while retaining provenance only for this first start.
    fn retry_probe_spec(first_capture: bool) -> RequestSpec {
        use crate::http_client::DEFAULT_BROWSER_UA;
        let mut extra_headers = HashMap::new();
        let task_ua = if first_capture {
            extra_headers.insert("User-Agent".into(), DEFAULT_BROWSER_UA.into());
            ""
        } else {
            DEFAULT_BROWSER_UA
        };
        let initial_captured_user_agent = snapshot_task_user_agent(&mut extra_headers, task_ua);
        assert_eq!(initial_captured_user_agent, first_capture);
        RequestSpec {
            explicit_user_agent: true,
            initial_captured_user_agent,
            extra_headers,
            ..RequestSpec::empty_get()
        }
    }

    fn retry_probe_client(port: u16) -> anyhow::Result<reqwest::Client> {
        Ok(configure_download_client(
            reqwest::Client::builder()
                .no_proxy()
                .user_agent(crate::http_client::DEFAULT_BROWSER_UA)
                .resolve("retry.ua.test", SocketAddr::from(([127, 0, 0, 1], port))),
            false,
        )
        .build()?)
    }

    fn probe_data() -> String {
        response(
            "200 OK",
            "Content-Type: application/octet-stream\r\n",
            "data",
        )
    }

    #[tokio::test]
    async fn task_ua_survives_two_transport_disconnects() -> anyhow::Result<()> {
        use crate::http_client::DEFAULT_BROWSER_UA;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let counter = AtomicUsize::new(0);
        let (port, log) = serve(move |seen, _| {
            if counter.fetch_add(1, Ordering::Relaxed) < 2 {
                return String::new(); // EOF before the HTTP response
            }
            if seen.header("user-agent") == Some(DEFAULT_BROWSER_UA) {
                probe_data()
            } else {
                response("403 Forbidden", "", "")
            }
        })
        .await;
        let client = retry_probe_client(port)?;
        let url = format!("http://retry.ua.test:{port}/file.bin");
        let (info, _, _) =
            crate::downloader::resolve_file_info_held(&client, &url, &retry_probe_spec(false))
                .await?;
        assert_eq!(info.total_bytes, 4);
        let seen = hops(&log);
        assert_eq!(seen.len(), 3);
        assert!(
            seen.iter()
                .all(|h| h.header("user-agent") == Some(DEFAULT_BROWSER_UA))
        );
        Ok(())
    }

    #[tokio::test]
    async fn task_ua_gets_inferred_referrer_even_after_transport_disconnect() -> anyhow::Result<()>
    {
        use crate::http_client::DEFAULT_BROWSER_UA;
        use std::sync::atomic::{AtomicUsize, Ordering};
        let counter = AtomicUsize::new(0);
        let (port, log) = serve(move |seen, port| {
            if counter.fetch_add(1, Ordering::Relaxed) == 0 {
                return String::new();
            }
            if seen.header("user-agent") == Some(DEFAULT_BROWSER_UA)
                && seen.header("referer") == Some(format!("http://retry.ua.test:{port}/").as_str())
            {
                probe_data()
            } else {
                response("403 Forbidden", "", "")
            }
        })
        .await;
        let client = retry_probe_client(port)?;
        let url = format!("http://retry.ua.test:{port}/file.bin");
        let (info, adapted, _) =
            crate::downloader::resolve_file_info_held(&client, &url, &retry_probe_spec(false))
                .await?;
        assert_eq!(info.total_bytes, 4);
        assert_eq!(
            adapted.unwrap().referrer,
            format!("http://retry.ua.test:{port}/")
        );
        let seen = hops(&log);
        assert_eq!(seen.len(), 3);
        assert!(
            seen.iter()
                .all(|h| h.header("user-agent") == Some(DEFAULT_BROWSER_UA))
        );
        assert_eq!(seen[1].header("referer"), None);
        assert_eq!(
            seen[2].header("referer"),
            Some(format!("http://retry.ua.test:{port}/").as_str())
        );
        Ok(())
    }

    #[tokio::test]
    async fn task_ua_survives_head_and_range_disconnect_until_plain_get() -> anyhow::Result<()> {
        use crate::http_client::DEFAULT_BROWSER_UA;
        use crate::http_exchange::adapt_probe_request;
        use crate::job::ProbeKind;
        let (port, log) = serve(|seen, _| {
            if seen.method == "HEAD" || seen.header("range").is_some() {
                return String::new();
            }
            if seen.header("user-agent") == Some(DEFAULT_BROWSER_UA) {
                probe_data()
            } else {
                response("403 Forbidden", "", "")
            }
        })
        .await;
        let client = retry_probe_client(port)?;
        let url = format!("http://retry.ua.test:{port}/file.bin");
        let (info, _, _) = adapt_probe_request(
            &client,
            &url,
            &retry_probe_spec(false),
            ProbeKind::HeadAndRange,
            None,
        )
        .await?;
        assert_eq!(info.total_bytes, 4);
        let seen = hops(&log);
        assert_eq!(seen.iter().filter(|h| h.method == "HEAD").count(), 3);
        assert_eq!(
            seen.iter().filter(|h| h.header("range").is_some()).count(),
            3
        );
        assert_eq!(
            seen.iter()
                .filter(|h| h.method == "GET" && h.header("range").is_none())
                .count(),
            1
        );
        assert!(
            seen.iter()
                .all(|h| h.header("user-agent") == Some(DEFAULT_BROWSER_UA))
        );
        Ok(())
    }

    #[tokio::test]
    async fn first_captured_ua_still_falls_back_after_two_transport_disconnects()
    -> anyhow::Result<()> {
        use crate::http_client::{DEFAULT_BROWSER_UA, DEFAULT_UA};
        use std::sync::atomic::{AtomicUsize, Ordering};
        let counter = AtomicUsize::new(0);
        let (port, log) = serve(move |seen, _| {
            if counter.fetch_add(1, Ordering::Relaxed) < 2 {
                return String::new();
            }
            if seen.header("user-agent") == Some(DEFAULT_UA) {
                probe_data()
            } else {
                response("403 Forbidden", "", "")
            }
        })
        .await;
        let client = retry_probe_client(port)?;
        let url = format!("http://retry.ua.test:{port}/file.bin");
        let (info, adapted, _) =
            crate::downloader::resolve_file_info_held(&client, &url, &retry_probe_spec(true))
                .await?;
        assert_eq!(info.total_bytes, 4);
        assert!(crate::http_exchange::has_neutral_ua(&adapted.unwrap()));
        assert_eq!(
            hops(&log)
                .iter()
                .map(|h| h.header("user-agent"))
                .collect::<Vec<_>>(),
            [
                Some(DEFAULT_BROWSER_UA),
                Some(DEFAULT_BROWSER_UA),
                Some(DEFAULT_UA)
            ]
        );
        Ok(())
    }

    fn site_ua_headers(
        port: u16,
        ua: &str,
    ) -> std::sync::Arc<crate::site_request_headers::SiteRequestHeaders> {
        let rules = serde_json::json!([{
            "origin": format!("http://retry.ua.test:{port}"),
            "headers": {"User-Agent": ua},
        }]);
        std::sync::Arc::new(
            crate::site_request_headers::SiteRequestHeaders::parse(&rules.to_string()).unwrap(),
        )
    }

    #[tokio::test]
    async fn rejected_first_capture_uses_the_site_header_ua_before_the_global_ua()
    -> anyhow::Result<()> {
        use crate::http_client::DEFAULT_BROWSER_UA;
        let (port, log) = serve(|seen, port| match seen.header("user-agent") {
            Some("Site-UA") if seen.path == "/moved.bin" => redirect(
                "302 Found",
                &format!("http://other.ua.test:{port}/file.bin"),
                "",
            ),
            Some("Site-UA") if seen.host == "retry.ua.test" => probe_data(),
            Some("Global-UA") if seen.host == "other.ua.test" => probe_data(),
            _ => response("403 Forbidden", "", ""),
        })
        .await;
        let client = configure_download_client(
            reqwest::Client::builder()
                .no_proxy()
                .user_agent(DEFAULT_BROWSER_UA)
                .resolve("retry.ua.test", SocketAddr::from(([127, 0, 0, 1], port)))
                .resolve("other.ua.test", SocketAddr::from(([127, 0, 0, 1], port))),
            false,
        )
        .build()?;
        let captured = RequestSpec {
            initial_capture_fallback_ua: Some("Global-UA".into()),
            site_request_headers: Some(site_ua_headers(port, "Site-UA")),
            ..retry_probe_spec(true)
        };
        // 插件整表替换请求头并固定 Referer：捕获值只由 client 发出，换到站点 UA 时
        // 请求头表不变，不能被当成重复请求而停止。
        let mut replaced = captured.clone();
        replaced.extra_headers.clear();
        replaced.referrer = format!("http://retry.ua.test:{port}/");
        replaced.pins.referrer = true;
        for (spec, path, expected) in [
            (
                &captured,
                "/file.bin",
                &[Some(DEFAULT_BROWSER_UA), Some("Site-UA")][..],
            ),
            (
                &replaced,
                "/file.bin",
                &[Some(DEFAULT_BROWSER_UA), Some("Site-UA")][..],
            ),
            (
                &captured,
                "/moved.bin",
                &[Some(DEFAULT_BROWSER_UA), Some("Site-UA"), Some("Global-UA")][..],
            ),
        ] {
            log.lock().unwrap().clear();
            let url = format!("http://retry.ua.test:{port}{path}");
            let (info, _, _) =
                crate::downloader::resolve_file_info_held(&client, &url, spec).await?;
            assert_eq!(info.total_bytes, 4);
            let seen = hops(&log);
            assert_eq!(
                seen.iter()
                    .map(|hop| hop.header("user-agent"))
                    .collect::<Vec<_>>(),
                expected
            );
        }
        Ok(())
    }

    #[test]
    fn removing_the_first_captured_ua_does_not_resend_it_from_the_client() {
        use super::{HttpRequest, Method, USER_AGENT, snapshot_user_agent};
        use crate::http_client::{DEFAULT_BROWSER_UA, DEFAULT_UA};
        let client = reqwest::Client::builder()
            .no_proxy()
            .user_agent(DEFAULT_BROWSER_UA)
            .build()
            .unwrap();
        let url = "http://retry.ua.test:80/file.bin";
        for (site, configured, expected) in [
            (None, Some("Global-UA"), "Global-UA"),
            (None, Some(""), DEFAULT_UA),
            (None, None, DEFAULT_UA),
            (Some("Site-UA"), Some("Global-UA"), "Site-UA"),
        ] {
            // 与 `removeHeaders: ["User-Agent"]` 的补丁结果相同。
            let mut spec = retry_probe_spec(true);
            spec.extra_headers.clear();
            spec.pins.user_agent = true;
            spec.initial_capture_fallback_ua = configured.map(str::to_owned);
            spec.site_request_headers = site.map(|ua| site_ua_headers(80, ua));
            let request = HttpRequest::new(&client, url, Method::GET, &spec).first_hop();
            assert_eq!(request.headers()[USER_AGENT], expected);
            assert_eq!(
                snapshot_user_agent(&spec, url, DEFAULT_BROWSER_UA),
                expected
            );
        }
    }

    #[tokio::test]
    async fn replaced_headers_try_the_captured_ua_with_inferred_referrer() -> anyhow::Result<()> {
        use crate::http_client::DEFAULT_BROWSER_UA;
        let (port, log) = serve(|seen, port| {
            if seen.header("user-agent") == Some(DEFAULT_BROWSER_UA)
                && seen.header("referer") == Some(format!("http://retry.ua.test:{port}/").as_str())
            {
                probe_data()
            } else {
                response("403 Forbidden", "", "")
            }
        })
        .await;
        let client = retry_probe_client(port)?;
        let url = format!("http://retry.ua.test:{port}/file.bin");
        let mut spec = retry_probe_spec(true);
        spec.extra_headers.clear();
        spec.initial_capture_fallback_ua = Some("Global-UA".into());
        let (info, _, _) = crate::downloader::resolve_file_info_held(&client, &url, &spec).await?;
        assert_eq!(info.total_bytes, 4);
        assert_eq!(hops(&log).len(), 2);
        Ok(())
    }

    #[tokio::test]
    async fn plain_probe_rejections_fall_back_to_client_ua_with_referrer() {
        use crate::downloader::resolve_file_info_held;
        use crate::http_client::DEFAULT_BROWSER_UA;

        fn route(seen: &Seen, port: u16) -> String {
            if seen.host == "entry.ua.test" {
                if seen.header("user-agent") == Some(DEFAULT_BROWSER_UA) {
                    return response(
                        "200 OK",
                        "Content-Type: application/octet-stream\r\n",
                        "data",
                    );
                }
                return redirect(
                    "302 Found",
                    &format!("http://probe.ua.test:{port}/redirected.bin"),
                    "",
                );
            }
            if seen.header("user-agent") == Some("Queue-UA")
                && seen.header("referer") == Some(format!("http://probe.ua.test:{port}/").as_str())
            {
                return response(
                    "200 OK",
                    "Content-Type: application/octet-stream\r\n",
                    "data",
                );
            }
            let status = if seen.path == "/limited.bin" {
                "429 Too Many Requests"
            } else {
                "403 Forbidden"
            };
            response(status, "", "")
        }

        let (port, log) = serve(route).await;
        let client = configure_download_client(
            reqwest::Client::builder()
                .no_proxy()
                .user_agent("Queue-UA")
                .resolve("probe.ua.test", SocketAddr::from(([127, 0, 0, 1], port)))
                .resolve("entry.ua.test", SocketAddr::from(([127, 0, 0, 1], port))),
            false,
        )
        .build()
        .unwrap();
        let spec = RequestSpec {
            site_user_agent_rules: crate::site_user_agent::Rules::parse(
                r#"[{"domain":"probe.ua.test","includeSubdomains":false,"userAgent":"Site-UA"}]"#,
            )
            .unwrap(),
            ..RequestSpec::empty_get()
        };
        for path in ["/forbidden.bin", "/limited.bin"] {
            let url = format!("http://probe.ua.test:{port}{path}");
            let (info, adapted, _) = resolve_file_info_held(&client, &url, &spec).await.unwrap();
            assert_eq!(info.total_bytes, 4);
            let adapted = adapted.expect("probe required the client UA and inferred Referer");
            assert!(adapted.temporary_adapted_user_agent);
            let seen = hops(&log);
            assert_eq!(
                seen.iter()
                    .filter(|hop| hop.path == path)
                    .map(|hop| hop.header("user-agent"))
                    .collect::<Vec<_>>(),
                [Some("Site-UA"), Some(DEFAULT_BROWSER_UA), Some("Queue-UA")],
            );
        }

        let url = format!("http://probe.ua.test:{port}/pinned.bin");
        let mut pinned = spec;
        pinned.referrer = format!("http://probe.ua.test:{port}/");
        pinned.pins.referrer = true;
        pinned.site_user_agent_rules = crate::site_user_agent::Rules::parse(
            &serde_json::json!([{
                "domain": "probe.ua.test",
                "includeSubdomains": false,
                "userAgent": DEFAULT_BROWSER_UA,
            }])
            .to_string(),
        )
        .unwrap();
        let (info, adapted, _) = resolve_file_info_held(&client, &url, &pinned)
            .await
            .unwrap();
        assert_eq!(info.total_bytes, 4);
        assert!(adapted.unwrap().temporary_adapted_user_agent);
        assert_eq!(
            hops(&log)
                .iter()
                .filter(|hop| hop.path == "/pinned.bin")
                .map(|hop| hop.header("user-agent"))
                .collect::<Vec<_>>(),
            [Some(DEFAULT_BROWSER_UA), Some("Queue-UA")],
        );

        log.lock().unwrap().clear();
        let url = format!("http://entry.ua.test:{port}/start.bin");
        let (info, _, _) = resolve_file_info_held(&client, &url, &pinned)
            .await
            .unwrap();
        assert_eq!(info.total_bytes, 4);
        assert_eq!(
            hops(&log)
                .iter()
                .map(|hop| (hop.host.as_str(), hop.header("user-agent")))
                .collect::<Vec<_>>(),
            [
                ("entry.ua.test", Some("Queue-UA")),
                ("probe.ua.test", Some(DEFAULT_BROWSER_UA)),
                ("entry.ua.test", Some(DEFAULT_BROWSER_UA)),
            ],
        );
    }

    #[tokio::test]
    async fn probe_utilizing_site_ua_before_redirect_does_not_persist_browser_fallback() {
        use crate::http_client::DEFAULT_BROWSER_UA;
        use crate::http_exchange::adapt_probe_request;
        use crate::http_exchange::persist_adapted_spec;
        use crate::job::ProbeKind;

        fn route(seen: &Seen, port: u16) -> String {
            if seen.host == "start.ua.test" {
                if seen.header("user-agent") == Some(DEFAULT_BROWSER_UA) {
                    return response(
                        "200 OK",
                        "Content-Type: application/octet-stream\r\n",
                        "data",
                    );
                }
                return redirect(
                    "302 Found",
                    &format!("http://denied.ua.test:{port}/f.bin"),
                    "",
                );
            }
            response("403 Forbidden", "", "")
        }

        let (port, log) = serve(route).await;
        let client = client(port, &["start.ua.test", "denied.ua.test"]);
        let url = format!("http://start.ua.test:{port}/f.bin");
        let spec = RequestSpec {
            site_user_agent_rules: crate::site_user_agent::Rules::parse(
                r#"[{"domain":"start.ua.test","includeSubdomains":false,"userAgent":"Site-UA"}]"#,
            )
            .unwrap(),
            ..RequestSpec::empty_get()
        };
        let db = crate::db::Db::connect("sqlite::memory:").await.unwrap();
        db.insert_task("redirect-ua", &url, "f.bin", "", 0, 0, "", "", "", 0)
            .await
            .unwrap();

        for kind in [ProbeKind::Held, ProbeKind::HeadAndRange] {
            log.lock().unwrap().clear();
            let (info, adapted, _) = adapt_probe_request(&client, &url, &spec, kind, None)
                .await
                .unwrap();
            assert_eq!(info.total_bytes, 4);
            let adapted = adapted.unwrap();
            assert_eq!(adapted.extra_headers["User-Agent"], DEFAULT_BROWSER_UA);
            assert!(adapted.temporary_adapted_user_agent);
            let seen = hops(&log);
            assert!(
                seen.iter().any(|hop| hop.host == "start.ua.test"
                    && hop.header("user-agent") == Some("Site-UA"))
            );
            assert!(
                seen.iter().any(|hop| hop.host == "denied.ua.test"
                    && hop.header("user-agent") != Some("Site-UA"))
            );
            persist_adapted_spec(&db, "redirect-ua", &adapted).await;
            let (_, _, headers) = db
                .load_task_request_context("redirect-ua")
                .await
                .unwrap()
                .unwrap();
            assert!(!headers.to_ascii_lowercase().contains("user-agent"));
        }
    }

    #[tokio::test]
    async fn concurrent_site_ua_fallback_and_refresh_publish_the_merged_identity() {
        use std::sync::atomic::Ordering;
        use std::time::Duration;

        use crate::downloader::test_support::{RefreshScript, params_with_interceptor};
        use crate::http_client::client_user_agent;
        use crate::http_exchange::{ActiveRequestIdentity, DownloadSpec};
        use crate::intercept::Refresher;
        use crate::url_kind::ProtocolKind;

        let (port, _) =
            serve(|_, _| response("403 Forbidden", "cf-mitigated: challenge\r\n", "")).await;
        let client = client(port, &["refresh.ua.test"]);
        let url = format!("http://refresh.ua.test:{port}/f.bin");
        let base = RequestSpec {
            site_user_agent_rules: crate::site_user_agent::Rules::parse(
                r#"[{"domain":"refresh.ua.test","includeSubdomains":false,"userAgent":"Site-UA"}]"#,
            )
            .unwrap(),
            ..RequestSpec::empty_get()
        };
        let source = Url::parse(&url).unwrap();
        for (reply, expected_ua, temporary, rewritten_url) in [
            (
                r#"{"cookies":"sid=fresh"}"#,
                client_user_agent(""),
                true,
                None,
            ),
            // Refresh permits the same host on a different port, not a different host.
            (
                r#"{"cookies":"sid=fresh","userAgent":"Plugin-UA","url":"http://refresh.ua.test/file"}"#,
                "Plugin-UA",
                false,
                Some("http://refresh.ua.test/file"),
            ),
        ] {
            let script = Arc::new(RefreshScript::new(Duration::from_millis(50), move |_| {
                Some(reply.to_owned())
            }));
            let params = params_with_interceptor(&url, script.clone()).await.unwrap();
            let identity = Arc::new(ActiveRequestIdentity::new(&url, "", &base));
            let worker = DownloadSpec::new(base.clone())
                .with_refresher(Refresher::for_params(&params, ProtocolKind::Http))
                .with_active_identity(Some(&identity));
            let used = worker.current();
            let mut trace = super::RequestTrace::default();
            let rejected = build_request(&client, &url, reqwest::Method::GET, &used)
                .send_tracked(&mut trace)
                .await
                .unwrap();
            let (fresh, ()) = tokio::join!(
                biased;
                worker.refresh_after_rejection(&used, rejected.status(), Some(rejected.url())),
                async {
                    assert_eq!(script.calls.load(Ordering::SeqCst), 1);
                    let neutral = worker
                        .escape_bot_challenge(&used, &rejected, &trace, &params.db, &params.task_id)
                        .await
                        .unwrap();
                    assert!(neutral.temporary_adapted_user_agent);
                },
            );
            let fresh = fresh.unwrap().unwrap();
            assert_eq!(worker.request_for(&url).0, rewritten_url.unwrap_or(&url));
            let (published, _) = match rewritten_url {
                Some(rewritten_url) => {
                    assert!(identity.current_for(&source).is_none());
                    identity.current_for(&Url::parse(rewritten_url).unwrap())
                }
                None => identity.current_for(&source),
            }
            .unwrap();
            assert!(Arc::ptr_eq(&fresh, &worker.current()));
            assert!(Arc::ptr_eq(&fresh, &published));
            assert_eq!(fresh.extra_headers["User-Agent"], expected_ua);
            assert_eq!(fresh.cookies, "sid=fresh");
            assert_eq!(fresh.temporary_adapted_user_agent, temporary);
        }
    }

    #[tokio::test]
    async fn plain_data_403_uses_site_ua_at_redirect_target_and_retries_temporarily()
    -> anyhow::Result<()> {
        use crate::downloader::{
            resolve_file_info_with_ua_fallback, run_download, test_support::params_with_interceptor,
        };
        use crate::job::PreprobedInfo;

        fn route(seen: &Seen, port: u16) -> String {
            if seen.host == "source.ua.test" {
                return redirect(
                    "302 Found",
                    &format!("http://payload.ua.test:{port}/f.bin"),
                    "",
                );
            }
            if seen.method == "HEAD" || seen.header("range").is_some() {
                return response(
                    "200 OK",
                    "Content-Type: application/octet-stream\r\n",
                    "data",
                );
            }
            if !seen
                .header("user-agent")
                .is_some_and(|ua| ua.starts_with("FluxDown/"))
            {
                return response("403 Forbidden", "", "");
            }
            response(
                "200 OK",
                "Content-Type: application/octet-stream\r\n",
                "data",
            )
        }

        let (port, log) = serve(route).await;
        let url = format!("http://source.ua.test:{port}/f.bin");
        let client = client(port, &["source.ua.test", "payload.ua.test"]);
        for (preprobed, resume) in [(false, false), (true, false), (false, true)] {
            log.lock().unwrap().clear();
            let mut params = params_with_interceptor(&url, crate::intercept::noop())
                .await
                .map_err(|err| anyhow::anyhow!("{err}"))?;
            let dir =
                std::env::temp_dir().join(format!("fluxdown_site_ua_{}", uuid::Uuid::new_v4()));
            tokio::fs::create_dir_all(&dir).await?;
            params.client = client.clone();
            params.save_dir = dir.to_string_lossy().into_owned();
            params.segment_count = 1;
            params.is_resume = resume;
            params.spec.site_user_agent_rules = crate::site_user_agent::Rules::parse(
                r#"[{"domain":"payload.ua.test","includeSubdomains":false,"userAgent":"Site-UA"}]"#,
            )
            .unwrap();
            if preprobed {
                let (info, adapted) =
                    resolve_file_info_with_ua_fallback(&client, &url, &params.spec).await?;
                assert!(adapted.is_none());
                params.preprobed = Some(Ok(PreprobedInfo {
                    info,
                    adapted,
                    held: None,
                }));
            } else if !resume {
                params.hint_file_size = 4;
            }
            let db = params.db.clone();
            let task_id = params.task_id.clone();
            let original_context = db.load_task_request_context(&task_id).await?.unwrap();
            run_download(params).await;

            let task = db.load_task_by_id(&task_id).await?.unwrap();
            assert_eq!(
                task.status, 3,
                "preprobed={preprobed}, resume={resume}: {}",
                task.error_message
            );
            assert_eq!(
                tokio::fs::read(dir.join("f.bin")).await?.as_slice(),
                b"data"
            );
            assert_eq!(
                db.load_task_request_context(&task_id).await?.unwrap(),
                original_context,
            );
            let seen = hops(&log);
            if resume {
                assert!(seen.iter().any(|hop| {
                    hop.host == "payload.ua.test"
                        && hop.header("range") == Some("bytes=0-0")
                        && hop.header("user-agent") == Some("Site-UA")
                }));
            }
            let data: Vec<_> = seen
                .iter()
                .filter(|hop| {
                    hop.host == "payload.ua.test"
                        && hop.method == "GET"
                        && hop.header("range").is_none()
                })
                .collect();
            assert_eq!(data.len(), 2, "preprobed={preprobed}, resume={resume}");
            assert_eq!(data[0].header("user-agent"), Some("Site-UA"));
            assert!(
                data[1]
                    .header("user-agent")
                    .is_some_and(|ua| ua.starts_with("FluxDown/"))
            );
            tokio::fs::remove_dir_all(&dir).await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn hinted_single_data_retry_uses_site_ua_from_redirect_source_only() -> anyhow::Result<()>
    {
        use crate::downloader::{run_download, test_support::params_with_interceptor};
        use crate::http_client::DEFAULT_UA;

        fn route(seen: &Seen, port: u16) -> String {
            if seen.host == "entry.hint-ua.test" {
                return redirect(
                    "302 Found",
                    &format!("http://target.hint-ua.test:{port}{}", seen.path),
                    "",
                );
            }
            if seen.header("user-agent") == Some(DEFAULT_UA) {
                return response(
                    "200 OK",
                    "Content-Type: application/octet-stream\r\n",
                    "data",
                );
            }
            let headers = if seen.path == "/challenge.bin" {
                "cf-mitigated: challenge\r\n"
            } else {
                ""
            };
            response("403 Forbidden", headers, "")
        }

        let (port, log) = serve(route).await;
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let client = configure_download_client(
            reqwest::Client::builder()
                .no_proxy()
                .user_agent("Queue-UA")
                .resolve("entry.hint-ua.test", addr)
                .resolve("target.hint-ua.test", addr),
            false,
        )
        .build()?;
        for path in ["/forbidden.bin", "/challenge.bin"] {
            log.lock().unwrap().clear();
            let url = format!("http://entry.hint-ua.test:{port}{path}");
            let mut params = params_with_interceptor(&url, crate::intercept::noop())
                .await
                .map_err(|err| anyhow::anyhow!("{err}"))?;
            let dir =
                std::env::temp_dir().join(format!("fluxdown_hint_ua_{}", uuid::Uuid::new_v4()));
            tokio::fs::create_dir_all(&dir).await?;
            params.client = client.clone();
            params.save_dir = dir.to_string_lossy().into_owned();
            params.segment_count = 1;
            params.range_verified = false;
            params.hint_file_size = 4;
            params.spec.site_user_agent_rules = crate::site_user_agent::Rules::parse(
                r#"[{"domain":"entry.hint-ua.test","includeSubdomains":false,"userAgent":"Site-UA"}]"#,
            )
            .unwrap();
            let db = params.db.clone();
            let task_id = params.task_id.clone();
            let original_context = db.load_task_request_context(&task_id).await?.unwrap();
            run_download(params).await;
            let task = db.load_task_by_id(&task_id).await?.unwrap();
            assert_eq!(task.status, 3, "{path}: {}", task.error_message);
            assert_eq!(
                tokio::fs::read(dir.join("f.bin")).await?.as_slice(),
                b"data"
            );
            assert_eq!(
                db.load_task_request_context(&task_id).await?.unwrap(),
                original_context,
            );
            assert_eq!(
                hops(&log)
                    .iter()
                    .map(|hop| (hop.host.as_str(), hop.header("user-agent")))
                    .collect::<Vec<_>>(),
                [
                    ("entry.hint-ua.test", Some("Site-UA")),
                    ("target.hint-ua.test", Some("Queue-UA")),
                    ("entry.hint-ua.test", Some(DEFAULT_UA)),
                    ("target.hint-ua.test", Some(DEFAULT_UA)),
                ],
            );
            tokio::fs::remove_dir_all(&dir).await?;
        }
        Ok(())
    }

    #[tokio::test]
    async fn single_stream_can_escape_site_ua_challenge_after_credential_refresh()
    -> anyhow::Result<()> {
        use crate::downloader::{
            run_download,
            test_support::{RefreshScript, params_with_interceptor},
        };
        use crate::http_client::DEFAULT_UA;

        fn route(seen: &Seen, _: u16) -> String {
            if seen.header("cookie") != Some("sid=fresh") {
                return response("401 Unauthorized", "", "");
            }
            if seen.header("user-agent") != Some(DEFAULT_UA) {
                return response("403 Forbidden", "cf-mitigated: challenge\r\n", "");
            }
            response(
                "200 OK",
                "Content-Type: application/octet-stream\r\n",
                "data",
            )
        }

        let (port, log) = serve(route).await;
        let url = format!("http://single.refresh.test:{port}/file");
        let script = Arc::new(RefreshScript::new(std::time::Duration::ZERO, |_| {
            Some(r#"{"cookies":"sid=fresh"}"#.to_owned())
        }));
        let mut params = params_with_interceptor(&url, script)
            .await
            .map_err(|err| anyhow::anyhow!("{err}"))?;
        let dir =
            std::env::temp_dir().join(format!("fluxdown_refresh_ua_{}", uuid::Uuid::new_v4()));
        tokio::fs::create_dir_all(&dir).await?;
        params.client = client(port, &["single.refresh.test"]);
        params.save_dir = dir.to_string_lossy().into_owned();
        params.segment_count = 1;
        params.range_verified = false;
        params.hint_file_size = 4;
        params.spec.site_user_agent_rules = crate::site_user_agent::Rules::parse(
            r#"[{"domain":"single.refresh.test","includeSubdomains":false,"userAgent":"Site-UA"}]"#,
        )
        .unwrap();
        let db = params.db.clone();
        let task_id = params.task_id.clone();
        run_download(params).await;
        let task = db.load_task_by_id(&task_id).await?.unwrap();
        assert_eq!(task.status, 3, "{}", task.error_message);
        assert_eq!(
            tokio::fs::read(dir.join("f.bin")).await?.as_slice(),
            b"data"
        );
        assert_eq!(
            hops(&log)
                .iter()
                .map(|hop| hop.header("user-agent"))
                .collect::<Vec<_>>(),
            [Some("Site-UA"), Some("Site-UA"), Some(DEFAULT_UA)],
        );
        let (_, _, headers) = db.load_task_request_context(&task_id).await?.unwrap();
        assert!(!headers.to_ascii_lowercase().contains("user-agent"));
        db.close().await;
        tokio::fs::remove_dir_all(&dir).await?;
        Ok(())
    }

    #[tokio::test]
    async fn site_user_agent_rules_are_reloaded_on_resume() {
        use crate::bt_config::BtConfig;
        use crate::download_manager::{NewTaskSpec, TaskDone, TaskDonePhase};
        use crate::proxy_config::ProxyConfig;
        use crate::site_user_agent::Rules;
        use crate::{Engine, EngineConfig, NoopSelection, NoopSink};
        use std::path::PathBuf;
        use std::time::Duration;

        struct WorkDir(PathBuf);
        impl Drop for WorkDir {
            fn drop(&mut self) {
                if let Err(error) = std::fs::remove_dir_all(&self.0) {
                    eprintln!("site User-Agent test directory cleanup failed: {error}");
                }
            }
        }

        fn route(seen: &Seen, port: u16) -> String {
            let ua = seen.header("user-agent");
            if (seen.path == "/probe-fallback.bin"
                && matches!(
                    ua,
                    Some("Fallback-UA" | crate::http_client::DEFAULT_BROWSER_UA)
                ))
                || (seen.path == "/data-fallback.bin" && ua == Some("Fallback-UA"))
            {
                return response("403 Forbidden", "", "");
            }
            if seen.host == "localhost"
                && seen.path == "/file.bin"
                && seen.header("range") == Some("bytes=0-")
            {
                return redirect(
                    "302 Found",
                    &format!("http://127.0.0.1:{port}/file.bin"),
                    "",
                );
            }
            let content_type = "Content-Type: application/octet-stream\r\n";
            // The identity test needs each transfer to publish its own output.
            let body = match seen.path.as_str() {
                "/probe-fallback.bin" => "meta",
                "/data-fallback.bin" => "body",
                _ => "data",
            };
            match (seen.method.as_str(), seen.header("range")) {
                ("HEAD", _) => format!(
                    "HTTP/1.1 200 OK\r\n{content_type}Content-Length: 4\r\nConnection: close\r\n\r\n"
                ),
                ("GET", Some("bytes=0-0")) => response(
                    "206 Partial Content",
                    "Content-Range: bytes 0-0/4\r\nContent-Type: application/octet-stream\r\n",
                    &body[..1],
                ),
                _ => response("200 OK", content_type, body),
            }
        }

        let work = WorkDir(
            std::env::temp_dir().join(format!("fluxdown-site-ua-{}", uuid::Uuid::new_v4())),
        );
        std::fs::create_dir(&work.0).unwrap();
        let (port, log) = serve(route).await;
        let dir = work.0.to_string_lossy().into_owned();
        let mut engine = Engine::new(
            EngineConfig {
                max_concurrent: 1,
                speed_limit_bps: 0,
                upload_limit_bps: 0,
                default_save_dir: dir.clone(),
                app_data_dir: dir.clone(),
                bt_config: BtConfig::default(),
                proxy_config: ProxyConfig::default(),
                user_agent: "Global-UA".into(),
                data_dir_override: Some(work.0.clone()),
                database_url: None,
            },
            Arc::new(NoopSink),
            Arc::new(NoopSelection),
        )
        .await
        .unwrap();
        if let Some(mut progress) = engine.manager.take_progress_rx() {
            tokio::spawn(async move { while progress.recv().await.is_some() {} });
        }
        let mut done = engine.manager.take_done_rx().unwrap();
        let set = |engine: &mut Engine, ua: &str| {
            let rules = serde_json::json!([
                { "domain": "localhost", "includeSubdomains": false, "userAgent": ua }
            ]);
            engine
                .manager
                .set_site_user_agent_rules(Rules::parse(&rules.to_string()).unwrap());
        };
        set(&mut engine, "Before-UA");
        let id = engine
            .manager
            .create_task(NewTaskSpec {
                url: format!("http://localhost:{port}/file.bin"),
                save_dir: dir,
                file_name: "file.bin".into(),
                segments: 1,
                start_paused: true,
                ..Default::default()
            })
            .await
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            while !log
                .lock()
                .unwrap()
                .iter()
                .any(|r| r.header("user-agent") == Some("Before-UA"))
            {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .unwrap();

        async fn measure_ua(engine: &Engine, id: &str, log: &Log) -> Result<Vec<Seen>, String> {
            log.lock().map_err(|error| error.to_string())?.clear();
            let report = engine
                .manager
                .measure_routes_future(crate::download_manager::net_probe::MeasureRequest {
                    task_id: Some(id.to_owned()),
                    connections: Some(1),
                    max_bytes: 4,
                    max_duration: Duration::from_secs(1),
                    ..Default::default()
                })
                .await
                .map_err(|error| error.to_string())?
                .await;
            if report.routes.len() != 2 || report.routes.iter().any(|route| !route.ok) {
                return Err(format!("{:?}", report.routes));
            }
            Ok(hops(log))
        }

        // Forward intermediate events without retiring the worker's request identity.
        async fn wait_for_worker_exit(
            engine: &mut Engine,
            done: &mut tokio::sync::mpsc::Receiver<TaskDone>,
            id: &str,
        ) -> TaskDone {
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let event = done.recv().await.expect("worker reports completion");
                    assert_eq!(event.task_id, id);
                    if matches!(event.phase, TaskDonePhase::Finished(_)) {
                        return event;
                    }
                    engine.manager.on_task_done(event).await;
                }
            })
            .await
            .expect("worker exits")
        }

        set(&mut engine, "After-UA");
        engine.manager.resume_task(&id).await;
        let mut event = Some(wait_for_worker_exit(&mut engine, &mut done, &id).await);
        // A worker's generation is still active until the actor processes its completion.
        set(&mut engine, "New-Default-UA");
        let download_hops = hops(&log);
        let source = Url::parse(&format!("http://localhost:{port}/file.bin")).unwrap();
        for (expected, rewritten_url) in [
            ("After-UA", None),
            ("After-UA", Some("https://cdn.ua.test/file")),
            ("New-Default-UA", None),
        ] {
            if let Some(rewritten_url) = rewritten_url {
                let identity = engine.manager.probe_active_identity(&id).unwrap();
                let (spec, _) = identity.current_for(&source).unwrap();
                let mut spec = (*spec).clone();
                spec.extra_headers
                    .insert("User-Agent".into(), "CDN-only-UA".into());
                identity.publish_spec(&spec, Some(rewritten_url));
            }
            let measured = measure_ua(&engine, &id, &log)
                .await
                .unwrap_or_else(|error| panic!("measurement failed: {error}"));
            let uas: Vec<_> = measured
                .iter()
                .filter(|r| r.header("range") == Some("bytes=0-"))
                .map(|r| (r.host.as_str(), r.header("user-agent")))
                .collect();
            let route = [
                ("localhost", Some(expected)),
                ("127.0.0.1", Some("Global-UA")),
            ];
            assert_eq!(uas, route.repeat(2));
            if rewritten_url.is_some()
                && let Some(event) = event.take()
            {
                engine.manager.on_task_done(event).await;
            }
        }
        let task = engine.db.load_task_by_id(&id).await.unwrap().unwrap();
        assert_eq!(task.status, 3, "{}", task.error_message);
        assert_eq!(std::fs::read(work.0.join(task.file_name)).unwrap(), b"data");
        assert!(download_hops.iter().any(|r| {
            r.method == "GET"
                && r.header("range") != Some("bytes=0-0")
                && r.header("user-agent") == Some("After-UA")
        }));
        let (_, _, headers) = engine
            .db
            .load_task_request_context(&id)
            .await
            .unwrap()
            .unwrap();
        assert!(!headers.contains("Before-UA") && !headers.contains("After-UA"));

        // The probe can suppress site rules and defer to the worker's client UA;
        // a rejection during data transfer can instead install an explicit neutral UA.
        for (file_name, hint_file_size) in [("probe-fallback.bin", 0), ("data-fallback.bin", 4)] {
            engine.manager.set_user_agent("Global-UA".into()).unwrap();
            set(&mut engine, "Fallback-UA");
            let id = engine
                .manager
                .create_task(NewTaskSpec {
                    url: format!("http://localhost:{port}/{file_name}"),
                    save_dir: work.0.to_string_lossy().into_owned(),
                    file_name: file_name.into(),
                    segments: 1,
                    hint_file_size,
                    ..Default::default()
                })
                .await
                .unwrap();
            let event = wait_for_worker_exit(&mut engine, &mut done, &id).await;
            engine
                .manager
                .set_user_agent("Changed-Global-UA".into())
                .unwrap();
            set(&mut engine, "New-Default-UA");

            let measured = measure_ua(&engine, &id, &log).await.unwrap();
            assert_eq!(measured.len(), 2);
            for hop in measured {
                let ua = hop.header("user-agent").unwrap();
                if hint_file_size == 0 {
                    assert_eq!(ua, "Global-UA");
                } else {
                    assert!(ua.starts_with("FluxDown/"), "{ua}");
                }
            }
            let (_, _, headers) = engine
                .db
                .load_task_request_context(&id)
                .await
                .unwrap()
                .unwrap();
            assert!(!headers.to_ascii_lowercase().contains("user-agent"));

            engine.manager.on_task_done(event).await;
            assert_eq!(
                engine
                    .db
                    .load_task_by_id(&id)
                    .await
                    .unwrap()
                    .unwrap()
                    .status,
                3
            );
            let measured = measure_ua(&engine, &id, &log).await.unwrap();
            assert_eq!(measured.len(), 2);
            assert!(
                measured
                    .iter()
                    .all(|hop| hop.header("user-agent") == Some("New-Default-UA"))
            );
        }
    }

    /// TikTok 形态：`www` 302 到同站 CDN 子域，CDN 只认浏览器的域 Cookie。Cookie 跟到
    /// 同站子域、Authorization 只留在源站、Referer 保持原值；跳出站点后两者都不带。
    #[tokio::test]
    async fn redirect_hops_carry_credentials_by_scope() {
        fn route(seen: &Seen, port: u16) -> String {
            match (seen.host.as_str(), seen.path.as_str()) {
                ("www.site.test", "/play") => redirect(
                    "302 Found",
                    &format!("http://cdn.site.test:{port}/video"),
                    "",
                ),
                ("www.site.test", "/away") => {
                    redirect("302 Found", &format!("http://evil.test:{port}/x"), "")
                }
                ("cdn.site.test", "/video")
                    if seen.header("cookie").is_some_and(|c| c.contains("tt=1")) =>
                {
                    response("200 OK", "", "media")
                }
                ("evil.test", "/x") => response("200 OK", "", "x"),
                _ => response("403 Forbidden", "", ""),
            }
        }
        let (port, log) = serve(route).await;
        let client = client(port, &["www.site.test", "cdn.site.test", "evil.test"]);
        let mut spec = RequestSpec {
            cookies: "tt=1".to_string(),
            referrer: "http://www.site.test/feed".to_string(),
            ..RequestSpec::empty_get()
        };
        spec.extra_headers
            .insert("Authorization".to_string(), "Bearer t".to_string());

        let play = format!("http://www.site.test:{port}/play");
        let resp = build_request(&client, &play, reqwest::Method::GET, &spec)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        assert_eq!(resp.url().host_str(), Some("cdn.site.test"));
        let seen = hops(&log);
        let cdn = &seen[1];
        assert_eq!(cdn.header("cookie"), Some("tt=1"));
        assert_eq!(cdn.header("authorization"), None);
        assert_eq!(cdn.header("referer"), Some("http://www.site.test/feed"));
        assert_eq!(seen[0].header("authorization"), Some("Bearer t"));

        let away = format!("http://www.site.test:{port}/away");
        let resp = build_request(&client, &away, reqwest::Method::GET, &spec)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        let evil = hops(&log).pop().unwrap();
        assert_eq!(evil.host, "evil.test");
        assert_eq!(evil.header("cookie"), None);
        assert_eq!(evil.header("authorization"), None);
    }

    /// #1532：OpenList 302 到百度网盘，CDN 拒绝外站 Referer。没有原始来源页时跨站跳转不得
    /// 自造 Referer（跳转前的地址还可能带签名），第一次请求就要成功且保留用户设置的 UA。
    #[tokio::test]
    async fn cross_site_redirect_without_a_source_page_sends_no_referer() {
        fn route(seen: &Seen, port: u16) -> String {
            match seen.host.as_str() {
                "openlist.home.test" => redirect(
                    "302 Found",
                    &format!("http://cdn.netdisk.example:{port}/file"),
                    "",
                ),
                _ if seen.header("referer").is_none()
                    && seen.header("user-agent") == Some("pan.baidu.com") =>
                {
                    response(
                        "200 OK",
                        "Content-Type: application/octet-stream\r\n",
                        "data",
                    )
                }
                _ => response("403 Forbidden", "", ""),
            }
        }
        let (port, log) = serve(route).await;
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let client = configure_download_client(
            reqwest::Client::builder()
                .no_proxy()
                .user_agent("pan.baidu.com")
                .resolve("openlist.home.test", addr)
                .resolve("cdn.netdisk.example", addr),
            false,
        )
        .build()
        .unwrap();
        let url = format!("http://openlist.home.test:{port}/d/file?sign=secret");
        let (info, adapted, _) =
            crate::downloader::resolve_file_info_held(&client, &url, &RequestSpec::empty_get())
                .await
                .unwrap();
        assert_eq!(info.total_bytes, 4);
        assert!(adapted.is_none());
        let seen = hops(&log);
        assert_eq!(seen.len(), 2);
        assert_eq!(seen[1].header("referer"), None);
    }

    /// 跨站目标确实要求来源站 Referer 时，被拒后的自适应重试仍会补上。
    #[tokio::test]
    async fn cross_site_target_requiring_the_source_referer_still_resolves() {
        fn route(seen: &Seen, port: u16) -> String {
            let source = format!("http://www.source.test:{port}/");
            if seen.host == "www.source.test" {
                redirect(
                    "302 Found",
                    &format!("http://cdn.hotlink.example:{port}/file"),
                    "",
                )
            } else if seen.header("referer") == Some(source.as_str()) {
                response(
                    "200 OK",
                    "Content-Type: application/octet-stream\r\n",
                    "data",
                )
            } else {
                response("403 Forbidden", "", "")
            }
        }
        let (port, log) = serve(route).await;
        let client = client(port, &["www.source.test", "cdn.hotlink.example"]);
        let url = format!("http://www.source.test:{port}/dl");
        let (info, adapted, _) =
            crate::downloader::resolve_file_info_held(&client, &url, &RequestSpec::empty_get())
                .await
                .unwrap();
        assert_eq!(info.total_bytes, 4);
        assert!(adapted.is_some());
        assert_eq!(hops(&log).len(), 4);
    }

    /// 302 里 `Set-Cookie` 下发的值要和捕获的 Cookie 一起发往下一跳（同名以新值为准）。
    #[tokio::test]
    async fn cookies_set_during_redirect_merge_with_captured() {
        fn route(seen: &Seen, _: u16) -> String {
            let cookie = seen.header("cookie").unwrap_or("");
            match seen.path.as_str() {
                "/gate" => redirect("302 Found", "/file", "Set-Cookie: ticket=new; Path=/\r\n"),
                "/file" if cookie.contains("sid=1") && cookie.contains("ticket=new") => {
                    response("200 OK", "", "data")
                }
                _ => response("403 Forbidden", "", ""),
            }
        }
        let (port, log) = serve(route).await;
        let client = client(port, &["jar.merge.test"]);
        let spec = RequestSpec {
            cookies: "sid=1; ticket=stale".to_string(),
            ..RequestSpec::empty_get()
        };
        let gate = format!("http://jar.merge.test:{port}/gate");
        let resp = build_request(&client, &gate, reqwest::Method::GET, &spec)
            .send()
            .await
            .unwrap();
        assert_eq!(resp.status(), 200);
        assert_eq!(hops(&log)[1].header("cookie"), Some("sid=1; ticket=new"));
    }

    /// 302 把 POST 改为无体 GET（连同请求体描述头），307 原样重放方法与请求体。
    #[tokio::test]
    async fn redirect_status_decides_method_and_body() {
        fn route(seen: &Seen, _: u16) -> String {
            match seen.path.as_str() {
                "/found" => redirect("302 Found", "/landing", ""),
                "/temporary" => redirect("307 Temporary Redirect", "/landing", ""),
                _ => response("200 OK", "", "ok"),
            }
        }
        let (port, log) = serve(route).await;
        let client = client(port, &["form.method.test"]);
        let spec = RequestSpec {
            method: reqwest::Method::POST,
            body: Some(RequestBodyDecoded::Urlencoded("k=v".to_string())),
            ..RequestSpec::empty_get()
        };
        for path in ["/found", "/temporary"] {
            let url = format!("http://form.method.test:{port}{path}");
            build_request(&client, &url, reqwest::Method::POST, &spec)
                .send()
                .await
                .unwrap();
        }
        let seen = hops(&log);
        let after_302 = &seen[1];
        assert_eq!(after_302.method, "GET");
        assert_eq!(after_302.body, "");
        assert_eq!(after_302.header("content-type"), None);
        let after_307 = &seen[3];
        assert_eq!(after_307.method, "POST");
        assert_eq!(after_307.body, "k=v");
    }

    /// 重定向环在上限处、跳往非 http(s) 地址时都报错，绝不把 3xx 交给调用方当成数据响应。
    #[tokio::test]
    async fn unfollowable_redirects_are_errors() {
        fn route(seen: &Seen, _: u16) -> String {
            match seen.path.as_str() {
                "/ftp" => redirect("302 Found", "ftp://mirror.example/f.iso?sig=private", ""),
                _ => redirect("302 Found", "/loop", ""),
            }
        }
        let (port, log) = serve(route).await;
        let client = client(port, &["loop.limit.test"]);
        let spec = RequestSpec::empty_get();
        let send = |path: &str| {
            let url = format!("http://loop.limit.test:{port}{path}");
            build_request(&client, &url, reqwest::Method::GET, &spec).send()
        };
        let looped = send("/loop?sig=private").await.unwrap_err();
        assert!(!looped.to_string().contains("private"));
        assert!(
            looped.to_string().contains("too many redirects"),
            "{looped}"
        );
        assert_eq!(hops(&log).len(), MAX_REDIRECTS + 1);
        let ftp = send("/ftp").await.unwrap_err();
        assert!(ftp.to_string().contains("unsupported scheme"), "{ftp}");
        assert!(!ftp.to_string().contains("private"));
    }

    /// 跨请求、跨任务时捕获（或插件刷新）的 Cookie 优先：先前响应下发的同名旧值不得盖掉它；
    /// 没有原始 Referer 时同站重定向的后一跳以上一跳 URL 作 Referer。
    #[tokio::test]
    async fn captured_cookies_win_across_requests_and_referer_falls_back() {
        fn route(seen: &Seen, _: u16) -> String {
            match seen.path.as_str() {
                "/login" => response("200 OK", "Set-Cookie: sid=old; Path=/\r\n", ""),
                "/dl" => redirect("302 Found", "/file", ""),
                _ => response("200 OK", "", "ok"),
            }
        }
        let (port, log) = serve(route).await;
        let client = client(port, &["stale.jar.test"]);
        let base = format!("http://stale.jar.test:{port}");
        let first = RequestSpec {
            cookies: "sid=first".to_string(),
            ..RequestSpec::empty_get()
        };
        build_request(
            &client,
            &format!("{base}/login"),
            reqwest::Method::GET,
            &first,
        )
        .send()
        .await
        .unwrap();
        let fresh = RequestSpec {
            cookies: "sid=fresh".to_string(),
            ..RequestSpec::empty_get()
        };
        build_request(&client, &format!("{base}/dl"), reqwest::Method::GET, &fresh)
            .send()
            .await
            .unwrap();
        let seen = hops(&log);
        let file = &seen[2];
        assert_eq!(file.header("cookie"), Some("sid=fresh"));
        assert_eq!(file.header("referer"), Some(format!("{base}/dl").as_str()));
    }
}
