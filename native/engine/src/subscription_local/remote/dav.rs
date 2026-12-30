//! Read-only WebDAV. Credentials are applied only to requests derived from the
//! authorized root. A listing and all its descendants share a client and budget.
use std::collections::{HashSet, VecDeque};

use bytes::Bytes;
use reqwest::{Client, Method, Response, StatusCode, header};
use sha2::{Digest, Sha256};
use tokio::sync::mpsc::Sender;
use url::Url;

use super::{Entry, Request};
use crate::proxy_config::{ProxyConfig, ProxyMode, detect_system_proxy};
use xml::Resource;

mod path;
#[cfg(test)]
mod tests;
mod xml;

const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_ENTRIES: usize = 10_000;
const MAX_DEPTH: usize = 8;
const MAX_DIRECTORIES: usize = 128;
const MAX_URL: usize = 2048;
const INVALID: &str = "remoteUnsafe";
const LIMIT: &str = "remoteLimit";
const CONNECTION: &str = "remoteConnection";
const AUTH: &str = "remoteAuth";
const CHANGED: &str = "remoteChanged";
const RESTART: &str = "remoteRestartRequired";
const PROPERTIES: &str = r#"<?xml version="1.0" encoding="utf-8"?>
<D:propfind xmlns:D="DAV:"><D:prop><D:resourcetype/><D:getcontentlength/>
<D:getlastmodified/><D:getetag/></D:prop></D:propfind>"#;
type DavResult<T> = Result<T, &'static str>;

fn http_error(err: reqwest::Error) -> &'static str {
    use std::error::Error;
    if err.is_timeout() {
        return "remoteTimeout";
    }
    let mut cause = err.source();
    while let Some(error) = cause {
        if error.is::<rustls::Error>()
            || error
                .downcast_ref::<std::io::Error>()
                .and_then(std::io::Error::get_ref)
                .is_some_and(|inner| inner.is::<rustls::Error>())
        {
            return "remoteTls";
        }
        cause = error.source();
    }
    CONNECTION
}

struct Session<'a> {
    client: Client,
    login: Option<&'a (String, String)>,
    remaining: usize,
}

impl<'a> Session<'a> {
    fn new(req: &'a Request) -> DavResult<Self> {
        if req.login.as_ref().is_some_and(|(user, password)| {
            user.is_empty()
                || user.contains(':')
                || user.chars().chain(password.chars()).any(char::is_control)
        }) {
            return Err(AUTH);
        }
        // The caller already selected the site route. Resolve System explicitly:
        // an error or incomplete manual endpoint must not fall back to direct.
        let resolved;
        let proxy = match req.proxy.as_ref() {
            Some(proxy) if proxy.mode == ProxyMode::System => {
                resolved = detect_system_proxy()
                    .map_err(|_| CONNECTION)?
                    .unwrap_or_default();
                &resolved
            }
            Some(proxy) => proxy,
            None => {
                resolved = ProxyConfig::default();
                &resolved
            }
        };
        if proxy.mode == ProxyMode::Manual && (proxy.host.is_empty() || proxy.port == 0) {
            return Err(CONNECTION);
        }
        let client = crate::http_client::build_client_builder(proxy, "", false)
            .map_err(|_| CONNECTION)?
            .redirect(reqwest::redirect::Policy::none())
            .cookie_store(false)
            .no_gzip()
            .no_brotli()
            .no_deflate()
            .no_zstd()
            .build()
            .map_err(|_| CONNECTION)?;
        Ok(Self {
            client,
            login: req.login.as_ref(),
            remaining: MAX_BYTES,
        })
    }

    fn request(&self, method: Method, url: &Url) -> reqwest::RequestBuilder {
        let builder = self
            .client
            .request(method, url.clone())
            .header(header::ACCEPT_ENCODING, "identity");
        match self.login {
            Some((user, password)) => builder.basic_auth(user, Some(password)),
            None => builder,
        }
    }

    async fn properties(&mut self, target: &Url, children: bool) -> DavResult<Vec<Resource>> {
        let method = Method::from_bytes(b"PROPFIND").map_err(|_| INVALID)?;
        let mut response = self
            .request(method, target)
            .header("Depth", if children { "1" } else { "0" })
            .header(header::CONTENT_TYPE, "application/xml; charset=utf-8")
            .body(PROPERTIES)
            .send()
            .await
            .map_err(http_error)?;
        check_response(&response, StatusCode::MULTI_STATUS)?;
        if response
            .content_length()
            .is_some_and(|len| len > self.remaining as u64)
        {
            return Err(LIMIT);
        }
        let mut xml = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(http_error)? {
            self.remaining = self.remaining.checked_sub(chunk.len()).ok_or(LIMIT)?;
            xml.extend_from_slice(&chunk);
        }
        xml::parse(&xml)
    }

    async fn stat(&mut self, url: &Url, collection: bool) -> DavResult<Resource> {
        let mut resources = self.properties(url, false).await?;
        let current = resources.pop().ok_or(CHANGED)?;
        if !resources.is_empty()
            || current.collection != collection
            || path::child(url, &current.href, collection)? != path::Child::Itself
        {
            return Err(INVALID);
        }
        Ok(current)
    }

    async fn verify(&mut self, url: &Url, file: &Entry) -> DavResult<Resource> {
        let current = self.stat(url, false).await?;
        let (size, revision) = current.version()?;
        if size != file.size || revision != file.revision {
            return Err(CHANGED);
        }
        Ok(current)
    }
}

fn check_response(response: &Response, expected: StatusCode) -> DavResult<()> {
    match response.status() {
        StatusCode::UNAUTHORIZED
        | StatusCode::FORBIDDEN
        | StatusCode::PROXY_AUTHENTICATION_REQUIRED => Err(AUTH),
        StatusCode::PRECONDITION_FAILED | StatusCode::NOT_FOUND => Err(CHANGED),
        status if status != expected => Err(INVALID),
        _ if response
            .headers()
            .get_all(header::CONTENT_ENCODING)
            .iter()
            .any(|v| v != "identity") =>
        {
            Err(INVALID)
        }
        _ => Ok(()),
    }
}

impl Resource {
    fn strong_etag(&self) -> Option<&str> {
        self.etag.as_deref().filter(|tag| !tag.starts_with("W/"))
    }

    fn version(&self) -> DavResult<(i64, String)> {
        let size = self.size.as_deref().ok_or(INVALID)?;
        if !size.bytes().all(|b| b.is_ascii_digit()) {
            return Err(INVALID);
        }
        let size = size.parse::<i64>().map_err(|_| INVALID)?;
        if let Some(tag) = self.etag.as_deref() {
            let opaque = tag.strip_prefix("W/").unwrap_or(tag);
            let inner = opaque
                .strip_prefix('"')
                .and_then(|s| s.strip_suffix('"'))
                .ok_or(INVALID)?;
            if !inner.bytes().all(|b| b.is_ascii_graphic() && b != b'"') {
                return Err(INVALID);
            }
        }
        if let Some(date) = self.modified.as_deref() {
            chrono::DateTime::parse_from_rfc2822(date).map_err(|_| INVALID)?;
        } else if self.etag.is_none() {
            return Err(INVALID);
        }
        let strength = if self.strong_etag().is_some() {
            "strong"
        } else {
            "weak"
        };
        let hash = Sha256::new()
            .chain_update(self.etag.as_deref().unwrap_or_default())
            .chain_update([0])
            .chain_update(self.modified.as_deref().unwrap_or_default())
            .finalize();
        Ok((size, format!("{strength}:{size}:{hash:x}")))
    }
}

pub(super) async fn lookup(req: &Request, target: &str) -> Result<Entry, String> {
    let url = path::file(&req.root, target)?;
    let mut parent = path::http(&req.root)?;
    let relative = url.path().strip_prefix(parent.path()).ok_or(INVALID)?;
    let mut parts = relative.split('/');
    let name = path::component(parts.next_back().ok_or(INVALID)?)?;
    let mut session = Session::new(req)?;
    session.stat(&parent, true).await?;
    for part in parts {
        parent = path::append(&parent, &path::component(part)?, true)?;
        session.stat(&parent, true).await?;
    }
    if path::append(&parent, &name, false)? != url {
        return Err(INVALID.into());
    }
    let (size, revision) = session.stat(&url, false).await?.version()?;
    Ok(Entry {
        name,
        identity: format!("path:{}", url.path()),
        url: target.into(),
        size,
        revision,
        nested: relative.contains('/'),
    })
}

pub(super) async fn list(req: &Request, recursive: bool) -> Result<Vec<Entry>, String> {
    let root = path::http(&req.root)?;
    if !root.path().ends_with('/') {
        return Err(INVALID.into());
    }
    let mut session = Session::new(req)?;
    let root_path_len = root.path().len();
    let mut queue = VecDeque::from([(root, 0)]);
    let mut directories = 1;
    let mut entries = Vec::new();
    let mut count = 0;
    let mut skipped = 0usize;
    while let Some((parent, depth)) = queue.pop_front() {
        let resources = session.properties(&parent, true).await?;
        let mut names = HashSet::new();
        let mut found_self = false;
        for resource in resources {
            let child = path::child(&parent, &resource.href, resource.collection)?;
            if child == path::Child::Itself {
                if found_self || !resource.collection {
                    return Err(INVALID.into());
                }
                found_self = true;
                continue;
            }
            count += 1;
            if count > MAX_ENTRIES {
                return Err(LIMIT.into());
            }
            let path::Child::Named(name) = child else {
                skipped += 1;
                continue;
            };
            if !names.insert(name.clone()) {
                return Err(INVALID.into());
            }
            let url = path::append(&parent, &name, resource.collection)?;
            if resource.collection {
                if recursive {
                    directories += 1;
                    if depth >= MAX_DEPTH || directories > MAX_DIRECTORIES {
                        return Err(LIMIT.into());
                    }
                    queue.push_back((url, depth + 1));
                }
            } else {
                let (size, revision) = resource.version()?;
                // Keep the original DAV authority (including an explicit default port).
                let relative = url.path().get(root_path_len..).ok_or(INVALID)?;
                entries.push(Entry {
                    name,
                    identity: format!("path:{}", url.path()),
                    url: format!("{}{relative}", req.root),
                    size,
                    revision,
                    nested: depth != 0,
                });
            }
        }
        if !found_self {
            return Err(INVALID.into());
        }
    }
    if skipped > 0 {
        tracing::warn!(skipped, "WebDAV listing skipped unsupported names");
    }
    Ok(entries)
}

fn check_download(
    headers: &header::HeaderMap,
    resource: &Resource,
    size: u64,
    offset: u64,
) -> DavResult<()> {
    for (key, expected) in [
        (header::ETAG, resource.etag.as_deref()),
        (header::LAST_MODIFIED, resource.modified.as_deref()),
    ] {
        if let Some(value) = expected {
            let mut actual = headers.get_all(&key).iter();
            match actual.next() {
                Some(found) if found != value || actual.next().is_some() => return Err(CHANGED),
                None if offset != 0 && key == header::ETAG => return Err(RESTART),
                _ => {}
            }
        }
    }
    let mut ranges = headers.get_all(header::CONTENT_RANGE).iter();
    if offset != 0 {
        let expected = format!("bytes {offset}-{}/{size}", size - 1);
        if ranges.next().is_none_or(|v| v != expected.as_str()) {
            return Err(INVALID);
        }
    }
    if ranges.next().is_some() {
        return Err(INVALID);
    }
    Ok(())
}

pub(super) async fn transfer(
    req: &Request,
    file: &Entry,
    offset: u64,
    tx: Sender<Bytes>,
) -> Result<(), String> {
    tokio::select! {
        biased;
        _ = tx.closed() => Ok(()),
        result = download(req, file, offset, &tx) => result.map_err(String::from),
    }
}

async fn download(req: &Request, file: &Entry, offset: u64, tx: &Sender<Bytes>) -> DavResult<()> {
    let url = path::file(&req.root, &file.url)?;
    let size = u64::try_from(file.size).map_err(|_| INVALID)?;
    if offset > size || (offset != 0 && !file.revision.starts_with("strong:")) {
        return Err(RESTART);
    }
    let mut session = Session::new(req)?;
    let current = session.verify(&url, file).await?;
    if offset != 0 && offset == size {
        return Ok(());
    }
    let mut get = session.request(Method::GET, &url);
    if let Some(tag) = current.strong_etag() {
        get = get.header(header::IF_MATCH, tag);
    } else if let Some(date) = current.modified.as_deref() {
        get = get.header(header::IF_UNMODIFIED_SINCE, date);
    }
    let status = if offset == 0 {
        StatusCode::OK
    } else {
        get = get.header(header::RANGE, format!("bytes={offset}-"));
        StatusCode::PARTIAL_CONTENT
    };
    let mut response = get.send().await.map_err(http_error)?;
    if offset != 0
        && matches!(
            response.status(),
            StatusCode::OK | StatusCode::RANGE_NOT_SATISFIABLE
        )
    {
        return Err(RESTART);
    }
    check_response(&response, status)?;
    check_download(response.headers(), &current, size, offset)?;
    let mut remaining = size - offset;
    if response
        .content_length()
        .is_some_and(|len| len != remaining)
    {
        return Err(CHANGED);
    }
    while let Some(mut chunk) = response.chunk().await.map_err(http_error)? {
        remaining = remaining.checked_sub(chunk.len() as u64).ok_or(CHANGED)?;
        while !chunk.is_empty() {
            let next = chunk.split_to(chunk.len().min(64 * 1024));
            if tx.send(next).await.is_err() {
                return Ok(());
            }
        }
    }
    if remaining != 0 {
        return Err(CHANGED);
    }
    session.verify(&url, file).await?;
    Ok(())
}
