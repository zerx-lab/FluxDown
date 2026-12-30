use url::Url;

use super::{DavResult, INVALID, MAX_DEPTH, MAX_URL};

// Validate the wire form before URL parsing can erase dot segments, backslashes,
// whitespace or an empty userinfo. A second decoding pass must not change a path.
pub(super) fn component(raw: &str) -> DavResult<String> {
    supported(decode(raw)?).ok_or(INVALID)
}

fn decode(raw: &str) -> DavResult<Vec<u8>> {
    let mut bytes = Vec::with_capacity(raw.len());
    let mut input = raw.bytes();
    while let Some(byte) = input.next() {
        if byte == b'%' {
            let mut digit = || (input.next()? as char).to_digit(16);
            let hi = digit().ok_or(INVALID)?;
            let lo = digit().ok_or(INVALID)?;
            bytes.push((hi * 16 + lo) as u8);
        } else {
            bytes.push(byte);
        }
    }
    Ok(bytes)
}

fn supported(bytes: Vec<u8>) -> Option<String> {
    let name = String::from_utf8(bytes).ok()?;
    if matches!(name.as_str(), "" | "." | "..")
        || name.contains(['/', '\\', ':'])
        || name.chars().any(char::is_control)
        || name
            .as_bytes()
            .windows(3)
            .any(|b| b[0] == b'%' && b[1].is_ascii_hexdigit() && b[2].is_ascii_hexdigit())
    {
        return None;
    }
    Some(name)
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Child {
    /// 被列出的目录自身。
    Itself,
    Named(String),
    /// 服务器上的合法名字，但无法安全写进任务地址：调用方跳过它。
    Unsupported,
}

/// 会指向其他目录的名字使整份列表不可信，其余不支持的名字只跳过自己。
fn listed(raw: &str) -> DavResult<Child> {
    let bytes = decode(raw)?;
    if matches!(bytes.as_slice(), b"" | b"." | b"..") || bytes.contains(&b'/') {
        return Err(INVALID);
    }
    Ok(supported(bytes).map_or(Child::Unsupported, Child::Named))
}

fn raw_path(raw: &str) -> DavResult<&str> {
    if raw.len() > MAX_URL
        || raw.trim() != raw
        || raw.contains(['?', '#', '\\'])
        || raw.chars().any(char::is_control)
    {
        return Err(INVALID);
    }
    if raw.starts_with('/') {
        return Ok(raw);
    }
    let (_, rest) = raw.split_once("://").ok_or(INVALID)?;
    let end = rest.find('/').ok_or(INVALID)?;
    let (authority, path) = rest.split_at_checked(end).ok_or(INVALID)?;
    if authority.is_empty() || authority.contains(['@', '%']) {
        return Err(INVALID);
    }
    Ok(path)
}

fn segments(path: &str) -> impl Iterator<Item = &str> {
    path.strip_prefix('/').unwrap_or(path).split_terminator('/')
}

pub(super) fn http(raw: &str) -> DavResult<Url> {
    let rest = raw.strip_prefix("dav").ok_or(INVALID)?;
    if !rest.starts_with("://") && !rest.starts_with("s://") {
        return Err(INVALID);
    }
    for part in segments(raw_path(raw)?) {
        component(part)?;
    }
    let url = Url::parse(&format!("http{rest}")).map_err(|_| INVALID)?;
    if url.port() == Some(0) {
        return Err(INVALID);
    }
    Ok(url)
}

pub(super) fn file(root: &str, target: &str) -> DavResult<Url> {
    let relative = target.strip_prefix(root).ok_or(INVALID)?;
    if !root.ends_with('/')
        || relative.is_empty()
        || target.ends_with('/')
        || relative.split('/').count() > MAX_DEPTH + 1
    {
        return Err(INVALID);
    }
    http(target)
}

/// RFC 4918 href is an absolute URI or absolute path. Return only a validated
/// basename; never follow or persist a URL supplied by the server.
pub(super) fn child(parent: &Url, href: &str, directory: bool) -> DavResult<Child> {
    let path = raw_path(href)?;
    if !href.starts_with('/') && Url::parse(href).map_err(|_| INVALID)?.origin() != parent.origin()
    {
        return Err(INVALID);
    }
    if path.ends_with('/') && !directory {
        return Err(INVALID);
    }
    let mut parts = segments(path);
    for expected in segments(parent.path()) {
        let actual = parts.next().ok_or(INVALID)?;
        if expected != actual && component(expected)? != component(actual)? {
            return Err(INVALID);
        }
    }
    let name = parts.next().map_or(Ok(Child::Itself), listed)?;
    if parts.next().is_some() {
        return Err(INVALID);
    }
    Ok(name)
}

pub(super) fn append(parent: &Url, name: &str, directory: bool) -> DavResult<Url> {
    let mut url = parent.clone();
    {
        let mut path = url.path_segments_mut().map_err(|_| INVALID)?;
        path.pop_if_empty().push(name);
        if directory {
            path.push("");
        }
    }
    if url.as_str().len() > MAX_URL {
        return Err(INVALID);
    }
    Ok(url)
}
