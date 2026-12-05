//! HTTP 来源的请求层：客户端、探测结论、`Content-Range` 解析、分片响应校验（都是纯函数，便于单测）。
//!
//! 与引擎无关：HTTP 来源由 [`crate::relay`] 自己取。出口与引擎同一个本机 `socks5h://`，所以连接期 SSRF 判定
//! （逐跳、逐次重定向）完全不变。每个请求都用租约里的原始 URL：重定向目标可能是会过期的签名地址，不能缓存。
//!
//! 来源 client 不自动跟随重定向（`Policy::none()`）：租约可能带 Cookie / Authorization 等请求上下文，每一跳带什么
//! 要按作用域重新判定，所以请求一律经 [`crate::source_request::RequestContext`] 发出，由它逐跳跟随（上限
//! [`MAX_REDIRECTS`]）。

use std::time::Duration;

use reqwest::StatusCode;
use reqwest::header::{
    ACCEPT_ENCODING, CONTENT_RANGE, ETAG, HeaderMap, HeaderValue, LAST_MODIFIED, RETRY_AFTER,
};

use crate::wire::MAX_VALIDATOR_CHARS;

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
}
