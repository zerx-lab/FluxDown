//! Proof for reusing HTTP bytes after replacing a download address.

use reqwest::{StatusCode, Url, header};
use sha2::{Digest as _, Sha256};

use crate::downloader::{detect_content_encoding, unsupported_content_encoding};

pub(crate) const UNVERIFIED_SOURCE_ERROR: &str = "download address changed; the existing partial file was kept because the new source could not be verified";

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
