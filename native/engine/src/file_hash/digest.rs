//! RFC 9530 file identities for downloads and optional subscription HEAD probes.

use std::time::Duration;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use reqwest::{StatusCode, header};
use url::Url;

use crate::proxy_config::{ProxyConfig, ProxyMode};
use crate::proxy_rules::RuleEgress;

/// `None` means the caller could not determine the subscription's exit, not direct.
pub(crate) async fn probe(
    url: &str,
    proxy: Option<ProxyConfig>,
    user_agent: String,
) -> Option<String> {
    let proxy = proxy?;
    let url = direct_url(url)?;
    // System proxy discovery and initial TLS root loading can block. Do not use the
    // download client's shared cookie jar or its per-hop credential reconstruction.
    let request = tokio::task::spawn_blocking(move || {
        let exit = probe_exit(proxy, &url)?;
        let client = crate::egress::client_builder(&exit, &user_agent)
            .ok()?
            .cookie_store(false)
            .redirect(reqwest::redirect::Policy::none())
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .build()
            .ok()?;
        Some(client.head(url).timeout(Duration::from_secs(5)))
    });
    let request = match request.await {
        Ok(request) => request?,
        Err(error) if error.is_cancelled() => return None,
        Err(error) => std::panic::resume_unwind(error.into_panic()),
    };
    let response = request.send().await.ok()?;
    representation(response.status(), response.headers())
}

fn direct_url(raw: &str) -> Option<Url> {
    // Reject userinfo before URL normalization (even an empty `@`) and skip
    // opaque query credentials instead of trying to enumerate signature keys.
    let (scheme, rest) = raw.split_once("://")?;
    let authority = rest.split('/').next()?;
    if !scheme.eq_ignore_ascii_case("https")
        || authority.is_empty()
        || authority.contains('@')
        || raw.contains(['\\', '?', '#'])
        || raw.bytes().any(|byte| byte <= b' ' || byte == 0x7f)
    {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    let name = crate::naming::extract_from_url(url.as_str())?;
    if let Some((_, extension)) = name.rsplit_once('.')
        && ["torrent", "m3u", "m3u8", "mpd", "meta4", "metalink"]
            .iter()
            .any(|ext| extension.eq_ignore_ascii_case(ext))
    {
        return None;
    }
    Some(url)
}

// Unlike an ordinary download, this optional request can be skipped if choosing
// an exit would require Auto racing or a fallback after proxy detection failed.
fn probe_exit(global: ProxyConfig, url: &Url) -> Option<ProxyConfig> {
    let rule = global
        .rules
        .as_ref()
        .and_then(|rules| rules.first_match_url(url))
        .map(|rule| rule.egress());
    let exit = match rule {
        Some(RuleEgress::Manual(None)) => return None,
        Some(RuleEgress::System) => return None,
        Some(egress) => egress.resolve(),
        None if global.mode == ProxyMode::System => return None,
        None => global,
    };
    match exit.mode {
        ProxyMode::None => Some(exit),
        ProxyMode::Manual if !exit.host.trim().is_empty() && exit.port != 0 => Some(exit),
        _ => None,
    }
}

/// Reject duplicates rather than trusting the first header chosen by `get`.
fn field<'a>(headers: &'a header::HeaderMap, name: &str, absent: &'a str) -> Option<&'a str> {
    let mut values = headers.get_all(name).iter();
    let Some(value) = values.next() else {
        return Some(absent);
    };
    if values.next().is_some() {
        return None;
    }
    Some(value.to_str().ok()?.trim_matches([' ', '\t']))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Request {
    Get,
    Head,
    SubscriptionHead,
}

#[derive(PartialEq, Eq)]
enum Digest {
    Sha256([u8; 32]),
    Sha512([u8; 64]),
}

pub(crate) fn response_sha256(
    status: StatusCode,
    headers: &header::HeaderMap,
    head: bool,
) -> Option<String> {
    let request = if head { Request::Head } else { Request::Get };
    match response_digest(status, headers, request)? {
        Digest::Sha256(bytes) => Some(hex::encode(bytes)),
        Digest::Sha512(_) => None,
    }
}

fn representation(status: StatusCode, headers: &header::HeaderMap) -> Option<String> {
    let digest = response_digest(status, headers, Request::SubscriptionHead)?;
    let (prefix, bytes): (_, &[u8]) = match &digest {
        Digest::Sha256(bytes) => ("sha256=", bytes),
        Digest::Sha512(bytes) => ("sha512=", bytes),
    };
    let mut result = vec![0; prefix.len() + bytes.len() * 2];
    let (label, digest) = result.split_at_mut(prefix.len());
    label.copy_from_slice(prefix.as_bytes());
    hex::encode_to_slice(bytes, digest).ok()?;
    String::from_utf8(result).ok()
}

fn response_digest(
    status: StatusCode,
    headers: &header::HeaderMap,
    request: Request,
) -> Option<Digest> {
    if status != StatusCode::OK
        && !(request == Request::Get && status == StatusCode::PARTIAL_CONTENT)
    {
        return None;
    }
    let strict = request == Request::SubscriptionHead;
    if strict {
        subscription_response(headers)?;
    } else if headers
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

    // A HEAD Content-Digest describes an empty message and a 206 one describes
    // only the range. Neither is a digest of the complete file.
    let repr = digest_header(headers, "repr-digest", strict)?;
    let content = if request == Request::Get
        && status == StatusCode::OK
        && !headers.contains_key(header::CONTENT_RANGE)
    {
        digest_header(headers, "content-digest", false)?
    } else {
        None
    };
    match (repr, content) {
        (Some(a), Some(b)) if a != b => None,
        (Some(digest), _) | (_, Some(digest)) => Some(digest),
        (None, None) => None,
    }
}

// Outer None means malformed or ambiguous, not merely absent. The optional
// subscription probe requires one unparameterized strong dictionary member.
fn digest_header(
    headers: &header::HeaderMap,
    name: &'static str,
    strict: bool,
) -> Option<Option<Digest>> {
    let mut result = None;
    for value in headers.get_all(name).iter() {
        for member in value.to_str().ok()?.split(',') {
            let (key, value) = member.trim().split_once('=')?;
            if !strict && key != "sha-256" {
                continue;
            }
            if result.is_some() {
                return None;
            }
            let value = if strict {
                value
            } else {
                value.split(';').next()?
            };
            let encoded = value.strip_prefix(':')?.strip_suffix(':')?;
            let mut bytes = [0; 64];
            let count = STANDARD.decode_slice(encoded, &mut bytes).ok()?;
            result = Some(match (key, count) {
                ("sha-256", 32) => Digest::Sha256(bytes[..32].try_into().ok()?),
                ("sha-512", 64) if strict => Digest::Sha512(bytes),
                _ => return None,
            });
        }
    }
    Some(result)
}

fn subscription_response(headers: &header::HeaderMap) -> Option<()> {
    if headers.contains_key(header::CONTENT_RANGE)
        || headers.contains_key(header::TRANSFER_ENCODING)
        || !field(headers, "content-encoding", "identity")?.eq_ignore_ascii_case("identity")
    {
        return None;
    }
    if headers.contains_key(header::CONTENT_LENGTH) {
        let length = field(headers, "content-length", "")?;
        if !length.bytes().all(|byte| byte.is_ascii_digit()) || length.parse::<u64>().is_err() {
            return None;
        }
    }
    let mime = field(headers, "content-type", "application/octet-stream")?
        .split(';')
        .next()?
        .trim();
    let (kind, subtype) = mime.split_once('/')?;
    if kind.is_empty()
        || subtype.is_empty()
        || subtype.contains('/')
        || mime.contains([',', ' ', '\t'])
        || kind.eq_ignore_ascii_case("multipart")
        || [
            "text/html",
            "application/xhtml+xml",
            "application/x-bittorrent",
            "application/dash+xml",
            "application/metalink+xml",
            "application/metalink4+xml",
            "application/vnd.apple.mpegurl",
            "application/x-mpegurl",
            "audio/mpegurl",
            "audio/x-mpegurl",
        ]
        .iter()
        .any(|blocked| mime.eq_ignore_ascii_case(blocked))
    {
        return None;
    }

    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy_rules::ProxyRuleSet;
    use header::HeaderMap;

    const SHA256: &str = "sha-256=:ungWv48Bz+pBQUDeXa4iI7ADYaOWF3qctBD/YfIAFa0=:";

    #[test]
    fn refuses_credentials_and_non_file_sources_before_networking() {
        for url in [
            "http://example.org/a",
            "https://user:secret@example.org/a",
            "https://@example.org/a",
            "https://example.org/a?token=secret",
            "https://example.org/a#fragment",
            "https://example.org/",
            "https://example.org/list%2Em3U8",
            "https://example.org/stream.mpd",
            "https://example.org/demo.TORRENT",
        ] {
            assert!(direct_url(url).is_none(), "{url}");
        }
        assert!(direct_url("https://example.org/a@b.zip").is_some());
    }

    #[test]
    fn first_matching_rule_wins_and_unknown_route_never_becomes_direct() {
        let url = Url::parse("https://cdn.example.org/file").unwrap();
        let mut global = ProxyConfig {
            mode: ProxyMode::Auto,
            ..ProxyConfig::default()
        };
        assert!(probe_exit(global.clone(), &url).is_none());
        global.mode = ProxyMode::System;
        assert!(probe_exit(global.clone(), &url).is_none());
        global.mode = ProxyMode::Manual;
        assert!(probe_exit(global.clone(), &url).is_none());
        global.rules = Some(std::sync::Arc::new(ProxyRuleSet::compile(
            r#"[
                {"id":"a","match":"domain","pattern":"example.org","action":"custom","proxy":"http://127.0.0.1:8989"},
                {"id":"b","match":"domain","pattern":"cdn.example.org","action":"direct"}
            ]"#,
            &global,
        )));
        let exit = probe_exit(global, &url).unwrap();
        assert_eq!(exit.mode, ProxyMode::Manual);
        assert_eq!(exit.port, 8989);
    }

    #[test]
    fn returns_canonical_whole_representation_digests() {
        let mut headers = HeaderMap::new();
        headers.insert("repr-digest", SHA256.parse().unwrap());
        assert_eq!(
            representation(StatusCode::OK, &headers).as_deref(),
            Some("sha256=ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad")
        );
        headers.insert("content-encoding", "Identity".parse().unwrap());
        headers.insert("content-length", "4294967296".parse().unwrap());
        let digest = format!("sha-512=:{}:", STANDARD.encode([0xab; 64]));
        headers.insert("repr-digest", digest.parse().unwrap());
        assert_eq!(
            representation(StatusCode::OK, &headers),
            Some(format!("sha512={}", "ab".repeat(64)))
        );
    }

    #[test]
    fn rejects_partial_transformed_and_ambiguous_responses() {
        let mut headers = HeaderMap::new();
        headers.insert("content-digest", SHA256.parse().unwrap());
        assert!(representation(StatusCode::OK, &headers).is_none());
        headers.insert("repr-digest", SHA256.parse().unwrap());
        for status in [
            StatusCode::PARTIAL_CONTENT,
            StatusCode::FOUND,
            StatusCode::NO_CONTENT,
        ] {
            assert!(representation(status, &headers).is_none());
        }
        for (name, bad) in [
            ("content-range", "bytes 0-1/2"),
            ("content-length", "3, 4"),
            ("content-encoding", "gzip"),
            ("transfer-encoding", "chunked"),
            ("content-type", "multipart/byteranges; boundary=abc"),
            ("content-type", "application/x-bittorrent"),
            ("repr-digest", SHA256),
        ] {
            let mut invalid = headers.clone();
            invalid.append(name, bad.parse().unwrap());
            assert!(representation(StatusCode::OK, &invalid).is_none(), "{name}");
        }
    }

    #[test]
    fn whole_get_rejects_conflicting_digests_but_ranges_and_head_use_only_repr() {
        let mut headers = HeaderMap::new();
        headers.insert("repr-digest", SHA256.parse().unwrap());
        let other = format!("sha-256=:{}:", STANDARD.encode([0; 32]));
        headers.insert("content-digest", other.parse().unwrap());
        assert_eq!(response_sha256(StatusCode::OK, &headers, false), None);
        let expected = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
        assert_eq!(
            response_sha256(StatusCode::OK, &headers, true).as_deref(),
            Some(expected)
        );
        assert_eq!(
            response_sha256(StatusCode::PARTIAL_CONTENT, &headers, false).as_deref(),
            Some(expected)
        );
        headers.insert(
            "repr-digest",
            format!("sha-512=:{}:, {SHA256};foo", STANDARD.encode([1; 64]))
                .parse()
                .unwrap(),
        );
        assert!(representation(StatusCode::OK, &headers).is_none());
        assert_eq!(
            response_sha256(StatusCode::OK, &headers, true).as_deref(),
            Some(expected)
        );
    }

    #[test]
    fn rejects_malformed_or_multiple_dictionary_members() {
        for bad in [
            "sha-256=:YWJj:".to_owned(),
            SHA256.replace("sha-256", "sha-512"),
            SHA256.replace("sha-256", "md5"),
            SHA256.replace("=:", ":"),
            SHA256.replace("ungW", "!!!!"),
            format!("{SHA256};foo"),
            format!("{SHA256}, {SHA256}"),
        ] {
            let mut headers = HeaderMap::new();
            headers.insert("repr-digest", bad.parse().unwrap());
            assert!(representation(StatusCode::OK, &headers).is_none(), "{bad}");
        }
    }
}
