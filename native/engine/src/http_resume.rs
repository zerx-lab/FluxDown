//! Proof for reusing HTTP bytes after replacing a download address.

use base64::Engine as _;
use reqwest::{StatusCode, Url, header};
use sha2::{Digest as _, Sha256};

/// Read the one strong entity-tag permitted on a representation.
pub(crate) fn strong_etag(headers: &header::HeaderMap) -> Option<&[u8]> {
    let mut etags = headers.get_all(header::ETAG).iter();
    let etag = etags.next()?.as_bytes();
    let opaque = etag.strip_prefix(b"\"")?.strip_suffix(b"\"")?;
    (etags.next().is_none()
        && opaque
            .iter()
            .all(|&b| b == 0x21 || (0x23..=0x7e).contains(&b) || b >= 0x80))
    .then_some(etag)
}

/// A strong ETag is scoped to a resource, not globally unique. Query
/// parameters are opaque; even names commonly used to sign URLs can select
/// the resource on an arbitrary origin.
pub(crate) fn response_identity(url: &Url, headers: &header::HeaderMap) -> Option<String> {
    let etag = strong_etag(headers)?;
    if detect_content_encoding(headers).is_some()
        || unsupported_content_encoding(headers).is_some()
        || !matches!(url.scheme(), "http" | "https")
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return None;
    }
    let mut hasher = Sha256::new();
    // Do not accept persisted identities computed with older query rules.
    hasher.update(b"full-query-v2\0");
    hasher.update(url.origin().ascii_serialization());
    hasher.update(b"\0");
    hasher.update(url.path());
    if let Some(query) = url.query() {
        hasher.update(b"?");
        hasher.update(query);
    }
    hasher.update(b"\0");
    hasher.update(etag);
    Some(hex::encode(hasher.finalize()))
}

pub(crate) fn confirms_range(
    expected_identity: &str,
    url: &Url,
    status: StatusCode,
    headers: &header::HeaderMap,
    start: i64,
    upper_bound: i64,
    total: i64,
) -> bool {
    fn range(headers: &header::HeaderMap) -> Option<(i64, i64, i64)> {
        let mut ranges = headers.get_all(header::CONTENT_RANGE).iter();
        let raw = ranges.next()?.to_str().ok()?;
        if ranges.next().is_some() {
            return None;
        }
        let (unit, remainder) = raw.split_once(' ')?;
        if !unit.eq_ignore_ascii_case("bytes") {
            return None;
        }
        let (interval, total) = remainder.split_once('/')?;
        let (start, end) = interval.split_once('-')?;
        Some((start.parse().ok()?, end.parse().ok()?, total.parse().ok()?))
    }
    status == StatusCode::PARTIAL_CONTENT
        && range(headers).is_some_and(|(a, b, size)| {
            a == start && b >= a && b == upper_bound && b < size && size == total && {
                let mut lengths = headers.get_all(header::CONTENT_LENGTH).iter();
                let matches = lengths.next().is_none_or(|value| {
                    value.to_str().ok().and_then(|raw| raw.parse::<i64>().ok()) == Some(b - a + 1)
                });
                matches && lengths.next().is_none()
            }
        })
        && response_identity(url, headers).as_deref() == Some(expected_identity)
}

/// RFC 9530: Repr-Digest hashes the full representation; Content-Digest only
/// hashes this message, so use it exclusively for a whole, identity GET.
pub(crate) fn response_sha256(
    status: StatusCode,
    headers: &header::HeaderMap,
    head: bool,
) -> Option<String> {
    if (status != StatusCode::OK && (head || status != StatusCode::PARTIAL_CONTENT))
        || headers
            .get_all(header::CONTENT_ENCODING)
            .iter()
            .any(|value| {
                !value
                    .to_str()
                    .is_ok_and(|value| value.trim().eq_ignore_ascii_case("identity"))
            })
    {
        return None;
    }
    let repr = digest_header(headers, "repr-digest")?;
    let content =
        if !head && status == StatusCode::OK && !headers.contains_key(header::CONTENT_RANGE) {
            digest_header(headers, "content-digest")?
        } else {
            None
        };
    match (repr, content) {
        (Some(a), Some(b)) if a != b => None,
        (Some(digest), _) | (_, Some(digest)) => Some(hex::encode(digest)),
        (None, None) => None,
    }
}

// Outer None means malformed or ambiguous, not merely absent.
pub(crate) fn digest_header(
    headers: &header::HeaderMap,
    name: &'static str,
) -> Option<Option<[u8; 32]>> {
    let mut result = None;
    for value in headers.get_all(name).iter() {
        for member in value.to_str().ok()?.split(',') {
            let (key, value) = member.trim().split_once('=')?;
            if key != "sha-256" {
                continue;
            }
            if result.is_some() {
                return None;
            }
            let encoded = value
                .split(';')
                .next()?
                .strip_prefix(':')?
                .strip_suffix(':')?;
            let mut bytes = [0; 33];
            let count = base64::engine::general_purpose::STANDARD
                .decode_slice(encoded, &mut bytes)
                .ok()?;
            result = Some(bytes.get(..count)?.try_into().ok()?);
        }
    }
    Some(result)
}

/// Content-Encoding types that the server may apply to response bodies.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentEncoding {
    Gzip,
    Brotli,
    Deflate,
    Zstd,
}

/// Detect the `Content-Encoding` from response headers.
///
/// Returns `Some(encoding)` when the server applied compression (gzip, br,
/// deflate, zstd).  Returns `None` when the header is absent, empty, or
/// `identity` (i.e. the body is uncompressed).
///
/// Unknown encodings are mapped to `None` — callers that need strict
/// validation should check the raw header separately.
pub fn detect_content_encoding(headers: &reqwest::header::HeaderMap) -> Option<ContentEncoding> {
    content_encoding_tokens(headers).find_map(|token| content_encoding(token).ok().flatten())
}

/// 检测响应是否带有【存在但本引擎无法解码】的 Content-Encoding（如 `compress`）。
///
/// `detect_content_encoding` 把未知编码映射为 `None`，调用方据此当作 identity 原样
/// 写盘——但若服务器实际做了我们不认识的压缩，原始压缩字节落盘即文件损坏
/// （BUG-HTTP-UNKNOWN-ENCODING-RAW）。本函数在存在非 identity、且不属于受支持集合
/// 的编码时返回该编码名，调用方应据此报错而非静默写出损坏内容。
pub fn unsupported_content_encoding(headers: &reqwest::header::HeaderMap) -> Option<String> {
    let mut seen_layer = false;
    let unsupported = content_encoding_tokens(headers).any(|token| match content_encoding(token) {
        Ok(None) => false,
        Ok(Some(_)) => std::mem::replace(&mut seen_layer, true),
        Err(()) => true,
    });
    unsupported.then(|| {
        content_encoding_tokens(headers)
            .filter(|token| !matches!(content_encoding(token), Ok(None)))
            .map(str::to_ascii_lowercase)
            .collect::<Vec<_>>()
            .join(", ")
    })
}

pub(crate) fn content_encoding_tokens(
    headers: &reqwest::header::HeaderMap,
) -> impl Iterator<Item = &str> {
    headers
        .get_all(reqwest::header::CONTENT_ENCODING)
        .into_iter()
        .flat_map(|value| {
            value
                .to_str()
                .unwrap_or("[invalid header value]")
                .split(',')
        })
        .map(str::trim)
}

pub(crate) fn content_encoding(token: &str) -> Result<Option<ContentEncoding>, ()> {
    use ContentEncoding::{Brotli, Deflate, Gzip, Zstd};
    // Some endpoints put a charset or transfer-framing token here even though
    // the HTTP body is already plain bytes.
    if ["identity", "none", "", "utf-8", "utf8", "aws-chunked"]
        .into_iter()
        .any(|noop| token.eq_ignore_ascii_case(noop))
    {
        return Ok(None);
    }
    [
        ("gzip", Gzip),
        ("x-gzip", Gzip),
        ("br", Brotli),
        ("brotli", Brotli),
        ("deflate", Deflate),
        ("zstd", Zstd),
    ]
    .into_iter()
    .find_map(|(name, encoding)| token.eq_ignore_ascii_case(name).then_some(Some(encoding)))
    .ok_or(())
}

/// 大小写不敏感地剥离 `Content-Range` 值的 `bytes ` 单位前缀。
///
/// RFC 9110 §14.1 规定 range-unit 比较【不区分大小写】——个别服务器/代理会发
/// `Bytes 0-1/100`。
pub(crate) fn strip_bytes_unit_prefix(raw: &str) -> Option<&str> {
    let (unit, rest) = raw.trim().split_at_checked(6)?;
    unit.eq_ignore_ascii_case("bytes ").then_some(rest)
}

/// 从 `Content-Range` 响应头解析【起始字节】。
///
/// `Content-Range` 形如 `bytes <start>-<end>/<total>`（RFC 9110 §14.4）。多段下载
/// 据此校验"服务器返回的区间起点是否等于我们请求的 Range 起点"——劣质 CDN 在链接
/// 失效时会对 `Range: bytes=X-Y` 回 206 却发【从 0 的全量流】，其 `Content-Range`
/// 起点为 0（或整体缺失），与请求偏移不符。
///
/// 以下情形一律返回 `None`（交由 [`is_range_response_misaligned`] 按"起点未知"裁决）：
///   - 头缺失或非 ASCII；
///   - 值不以 `bytes ` 前缀开头（大小写不敏感，见 [`strip_bytes_unit_prefix`]）；
///   - unsatisfied-range 形式 `bytes */<total>`（`*` 非法数字）；
///   - `<start>` 解析失败。
pub(crate) fn parse_content_range_start(headers: &reqwest::header::HeaderMap) -> Option<i64> {
    let raw = headers.get("content-range")?.to_str().ok()?;
    // "bytes 100-199/1234" → 去前缀 → "100-199/1234"
    let rest = strip_bytes_unit_prefix(raw)?;
    // 取 '/' 前的区间部分："100-199"（unsatisfied 时为 "*"）
    let range_part = rest.split('/').next()?;
    // 取 '-' 前的起点："100"（unsatisfied 时为 "*"，parse 失败 → None）
    let start_str = range_part.split('-').next()?;
    start_str.trim().parse::<i64>().ok()
}

/// 从 `Content-Range` 响应头解析【文件总大小】（斜杠后的分母）。
///
/// `Content-Range` 形如 `bytes <start>-<end>/<total>`（RFC 9110 §14.4）。多段下载据此
/// 发现服务器【自报的真实总大小】——当它明显大于当前规划的总大小（如浏览器扩展给的
/// hint 偏小、或文件仍在上传中增长）时，规划区间 `[0, planned)` 只覆盖了文件前缀，继续
/// 下去会静默截断。coordinator 据此【就地扩容】（追加尾段）下满整文件。
///
/// 以下情形返回 `None`（总大小未知，调用方【不据此扩容】，避免误判）：
///   - 头缺失或非 ASCII；
///   - 值不以 `bytes ` 前缀开头（大小写不敏感，见 [`strip_bytes_unit_prefix`]）；
///   - `<total>` 为 `*`（unsatisfied/未知）或整体缺失/解析失败。
pub(crate) fn parse_content_range_total(headers: &reqwest::header::HeaderMap) -> Option<i64> {
    let raw = headers.get("content-range")?.to_str().ok()?;
    // "bytes 100-199/1234" → 去前缀 → "100-199/1234" → 取 '/' 后 → "1234"
    let rest = strip_bytes_unit_prefix(raw)?;
    let total_str = rest.split('/').nth(1)?;
    total_str.trim().parse::<i64>().ok()
}

#[cfg(test)]
mod tests {
    use super::{confirms_range, response_identity};
    use reqwest::{
        StatusCode, Url,
        header::{self, HeaderMap, HeaderValue},
    };

    #[test]
    fn replacement_rejects_encoding_in_any_header_field() {
        let url = Url::parse("https://cdn.test/archive").unwrap();
        let mut headers = HeaderMap::new();
        headers.insert(header::ETAG, HeaderValue::from_static("\"edition-a\""));
        headers.insert(
            header::CONTENT_RANGE,
            HeaderValue::from_static("bytes 4-7/8"),
        );
        headers.insert(
            header::CONTENT_ENCODING,
            HeaderValue::from_static("identity"),
        );
        let identity = response_identity(&url, &headers).expect("plain response proof");

        for value in [
            HeaderValue::from_static("gzip"),
            HeaderValue::from_static("compress"),
            HeaderValue::from_bytes(&[0x80]).unwrap(),
        ] {
            let mut encoded = headers.clone();
            encoded.append(header::CONTENT_ENCODING, value);
            assert!(!confirms_range(
                &identity,
                &url,
                StatusCode::PARTIAL_CONTENT,
                &encoded,
                4,
                7,
                8,
            ));
            assert!(response_identity(&url, &encoded).is_none());
        }
    }

    #[test]
    fn replacement_accepts_opaque_etag_bytes() {
        let url = Url::parse("https://cdn.test/archive").unwrap();
        let mut headers = HeaderMap::new();
        let tag = |b| HeaderValue::from_bytes(&[b'"', b, b'"']).unwrap();
        headers.insert(header::ETAG, tag(0xff));
        headers.insert(
            header::CONTENT_RANGE,
            HeaderValue::from_static("bytes 4-7/8"),
        );
        let identity = response_identity(&url, &headers).expect("opaque response proof");
        let confirms = |headers: &HeaderMap| {
            confirms_range(
                &identity,
                &url,
                StatusCode::PARTIAL_CONTENT,
                headers,
                4,
                7,
                8,
            )
        };
        assert!(confirms(&headers));
        headers.insert(header::ETAG, tag(0x80));
        assert!(!confirms(&headers));
    }

    #[test]
    fn replacement_needs_matching_resource_version_and_exact_range() {
        let known = Url::parse("https://cdn.test/iso?file=1&X-Amz-Signature=old").expect("old URL");
        let headers = |tag| {
            let mut headers = HeaderMap::new();
            headers.insert(header::ETAG, HeaderValue::from_static(tag));
            headers.insert(
                header::CONTENT_RANGE,
                HeaderValue::from_static("bytes 100-199/200"),
            );
            headers.insert(header::CONTENT_LENGTH, HeaderValue::from_static("100"));
            headers
        };
        let base = headers("\"edition-a\"");
        let identity = response_identity(&known, &base).expect("stored proof");
        let fresh = known;
        let check = |url: &Url, tag, status, start, end, total| {
            confirms_range(&identity, url, status, &headers(tag), start, end, total)
        };
        let partial = StatusCode::PARTIAL_CONTENT;
        assert!(check(&fresh, "\"edition-a\"", partial, 100, 199, 200));
        assert!(!check(&fresh, "\"edition-b\"", partial, 100, 199, 200));
        assert!(!check(&fresh, "W/\"edition-a\"", partial, 100, 199, 200));
        assert!(!check(
            &fresh,
            "\"edition-a\"",
            StatusCode::OK,
            100,
            199,
            200
        ));
        assert!(!check(&fresh, "\"edition-a\"", partial, 101, 199, 200));
        assert!(!check(&fresh, "\"edition-a\"", partial, 100, 198, 200));
        assert!(!check(&fresh, "\"edition-a\"", partial, 100, 199, 201));
        let mut ambiguous = headers("\"edition-a\"");
        ambiguous.append(
            header::CONTENT_RANGE,
            HeaderValue::from_static("bytes 99-198/200"),
        );
        assert!(!confirms_range(
            &identity, &fresh, partial, &ambiguous, 100, 199, 200
        ));
        let mut chunked = headers("\"edition-a\"");
        chunked.remove(header::CONTENT_LENGTH);
        assert!(confirms_range(
            &identity, &fresh, partial, &chunked, 100, 199, 200
        ));
        for changed in [
            "https://cdn.test/iso?file=1&X-Amz-Signature=new",
            "https://cdn.test/iso?file=1&X-Goog-Signature=old",
            "https://cdn.test/iso?file=2",
            "https://cdn.test/other?file=1",
            "https://other.test/iso?file=1",
        ] {
            let url = Url::parse(changed).expect("other URL");
            assert!(!check(&url, "\"edition-a\"", partial, 100, 199, 200));
        }
    }
}
