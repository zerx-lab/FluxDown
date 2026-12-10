//! HTTP 来源的请求层：客户端、探测结论、`Content-Range` 解析、分片响应校验（都是纯函数，便于单测）。
//!
//! 与引擎无关：HTTP 来源由 [`crate::relay`] 自己取。出口与引擎同一个本机 `socks5h://`，所以连接期 SSRF 判定
//! （逐跳、逐次重定向）完全不变。每个请求都用租约里的原始 URL：重定向目标可能是会过期的签名地址，不能缓存。
//!
//! 来源 client 不自动跟随重定向（`Policy::none()`）：租约可能带 Cookie / Authorization 等请求上下文，每一跳带什么
//! 要按作用域重新判定，所以请求一律经 [`crate::source_request::RequestContext`] 发出，由它逐跳跟随（上限
//! [`MAX_REDIRECTS`]）。

use std::time::Duration;

use fluxdown_engine::net_failure::{self, NetFailure};
use reqwest::StatusCode;
use reqwest::header::{
    ACCEPT_ENCODING, CONTENT_RANGE, CONTENT_TYPE, ETAG, HeaderMap, HeaderValue, LAST_MODIFIED,
    RETRY_AFTER,
};

use base64::Engine as _;
use base64::engine::general_purpose::{
    STANDARD as BASE64_STANDARD, STANDARD_NO_PAD as BASE64_STANDARD_NO_PAD,
};

use crate::wire::{DigestAlg, DigestEntry, Evidence, MAX_DIGESTS, MAX_VALIDATOR_CHARS};

/// 与引擎默认 UA 同一形态（`FluxDown/<版本>`）：非浏览器 UA 配非浏览器 TLS 指纹，不会被 Cloudflare
/// 当成「伪装浏览器的机器人」。引擎的常量是私有的，这里取本 crate 版本。
pub const USER_AGENT: &str = concat!("FluxDown/", env!("CARGO_PKG_VERSION"));
/// 重定向跳数上限（每一跳的连接目标都要过 SOCKS 层的 SSRF 判定）。
pub const MAX_REDIRECTS: usize = 10;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// 单次读超时：连接建立后 60s 一个字节都没有就算断流（响应体读到一半卡死也靠它发现）。
pub const READ_TIMEOUT: Duration = Duration::from_secs(60);

/// 构造来源客户端：经本机 SOCKS5 出口、HTTP/1.1（Range 在 1.1 上最可靠）、`Accept-Encoding: identity`、
/// 不自动解压（分片字节必须与来源逐字节一致）。
///
/// # Errors
/// 代理地址无效或客户端构造失败。
pub fn build_client(proxy_url: &str) -> Result<reqwest::Client, reqwest::Error> {
    let mut headers = HeaderMap::new();
    headers.insert(ACCEPT_ENCODING, HeaderValue::from_static("identity"));
    reqwest::Client::builder()
        .proxy(reqwest::Proxy::all(proxy_url)?)
        .http1_only()
        .user_agent(USER_AGENT)
        .default_headers(headers)
        .no_gzip()
        .no_brotli()
        .no_deflate()
        .no_zstd()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .read_timeout(READ_TIMEOUT)
        .tcp_nodelay(true)
        .tcp_keepalive(Duration::from_secs(60))
        .pool_idle_timeout(Duration::from_secs(90))
        .build()
}

/// 把错误链拼成一行（`a → b → c`）。reqwest 的 `Display` 只有最外层，真正的原因（SOCKS 应答码、证书错误）
/// 在 `source()` 里。
#[must_use]
pub fn error_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let mut text = error.to_string();
    let mut next = error.source();
    while let Some(cause) = next {
        text.push_str(" → ");
        text.push_str(&cause.to_string());
        next = cause.source();
    }
    text
}

/// 传输层错误的展示文本：去掉 URL（可能带签名令牌）、拼出错误链、把 SOCKS 应答码措辞改成目标侧结果。
#[must_use]
pub fn transport_text(error: reqwest::Error) -> String {
    crate::fetch::humanize_egress_error(&error_chain(&error.without_url()))
}

/// 本机 SOCKS 出口对「被 SSRF 策略拒绝的目标」的应答（`0x02`，hyper-util 的 `Status::ConnectionNotAllowed`）在
/// 错误链里的文本：`SocksError` 的 `Display` 前缀 + 状态文本。
const POLICY_BLOCKED_TEXT: &str = "SOCKS error: connection not allowed";

/// 这次请求失败是不是因为目标被本机 SOCKS 出口按 SSRF 策略拦下（来源地址 / 重定向落在私网、回环等被禁网段）。
///
/// 出口只在 [`crate::ssrf::Policy`] 拒绝了解析出的全部候选地址时才回 `0x02`（见 `socks.rs` 的 `REPLY_NOT_ALLOWED`），
/// 其它失败（拒绝连接、不可达、超时）用别的应答码，所以沿错误链认这一条就是认「被拦」，并且只看本次请求自己
/// 的错误，不受同节点其它任务（含 BT 对端）被拦的影响。
#[must_use]
pub fn is_policy_blocked(error: &(dyn std::error::Error + 'static)) -> bool {
    let mut next = Some(error);
    while let Some(cause) = next {
        if cause.to_string() == POLICY_BLOCKED_TEXT {
            return true;
        }
        next = cause.source();
    }
    false
}

/// 来源连不上的类别（节点 API `fail.net`）：只描述传输层失败（没有拿到 HTTP 应答），不含 HTTP 状态码。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NetClass {
    /// 域名解析失败。
    Dns,
    /// 连接被拒。
    Refused,
    /// 建连 / 等应答超时。
    Timeout,
    /// 连接被重置或在应答前被关闭。
    Reset,
    /// TLS 握手 / 证书失败。
    Tls,
    /// 网络 / 主机不可达。
    Unreachable,
    /// 建连失败但原因不可辨识。
    Connect,
}

impl NetClass {
    /// 节点 API 里的取值。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Dns => "dns",
            Self::Refused => "refused",
            Self::Timeout => "timeout",
            Self::Reset => "reset",
            Self::Tls => "tls",
            Self::Unreachable => "unreachable",
            Self::Connect => "connect",
        }
    }

    /// 给用户看的一句话原因（写进任务失败说明）。
    #[must_use]
    pub const fn describe(self) -> &'static str {
        match self {
            Self::Dns => "域名解析失败",
            Self::Refused => "连接被拒绝",
            Self::Timeout => "连接超时",
            Self::Reset => "连接被重置",
            Self::Tls => "TLS 握手失败",
            Self::Unreachable => "网络不可达",
            Self::Connect => "连接失败",
        }
    }

    /// 引擎的传输失败分类 -> 节点 API 类别：建连超时与读超时合并为 `timeout`，应答中途断流按 `reset`，
    /// 引擎自己的停滞判定按 `timeout`。
    fn from_engine(failure: NetFailure) -> Self {
        match failure {
            NetFailure::Dns => Self::Dns,
            NetFailure::Refused => Self::Refused,
            NetFailure::ConnectTimeout | NetFailure::Timeout | NetFailure::Stalled => Self::Timeout,
            NetFailure::Unreachable => Self::Unreachable,
            NetFailure::Reset | NetFailure::Interrupted => Self::Reset,
            NetFailure::Tls => Self::Tls,
            NetFailure::Connect => Self::Connect,
        }
    }
}

/// 本机 SOCKS 出口应答码在错误链里的文本前缀（hyper-util 的 `SocksError` `Display`）。
const SOCKS_ERROR_PREFIX: &str = "SOCKS error: ";

/// 出口回的 SOCKS 应答：`0x05` 拒绝连接、`0x04`（目标解析失败 / 连接失败 / 连接超时，见 `socks.rs`）不可达。
/// 这是出口替目标侧报告的结果，比 reqwest 的 `is_connect` 标志更具体，所以优先于引擎的通用分类。
fn socks_status(status: &str) -> Option<NetClass> {
    match status {
        "connection refused" => Some(NetClass::Refused),
        "host unreachable" | "network unreachable" => Some(NetClass::Unreachable),
        "ttl expired" => Some(NetClass::Timeout),
        _ => None,
    }
}

/// 沿错误链判定一次请求为什么没拿到 HTTP 应答；不是传输层失败（或原因不可辨识）返回 `None`。
///
/// 被 SSRF 策略拦下的目标（`0x02`）不在此列，调用方先用 [`is_policy_blocked`] 区分。
#[must_use]
pub fn classify_transport(error: &(dyn std::error::Error + 'static)) -> Option<NetClass> {
    let mut next = Some(error);
    while let Some(cause) = next {
        let text = cause.to_string();
        if let Some(class) = text.strip_prefix(SOCKS_ERROR_PREFIX).and_then(socks_status) {
            return Some(class);
        }
        next = cause.source();
    }
    net_failure::classify(error).map(NetClass::from_engine)
}

/// 引擎失败文案（BT 任务的错误文本，不是错误链）里的「连不上」类别：SOCKS 应答措辞优先，其次是引擎的
/// `[net:<code>]` 标签。应答中途断流（`interrupted`）与引擎停滞（`stalled`）不是「连不上」，不归入。
#[must_use]
pub fn classify_text(message: &str) -> Option<NetClass> {
    for (status, class) in [
        ("connection refused", NetClass::Refused),
        ("host unreachable", NetClass::Unreachable),
        ("network unreachable", NetClass::Unreachable),
        ("ttl expired", NetClass::Timeout),
    ] {
        if message.contains(&format!("{SOCKS_ERROR_PREFIX}{status}")) {
            return Some(class);
        }
    }
    match net_failure::tag_of(message)? {
        NetFailure::Interrupted | NetFailure::Stalled => None,
        failure => Some(NetClass::from_engine(failure)),
    }
}

/// HLS / DASH 分段清单的 `Content-Type`（媒体类型部分，大小写不敏感）。
const SEGMENTED_CONTENT_TYPES: &[&str] = &[
    "application/vnd.apple.mpegurl",
    "application/x-mpegurl",
    "audio/mpegurl",
    "audio/x-mpegurl",
    "application/dash+xml",
];

/// HLS / DASH 分段清单的 URL 路径后缀。
const SEGMENTED_SUFFIXES: &[&str] = &[".m3u8", ".m3u", ".mpd"];

/// 分段清单来源的失败说明（不含地址：地址可能带签名令牌）。
pub const SEGMENTED_UNSUPPORTED: &str =
    "来源是 HLS / DASH 分段清单（.m3u8 / .m3u / .mpd），云端离线下载不支持";

fn ends_with_ignore_case(text: &str, suffix: &str) -> bool {
    text.len()
        .checked_sub(suffix.len())
        .and_then(|start| text.as_bytes().get(start..))
        .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix.as_bytes()))
}

/// URL 路径（忽略 query / fragment，大小写不敏感）是不是以 HLS / DASH 清单后缀结尾；地址解析不了按否。
#[must_use]
pub fn is_segmented_url(url: &str) -> bool {
    reqwest::Url::parse(url.trim()).is_ok_and(|parsed| is_segmented_path(parsed.path()))
}

fn is_segmented_path(path: &str) -> bool {
    SEGMENTED_SUFFIXES
        .iter()
        .any(|suffix| ends_with_ignore_case(path, suffix))
}

/// 应答 `Content-Type` 是不是 HLS / DASH 清单类型。
#[must_use]
pub fn is_segmented_content_type(value: &str) -> bool {
    let media_type = value.split(';').next().unwrap_or_default().trim();
    SEGMENTED_CONTENT_TYPES
        .iter()
        .any(|known| media_type.eq_ignore_ascii_case(known))
}

/// 探测应答是不是 HLS / DASH 分段清单：`Content-Type` 命中，或最终 URL（跟随重定向之后）的路径后缀命中。
#[must_use]
pub fn is_segmented_response(headers: &HeaderMap, final_url: &reqwest::Url) -> bool {
    headers
        .get(CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .is_some_and(is_segmented_content_type)
        || is_segmented_path(final_url.path())
}

/// `Content-Range` 头。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ContentRange {
    /// `bytes first-last/total`；`last` 是闭区间端点，`total` 为 `*` 时为 `None`。
    Span {
        first: u64,
        last: u64,
        total: Option<u64>,
    },
    /// `bytes */total`（416 的应答）。
    Unsatisfied { total: u64 },
}

fn digits(text: &str) -> Option<u64> {
    let text = text.trim();
    if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// 解析 `Content-Range`；不合法（单位不是 bytes、端点倒置、`last` 越过 `total`、溢出）返回 `None`。
#[must_use]
pub fn parse_content_range(value: &str) -> Option<ContentRange> {
    let (unit, spec) = value.trim().split_once(' ')?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (range, total) = spec.trim().split_once('/')?;
    let total = match total.trim() {
        "*" => None,
        text => Some(digits(text)?),
    };
    let range = range.trim();
    if range == "*" {
        return Some(ContentRange::Unsatisfied { total: total? });
    }
    let (first, last) = range.split_once('-')?;
    let (first, last) = (digits(first)?, digits(last)?);
    if last < first || total.is_some_and(|total| last >= total) {
        return None;
    }
    Some(ContentRange::Span { first, last, total })
}

fn content_range(headers: &HeaderMap) -> Option<ContentRange> {
    headers
        .get(CONTENT_RANGE)
        .and_then(|value| value.to_str().ok())
        .and_then(parse_content_range)
}

/// 校验器的种类：决定跨租约核对时的前缀。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ValidatorKind {
    Etag,
    LastModified,
}

/// 强 ETag 优先（弱 ETag 按 RFC 9110 不能用于 `If-Range`），否则 `Last-Modified`。
fn pick_validator(headers: &HeaderMap) -> Option<(ValidatorKind, &HeaderValue)> {
    let etag = headers.get(ETAG).filter(|value| {
        let bytes = value.as_bytes();
        !bytes.is_empty() && !bytes.starts_with(b"W/") && !bytes.starts_with(b"w/")
    });
    if let Some(value) = etag {
        return Some((ValidatorKind::Etag, value));
    }
    headers
        .get(LAST_MODIFIED)
        .filter(|value| !value.as_bytes().is_empty())
        .map(|value| (ValidatorKind::LastModified, value))
}

/// `If-Range` 用的校验器：强 ETag 优先（弱 ETag 按 RFC 9110 不能用于 `If-Range`），否则 `Last-Modified`。
#[must_use]
pub fn validator_of(headers: &HeaderMap) -> Option<HeaderValue> {
    pick_validator(headers).map(|(_, value)| value.clone())
}

/// 校验器的文本形式，登记时上报给服务端、续租时与探测结果核对：`etag:<强 ETag 原样（含引号）>` 或
/// `lm:<Last-Modified 原样>`。选择规则与 [`validator_of`] 相同。不是可见 ASCII、含控制字符、
/// 或超过 [`MAX_VALIDATOR_CHARS`] 个字符的校验器按没有处理（服务端同样不存）。
#[must_use]
pub fn validator_text(headers: &HeaderMap) -> Option<String> {
    let (kind, value) = pick_validator(headers)?;
    let text = value.to_str().ok()?;
    if text.chars().any(char::is_control) {
        return None;
    }
    let prefix = match kind {
        ValidatorKind::Etag => "etag:",
        ValidatorKind::LastModified => "lm:",
    };
    let full = format!("{prefix}{text}");
    (full.chars().count() <= MAX_VALIDATOR_CHARS).then_some(full)
}

/// 把来源给的摘要文本规范化成小写 hex：`value` 是 `alg` 对应长度的 hex 就转小写，否则按 base64
/// （标准字母表，带不带填充都认）解码、长度必须恰好是摘要字节数。非法值返回 `None`。
fn normalize_digest(alg: DigestAlg, value: &str) -> Option<String> {
    let bytes = match alg {
        DigestAlg::Sha256 => 32,
        DigestAlg::Md5 => 16,
        DigestAlg::Sha1 => 20,
    };
    let value = value.trim();
    if value.len() == bytes * 2 && value.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Some(value.to_ascii_lowercase());
    }
    let raw = BASE64_STANDARD
        .decode(value)
        .or_else(|_| BASE64_STANDARD_NO_PAD.decode(value.trim_end_matches('=')))
        .ok()?;
    (raw.len() == bytes).then(|| hex::encode(raw))
}

/// 摘要算法名 -> 节点支持的算法；`sha-512` 等其它算法返回 `None`（丢弃）。
fn digest_alg(name: &str) -> Option<DigestAlg> {
    match name.trim().to_ascii_lowercase().as_str() {
        "sha-256" | "sha256" => Some(DigestAlg::Sha256),
        "md5" => Some(DigestAlg::Md5),
        // RFC 3230 的 `SHA` 即 SHA-1。
        "sha" | "sha-1" | "sha1" => Some(DigestAlg::Sha1),
        _ => None,
    }
}

/// 一条摘要加进清单：同算法同值只留一条（来源明说的优先于 ETag 猜测），超过 [`MAX_DIGESTS`] 条丢弃。
fn push_digest(out: &mut Vec<DigestEntry>, alg: DigestAlg, value: String, weak: bool) {
    if let Some(existing) = out
        .iter_mut()
        .find(|entry| entry.alg == alg && entry.value == value)
    {
        existing.weak &= weak;
        return;
    }
    if out.len() < MAX_DIGESTS {
        out.push(DigestEntry { alg, value, weak });
    }
}

/// RFC 9530 结构化字典头（`Repr-Digest` / `Content-Digest`）：`sha-256=:<base64>:, md5=:<base64>:`。
fn push_dictionary_digests(out: &mut Vec<DigestEntry>, headers: &HeaderMap, name: &str) {
    for value in headers.get_all(name) {
        let Ok(text) = value.to_str() else { continue };
        for member in text.split(',') {
            let Some((alg, item)) = member.split_once('=') else {
                continue;
            };
            let item = item.trim();
            // 字节序列项写成 `:base64:`；不是这个形态的项（整数 / 字符串等）不是摘要。
            let Some(inner) = item
                .strip_prefix(':')
                .and_then(|rest| rest.strip_suffix(':'))
            else {
                continue;
            };
            if let Some((alg, value)) =
                digest_alg(alg).and_then(|alg| Some((alg, normalize_digest(alg, inner)?)))
            {
                push_digest(out, alg, value, false);
            }
        }
    }
}

/// 从响应头收集来源声明的摘要（≤ [`MAX_DIGESTS`] 条，小写 hex）。
///
/// 来源：`Repr-Digest`（RFC 9530）、`Content-Digest`（仅 `whole_body` 时，即响应体就是完整表示）、
/// RFC 3230 `Digest`（`SHA-256=` / `MD5=` / `SHA=`，base64 或 hex）、`Content-MD5`、`x-goog-hash: md5=`、
/// 无 `W/` 且形如 32 位 hex 的 `ETag`（`md5` + `weak`：只是猜测，不是来源明说的摘要）。
/// 不支持的算法与非法值丢弃。
#[must_use]
pub fn digests_of(headers: &HeaderMap, whole_body: bool) -> Vec<DigestEntry> {
    let mut out = Vec::new();
    push_dictionary_digests(&mut out, headers, "repr-digest");
    if whole_body {
        push_dictionary_digests(&mut out, headers, "content-digest");
    }
    for value in headers.get_all("digest") {
        let Ok(text) = value.to_str() else { continue };
        for member in text.split(',') {
            let Some((alg, value)) = member.split_once('=') else {
                continue;
            };
            if let Some(alg) = digest_alg(alg)
                && let Some(value) = normalize_digest(alg, value)
            {
                push_digest(&mut out, alg, value, false);
            }
        }
    }
    for value in headers.get_all("content-md5") {
        if let Some(value) = value
            .to_str()
            .ok()
            .and_then(|text| normalize_digest(DigestAlg::Md5, text))
        {
            push_digest(&mut out, DigestAlg::Md5, value, false);
        }
    }
    for value in headers.get_all("x-goog-hash") {
        let Ok(text) = value.to_str() else { continue };
        for member in text.split(',') {
            // base64 值自带 `=` 填充，只按第一个 `=` 切。
            let Some((alg, value)) = member.trim().split_once('=') else {
                continue;
            };
            if alg.trim().eq_ignore_ascii_case("md5")
                && let Some(value) = normalize_digest(DigestAlg::Md5, value)
            {
                push_digest(&mut out, DigestAlg::Md5, value, false);
            }
        }
    }
    if let Some(etag) = headers.get(ETAG).and_then(|value| value.to_str().ok()) {
        let etag = etag.trim();
        if !etag.starts_with("W/") && !etag.starts_with("w/") {
            let inner = etag.trim_matches('"');
            if inner.len() == 32 && inner.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                push_digest(&mut out, DigestAlg::Md5, inner.to_ascii_lowercase(), true);
            }
        }
    }
    out
}

/// 一个 HTTP 文件的内容证据；没有任何证据（不支持取样、也没有摘要）返回 `None`，登记时不带。
///
/// `ranged` = 探测请求 `Range: bytes=0-` 得到 206 且 `Content-Range` 总长等于文件体积
/// （[`Shape::Ranged`]）；`whole_body` = 探测响应体就是完整表示（200，或 206 覆盖了全部字节）。
#[must_use]
pub fn evidence_of(headers: &HeaderMap, shape: Shape) -> Option<Evidence> {
    let (ranged, whole_body) = match shape {
        Shape::Ranged { size, covered } => (true, covered >= size),
        Shape::Sequential { .. } | Shape::Unknown => (false, true),
        Shape::Empty => (false, false),
    };
    let evidence = Evidence {
        ranges: ranged,
        digests: digests_of(headers, whole_body),
    };
    (!evidence.is_empty()).then_some(evidence)
}

/// `Retry-After`（只认秒数；HTTP-date 形式罕见，按没有处理）。
#[must_use]
pub fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    headers
        .get(RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(digits)
        .map(Duration::from_secs)
}

/// 状态码是否值得重试：408 / 429 与全部 5xx。
#[must_use]
pub fn is_transient(status: StatusCode) -> bool {
    status == StatusCode::REQUEST_TIMEOUT
        || status == StatusCode::TOO_MANY_REQUESTS
        || status.is_server_error()
}

/// 429 / 503：来源在限流，要退避并降并发。
#[must_use]
pub fn is_throttle(status: StatusCode) -> bool {
    status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::SERVICE_UNAVAILABLE
}

/// 来源的形态（探测结论）。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    /// 支持 Range、总长已知。`covered` 是探测响应实际给出的前缀字节数（`bytes=0-` 通常覆盖整个文件）。
    Ranged { size: u64, covered: u64 },
    /// 200 + `Content-Length`：不支持 Range，只能顺序读。
    Sequential { size: u64 },
    /// 200 没有长度（chunked / 连接关闭定界）。
    Unknown,
    /// 空文件（416 `bytes */0`）。
    Empty,
}

/// 探测响应的判定。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    Shape(Shape),
    /// 来源对 `bytes=0-` 回了 416 但文件并不为空：去掉 Range 再探一次。
    PlainRetry,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProbeError {
    Status(StatusCode),
    /// 来源的应答自相矛盾（206 缺 / 坏 `Content-Range`，或没要 Range 却给了 206）。
    RangeInvalid(String),
}

/// 判定探测响应。`ranged` 表示请求带了 `Range: bytes=0-`；`content_length` 是响应声明的长度。
///
/// # Errors
/// 状态码不可用，或应答自相矛盾。
pub fn classify_probe(
    status: StatusCode,
    headers: &HeaderMap,
    content_length: Option<u64>,
    ranged: bool,
) -> Result<Verdict, ProbeError> {
    if status == StatusCode::PARTIAL_CONTENT {
        if !ranged {
            return Err(ProbeError::RangeInvalid(
                "来源对没有 Range 的请求回了 206".to_owned(),
            ));
        }
        return match content_range(headers) {
            Some(ContentRange::Span {
                first: 0,
                last,
                total: Some(size),
            }) => Ok(Verdict::Shape(Shape::Ranged {
                size,
                covered: last + 1,
            })),
            // 总长未知的 206（`bytes 0-n/*`）：不能按分片取，只能把这条流当成长度未知的来源读完。
            Some(ContentRange::Span {
                first: 0,
                total: None,
                ..
            }) => Ok(Verdict::Shape(Shape::Unknown)),
            _ => Err(ProbeError::RangeInvalid(format!(
                "来源 206 应答的 Content-Range 无效: {:?}",
                headers.get(CONTENT_RANGE)
            ))),
        };
    }
    if status == StatusCode::OK {
        return Ok(Verdict::Shape(match content_length {
            Some(size) => Shape::Sequential { size },
            None => Shape::Unknown,
        }));
    }
    if status == StatusCode::RANGE_NOT_SATISFIABLE && ranged {
        return Ok(match content_range(headers) {
            Some(ContentRange::Unsatisfied { total: 0 }) => Verdict::Shape(Shape::Empty),
            _ => Verdict::PlainRetry,
        });
    }
    Err(ProbeError::Status(status))
}

/// 一个分片请求的应答判定。
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PartVerdict {
    /// 206 且 `Content-Range` 精确匹配，可以读响应体。
    Ok,
    /// 来源内容已变（校验器不再匹配 / 总长变了 / 416）：不可重试。
    Changed(String),
    /// 来源不遵守 Range（没有校验器时回 200，或区间对不上）：可重试，换节点也许能好。
    RangeInvalid(String),
    /// 其它状态码，由调用方按是否瞬时处理。
    Status(StatusCode),
}

/// 判定一个分片请求（`bytes=start-(start+len-1)`，带校验器时同时带 `If-Range`）的应答。
#[must_use]
pub fn check_part_response(
    status: StatusCode,
    headers: &HeaderMap,
    content_length: Option<u64>,
    start: u64,
    len: u64,
    total: u64,
    has_validator: bool,
) -> PartVerdict {
    if status == StatusCode::PARTIAL_CONTENT {
        return match content_range(headers) {
            Some(ContentRange::Span {
                first,
                last,
                total: Some(reported),
            }) => {
                if reported != total {
                    PartVerdict::Changed(format!("来源总长已从 {total} 变为 {reported} 字节"))
                } else if first != start || Some(last) != start.checked_add(len.saturating_sub(1)) {
                    PartVerdict::RangeInvalid(format!(
                        "请求 {start}-{} 却收到 Content-Range {first}-{last}",
                        start.saturating_add(len).saturating_sub(1)
                    ))
                } else if content_length.is_some_and(|declared| declared != len) {
                    PartVerdict::RangeInvalid(format!(
                        "Content-Length {content_length:?} 与分片长度 {len} 不符"
                    ))
                } else {
                    PartVerdict::Ok
                }
            }
            _ => PartVerdict::RangeInvalid(format!(
                "分片应答的 Content-Range 无效: {:?}",
                headers.get(CONTENT_RANGE)
            )),
        };
    }
    if status == StatusCode::OK {
        return if has_validator {
            PartVerdict::Changed("If-Range 校验器已不匹配，来源内容已变化".to_owned())
        } else {
            PartVerdict::RangeInvalid("来源忽略了 Range 请求（回了 200）".to_owned())
        };
    }
    if status == StatusCode::RANGE_NOT_SATISFIABLE {
        return PartVerdict::Changed("来源已变短（416），登记的区间不再有效".to_owned());
    }
    PartVerdict::Status(status)
}

/// 状态码是否表示来源本身不可用（重试、换节点都没有意义）。
#[must_use]
pub fn is_permanent_status(status: StatusCode) -> bool {
    status.is_client_error() && !is_transient(status)
}

/// 指数退避：第 `attempt`（从 1 起）次失败后的等待，500ms 起、翻倍、封顶 10s。
#[must_use]
pub fn backoff(attempt: u32) -> Duration {
    let shift = attempt.saturating_sub(1).min(5);
    Duration::from_millis(500u64 << shift).min(Duration::from_secs(10))
}

#[cfg(test)]
mod tests {
    use reqwest::header::HeaderName;

    use super::*;

    fn headers(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut map = HeaderMap::new();
        for (name, value) in pairs {
            map.insert(
                HeaderName::from_bytes(name.as_bytes()).unwrap(),
                HeaderValue::from_str(value).unwrap(),
            );
        }
        map
    }

    #[test]
    fn content_range_forms() {
        assert_eq!(
            parse_content_range("bytes 0-9/10"),
            Some(ContentRange::Span {
                first: 0,
                last: 9,
                total: Some(10)
            })
        );
        assert_eq!(
            parse_content_range("  BYTES 5-5/*  "),
            Some(ContentRange::Span {
                first: 5,
                last: 5,
                total: None
            })
        );
        assert_eq!(
            parse_content_range("bytes */0"),
            Some(ContentRange::Unsatisfied { total: 0 })
        );
    }

    #[test]
    fn malformed_content_ranges_are_rejected() {
        for bad in [
            "",
            "bytes",
            "bytes 0-9",
            "items 0-9/10",
            "bytes 9-0/10",
            "bytes 0-10/10",
            "bytes 0-a/10",
            "bytes +0-9/10",
            "bytes -1-9/10",
            "bytes 0-9/-1",
            "bytes */*",
            "bytes 0-99999999999999999999/*",
        ] {
            assert_eq!(parse_content_range(bad), None, "{bad:?} must be rejected");
        }
    }

    #[test]
    fn probe_of_a_range_capable_source() {
        let h = headers(&[("content-range", "bytes 0-99/100")]);
        assert_eq!(
            classify_probe(StatusCode::PARTIAL_CONTENT, &h, Some(100), true),
            Ok(Verdict::Shape(Shape::Ranged {
                size: 100,
                covered: 100
            }))
        );
        // 服务端把响应截短：只有前 40 字节可用于第 1 片。
        let h = headers(&[("content-range", "bytes 0-39/100")]);
        assert_eq!(
            classify_probe(StatusCode::PARTIAL_CONTENT, &h, Some(40), true),
            Ok(Verdict::Shape(Shape::Ranged {
                size: 100,
                covered: 40
            }))
        );
    }

    #[test]
    fn probe_of_sources_without_range_support() {
        let none = HeaderMap::new();
        assert_eq!(
            classify_probe(StatusCode::OK, &none, Some(7), true),
            Ok(Verdict::Shape(Shape::Sequential { size: 7 }))
        );
        assert_eq!(
            classify_probe(StatusCode::OK, &none, None, true),
            Ok(Verdict::Shape(Shape::Unknown))
        );
        // 总长未知的 206 当长度未知处理。
        let h = headers(&[("content-range", "bytes 0-9/*")]);
        assert_eq!(
            classify_probe(StatusCode::PARTIAL_CONTENT, &h, Some(10), true),
            Ok(Verdict::Shape(Shape::Unknown))
        );
    }

    #[test]
    fn probe_edge_statuses() {
        let empty = headers(&[("content-range", "bytes */0")]);
        assert_eq!(
            classify_probe(StatusCode::RANGE_NOT_SATISFIABLE, &empty, None, true),
            Ok(Verdict::Shape(Shape::Empty))
        );
        let other = headers(&[("content-range", "bytes */500")]);
        assert_eq!(
            classify_probe(StatusCode::RANGE_NOT_SATISFIABLE, &other, None, true),
            Ok(Verdict::PlainRetry)
        );
        // 已经去掉 Range 还收到 416 / 206：应答自相矛盾或状态不可用。
        assert_eq!(
            classify_probe(StatusCode::RANGE_NOT_SATISFIABLE, &other, None, false),
            Err(ProbeError::Status(StatusCode::RANGE_NOT_SATISFIABLE))
        );
        assert!(matches!(
            classify_probe(StatusCode::PARTIAL_CONTENT, &other, None, false),
            Err(ProbeError::RangeInvalid(_))
        ));
        // 206 缺 Content-Range / 不从 0 开始。
        assert!(matches!(
            classify_probe(StatusCode::PARTIAL_CONTENT, &HeaderMap::new(), None, true),
            Err(ProbeError::RangeInvalid(_))
        ));
        let late = headers(&[("content-range", "bytes 5-9/10")]);
        assert!(matches!(
            classify_probe(StatusCode::PARTIAL_CONTENT, &late, None, true),
            Err(ProbeError::RangeInvalid(_))
        ));
        assert_eq!(
            classify_probe(StatusCode::NOT_FOUND, &HeaderMap::new(), None, true),
            Err(ProbeError::Status(StatusCode::NOT_FOUND))
        );
    }

    const MIB: u64 = 1024 * 1024;

    fn part(
        status: StatusCode,
        pairs: &[(&str, &str)],
        len_header: Option<u64>,
        has_validator: bool,
    ) -> PartVerdict {
        // 请求第 2 片：[16 MiB, 32 MiB)，文件总长 40 MiB。
        check_part_response(
            status,
            &headers(pairs),
            len_header,
            16 * MIB,
            16 * MIB,
            40 * MIB,
            has_validator,
        )
    }

    #[test]
    fn exact_206_is_accepted() {
        let range = format!("bytes {}-{}/{}", 16 * MIB, 32 * MIB - 1, 40 * MIB);
        assert_eq!(
            part(
                StatusCode::PARTIAL_CONTENT,
                &[("content-range", &range)],
                Some(16 * MIB),
                true
            ),
            PartVerdict::Ok
        );
    }

    #[test]
    fn part_responses_that_do_not_match_exactly_are_classified() {
        // 区间不符（来源给了别的区段）。
        let wrong = format!("bytes 0-{}/{}", 16 * MIB - 1, 40 * MIB);
        assert!(matches!(
            part(
                StatusCode::PARTIAL_CONTENT,
                &[("content-range", &wrong)],
                None,
                true
            ),
            PartVerdict::RangeInvalid(_)
        ));
        // 终点多 / 少一字节。
        for last in [32 * MIB, 32 * MIB - 2] {
            let range = format!("bytes {}-{last}/{}", 16 * MIB, 40 * MIB);
            assert!(matches!(
                part(
                    StatusCode::PARTIAL_CONTENT,
                    &[("content-range", &range)],
                    None,
                    true
                ),
                PartVerdict::RangeInvalid(_)
            ));
        }
        // 总长变了 = 来源变了。
        let grown = format!("bytes {}-{}/{}", 16 * MIB, 32 * MIB - 1, 41 * MIB);
        assert!(matches!(
            part(
                StatusCode::PARTIAL_CONTENT,
                &[("content-range", &grown)],
                None,
                true
            ),
            PartVerdict::Changed(_)
        ));
        // Content-Length 与分片长度不符。
        let range = format!("bytes {}-{}/{}", 16 * MIB, 32 * MIB - 1, 40 * MIB);
        assert!(matches!(
            part(
                StatusCode::PARTIAL_CONTENT,
                &[("content-range", &range)],
                Some(5),
                true
            ),
            PartVerdict::RangeInvalid(_)
        ));
        // 206 没有 Content-Range。
        assert!(matches!(
            part(StatusCode::PARTIAL_CONTENT, &[], None, false),
            PartVerdict::RangeInvalid(_)
        ));
    }

    #[test]
    fn a_200_means_changed_with_a_validator_and_range_invalid_without() {
        assert!(matches!(
            part(StatusCode::OK, &[], Some(40 * MIB), true),
            PartVerdict::Changed(_)
        ));
        assert!(matches!(
            part(StatusCode::OK, &[], Some(40 * MIB), false),
            PartVerdict::RangeInvalid(_)
        ));
        assert!(matches!(
            part(StatusCode::RANGE_NOT_SATISFIABLE, &[], None, true),
            PartVerdict::Changed(_)
        ));
        assert_eq!(
            part(StatusCode::TOO_MANY_REQUESTS, &[], None, true),
            PartVerdict::Status(StatusCode::TOO_MANY_REQUESTS)
        );
    }

    #[test]
    fn validators_prefer_strong_etags_and_skip_weak_ones() {
        let strong = headers(&[
            ("etag", "\"abc\""),
            ("last-modified", "Sun, 06 Nov 1994 08:49:37 GMT"),
        ]);
        assert_eq!(validator_of(&strong).unwrap(), "\"abc\"");
        let weak = headers(&[
            ("etag", "W/\"abc\""),
            ("last-modified", "Sun, 06 Nov 1994 08:49:37 GMT"),
        ]);
        assert_eq!(
            validator_of(&weak).unwrap(),
            "Sun, 06 Nov 1994 08:49:37 GMT"
        );
        assert!(validator_of(&headers(&[("etag", "W/\"abc\"")])).is_none());
        assert!(validator_of(&HeaderMap::new()).is_none());
    }

    #[test]
    fn validator_text_names_the_kind_and_keeps_the_value_verbatim() {
        let strong = headers(&[
            ("etag", "\"abc\""),
            ("last-modified", "Sun, 06 Nov 1994 08:49:37 GMT"),
        ]);
        assert_eq!(validator_text(&strong).as_deref(), Some("etag:\"abc\""));
        let weak = headers(&[
            ("etag", "W/\"abc\""),
            ("last-modified", "Sun, 06 Nov 1994 08:49:37 GMT"),
        ]);
        assert_eq!(
            validator_text(&weak).as_deref(),
            Some("lm:Sun, 06 Nov 1994 08:49:37 GMT")
        );
        assert_eq!(validator_text(&headers(&[("etag", "W/\"abc\"")])), None);
        assert_eq!(validator_text(&HeaderMap::new()), None);
    }

    #[test]
    fn validator_text_longer_than_the_wire_limit_is_dropped() {
        let fits = format!(
            "\"{}\"",
            "a".repeat(MAX_VALIDATOR_CHARS - "etag:\"\"".len())
        );
        assert_eq!(
            validator_text(&headers(&[("etag", fits.as_str())])).map(|text| text.chars().count()),
            Some(MAX_VALIDATOR_CHARS)
        );
        let too_long = format!("\"{}\"", "a".repeat(MAX_VALIDATOR_CHARS));
        assert_eq!(
            validator_text(&headers(&[("etag", too_long.as_str())])),
            None
        );
    }

    #[test]
    fn status_classes() {
        assert!(is_transient(StatusCode::TOO_MANY_REQUESTS));
        assert!(is_transient(StatusCode::BAD_GATEWAY));
        assert!(is_transient(StatusCode::REQUEST_TIMEOUT));
        assert!(!is_transient(StatusCode::NOT_FOUND));
        assert!(is_permanent_status(StatusCode::FORBIDDEN));
        assert!(!is_permanent_status(StatusCode::TOO_MANY_REQUESTS));
        assert!(!is_permanent_status(StatusCode::INTERNAL_SERVER_ERROR));
        assert!(is_throttle(StatusCode::SERVICE_UNAVAILABLE));
        assert!(!is_throttle(StatusCode::BAD_GATEWAY));
        assert_eq!(
            retry_after(&headers(&[("retry-after", "7")])),
            Some(Duration::from_secs(7))
        );
        assert_eq!(
            retry_after(&headers(&[(
                "retry-after",
                "Wed, 21 Oct 2026 07:28:00 GMT"
            )])),
            None
        );
    }

    #[test]
    fn backoff_doubles_and_is_capped() {
        let waits: Vec<Duration> = (1..=8).map(backoff).collect();
        assert_eq!(waits[0], Duration::from_millis(500));
        assert_eq!(waits[1], Duration::from_secs(1));
        assert_eq!(waits[4], Duration::from_secs(8));
        assert_eq!(waits[5], Duration::from_secs(10));
        assert_eq!(waits[7], Duration::from_secs(10));
    }

    /// 人造错误链：`text` 是本层的 `Display`，`source` 是下一层。
    #[derive(Debug)]
    struct Link {
        text: String,
        source: Option<Box<dyn std::error::Error + 'static>>,
    }

    impl std::fmt::Display for Link {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(&self.text)
        }
    }

    impl std::error::Error for Link {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            self.source.as_deref()
        }
    }

    /// 由外到内的文本链。
    fn chain(texts: &[&str]) -> Link {
        let mut inner: Option<Box<dyn std::error::Error + 'static>> = None;
        for text in texts.iter().rev() {
            inner = Some(Box::new(Link {
                text: (*text).to_owned(),
                source: inner.take(),
            }));
        }
        Link {
            text: "error sending request".to_owned(),
            source: inner,
        }
    }

    /// 外层包着一个 `io::Error` 的链（reqwest / hyper 的错误链末端就是它）。
    fn io_chain(kind: std::io::ErrorKind) -> Link {
        Link {
            text: "error sending request".to_owned(),
            source: Some(Box::new(std::io::Error::from(kind))),
        }
    }

    #[test]
    fn socks_replies_from_the_local_egress_decide_refused_and_unreachable() {
        let socks = |status: &str| {
            chain(&[
                "client error (Connect)",
                "error connecting to socks proxy",
                &format!("SOCKS error: {status}"),
            ])
        };
        assert_eq!(
            classify_transport(&socks("connection refused")),
            Some(NetClass::Refused)
        );
        assert_eq!(
            classify_transport(&socks("host unreachable")),
            Some(NetClass::Unreachable)
        );
        assert_eq!(
            classify_transport(&socks("network unreachable")),
            Some(NetClass::Unreachable)
        );
        assert_eq!(
            classify_transport(&socks("ttl expired")),
            Some(NetClass::Timeout)
        );
    }

    #[test]
    fn io_and_tls_failures_in_the_chain_get_their_own_class() {
        use std::io::ErrorKind as K;
        for (kind, expected) in [
            (K::ConnectionReset, NetClass::Reset),
            (K::ConnectionAborted, NetClass::Reset),
            // 握手 / 应答头读到一半对端关连接。
            (K::UnexpectedEof, NetClass::Reset),
            (K::TimedOut, NetClass::Timeout),
            (K::ConnectionRefused, NetClass::Refused),
            (K::NetworkUnreachable, NetClass::Unreachable),
            (K::HostUnreachable, NetClass::Unreachable),
        ] {
            assert_eq!(
                classify_transport(&io_chain(kind)),
                Some(expected),
                "{kind:?}"
            );
        }
        assert_eq!(
            classify_transport(&chain(&[
                "client error (Connect)",
                "invalid peer certificate: UnknownIssuer"
            ])),
            Some(NetClass::Tls)
        );
        assert_eq!(
            classify_transport(&chain(&[
                "client error (Connect)",
                "received fatal alert: HandshakeFailure"
            ])),
            Some(NetClass::Tls)
        );
        assert_eq!(
            classify_transport(&chain(&[
                "client error (Connect)",
                "dns error: failed to lookup address information"
            ])),
            Some(NetClass::Dns)
        );
    }

    #[test]
    fn errors_that_are_not_transport_failures_stay_unclassified() {
        assert_eq!(classify_transport(&chain(&["builder error"])), None);
        // 出口自己回的「被策略拒绝」不是类别：由 `is_policy_blocked` 先拦。
        let blocked = chain(&["error connecting to socks proxy", POLICY_BLOCKED_TEXT]);
        assert!(is_policy_blocked(&blocked));
        assert_eq!(classify_transport(&blocked), None);
    }

    #[test]
    fn engine_failure_text_is_classified_by_socks_wording_then_by_tag() {
        let refused = "probes failed: plain GET=network-error: error sending request for url (http://x/a) → client error (Connect) → error connecting to socks proxy → SOCKS error: connection refused [net:connect]";
        assert_eq!(classify_text(refused), Some(NetClass::Refused));
        assert_eq!(
            classify_text("x → SOCKS error: host unreachable [net:connect]"),
            Some(NetClass::Unreachable)
        );
        assert_eq!(classify_text("boom [net:tls]"), Some(NetClass::Tls));
        assert_eq!(classify_text("boom [net:dns]"), Some(NetClass::Dns));
        assert_eq!(
            classify_text("boom [net:connect-timeout]"),
            Some(NetClass::Timeout)
        );
        assert_eq!(classify_text("boom [net:reset]"), Some(NetClass::Reset));
        // 传输中途的断流 / 停滞不是「连不上」。
        assert_eq!(classify_text("boom [net:interrupted]"), None);
        assert_eq!(classify_text("download stalled: 30s [net:stalled]"), None);
        assert_eq!(classify_text("probes failed: plain GET=404"), None);
    }

    #[test]
    fn net_class_wire_names_match_the_node_api() {
        let all = [
            (NetClass::Dns, "dns"),
            (NetClass::Refused, "refused"),
            (NetClass::Timeout, "timeout"),
            (NetClass::Reset, "reset"),
            (NetClass::Tls, "tls"),
            (NetClass::Unreachable, "unreachable"),
            (NetClass::Connect, "connect"),
        ];
        for (class, name) in all {
            assert_eq!(class.as_str(), name);
        }
    }

    #[test]
    fn manifest_urls_are_recognized_by_path_suffix_only() {
        for url in [
            "https://e.test/live/index.m3u8",
            "https://e.test/live/INDEX.M3U8?token=a#frag",
            "https://e.test/pl/list.m3u",
            "http://e.test/dash/manifest.mpd?sig=1",
            "  https://e.test/a/b.Mpd  ",
        ] {
            assert!(is_segmented_url(url), "{url}");
        }
        for url in [
            "https://e.test/video.mp4",
            "https://e.test/video.mp4?name=x.m3u8",
            "https://e.test/a.m3u8.mp4",
            "https://e.test/m3u8",
            "https://e.test/a.m3u8/segment-1.ts",
            "not a url",
        ] {
            assert!(!is_segmented_url(url), "{url}");
        }
    }

    #[test]
    fn manifest_content_types_are_recognized_ignoring_case_and_parameters() {
        for value in [
            "application/vnd.apple.mpegurl",
            "Application/X-MPEGURL; charset=utf-8",
            "audio/mpegurl",
            "audio/x-mpegurl",
            " application/dash+xml ",
        ] {
            assert!(is_segmented_content_type(value), "{value}");
        }
        for value in [
            "application/octet-stream",
            "video/mp4",
            "audio/mpeg",
            "application/xml",
            "",
        ] {
            assert!(!is_segmented_content_type(value), "{value}");
        }
    }

    #[test]
    fn a_response_is_a_manifest_by_content_type_or_by_its_final_url() {
        let plain = reqwest::Url::parse("https://e.test/v").unwrap();
        let manifest = reqwest::Url::parse("https://e.test/v/index.m3u8?a=1").unwrap();
        let by_type = headers(&[("content-type", "application/vnd.apple.mpegurl")]);
        let binary = headers(&[("content-type", "application/octet-stream")]);
        assert!(is_segmented_response(&by_type, &plain));
        assert!(
            is_segmented_response(&binary, &manifest),
            "重定向后的最终地址"
        );
        assert!(is_segmented_response(&HeaderMap::new(), &manifest));
        assert!(!is_segmented_response(&binary, &plain));
        assert!(!is_segmented_response(&HeaderMap::new(), &plain));
    }

    const EMPTY_MD5: &str = "d41d8cd98f00b204e9800998ecf8427e";
    const EMPTY_MD5_B64: &str = "1B2M2Y8AsgTpgAmY7PhCfg==";
    const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    const EMPTY_SHA256_B64: &str = "47DEQpj8HBSa+/TImW+5JCeuQeRkm5NMpJWZG3hSuFU=";
    const EMPTY_SHA1: &str = "da39a3ee5e6b4b0d3255bfef95601890afd80709";
    const EMPTY_SHA1_B64: &str = "2jmj7l5rSw0yVb/vlWAYkK/YBwk=";

    fn digest(alg: DigestAlg, value: &str, weak: bool) -> DigestEntry {
        DigestEntry {
            alg,
            value: value.to_owned(),
            weak,
        }
    }

    #[test]
    fn repr_digest_reads_the_rfc9530_dictionary_and_drops_unsupported_algorithms() {
        let value = format!("sha-512=:AAAA:, sha-256=:{EMPTY_SHA256_B64}:, md5=:{EMPTY_MD5_B64}:");
        assert_eq!(
            digests_of(&headers(&[("repr-digest", &value)]), true),
            vec![
                digest(DigestAlg::Sha256, EMPTY_SHA256, false),
                digest(DigestAlg::Md5, EMPTY_MD5, false),
            ]
        );
    }

    #[test]
    fn content_digest_counts_only_when_the_body_is_the_whole_representation() {
        let value = format!("sha-256=:{EMPTY_SHA256_B64}:");
        let map = headers(&[("content-digest", &value)]);
        assert_eq!(
            digests_of(&map, true),
            vec![digest(DigestAlg::Sha256, EMPTY_SHA256, false)]
        );
        assert!(digests_of(&map, false).is_empty());
    }

    #[test]
    fn rfc3230_digest_accepts_base64_and_hex_in_any_letter_case() {
        let value = format!("SHA-256={EMPTY_SHA256_B64},MD5={EMPTY_MD5_B64}, SHA={EMPTY_SHA1}");
        assert_eq!(
            digests_of(&headers(&[("digest", &value)]), true),
            vec![
                digest(DigestAlg::Sha256, EMPTY_SHA256, false),
                digest(DigestAlg::Md5, EMPTY_MD5, false),
                digest(DigestAlg::Sha1, EMPTY_SHA1, false),
            ]
        );
        let upper = EMPTY_SHA256.to_ascii_uppercase();
        assert_eq!(
            digests_of(&headers(&[("digest", &format!("sha-256={upper}"))]), true),
            vec![digest(DigestAlg::Sha256, EMPTY_SHA256, false)]
        );
        // 没有填充的 base64 也认。
        assert_eq!(
            digests_of(
                &headers(&[(
                    "digest",
                    &format!("sha={}", EMPTY_SHA1_B64.trim_end_matches('='))
                )]),
                true
            ),
            vec![digest(DigestAlg::Sha1, EMPTY_SHA1, false)]
        );
    }

    #[test]
    fn content_md5_and_x_goog_hash_carry_base64_md5() {
        assert_eq!(
            digests_of(&headers(&[("content-md5", EMPTY_MD5_B64)]), true),
            vec![digest(DigestAlg::Md5, EMPTY_MD5, false)]
        );
        let goog = format!("crc32c=AAAAAA==, md5={EMPTY_MD5_B64}");
        assert_eq!(
            digests_of(&headers(&[("x-goog-hash", &goog)]), true),
            vec![digest(DigestAlg::Md5, EMPTY_MD5, false)]
        );
    }

    #[test]
    fn a_strong_md5_looking_etag_is_a_weak_digest_and_a_weak_etag_is_not_one() {
        let quoted = format!("\"{}\"", EMPTY_MD5.to_ascii_uppercase());
        assert_eq!(
            digests_of(&headers(&[("etag", &quoted)]), true),
            vec![digest(DigestAlg::Md5, EMPTY_MD5, true)]
        );
        let weak = format!("W/\"{EMPTY_MD5}\"");
        assert!(digests_of(&headers(&[("etag", &weak)]), true).is_empty());
        // S3 分段上传的 ETag（`<md5>-<份数>`）与任意不透明 ETag 都不是摘要。
        for etag in [format!("\"{EMPTY_MD5}-12\""), "\"abc123\"".to_owned()] {
            assert!(
                digests_of(&headers(&[("etag", &etag)]), true).is_empty(),
                "{etag}"
            );
        }
    }

    #[test]
    fn an_explicit_digest_wins_over_the_etag_guess_with_the_same_value() {
        let quoted = format!("\"{EMPTY_MD5}\"");
        let map = headers(&[("content-md5", EMPTY_MD5_B64), ("etag", &quoted)]);
        assert_eq!(
            digests_of(&map, true),
            vec![digest(DigestAlg::Md5, EMPTY_MD5, false)]
        );
    }

    #[test]
    fn invalid_digest_values_are_dropped() {
        for (name, value) in [
            ("digest", "sha-256=not*base64"),
            ("digest", "sha-256=AAAA"),
            ("digest", "md5"),
            ("digest", "unixsum=30637"),
            ("repr-digest", "sha-256=AAAA"),
            ("repr-digest", "sha-256=:AAAA:"),
            ("content-md5", "!!!"),
            ("content-md5", "AAAA"),
            ("x-goog-hash", "md5=AAAA"),
        ] {
            assert!(
                digests_of(&headers(&[(name, value)]), true).is_empty(),
                "{name}: {value}"
            );
        }
    }

    #[test]
    fn digests_are_capped_at_the_contract_limit() {
        let mut out = Vec::new();
        for index in 0..MAX_DIGESTS + 3 {
            push_digest(&mut out, DigestAlg::Md5, format!("{index:032x}"), false);
        }
        assert_eq!(out.len(), MAX_DIGESTS);
    }

    #[test]
    fn evidence_marks_ranges_only_for_a_ranged_probe_and_is_absent_when_empty() {
        let ranged = Shape::Ranged {
            size: 10,
            covered: 10,
        };
        let plain = Shape::Sequential { size: 10 };
        let bare = HeaderMap::new();
        assert_eq!(
            evidence_of(&bare, ranged),
            Some(Evidence {
                ranges: true,
                digests: Vec::new()
            })
        );
        assert_eq!(evidence_of(&bare, plain), None);
        assert_eq!(evidence_of(&bare, Shape::Unknown), None);
        let with_digest = headers(&[("content-md5", EMPTY_MD5_B64)]);
        assert_eq!(
            evidence_of(&with_digest, plain),
            Some(Evidence {
                ranges: false,
                digests: vec![digest(DigestAlg::Md5, EMPTY_MD5, false)]
            })
        );
        // 探测响应只覆盖了前缀（`covered < size`）时，`Content-Digest` 不是整份表示的摘要。
        let prefix = Shape::Ranged {
            size: 10,
            covered: 4,
        };
        let content_digest = headers(&[("content-digest", &format!("md5=:{EMPTY_MD5_B64}:"))]);
        assert_eq!(
            evidence_of(&content_digest, prefix),
            Some(Evidence {
                ranges: true,
                digests: Vec::new()
            })
        );
    }
}
