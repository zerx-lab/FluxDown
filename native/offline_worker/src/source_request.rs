//! 取源请求上下文：把租约里的方法、请求头与请求体带到每一个取源请求上，并由 worker 自己逐跳跟随重定向。
//!
//! 租约（[`crate::wire::SourceRequest`]）里的头都是凭据级数据：浏览器扩展捕获的 Cookie、User-Agent、Referer、
//! 自定义头、HTTP Basic（已折成 `Authorization`），以及表单 POST 的方法与请求体。本模块做两件事：
//!
//! 1. **防御式校验**（[`RequestContext::from_lease`]）：云端已经严格校验过，worker 仍按契约 §2 再筛一遍——
//!    禁用 / 非法 / 重复 / 超限的头直接跳过并**只记头名**，方法只认 `GET` / `POST`，请求体解码后 1..=64 KiB。
//!    头值与请求体永远不进日志、错误文本。
//! 2. **逐跳发送**（[`RequestContext::send`]）：来源 client 用 `redirect(Policy::none())`，由这里跟随，语义镜像引擎
//!    `native/engine/src/http_request.rs`，作用域判定直接用 [`fluxdown_engine::credential_scope`]：
//!    - Cookie 只在与来源地址同站的跳上发，并与**本条跳转链内**服务器 `Set-Cookie` 下发的同站 Cookie 按名合并（新值优先）；
//!    - `Authorization` 类头（[`credential_scope::is_authorization_header`]）只在同源（或同主机 http→https 升级）的跳上发，
//!      其余自定义头每跳都带；
//!    - 租约里有 `Referer` 就保持，仅 https→http 降级时丢弃；没有则只在同站跳转以上一跳作 `Referer`，跨站不发；
//!    - 301 / 302 的 POST 与 303 的非 HEAD 改成无体 GET（同时丢掉请求体描述头），307 / 308 原样重放；
//!    - `Range` / `If-Range` 等调用方给的分片头每跳都带；
//!    - 最多 [`MAX_REDIRECTS`] 跳，跳往非 http(s) 报错；`Location` 缺失或无法解析时把该 3xx 原样交给调用方。
//!
//!    SSRF 仍由本机 SOCKS 出口对**每一个新连接**判定，跟随重定向不会绕过它。

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::collections::HashSet;
use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use fluxdown_engine::credential_scope;
use reqwest::header::{
    CONTENT_TYPE, COOKIE, HeaderMap, HeaderName, HeaderValue, LOCATION, REFERER, SET_COOKIE,
    USER_AGENT,
};
use reqwest::{Client, Method, RequestBuilder, Response, StatusCode, Url};
use tokio_util::bytes::Bytes;

use crate::http_source::{MAX_REDIRECTS, READ_TIMEOUT};
use crate::wire;

/// 头名长度上限（字节）。
pub const MAX_HEADER_NAME: usize = 64;
/// 头值长度上限（字节）。
pub const MAX_HEADER_VALUE: usize = 8192;
/// 头的个数上限。
pub const MAX_HEADERS: usize = 32;
/// 全部头 Σ(名字 + 值) 的字节上限。
pub const MAX_HEADER_BYTES: usize = 16 * 1024;
/// 请求体解码后的字节上限。
pub const MAX_BODY_BYTES: usize = 64 * 1024;
/// 请求体 `Content-Type` 的字节上限。
pub const MAX_CONTENT_TYPE: usize = 256;

/// 租约里不许出现的头（小写）：连接 / 分片 / 缓存协商由 worker 自己决定，放进来会破坏取源语义。
const FORBIDDEN_HEADERS: &[&str] = &[
    "host",
    "content-length",
    "content-type",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "proxy-connection",
    "proxy-authorization",
    "upgrade",
    "te",
    "trailer",
    "expect",
    "range",
    "if-range",
    "if-match",
    "if-none-match",
    "if-modified-since",
    "if-unmodified-since",
    "accept-encoding",
];

/// 改成无体 GET 后不再适用的请求体描述头（Fetch 规范 request-body-header name，小写）。
const BODY_HEADERS: &[&str] = &[
    "content-type",
    "content-language",
    "content-location",
    "content-encoding",
];

/// 一个自定义请求头（Cookie / Referer / User-Agent 另有专门字段）。
struct ExtraHeader {
    name: HeaderName,
    value: HeaderValue,
    /// 凭据类（`Authorization` 等）：只在同源的跳上发。
    credential: bool,
    /// 请求体描述头：改成无体 GET 后不再发。
    body_header: bool,
}

/// 表单 POST 的请求体。
struct Payload {
    content_type: Option<HeaderValue>,
    bytes: Bytes,
}

/// 一个已校验的取源请求上下文。没有租约里的 `request` 时 = 普通 GET（仍然逐跳跟随重定向）。
pub struct RequestContext {
    /// 租约里的来源地址，同时是凭据锚点：Cookie / Authorization 属于发往它的请求。
    anchor: Url,
    method: Method,
    user_agent: Option<HeaderValue>,
    cookie: Option<String>,
    referer: Option<String>,
    headers: Vec<ExtraHeader>,
    body: Option<Payload>,
}

impl fmt::Debug for RequestContext {
    /// 头值、Cookie 与请求体都是凭据：只输出头名与长度。
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RequestContext")
            .field("method", &self.method)
            .field("has_user_agent", &self.user_agent.is_some())
            .field("has_cookie", &self.cookie.is_some())
            .field("has_referer", &self.referer.is_some())
            .field(
                "headers",
                &self
                    .headers
                    .iter()
                    .map(|header| header.name.as_str())
                    .collect::<Vec<_>>(),
            )
            .field("body_len", &self.body.as_ref().map(|body| body.bytes.len()))
            .finish_non_exhaustive()
    }
}

/// RFC 9110 `tchar`。
fn is_tchar(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte)
}

fn valid_name(name: &str) -> bool {
    (1..=MAX_HEADER_NAME).contains(&name.len()) && name.bytes().all(is_tchar)
}

/// 值不得含 0x00–0x1F（HTAB 除外）与 0x7F；UTF-8 / obs-text 允许。
fn valid_value(value: &str) -> bool {
    value.len() <= MAX_HEADER_VALUE
        && value
            .bytes()
            .all(|byte| byte == b'\t' || (byte >= 0x20 && byte != 0x7F))
}

/// 日志里只出现合法的头名；非法名字（可能带控制字符）不原样输出。
fn printable(name: &str) -> &str {
    if valid_name(name) { name } else { "<invalid>" }
}

fn parse_method(method: Option<&str>) -> Result<Method, String> {
    match method {
        None | Some("GET") => Ok(Method::GET),
        Some("POST") => Ok(Method::POST),
        Some(_) => Err("取源请求的方法只支持 GET / POST".to_owned()),
    }
}

fn parse_body(method: &Method, body: Option<&wire::SourceBody>) -> Result<Option<Payload>, String> {
    let Some(body) = body else {
        return Ok(None);
    };
    if *method != Method::POST {
        return Err("只有 POST 的取源请求可以带请求体".to_owned());
    }
    let bytes = STANDARD
        .decode(body.base64.trim())
        .map_err(|_| "取源请求体不是合法的 base64".to_owned())?;
    if bytes.is_empty() || bytes.len() > MAX_BODY_BYTES {
        return Err(format!(
            "取源请求体解码后须为 1 到 {MAX_BODY_BYTES} 字节（实际 {} 字节）",
            bytes.len()
        ));
    }
    let content_type = match body.content_type.as_deref().map(str::trim) {
        None | Some("") => None,
        Some(text) if text.len() <= MAX_CONTENT_TYPE && valid_value(text) => Some(
            HeaderValue::from_bytes(text.as_bytes())
                .map_err(|_| "取源请求体的 Content-Type 无效".to_owned())?,
        ),
        Some(_) => return Err("取源请求体的 Content-Type 无效".to_owned()),
    };
    Ok(Some(Payload {
        content_type,
        bytes: Bytes::from(bytes),
    }))
}

/// 校验一个头，返回去掉首尾空白的值；`Err` 是跳过的原因（不含头值）。
fn vet_header<'a>(name: &str, value: &'a str) -> Result<&'a str, &'static str> {
    if !valid_name(name) {
        return Err("invalid name");
    }
    if FORBIDDEN_HEADERS
        .iter()
        .any(|forbidden| name.eq_ignore_ascii_case(forbidden))
    {
        return Err("forbidden name");
    }
    if !valid_value(value) {
        return Err("invalid value");
    }
    Ok(value.trim())
}

impl RequestContext {
    /// 由租约来源地址与（可选的）请求上下文构造。
    ///
    /// 头的问题只跳过那一个头；方法 / 请求体的问题无法在不改变请求语义的前提下绕过，整体拒绝。
    ///
    /// # Errors
    /// 来源地址不是 http(s)；方法不是 `GET` / `POST`；非 POST 带了请求体；请求体不是合法 base64、长度越界或
    /// `Content-Type` 无效。错误文本不含任何头值 / 请求体内容。
    pub fn from_lease(url: &str, request: Option<&wire::SourceRequest>) -> Result<Self, String> {
        let anchor = Url::parse(url.trim()).map_err(|error| format!("来源地址无效: {error}"))?;
        if !matches!(anchor.scheme(), "http" | "https") || anchor.host().is_none() {
            return Err("HTTP 来源只接受带主机的 http(s) 地址".to_owned());
        }
        let mut context = Self {
            anchor,
            method: Method::GET,
            user_agent: None,
            cookie: None,
            referer: None,
            headers: Vec::new(),
            body: None,
        };
        let Some(request) = request else {
            return Ok(context);
        };
        context.method = parse_method(request.method.as_deref())?;
        context.body = parse_body(&context.method, request.body.as_ref())?;
        context.absorb_headers(&request.headers);
        Ok(context)
    }

    /// 是不是 POST：POST 探测不带 `Range`，只走顺序读，从不并发分片。
    #[must_use]
    pub fn is_post(&self) -> bool {
        self.method == Method::POST
    }

    /// 校验并收下租约里的头；个数 / 总字节数超限的部分按到达顺序（头名字典序）丢弃。
    fn absorb_headers(&mut self, headers: &BTreeMap<String, String>) {
        let mut seen: HashSet<String> = HashSet::new();
        let mut total = 0usize;
        for (name, value) in headers {
            let value = match vet_header(name, value) {
                Ok("") => continue,
                Ok(value) => value,
                Err(reason) => {
                    tracing::warn!(header = %printable(name), reason, "source request header skipped");
                    continue;
                }
            };
            let lower = name.to_ascii_lowercase();
            if seen.contains(&lower) {
                tracing::warn!(header = %printable(name), "source request header skipped: duplicate name");
                continue;
            }
            let size = name.len() + value.len();
            if seen.len() >= MAX_HEADERS || total + size > MAX_HEADER_BYTES {
                tracing::warn!(header = %printable(name), "source request header skipped: over the limit");
                continue;
            }
            if self.store_header(name, &lower, value) {
                total += size;
                seen.insert(lower);
            } else {
                tracing::warn!(header = %printable(name), "source request header skipped: not a valid header");
            }
        }
    }

    /// 把一个已校验的头放进对应字段；`false` = 名字 / 值构造不出 HTTP 头。
    fn store_header(&mut self, name: &str, lower: &str, value: &str) -> bool {
        let Ok(header_value) = HeaderValue::from_bytes(value.as_bytes()) else {
            return false;
        };
        match lower {
            "user-agent" => self.user_agent = Some(header_value),
            "cookie" => self.cookie = Some(value.to_owned()),
            "referer" => self.referer = Some(value.to_owned()),
            _ => {
                let Ok(header_name) = HeaderName::from_bytes(name.as_bytes()) else {
                    return false;
                };
                self.headers.push(ExtraHeader {
                    name: header_name,
                    value: header_value,
                    credential: credential_scope::is_authorization_header(name),
                    body_header: BODY_HEADERS.contains(&lower),
                });
            }
        }
        true
    }
}

/// 发送失败。文本都不含地址、头值与请求体。
#[derive(Debug)]
pub enum SendFailure {
    /// 连接 / TLS / SOCKS / 协议层错误。
    Transport(reqwest::Error),
    /// 某一跳 [`READ_TIMEOUT`] 内没有收到响应头。
    Timeout,
    /// 重定向本身不可跟随：跳往非 http(s)，或超过 [`MAX_REDIRECTS`] 跳。
    Redirect(String),
}

/// 一跳的上下文。
struct Hop<'a> {
    url: &'a Url,
    method: &'a Method,
    /// 请求体是否仍然适用（改成无体 GET 后为 `false`）。
    keeps_body: bool,
    /// 上一跳 URL：租约没有 `Referer` 且同站时用作 `Referer`。
    previous: Option<&'a Url>,
    /// 本条跳转链内服务器下发的 Cookie：（下发方 URL, `name=value`）。
    learned: &'a [(Url, String)],
}

impl RequestContext {
    /// 发送请求并逐跳跟随重定向，返回最后一跳的响应。`extra` 是调用方给的分片头（`Range` / `If-Range`），每一跳都带。
    ///
    /// # Errors
    /// 见 [`SendFailure`]。
    pub async fn send(&self, client: &Client, extra: &HeaderMap) -> Result<Response, SendFailure> {
        let mut url = self.anchor.clone();
        let mut method = self.method.clone();
        let mut keeps_body = true;
        let mut previous: Option<Url> = None;
        let mut learned: Vec<(Url, String)> = Vec::new();
        let mut hops = 0usize;
        loop {
            let hop = Hop {
                url: &url,
                method: &method,
                keeps_body,
                previous: previous.as_ref(),
                learned: &learned,
            };
            let request = self.build_hop(client, &hop, extra);
            let response = match tokio::time::timeout(READ_TIMEOUT, request.send()).await {
                Ok(Ok(response)) => response,
                Ok(Err(error)) => return Err(SendFailure::Transport(error)),
                Err(_) => return Err(SendFailure::Timeout),
            };
            let status = response.status();
            if !is_redirect(status) {
                return Ok(response);
            }
            let Some(next) = response
                .headers()
                .get(LOCATION)
                .and_then(|location| redirect_target(&url, location))
            else {
                tracing::debug!(%status, "redirect without a usable Location, handing it back");
                return Ok(response);
            };
            if !matches!(next.scheme(), "http" | "https") {
                return Err(SendFailure::Redirect(format!(
                    "来源重定向到不支持的协议 `{}`",
                    next.scheme()
                )));
            }
            if hops == MAX_REDIRECTS {
                return Err(SendFailure::Redirect(format!(
                    "来源重定向超过 {MAX_REDIRECTS} 跳"
                )));
            }
            hops += 1;
            learned.extend(set_cookie_pairs(&response).map(|pair| (url.clone(), pair)));
            if rewrites_to_get(status, &method) {
                method = Method::GET;
                keeps_body = false;
            }
            drop(response);
            previous = Some(std::mem::replace(&mut url, next));
        }
    }

    fn build_hop(&self, client: &Client, hop: &Hop<'_>, extra: &HeaderMap) -> RequestBuilder {
        let mut request = client.request(hop.method.clone(), hop.url.clone());
        if let Some(agent) = &self.user_agent {
            request = request.header(USER_AGENT, agent);
        }
        if let Some(cookie) = self.cookie_for(hop) {
            request = request.header(COOKIE, cookie);
        }
        if let Some(referer) = self.referer_for(hop) {
            request = request.header(REFERER, referer);
        }
        let authorized = credential_scope::authorization_applies(&self.anchor, hop.url);
        for header in &self.headers {
            if (header.credential && !authorized) || (header.body_header && !hop.keeps_body) {
                continue;
            }
            request = request.header(&header.name, &header.value);
        }
        if hop.keeps_body
            && *hop.method == Method::POST
            && let Some(body) = &self.body
        {
            if let Some(content_type) = &body.content_type {
                request = request.header(CONTENT_TYPE, content_type);
            }
            request = request.body(body.bytes.clone());
        }
        for (name, value) in extra {
            request = request.header(name, value);
        }
        request
    }

    /// 本跳要带的 Cookie：租约里的 Cookie（仅同站）与本链内下发的同站 Cookie 按名合并，新值优先。
    fn cookie_for(&self, hop: &Hop<'_>) -> Option<HeaderValue> {
        let captured = self
            .cookie
            .as_deref()
            .filter(|_| credential_scope::cookies_apply(&self.anchor, hop.url))
            .unwrap_or_default();
        let fresh = hop
            .learned
            .iter()
            .filter(|(setter, _)| credential_scope::cookies_apply(setter, hop.url))
            .map(|(_, pair)| pair.as_str())
            .collect::<Vec<_>>()
            .join("; ");
        let merged = credential_scope::merge_cookies(captured, Some(&fresh));
        if merged.is_empty() {
            return None;
        }
        HeaderValue::from_bytes(merged.as_bytes()).ok()
    }

    /// 本跳要带的 `Referer`：租约里的原样保持（仅 https→http 降级时丢弃）；没有则同站跳转以上一跳作 `Referer`，跨站不发。
    fn referer_for(&self, hop: &Hop<'_>) -> Option<HeaderValue> {
        if let Some(referer) = &self.referer {
            return credential_scope::referer_applies(referer, hop.url)
                .then(|| HeaderValue::from_bytes(referer.as_bytes()).ok())
                .flatten();
        }
        let referer = credential_scope::redirect_referer(hop.previous?, hop.url)?;
        HeaderValue::from_bytes(referer.as_str().as_bytes()).ok()
    }
}

fn is_redirect(status: StatusCode) -> bool {
    matches!(status.as_u16(), 301 | 302 | 303 | 307 | 308)
}

/// Fetch 规范 HTTP-redirect fetch：301 / 302 的 POST、303 的非 GET/HEAD 改为 GET。
fn rewrites_to_get(status: StatusCode, method: &Method) -> bool {
    match status.as_u16() {
        301 | 302 => *method == Method::POST,
        303 => *method != Method::GET && *method != Method::HEAD,
        _ => false,
    }
}

/// 解析 `Location`（相对地址按当前 URL 解析）。非 UTF-8 的原始字节（GBK 等未编码的文件名）逐字节百分号编码后再解析。
fn redirect_target(current: &Url, location: &HeaderValue) -> Option<Url> {
    let raw = location.as_bytes();
    let text = match std::str::from_utf8(raw) {
        Ok(text) => Cow::Borrowed(text),
        Err(_) => Cow::Owned(percent_encode_high_bytes(raw)),
    };
    current.join(text.trim()).ok()
}

fn percent_encode_high_bytes(raw: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(raw.len() * 3);
    for &byte in raw {
        if byte.is_ascii() {
            out.push(char::from(byte));
        } else {
            out.push('%');
            out.push(char::from(HEX[usize::from(byte >> 4)]));
            out.push(char::from(HEX[usize::from(byte & 0x0F)]));
        }
    }
    out
}

/// 响应 `Set-Cookie` 的 `name=value` 部分（属性丢弃；作用范围由下发方 URL 按站点判定）。
fn set_cookie_pairs(response: &Response) -> impl Iterator<Item = String> + '_ {
    response
        .headers()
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

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::net::SocketAddr;
    use std::sync::{Arc, Mutex};

    use reqwest::header::RANGE;
    use serde_json::{Value, json};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    use super::*;

    /// 服务端看到的一次请求（头名小写）。
    #[derive(Clone, Debug)]
    struct Seen {
        host: String,
        method: String,
        path: String,
        headers: HashMap<String, String>,
        body: Vec<u8>,
    }

    impl Seen {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers.get(name).map(String::as_str)
        }
    }

    type Log = Arc<Mutex<Vec<Seen>>>;

    /// 每个连接只处理一个请求（`Connection: close`）。`route` 返回完整的响应报文。
    async fn serve(route: fn(&Seen, u16) -> String) -> (u16, Log) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let log: Log = Arc::default();
        let seen_log = Arc::clone(&log);
        tokio::spawn(async move {
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let log = Arc::clone(&seen_log);
                tokio::spawn(async move {
                    let mut raw = Vec::new();
                    let mut buf = [0u8; 4096];
                    let head_end = loop {
                        let n = stream.read(&mut buf).await.unwrap();
                        assert!(n > 0, "连接在请求头读完前被关闭");
                        raw.extend_from_slice(&buf[..n]);
                        if let Some(at) = raw.windows(4).position(|window| window == b"\r\n\r\n") {
                            break at;
                        }
                    };
                    let head = String::from_utf8(raw[..head_end].to_vec()).unwrap();
                    let mut lines = head.split("\r\n");
                    let mut start = lines.next().unwrap().split(' ');
                    let method = start.next().unwrap().to_owned();
                    let path = start.next().unwrap().to_owned();
                    let headers: HashMap<String, String> = lines
                        .filter_map(|line| line.split_once(':'))
                        .map(|(name, value)| {
                            (name.trim().to_ascii_lowercase(), value.trim().to_owned())
                        })
                        .collect();
                    let len: usize = headers
                        .get("content-length")
                        .map_or(0, |value| value.parse().unwrap());
                    let mut body = raw[head_end + 4..].to_vec();
                    while body.len() < len {
                        let n = stream.read(&mut buf).await.unwrap();
                        assert!(n > 0, "连接在请求体读完前被关闭");
                        body.extend_from_slice(&buf[..n]);
                    }
                    let seen = Seen {
                        host: headers["host"].split(':').next().unwrap().to_owned(),
                        method,
                        path,
                        headers,
                        body,
                    };
                    let reply = route(&seen, port);
                    log.lock().unwrap().push(seen);
                    stream.write_all(reply.as_bytes()).await.unwrap();
                    stream.shutdown().await.unwrap();
                });
            }
        });
        (port, log)
    }

    fn reply(status: &str, extra: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn redirect_to(status: &str, location: &str, extra: &str) -> String {
        reply(status, &format!("Location: {location}\r\n{extra}"), "")
    }

    /// 与生产一样关闭自动跟随；`hosts` 里的假域名都解析到本机测试服务器。
    fn client(port: u16, hosts: &[&str]) -> Client {
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        hosts
            .iter()
            .fold(
                Client::builder()
                    .no_proxy()
                    .no_gzip()
                    .no_brotli()
                    .no_deflate()
                    .no_zstd()
                    .redirect(reqwest::redirect::Policy::none()),
                |builder, host| builder.resolve(host, addr),
            )
            .build()
            .unwrap()
    }

    fn context(url: &str, request: &Value) -> RequestContext {
        let request: wire::SourceRequest = serde_json::from_value(request.clone()).unwrap();
        RequestContext::from_lease(url, Some(&request)).unwrap()
    }

    fn hops(log: &Log) -> Vec<Seen> {
        log.lock().unwrap().clone()
    }

    fn range_header(value: &'static str) -> HeaderMap {
        let mut extra = HeaderMap::new();
        extra.insert(RANGE, HeaderValue::from_static(value));
        extra
    }

    #[tokio::test]
    async fn first_hop_carries_the_captured_context_and_the_part_headers() {
        fn route(_: &Seen, _: u16) -> String {
            reply("200 OK", "", "ok")
        }
        let (port, log) = serve(route).await;
        let client = client(port, &["files.site.test"]);
        let ctx = context(
            &format!("http://files.site.test:{port}/a"),
            &json!({"headers": {
                "Cookie": "sid=1",
                "User-Agent": "UA/1",
                "Referer": "http://www.site.test/page",
                "Authorization": "Bearer t",
                "X-Token": "abc",
            }}),
        );

        let response = ctx.send(&client, &range_header("bytes=0-9")).await.unwrap();
        assert_eq!(response.status(), 200);
        let seen = hops(&log);
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].method, "GET");
        assert_eq!(seen[0].header("cookie"), Some("sid=1"));
        assert_eq!(seen[0].header("user-agent"), Some("UA/1"));
        assert_eq!(seen[0].header("referer"), Some("http://www.site.test/page"));
        assert_eq!(seen[0].header("authorization"), Some("Bearer t"));
        assert_eq!(seen[0].header("x-token"), Some("abc"));
        assert_eq!(seen[0].header("range"), Some("bytes=0-9"));
    }

    /// 禁用 / 非法 / 空值 / 重名的头被跳过，其余照常发送；调用方的分片头不会被租约里的同名头覆盖。
    #[tokio::test]
    async fn forbidden_and_invalid_headers_are_skipped_and_the_rest_is_sent() {
        fn route(_: &Seen, _: u16) -> String {
            reply("200 OK", "", "ok")
        }
        let (port, log) = serve(route).await;
        let client = client(port, &["files.site.test"]);
        let ctx = context(
            &format!("http://files.site.test:{port}/a"),
            &json!({"headers": {
                "Host": "evil.test",
                "Range": "bytes=5-",
                "If-Range": "\"x\"",
                "Content-Length": "1",
                "Accept-Encoding": "gzip",
                "Proxy-Authorization": "Basic abc",
                "X-Bad Name": "v",
                "X-Ctl": "a\r\nInjected: 1",
                "X-Empty": "   ",
                "X-Dup": "first",
                "x-dup": "second",
                "X-Ok": " v ",
            }}),
        );

        ctx.send(&client, &range_header("bytes=0-9")).await.unwrap();
        let seen = &hops(&log)[0];
        assert_eq!(seen.host, "files.site.test");
        assert_eq!(seen.header("range"), Some("bytes=0-9"));
        assert_eq!(seen.header("if-range"), None);
        assert_eq!(seen.header("content-length"), None);
        assert_eq!(seen.header("accept-encoding"), None);
        assert_eq!(seen.header("proxy-authorization"), None);
        assert_eq!(seen.header("x-ctl"), None);
        assert_eq!(seen.header("injected"), None);
        assert_eq!(seen.header("x-empty"), None);
        assert_eq!(seen.header("x-dup"), Some("first"));
        assert_eq!(seen.header("x-ok"), Some("v"));
    }

    #[test]
    fn header_count_and_size_limits_drop_the_excess() {
        let headers: BTreeMap<String, String> = (0..MAX_HEADERS + 5)
            .map(|index| (format!("X-H{index:03}"), "v".to_owned()))
            .collect();
        let request = wire::SourceRequest {
            headers,
            ..wire::SourceRequest::default()
        };
        let ctx = RequestContext::from_lease("http://a.test/x", Some(&request)).unwrap();
        assert_eq!(ctx.headers.len(), MAX_HEADERS);

        let big = "v".repeat(MAX_HEADER_VALUE);
        let request = wire::SourceRequest {
            headers: (0..4)
                .map(|index| (format!("X-Big{index}"), big.clone()))
                .collect(),
            ..wire::SourceRequest::default()
        };
        let ctx = RequestContext::from_lease("http://a.test/x", Some(&request)).unwrap();
        assert_eq!(
            ctx.headers.len(),
            1,
            "两个 8 KiB 的头就超过 16 KiB 的总量上限"
        );
    }

    #[test]
    fn bad_method_or_body_is_rejected_without_echoing_the_payload() {
        let rejected = |request: Value| {
            let request: wire::SourceRequest = serde_json::from_value(request).unwrap();
            RequestContext::from_lease("http://a.test/x", Some(&request)).unwrap_err()
        };
        assert!(rejected(json!({"method": "PUT"})).contains("GET / POST"));
        assert!(rejected(json!({"body": {"base64": "YT0x"}})).contains("POST"));
        let secret = STANDARD.encode("password=hunter2");
        let post = |body: Value| json!({"method": "POST", "body": body});
        assert!(rejected(post(json!({"base64": "***"}))).contains("base64"));
        assert!(rejected(post(json!({"base64": ""}))).contains("1 到"));
        let oversized = STANDARD.encode(vec![b'a'; MAX_BODY_BYTES + 1]);
        assert!(rejected(post(json!({"base64": oversized}))).contains("1 到"));
        let bad_type = rejected(post(json!({"base64": secret, "contentType": "a\r\nb"})));
        assert!(
            !bad_type.contains("hunter2") && !bad_type.contains(&secret),
            "{bad_type}"
        );
        assert!(RequestContext::from_lease("ftp://a.test/x", None).is_err());
        assert!(RequestContext::from_lease("http://a.test/x", None).is_ok());
    }

    #[test]
    fn debug_output_never_contains_header_values_or_the_body() {
        let ctx = context(
            "http://a.test/x",
            &json!({
                "method": "POST",
                "headers": {"Cookie": "sid=SECRET1", "X-Token": "SECRET2", "Authorization": "Bearer SECRET3"},
                "body": {"base64": STANDARD.encode("SECRET4")},
            }),
        );
        let text = format!("{ctx:?}");
        for secret in ["SECRET1", "SECRET2", "SECRET3", "SECRET4"] {
            assert!(!text.contains(secret), "{text}");
        }
        assert!(
            text.contains("X-Token") || text.contains("x-token"),
            "{text}"
        );
    }

    /// TikTok 形态：`www` 302 到同站 CDN 子域，CDN 只认浏览器的域 Cookie。Cookie 跟到同站子域、Authorization 只留在源站、
    /// Referer 保持原值；跳出站点后 Cookie 与 Authorization 都不带，自定义头与分片头每跳都带。
    #[tokio::test]
    async fn redirect_hops_carry_credentials_by_scope() {
        fn route(seen: &Seen, port: u16) -> String {
            match (seen.host.as_str(), seen.path.as_str()) {
                ("www.site.test", "/play") => redirect_to(
                    "302 Found",
                    &format!("http://cdn.site.test:{port}/video"),
                    "",
                ),
                ("www.site.test", "/away") => {
                    redirect_to("302 Found", &format!("http://evil.test:{port}/x"), "")
                }
                ("cdn.site.test", "/video")
                    if seen
                        .header("cookie")
                        .is_some_and(|cookie| cookie.contains("tt=1")) =>
                {
                    reply("200 OK", "", "media")
                }
                ("evil.test", "/x") => reply("200 OK", "", "x"),
                _ => reply("403 Forbidden", "", ""),
            }
        }
        let (port, log) = serve(route).await;
        let client = client(port, &["www.site.test", "cdn.site.test", "evil.test"]);
        let request = json!({"headers": {
            "Cookie": "tt=1",
            "Referer": "http://www.site.test/feed",
            "Authorization": "Bearer t",
            "X-Custom": "c",
        }});
        let extra = range_header("bytes=0-9");

        let play = context(&format!("http://www.site.test:{port}/play"), &request);
        let response = play.send(&client, &extra).await.unwrap();
        assert_eq!(response.status(), 200);
        assert_eq!(response.url().host_str(), Some("cdn.site.test"));
        let seen = hops(&log);
        let (origin, cdn) = (&seen[0], &seen[1]);
        assert_eq!(origin.header("authorization"), Some("Bearer t"));
        assert_eq!(cdn.header("cookie"), Some("tt=1"));
        assert_eq!(cdn.header("authorization"), None);
        assert_eq!(cdn.header("referer"), Some("http://www.site.test/feed"));
        for hop in [origin, cdn] {
            assert_eq!(hop.header("x-custom"), Some("c"));
            assert_eq!(hop.header("range"), Some("bytes=0-9"));
        }

        let away = context(&format!("http://www.site.test:{port}/away"), &request);
        let response = away.send(&client, &extra).await.unwrap();
        assert_eq!(response.status(), 200);
        let evil = hops(&log).pop().unwrap();
        assert_eq!(evil.host, "evil.test");
        assert_eq!(evil.header("cookie"), None);
        assert_eq!(evil.header("authorization"), None);
        assert_eq!(evil.header("x-custom"), Some("c"));
        assert_eq!(evil.header("range"), Some("bytes=0-9"));
    }

    /// 没有显式 `Referer` 时，同站的下一跳以上一跳作 `Referer`（去掉片段与用户信息），跨站与 https→http 降级时不带。
    #[tokio::test]
    async fn without_a_referer_the_previous_hop_becomes_the_referer() {
        fn route(seen: &Seen, port: u16) -> String {
            match seen.path.as_str() {
                "/a" => redirect_to("302 Found", &format!("http://two.site.test:{port}/b"), ""),
                "/b" => redirect_to("302 Found", &format!("http://cdn.other.test:{port}/c"), ""),
                _ => reply("200 OK", "", "ok"),
            }
        }
        let (port, log) = serve(route).await;
        let client = client(port, &["one.site.test", "two.site.test", "cdn.other.test"]);
        let ctx = context(&format!("http://one.site.test:{port}/a"), &json!({}));

        ctx.send(&client, &HeaderMap::new()).await.unwrap();
        let seen = hops(&log);
        assert_eq!(seen[0].header("referer"), None);
        assert_eq!(
            seen[1].header("referer"),
            Some(format!("http://one.site.test:{port}/a").as_str())
        );
        assert_eq!(seen[2].host, "cdn.other.test");
        assert_eq!(seen[2].header("referer"), None);
    }

    /// 302 里 `Set-Cookie` 下发的值要和租约里的 Cookie 一起发往下一跳（同名以新值为准）。
    #[tokio::test]
    async fn cookies_set_during_a_redirect_merge_with_the_captured_ones() {
        fn route(seen: &Seen, _: u16) -> String {
            let cookie = seen.header("cookie").unwrap_or("");
            match seen.path.as_str() {
                "/gate" => redirect_to(
                    "302 Found",
                    "/file",
                    "Set-Cookie: ticket=new; Path=/; HttpOnly\r\n",
                ),
                "/file" if cookie.contains("sid=1") && cookie.contains("ticket=new") => {
                    reply("200 OK", "", "data")
                }
                _ => reply("403 Forbidden", "", ""),
            }
        }
        let (port, log) = serve(route).await;
        let client = client(port, &["jar.merge.test"]);
        let ctx = context(
            &format!("http://jar.merge.test:{port}/gate"),
            &json!({"headers": {"Cookie": "sid=1; ticket=stale"}}),
        );

        let response = ctx.send(&client, &HeaderMap::new()).await.unwrap();
        assert_eq!(response.status(), 200);
        let seen = hops(&log);
        assert_eq!(seen[0].header("cookie"), Some("sid=1; ticket=stale"));
        assert_eq!(seen[1].header("cookie"), Some("sid=1; ticket=new"));
    }

    /// 一个站点下发的 Cookie 不会跟到跳往另一个站点的下一跳；每次 `send` 的 Cookie 只在本条跳转链内累积。
    #[tokio::test]
    async fn learned_cookies_stay_on_their_site_and_in_their_own_chain() {
        fn route(seen: &Seen, port: u16) -> String {
            match (seen.host.as_str(), seen.path.as_str()) {
                ("a.site.test", "/gate") => redirect_to(
                    "302 Found",
                    &format!("http://b.other.test:{port}/file"),
                    "Set-Cookie: leak=1; Path=/\r\n",
                ),
                _ => reply("200 OK", "", "ok"),
            }
        }
        let (port, log) = serve(route).await;
        let client = client(port, &["a.site.test", "b.other.test"]);
        let ctx = context(&format!("http://a.site.test:{port}/gate"), &json!({}));

        ctx.send(&client, &HeaderMap::new()).await.unwrap();
        ctx.send(&client, &HeaderMap::new()).await.unwrap();
        let seen = hops(&log);
        assert_eq!(seen.len(), 4);
        for hop in &seen {
            assert_eq!(hop.header("cookie"), None, "{hop:?}");
        }
    }

    /// 302 / 303 把 POST 改为无体 GET（连同请求体描述头），307 / 308 原样重放方法与请求体。
    #[tokio::test]
    async fn redirect_status_decides_method_and_body() {
        fn route(seen: &Seen, _: u16) -> String {
            match seen.path.as_str() {
                "/p302" => redirect_to("302 Found", "/final", ""),
                "/p303" => redirect_to("303 See Other", "/final", ""),
                "/p307" => redirect_to("307 Temporary Redirect", "/final", ""),
                "/p308" => redirect_to("308 Permanent Redirect", "/final", ""),
                _ => reply("200 OK", "", "done"),
            }
        }
        let (port, log) = serve(route).await;
        let client = client(port, &["post.site.test"]);
        let request = json!({
            "method": "POST",
            "headers": {"Content-Language": "zh", "X-Keep": "1"},
            "body": {"contentType": "application/x-www-form-urlencoded", "base64": STANDARD.encode("a=1&b=2")},
        });

        for (path, replayed) in [
            ("p302", false),
            ("p303", false),
            ("p307", true),
            ("p308", true),
        ] {
            log.lock().unwrap().clear();
            let ctx = context(&format!("http://post.site.test:{port}/{path}"), &request);
            ctx.send(&client, &HeaderMap::new()).await.unwrap();
            let seen = hops(&log);
            assert_eq!(seen.len(), 2, "{path}");
            assert_eq!(seen[0].method, "POST", "{path}");
            assert_eq!(seen[0].body, b"a=1&b=2", "{path}");
            assert_eq!(seen[1].header("x-keep"), Some("1"), "{path}");
            if replayed {
                assert_eq!(seen[1].method, "POST", "{path}");
                assert_eq!(seen[1].body, b"a=1&b=2", "{path}");
                assert_eq!(
                    seen[1].header("content-type"),
                    Some("application/x-www-form-urlencoded"),
                    "{path}"
                );
                assert_eq!(seen[1].header("content-language"), Some("zh"), "{path}");
            } else {
                assert_eq!(seen[1].method, "GET", "{path}");
                assert!(seen[1].body.is_empty(), "{path}");
                assert_eq!(seen[1].header("content-type"), None, "{path}");
                assert_eq!(seen[1].header("content-language"), None, "{path}");
            }
        }
    }

    #[tokio::test]
    async fn redirect_chain_is_capped_and_unusable_redirects_are_handled() {
        fn route(seen: &Seen, _: u16) -> String {
            match seen.path.as_str() {
                "/loop" => redirect_to("302 Found", "/loop", ""),
                "/ftp" => redirect_to("302 Found", "ftp://files.site.test/x", ""),
                "/nowhere" => reply("302 Found", "", ""),
                _ => reply("200 OK", "", ""),
            }
        }
        let (port, log) = serve(route).await;
        let client = client(port, &["loop.site.test"]);
        let base = format!("http://loop.site.test:{port}");
        let plain = json!({"headers": {"X-Keep": "1"}});

        let looped = context(&format!("{base}/loop"), &plain)
            .send(&client, &HeaderMap::new())
            .await
            .unwrap_err();
        assert!(matches!(looped, SendFailure::Redirect(_)), "{looped:?}");
        assert_eq!(hops(&log).len(), MAX_REDIRECTS + 1);

        log.lock().unwrap().clear();
        let ftp = context(&format!("{base}/ftp"), &plain)
            .send(&client, &HeaderMap::new())
            .await
            .unwrap_err();
        assert!(matches!(ftp, SendFailure::Redirect(_)), "{ftp:?}");
        assert_eq!(hops(&log).len(), 1);

        let nowhere = context(&format!("{base}/nowhere"), &plain)
            .send(&client, &HeaderMap::new())
            .await
            .unwrap();
        assert_eq!(nowhere.status(), 302, "没有 Location 的 3xx 原样交还调用方");
    }

    #[test]
    fn relative_and_non_utf8_locations_resolve_against_the_current_url() {
        let current = Url::parse("http://a.test/dir/file").unwrap();
        let relative = redirect_target(&current, &HeaderValue::from_static("../x?y=1")).unwrap();
        assert_eq!(relative.as_str(), "http://a.test/x?y=1");
        let gbk = HeaderValue::from_bytes(b"/d/\xCE\xC4.bin").unwrap();
        assert_eq!(
            redirect_target(&current, &gbk).unwrap().as_str(),
            "http://a.test/d/%CE%C4.bin"
        );
    }
}
