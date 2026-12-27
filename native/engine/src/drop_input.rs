//! Pure preflight for shared-folder submissions. Errors never include submitted text.

use crate::file_hash::sha256_hex;
use sha2::{Digest, Sha256};
use url::Url;

#[cfg(feature = "bt")]
mod bencode;
#[cfg(test)]
mod tests;

pub struct DropLine {
    pub line: u32,
    pub item: Result<DropItem, &'static str>,
}

pub struct DropItem {
    pub url: String,
    pub torrent: Vec<u8>,
    pub key: String,
    /// Check both keys for duplicates. Only metainfo bytes verify a magnet's claimed alias.
    pub secondary_key: Option<String>,
    pub bt: bool,
}

impl DropItem {
    /// 去重要查的全部键。
    pub fn keys(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.key.as_str()).chain(self.secondary_key.as_deref())
    }
}

pub fn parse(bytes: Vec<u8>, torrent: bool) -> Result<Vec<DropLine>, &'static str> {
    if torrent {
        if bytes.len() > 4 * 1024 * 1024 {
            return Err("limit");
        }
        #[cfg(not(feature = "bt"))]
        return Err("bt_disabled");
        #[cfg(feature = "bt")]
        {
            bencode::check(&bytes)?;
            let metadata = crate::bt_downloader::rule_metadata::inspect(&bytes, None)
                .map_err(|_| "invalid")?;
            let (key, secondary_key) = bt_keys(metadata.v1, metadata.v2)?;
            return Ok(vec![DropLine {
                line: 0,
                item: Ok(DropItem {
                    key,
                    secondary_key,
                    url: String::new(),
                    torrent: bytes,
                    bt: true,
                }),
            }]);
        }
    }
    if bytes.len() > 256 * 1024 {
        return Err("limit");
    }
    let text = std::str::from_utf8(&bytes).map_err(|_| "invalid")?;
    let mut lines = Vec::new();
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    for (index, line) in text.lines().enumerate() {
        if line.is_empty() {
            continue;
        }
        if lines.len() == 256 {
            return Err("limit");
        }
        lines.push(DropLine {
            line: u32::try_from(index + 1).map_err(|_| "limit")?,
            item: if line.len() > 8192 {
                Err("limit")
            } else {
                parse_line(line)
            },
        });
    }
    if lines.is_empty() {
        return Err("invalid");
    }
    Ok(lines)
}

fn parse_line(line: &str) -> Result<DropItem, &'static str> {
    let bt = line
        .get(..8)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case("magnet:?"));
    let (key, secondary_key) = if bt {
        #[cfg(not(feature = "bt"))]
        return Err("bt_disabled");
        #[cfg(feature = "bt")]
        magnet_keys(line)?
    } else {
        check_url(line, false)?;
        (sha256_hex(line.as_bytes()), None)
    };
    Ok(DropItem {
        url: line.to_owned(),
        torrent: Vec::new(),
        key,
        secondary_key,
        bt,
    })
}

// URL parsers can silently drop whitespace, rewrite backslashes, and remove empty userinfo.
fn check_spelling(raw: &str) -> Result<(), &'static str> {
    if raw
        .chars()
        .any(|c| c.is_control() || c.is_whitespace() || c == '\\')
    {
        return Err("invalid");
    }
    for escape in raw.split('%').skip(1) {
        let pair = escape.get(..2).ok_or("invalid")?;
        if !pair.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("invalid");
        }
        let byte = u8::from_str_radix(pair, 16).map_err(|_| "invalid")?;
        if byte.is_ascii_control() || byte == b'\\' {
            return Err("invalid");
        }
    }
    Ok(())
}

fn check_url(raw: &str, tracker: bool) -> Result<(), &'static str> {
    check_spelling(raw)?;
    let (scheme, rest) = raw.split_once("://").ok_or("invalid")?;
    if !(scheme.eq_ignore_ascii_case("http")
        || scheme.eq_ignore_ascii_case("https")
        || tracker && scheme.eq_ignore_ascii_case("udp"))
    {
        return Err("invalid");
    }
    let authority = rest.split(['/', '?', '#']).next().ok_or("invalid")?;
    if authority.is_empty() {
        return Err("invalid");
    }
    if authority.contains('@') {
        return Err("credentials");
    }
    let url = Url::parse(raw).map_err(|_| "invalid")?;
    if !url.has_host() {
        return Err("invalid");
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("credentials");
    }
    if let Some(query) = url.query() {
        for part in query.split(';') {
            for (name, _) in url::form_urlencoded::parse(part.as_bytes()) {
                let key: String = name
                    .bytes()
                    .filter(u8::is_ascii_alphanumeric)
                    .map(|b| char::from(b.to_ascii_lowercase()))
                    .collect();
                if matches!(
                    key.as_str(),
                    "sig" | "sign" | "pwd" | "pass" | "bearer" | "jwt"
                ) || [
                    "auth",
                    "token",
                    "password",
                    "passwd",
                    "key",
                    "signature",
                    "cookie",
                    "secret",
                    "credential",
                    "session",
                ]
                .iter()
                .any(|word| key.contains(word))
                {
                    return Err("credentials");
                }
            }
        }
    }
    Ok(())
}

#[cfg(feature = "bt")]
fn bt_keys(
    v1: Option<String>,
    v2: Option<String>,
) -> Result<(String, Option<String>), &'static str> {
    let v2 = v2.map(|hash| hash_key(b"v2:", &hash));
    match (v1, v2) {
        (Some(hash), secondary) => Ok((hash_key(b"v1:", &hash), secondary)),
        (None, Some(key)) => Ok((key, None)),
        (None, None) => Err("invalid"),
    }
}

#[cfg(feature = "bt")]
fn hash_key(domain: &[u8; 3], hash: &str) -> String {
    hex::encode(
        Sha256::new()
            .chain_update(domain)
            .chain_update(hash)
            .finalize(),
    )
}

#[cfg(feature = "bt")]
fn magnet_keys(raw: &str) -> Result<(String, Option<String>), &'static str> {
    check_spelling(raw)?;
    if raw.contains('#') {
        return Err("invalid");
    }
    let mut v1 = false;
    let mut v2 = false;
    let mut name = false;
    // Validate the complete allowlist before normalization (which drops unsupported xt)
    // or librqbit (which could otherwise expand arbitrary selection ranges).
    for field in raw.get(8..).ok_or("invalid")?.split('&') {
        let (key, value) = field.split_once('=').ok_or("invalid")?;
        if value.is_empty() {
            return Err("invalid");
        }
        let (_, decoded) = url::form_urlencoded::parse(field.as_bytes())
            .next()
            .ok_or("invalid")?;
        if decoded.contains('\u{fffd}') || decoded.chars().any(char::is_control) {
            return Err("invalid");
        }
        if key.eq_ignore_ascii_case("xt") {
            let lower = decoded.to_ascii_lowercase();
            if let Some(hash) = lower.strip_prefix("urn:btih:") {
                let hex = hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit());
                let base32 = hash.len() == 32
                    && hash
                        .bytes()
                        .all(|b| b.is_ascii_lowercase() || matches!(b, b'2'..=b'7'));
                if v1 || !(hex || base32) {
                    return Err("invalid");
                }
                v1 = true;
            } else if let Some(hash) = lower.strip_prefix("urn:btmh:1220") {
                if v2 || hash.len() != 64 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err("invalid");
                }
                v2 = true;
            } else {
                return Err("invalid");
            }
        } else if key == "tr" {
            check_url(&decoded, true)?;
        } else if key == "dn" && !name {
            name = true;
        } else {
            return Err("invalid");
        }
    }
    let magnet = librqbit::Magnet::parse(&crate::bt_downloader::normalize_magnet(raw))
        .map_err(|_| "invalid")?;
    let first = magnet.as_id20();
    let second = magnet.as_id32();
    if first.is_some() != v1 || second.is_some() != v2 {
        return Err("invalid");
    }
    bt_keys(
        first.map(|id| id.as_string()),
        second.map(|id| id.as_string()),
    )
}
