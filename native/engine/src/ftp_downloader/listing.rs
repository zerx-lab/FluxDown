//! Read-only RFC 3659 listings. suppaftp's `mlsd` collects the entire response
//! before returning and its command tracing can include PASS. Keep both channels
//! bounded here and never include commands, peer replies or proxy errors in errors.

use std::collections::{HashSet, VecDeque};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use chrono::NaiveDateTime;
use tokio_util::sync::CancellationToken;
use url::Url;

use super::{
    FTP_CONTROL_READ_TIMEOUT, FTP_DATA_READ_TIMEOUT, FtpUrl, ProxyConfig, connects_via_proxy,
    parse_ftp_url, proxy_config, url_decode,
};

pub(crate) const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_ENTRIES: usize = 10_000;
const MAX_DEPTH: usize = 8;
const MAX_DIRECTORIES: usize = 128;
pub(crate) const MAX_DIRECTORY_URL: usize = 2048;
const CANCELLED: &str = "FTP listing cancelled";
const MAX_REPLY: u64 = 16 * 1024;
const INVALID_URL: &str = "Invalid FTP directory URL";
const INVALID_LIST: &str = "Invalid FTP directory listing";
pub(crate) const LIMIT: &str = "FTP directory listing exceeds the limit";
pub(crate) const CONNECTION: &str = "FTP connection failed";
const REPLY: &str = "Invalid FTP server response";
const METADATA: &str = "FTP file size or modification time unavailable";
const TIMEOUT: &str = "FTP directory listing timed out";
const AUTH: &str = "FTP login failed";
type ListingResult<T> = Result<T, &'static str>;

pub(crate) struct FtpEntry {
    pub name: String,
    pub url: String,
    pub size: i64,
    pub revision: String,
    pub identity: String,
    pub nested: bool,
}

// Keep FTP parser details local. The subscription scan and task version check
// must return the same stable codes as the other remote providers.
fn remote_error(error: &'static str) -> String {
    match error {
        AUTH => "remoteAuth",
        CONNECTION => "remoteConnection",
        LIMIT => "remoteLimit",
        TIMEOUT => "remoteTimeout",
        CANCELLED => "remoteCancelled",
        _ => "remoteUnsafe",
    }
    .into()
}

fn io_error(error: io::Error) -> &'static str {
    match error.kind() {
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock => TIMEOUT,
        io::ErrorKind::InvalidData => INVALID_LIST,
        _ => CONNECTION,
    }
}

/// A single control session, deadline and response budget cover the entire tree.
pub(crate) async fn list_directory(
    url: &str,
    proxy: Option<ProxyConfig>,
    login: Option<(String, String)>,
    recursive: bool,
) -> Result<Vec<FtpEntry>, String> {
    let (base, mut target) = directory_url(url).map_err(remote_error)?;
    if let Some((user, password)) = login {
        if user.is_empty() || user.chars().chain(password.chars()).any(char::is_control) {
            return Err(remote_error(AUTH));
        }
        target.username = user;
        target.password = password;
    }
    // Dropping a spawn_blocking handle alone would leave the worker issuing commands.
    let cancel = CancellationToken::new();
    let _guard = cancel.clone().drop_guard();
    tokio::task::spawn_blocking(move || list_sync(base, target, proxy.as_ref(), recursive, cancel))
        .await
        .unwrap_or_else(|err| {
            Err(if err.is_cancelled() {
                CANCELLED
            } else {
                CONNECTION
            })
        })
        .map_err(remote_error)
}

fn directory_url(raw: &str) -> ListingResult<(Url, FtpUrl)> {
    // Inspect before URL normalization: the URL parser resolves encoded dot segments.
    if raw.len() > MAX_DIRECTORY_URL
        || raw.trim() != raw
        || raw.contains(['?', '#', '\\'])
        || raw.chars().any(char::is_control)
    {
        return Err(INVALID_URL);
    }
    let (scheme, rest) = raw.split_once("://").ok_or(INVALID_URL)?;
    if !scheme.eq_ignore_ascii_case("ftp") {
        return Err(INVALID_URL);
    }
    let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
    if authority.is_empty() || authority.contains(['@', '%']) {
        return Err(INVALID_URL);
    }
    for part in path.split('/') {
        if !part.is_empty() && !safe_component(&url_decode(part)) {
            return Err(INVALID_URL);
        }
    }
    let base = Url::parse(raw).map_err(|_| INVALID_URL)?;
    if base.port() == Some(0) {
        return Err(INVALID_URL);
    }
    let target = parse_ftp_url(base.as_str()).map_err(|_| INVALID_URL)?;
    Ok((base, target))
}

/// Accept only paths the MLSD walker could have emitted. In particular, don't
/// parse `file` first: URL normalization would hide dot segments and backslashes.
pub(crate) fn entry_parent(root: &str, file: &str, recursive: bool) -> Option<String> {
    let (parent, _) = directory_url(root).ok()?;
    validated_parent(parent, file, recursive)
}

pub(crate) fn validated_parent(mut parent: Url, file: &str, recursive: bool) -> Option<String> {
    let prefix = parent.as_str().strip_suffix('/').unwrap_or(parent.as_str());
    let relative = file.strip_prefix(prefix)?.strip_prefix('/')?;
    let mut segments = relative.split('/').peekable();
    let mut depth = 0;
    while let Some(segment) = segments.next() {
        let name = url_decode(segment);
        if !safe_component(&name) {
            return None;
        }
        if segments.peek().is_none() {
            let mut expected = parent.clone();
            expected
                .path_segments_mut()
                .ok()?
                .pop_if_empty()
                .push(&name);
            return (expected.as_str() == file).then(|| parent.into());
        }
        depth += 1;
        if !recursive || depth > MAX_DEPTH {
            return None;
        }
        parent.path_segments_mut().ok()?.pop_if_empty().push(&name);
        if parent.as_str().len() > MAX_DIRECTORY_URL {
            return None;
        }
    }
    None
}

/// 会指向其他目录的名字：正常列表里不会出现，整份列表都不可信。
pub(crate) fn traverses(name: &str) -> bool {
    matches!(name, "" | "." | "..") || name.contains('/')
}

pub(crate) fn safe_component(name: &str) -> bool {
    !name.is_empty()
        && !matches!(name, "." | "..")
        && !name.contains(['/', '\\', ':', char::REPLACEMENT_CHARACTER])
        && !name.chars().any(char::is_control)
        && !name.as_bytes().windows(3).any(
            |bytes| matches!(bytes, [b'%', a, b] if a.is_ascii_hexdigit() && b.is_ascii_hexdigit()),
        )
}

fn connect(
    target: &FtpUrl,
    proxy: Option<&ProxyConfig>,
    peer: Option<SocketAddr>,
    port: u16,
    deadline: Instant,
    cancel: &CancellationToken,
) -> ListingResult<TcpStream> {
    let timeout = || {
        if cancel.is_cancelled() {
            return Err(CANCELLED);
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(TIMEOUT);
        }
        Ok(remaining.min(FTP_DATA_READ_TIMEOUT))
    };
    if let Some(proxy) = proxy {
        return proxy_config::proxy_connect_sync(proxy, &target.host, port, timeout()?)
            .map_err(|_| CONNECTION);
    }
    // Never use a server-supplied PASV host or resolve the host again for data.
    if let Some(mut peer) = peer {
        peer.set_port(port);
        return TcpStream::connect_timeout(&peer, timeout()?).map_err(io_error);
    }
    let addresses = (target.host.trim_matches(['[', ']']), port)
        .to_socket_addrs()
        .map_err(|_| CONNECTION)?;
    let mut failure = CONNECTION;
    for addr in addresses {
        match TcpStream::connect_timeout(&addr, timeout()?) {
            Ok(socket) => return Ok(socket),
            Err(error) => failure = io_error(error),
        }
    }
    Err(failure)
}

// Socket idle timeouts alone do not bound a drip-fed listing or multiline reply.
struct TimedStream {
    socket: TcpStream,
    deadline: Instant,
    idle: Duration,
    cancel: CancellationToken,
}

impl TimedStream {
    fn new(
        socket: TcpStream,
        deadline: Instant,
        idle: Duration,
        cancel: &CancellationToken,
    ) -> ListingResult<Self> {
        // Wake an idle blocking read on cancellation without shortening the idle budget.
        socket
            .set_read_timeout(Some(Duration::from_millis(250)))
            .map_err(|_| CONNECTION)?;
        Ok(Self {
            socket,
            deadline,
            idle,
            cancel: cancel.clone(),
        })
    }
}

impl Read for TimedStream {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let until = self.deadline.min(Instant::now() + self.idle);
        loop {
            if self.cancel.is_cancelled() {
                return Err(io::ErrorKind::ConnectionAborted.into());
            }
            if Instant::now() >= until {
                return Err(io::ErrorKind::TimedOut.into());
            }
            match self.socket.read(buf) {
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                    ) =>
                {
                    continue;
                }
                result => return result,
            }
        }
    }
}

pub(crate) struct Control(BufReader<TimedStream>);

impl Control {
    fn reply(&mut self) -> ListingResult<(u16, String)> {
        Self::read_reply(&mut self.0)
    }

    pub(crate) fn read_reply(reader: &mut impl BufRead) -> ListingResult<(u16, String)> {
        let mut input = reader.by_ref().take(MAX_REPLY);
        let mut line = Vec::new();
        let mut multiline = None;
        loop {
            line.clear();
            input.read_until(b'\n', &mut line).map_err(io_error)?;
            if line.last() != Some(&b'\n') {
                return Err(REPLY);
            }
            let prefix = line.get(..3).and_then(|s| std::str::from_utf8(s).ok());
            let code = prefix.and_then(|s| s.parse::<u16>().ok());
            if let Some(first) = multiline {
                if code != Some(first) || line.get(3) != Some(&b' ') {
                    continue;
                }
            } else if line.get(3) == Some(&b'-') {
                multiline = Some(code.ok_or(REPLY)?);
                continue;
            } else if line.get(3) != Some(&b' ') {
                return Err(REPLY);
            }
            let text = String::from_utf8_lossy(line.get(4..).ok_or(REPLY)?);
            return Ok((code.ok_or(REPLY)?, text.trim_end().to_owned()));
        }
    }

    fn command(&mut self, command: std::fmt::Arguments<'_>) -> ListingResult<(u16, String)> {
        let stream = self.0.get_mut();
        if stream.cancel.is_cancelled() {
            return Err(CANCELLED);
        }
        if Instant::now() >= stream.deadline {
            return Err(TIMEOUT);
        }
        write!(stream.socket, "{command}\r\n").map_err(io_error)?;
        self.reply()
    }

    fn login(&mut self, target: &FtpUrl) -> ListingResult<()> {
        if self.reply()?.0 != 220 {
            return Err(CONNECTION);
        }
        let mut status = self.command(format_args!("USER {}", target.username))?.0;
        if status == 331 {
            status = self.command(format_args!("PASS {}", target.password))?.0;
        }
        if status != 230 {
            return Err(AUTH);
        }
        if self.command(format_args!("TYPE I"))?.0 != 200 {
            return Err("FTP binary mode unavailable");
        }
        Ok(())
    }

    fn passive_port(&mut self) -> ListingResult<u16> {
        Self::negotiate_port(|cmd| self.command(format_args!("{cmd}")))
    }

    pub(crate) fn negotiate_port(
        mut command: impl FnMut(&str) -> ListingResult<(u16, String)>,
    ) -> ListingResult<u16> {
        let (code, response) = command("EPSV")?;
        let port = match code {
            229 => {
                let value = parenthesized(&response)?;
                let delimiter = value.chars().next().ok_or(REPLY)?;
                let mut parts = value.split(delimiter);
                if !parts.by_ref().take(3).eq(["", "", ""]) {
                    return Err(REPLY);
                }
                let port = parts
                    .next()
                    .ok_or(REPLY)?
                    .parse::<u16>()
                    .map_err(|_| REPLY)?;
                if !parts.eq([""]) {
                    return Err(REPLY);
                }
                port
            }
            500..=599 => {
                let (code, response) = command("PASV")?;
                if code != 227 {
                    return Err(REPLY);
                }
                let mut parts = parenthesized(&response)?.split(',');
                let mut octets = [0_u8; 6];
                for octet in &mut octets {
                    *octet = parts
                        .next()
                        .ok_or(REPLY)?
                        .trim()
                        .parse()
                        .map_err(|_| REPLY)?;
                }
                if parts.next().is_some() {
                    return Err(REPLY);
                }
                u16::from_be_bytes([octets[4], octets[5]])
            }
            _ => return Err(REPLY),
        };
        if port == 0 { Err(REPLY) } else { Ok(port) }
    }
}

fn parenthesized(reply: &str) -> ListingResult<&str> {
    let (_, tail) = reply.split_once('(').ok_or(REPLY)?;
    Ok(tail.split_once(')').ok_or(REPLY)?.0)
}

fn list_sync(
    base: Url,
    target: FtpUrl,
    proxy: Option<&ProxyConfig>,
    recursive: bool,
    cancel: CancellationToken,
) -> ListingResult<Vec<FtpEntry>> {
    if cancel.is_cancelled() {
        return Err(CANCELLED);
    }
    let deadline = Instant::now() + FTP_CONTROL_READ_TIMEOUT;
    let proxy = proxy.filter(|p| connects_via_proxy(&target, Some(p)));
    let socket = connect(&target, proxy, None, target.port, deadline, &cancel)?;
    socket
        .set_write_timeout(Some(FTP_CONTROL_READ_TIMEOUT))
        .map_err(|_| CONNECTION)?;
    let peer = socket.peer_addr().map_err(|_| CONNECTION)?;
    socket.set_nodelay(true).map_err(|_| CONNECTION)?;
    let stream = TimedStream::new(socket, deadline, FTP_CONTROL_READ_TIMEOUT, &cancel)?;
    let mut control = Control(BufReader::new(stream));
    control.login(&target)?;
    let mut tree = Listing::new(recursive);
    tree.pending.push_back((base, 0));
    let mut remaining = MAX_BYTES;
    while let Some((base, depth)) = tree.pending.pop_front() {
        let port = control.passive_port()?;
        let data = connect(&target, proxy, Some(peer), port, deadline, &cancel)?;
        let data = TimedStream::new(data, deadline, FTP_DATA_READ_TIMEOUT, &cancel)?;
        let path = url_decode(base.path());
        let status = control.command(format_args!("MLSD {path}"))?.0;
        if !matches!(status, 125 | 150) {
            return Err("FTP directory unavailable or MLSD unsupported");
        }
        let listing = read_listing(data, &mut remaining)?;
        if !matches!(control.reply()?.0, 226 | 250) {
            return Err(INVALID_LIST);
        }
        tree.parse_listing(&base, depth, &path, &listing, |command, path| {
            let (status, value) = control.command(format_args!("{command} {path}"))?;
            if status != 213 {
                return Err(METADATA);
            }
            Ok(value)
        })?;
    }
    tree.entries.sort_unstable_by(|a, b| a.url.cmp(&b.url));
    if Instant::now() >= deadline {
        return Err(TIMEOUT);
    }
    Ok(tree.entries)
}

pub(crate) fn read_listing(data: impl Read, remaining: &mut usize) -> ListingResult<String> {
    let mut bytes = Vec::new();
    data.take(u64::try_from(*remaining + 1).map_err(|_| LIMIT)?)
        .read_to_end(&mut bytes)
        .map_err(io_error)?;
    *remaining = remaining.checked_sub(bytes.len()).ok_or(LIMIT)?;
    // A name in another encoding becomes a replacement character and is skipped
    // by `safe_component`; it must not hide the rest of the directory.
    let listing = String::from_utf8_lossy(&bytes).into_owned();
    if !listing.is_empty() && !listing.ends_with('\n') {
        return Err(INVALID_LIST);
    }
    Ok(listing)
}

#[derive(Default)]
struct Facts<'a> {
    kind: Option<&'a str>,
    size: Option<&'a str>,
    modify: Option<&'a str>,
    unique: Option<&'a str>,
}

fn facts(input: &str) -> ListingResult<Facts<'_>> {
    let mut facts = Facts::default();
    for fact in input.strip_suffix(';').ok_or(INVALID_LIST)?.split(';') {
        let (key, value) = fact.split_once('=').ok_or(INVALID_LIST)?;
        let slot = if key.eq_ignore_ascii_case("type") {
            &mut facts.kind
        } else if key.eq_ignore_ascii_case("size") {
            &mut facts.size
        } else if key.eq_ignore_ascii_case("modify") {
            &mut facts.modify
        } else if key.eq_ignore_ascii_case("unique") {
            &mut facts.unique
        } else {
            continue;
        };
        if slot.replace(value).is_some() {
            return Err(INVALID_LIST);
        }
    }
    Ok(facts)
}

fn modification(value: &str) -> ListingResult<&str> {
    let (date, fraction) = value.split_once('.').unwrap_or((value, ""));
    if date.len() != 14
        || value.ends_with('.')
        || !date
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
        || NaiveDateTime::parse_from_str(date, "%Y%m%d%H%M%S").is_err()
    {
        return Err(METADATA);
    }
    Ok(if fraction.is_empty() {
        date
    } else {
        value.trim_end_matches('0').trim_end_matches('.')
    })
}

pub(crate) struct Listing {
    recursive: bool,
    pub(crate) pending: VecDeque<(Url, usize)>,
    directories: usize,
    lines: usize,
    pub(crate) entries: Vec<FtpEntry>,
}

impl Listing {
    pub(crate) fn new(recursive: bool) -> Self {
        Self {
            recursive,
            pending: VecDeque::new(),
            directories: 1, // root
            lines: 0,
            entries: Vec::new(),
        }
    }

    pub(crate) fn parse_listing(
        &mut self,
        base: &Url,
        depth: usize,
        directory: &str,
        listing: &str,
        mut query: impl FnMut(&str, &str) -> ListingResult<String>,
    ) -> ListingResult<()> {
        let directory = directory.strip_suffix('/').unwrap_or(directory);
        let mut names = HashSet::new();
        let mut skipped = 0usize;
        for line in listing.lines() {
            self.lines += 1;
            if self.lines > MAX_ENTRIES || line.len() > 8192 {
                return Err(LIMIT);
            }
            let (raw, name) = line.split_once(' ').ok_or(INVALID_LIST)?;
            let facts = facts(raw)?;
            let kind = facts.kind.ok_or(INVALID_LIST)?;
            let descend = self.recursive && kind.eq_ignore_ascii_case("dir");
            if !descend && !kind.eq_ignore_ascii_case("file") {
                continue;
            }
            if traverses(name) {
                return Err(INVALID_LIST);
            }
            if !safe_component(name) {
                // 服务器上的合法文件名，只是无法安全写进任务地址：跳过它，其余照常。
                skipped += 1;
                continue;
            }
            if !names.insert(name) {
                return Err(INVALID_LIST);
            }
            let mut url = base.clone();
            url.path_segments_mut()
                .map_err(|_| INVALID_URL)?
                .pop_if_empty()
                .push(name);
            if descend {
                if depth >= MAX_DEPTH
                    || self.directories >= MAX_DIRECTORIES
                    || url.as_str().len() > MAX_DIRECTORY_URL
                {
                    return Err(LIMIT);
                }
                self.directories += 1;
                self.pending.push_back((url, depth + 1));
                continue;
            }
            self.entries
                .push(file_entry(url, name, depth, directory, facts, &mut query)?);
        }
        if skipped > 0 {
            tracing::warn!(skipped, "directory listing skipped unsupported names");
        }
        Ok(())
    }
}

fn file_entry(
    url: Url,
    name: &str,
    depth: usize,
    directory: &str,
    facts: Facts<'_>,
    query: &mut impl FnMut(&str, &str) -> ListingResult<String>,
) -> ListingResult<FtpEntry> {
    let path = std::cell::LazyCell::new(|| format!("{directory}/{name}"));
    let size_reply;
    let size = match facts.size {
        Some(size) => size,
        None => {
            size_reply = query("SIZE", &path)?;
            &size_reply
        }
    };
    if !size.bytes().all(|b| b.is_ascii_digit()) {
        return Err(METADATA);
    }
    let size = size.parse::<i64>().map_err(|_| METADATA)?;
    let time_reply;
    let modified = match facts.modify {
        Some(time) => time,
        None => {
            time_reply = query("MDTM", &path)?;
            &time_reply
        }
    };
    let revision = format!("{}:{size}", modification(modified)?);
    let identity = match facts.unique {
        Some(id) if !id.is_empty() && id.bytes().all(|b| b.is_ascii_graphic()) => {
            format!("unique:{id}")
        }
        Some(_) => return Err(INVALID_LIST),
        None => format!("path:{directory}/{name}"),
    };
    Ok(FtpEntry {
        name: name.to_owned(),
        url: url.into(),
        size,
        revision,
        identity,
        nested: depth != 0,
    })
}

#[cfg(test)]
mod tests {
    use super::{FtpEntry, LIMIT, MAX_BYTES, MAX_ENTRIES, METADATA, directory_url, list_directory};
    use super::{Listing, ListingResult, MAX_DEPTH, MAX_DIRECTORIES, entry_parent, read_listing};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::TcpListener;

    fn parse(list: &str) -> ListingResult<Vec<FtpEntry>> {
        let (base, _) = directory_url("ftp://files.invalid/releases")?;
        let mut tree = Listing::new(false);
        tree.parse_listing(&base, 0, base.path(), list, |_, _| Err(METADATA))?;
        Ok(tree.entries)
    }

    #[test]
    fn only_file_entries_have_revisions_and_rename_stable_ids() -> ListingResult<()> {
        let entries = parse(concat!(
            "type=cdir; .\r\ntype=pdir; ..\r\ntype=dir; sub\r\n",
            "type=OS.unix=slink; link\r\n",
            "Type=File;Size=0;Modify=20261220121212.300;Unique=Ab; a #?%.bin\r\n",
            "unique=Ab;modify=20261220121212.3;size=0;type=file; b.bin\r\n",
            "type=file;size=1;modify=20261220121212.3;unique=Ab; c.bin\r\n",
            "type=file;size=0;modify=20261220121212.31;unique=Ab; d.bin\r\n"
        ))?;
        assert_eq!(entries.len(), 4);
        assert_eq!(entries[0].name, "a #?%.bin");
        assert_eq!(entries[0].size, 0);
        assert_eq!(
            entries[0].url,
            "ftp://files.invalid/releases/a%20%23%3F%25.bin"
        );
        assert_eq!(entries[0].identity, entries[1].identity);
        assert_eq!(entries[0].revision, entries[1].revision);
        assert_ne!(entries[0].revision, entries[2].revision);
        assert_ne!(entries[0].revision, entries[3].revision);
        Ok(())
    }

    #[test]
    fn rejects_traversal_before_normalization_or_metadata_queries() {
        for url in [
            "ftp://user:password@files.invalid/path",
            "ftp://files.invalid/path/../secret",
            "ftp://files.invalid/path/%2e./secret",
            "ftp://files.invalid/path%2fsecret",
            "ftp://files.invalid/%250d%250a",
            "ftp://files.invalid/path%0a",
            "ftp://files.invalid/path?q=token",
            "ftp://files.invalid/path#token",
        ] {
            assert!(directory_url(url).is_err());
        }
        for name in ["", ".", "..", "../a", "/a"] {
            let entry = format!("type=file;size=1;modify=20261220121212; {name}\r\n");
            assert!(parse(&entry).is_err());
        }
    }

    #[test]
    fn unsupported_names_are_skipped_without_metadata_queries() -> ListingResult<()> {
        for name in [
            "a\\b",
            "%2F",
            "backup-10:00.tar.gz",
            "a%20b",
            "a\rb",
            "a\0b",
        ] {
            // The bad entry has no facts: a query for it would fail the listing.
            let entries = parse(&format!(
                "type=file; {name}\r\ntype=file;size=1;modify=20261220121212; ok.bin\r\n"
            ))?;
            assert_eq!(entries.len(), 1, "{name}");
            assert_eq!(entries[0].name, "ok.bin");
        }
        // Two GBK names decode to the same text; neither is a duplicate entry.
        let listing = b"type=file; \xce\xc4\r\ntype=file; \xb5\xb5\r\ntype=file;size=1;modify=20261220121212; ok.bin\r\n";
        let mut remaining = MAX_BYTES;
        let text = read_listing(listing.as_slice(), &mut remaining)?;
        assert_eq!(remaining, MAX_BYTES - listing.len());
        assert_eq!(parse(&text)?.len(), 1);
        Ok(())
    }

    #[test]
    fn task_parent_checks_exact_root_canonical_segments_and_depth() {
        let root = "ftp://files.invalid/path/";
        let nested = "ftp://files.invalid/path/sub%20%23/a%3Fb";
        assert_eq!(entry_parent(root, nested, false), None);
        assert_eq!(
            entry_parent(root, nested, true).as_deref(),
            Some("ftp://files.invalid/path/sub%20%23")
        );
        assert_eq!(
            entry_parent(root, &format!("{root}a"), false).as_deref(),
            Some(root)
        );
        for file in [
            "ftp://files.invalid/path2/a",
            "ftp://other.invalid/path/a",
            "ftp://files.invalid:2121/path/a",
            "ftp://user@files.invalid/path/a",
            "ftp://files.invalid/path/a/",
            "ftp://files.invalid/path//a",
            "ftp://files.invalid/path/%2e./a",
            "ftp://files.invalid/path/a/../b",
            "ftp://files.invalid/path/a%2Fb/file",
            "ftp://files.invalid/path/a%255Cb/file",
            "ftp://files.invalid/path/a%0d/file",
            "ftp://files.invalid/path/a?query",
            "ftp://files.invalid/path/file#fragment",
        ] {
            assert_eq!(entry_parent(root, file, true), None, "{file}");
        }
        let deepest = format!("{root}{}", "d/".repeat(MAX_DEPTH));
        assert!(entry_parent(root, &format!("{deepest}file"), true).is_some());
        assert_eq!(entry_parent(root, &format!("{deepest}d/file"), true), None);
    }

    #[test]
    fn recursive_listings_reject_ambiguous_paths_and_share_limits() -> ListingResult<()> {
        let (base, _) = directory_url("ftp://files.invalid/")?;
        let add = |tree: &mut Listing, depth, text: &str| {
            tree.parse_listing(&base, depth, "/", text, |_, _| Err(METADATA))
        };
        for line in [
            "type=dir; ..\r\n",
            "type=dir; foo/bar\r\n",
            "type=dir; foo\r\ntype=dir; foo\r\n",
            "type=dir; foo\r\ntype=file;size=1;modify=20261220121212; foo\r\n",
        ] {
            assert!(add(&mut Listing::new(true), 0, line).is_err());
        }
        let mut tree = Listing::new(true);
        add(&mut tree, MAX_DEPTH - 1, "type=dir; last\r\n")?;
        assert_eq!(add(&mut tree, MAX_DEPTH, "type=dir; extra\r\n"), Err(LIMIT));
        let mut tree = Listing::new(true);
        for n in 1..MAX_DIRECTORIES {
            add(&mut tree, 0, &format!("type=dir; d{n}\r\n"))?;
        }
        assert_eq!(add(&mut tree, 1, "type=dir; extra\r\n"), Err(LIMIT));
        let mut tree = Listing::new(true);
        add(&mut tree, 0, &"type=cdir; .\r\n".repeat(MAX_ENTRIES))?;
        assert_eq!(add(&mut tree, 1, "type=pdir; ..\r\n"), Err(LIMIT));
        let line = b"type=dir; d\r\n";
        let mut remaining = line.len();
        assert_eq!(
            read_listing(line.as_slice(), &mut remaining)?.as_bytes(),
            line
        );
        assert_eq!(
            read_listing(line.as_slice(), &mut remaining).err(),
            Some(LIMIT)
        );
        Ok(())
    }

    #[test]
    fn missing_or_invalid_facts_never_manufacture_stability() {
        for facts in [
            "size=1;",
            "modify=20261220121212;",
            "size=-1;modify=20261220121212;",
            "size=9223372036854775808;modify=20261220121212;",
            "size=0;modify=20260230121212;",
            "size=1;size=2;modify=20261220121212;",
        ] {
            assert!(parse(&format!("type=file;{facts} f\r\n")).is_err());
        }
    }

    #[test]
    fn oversized_or_partial_listings_fail_instead_of_publishing_a_prefix() {
        let bytes = vec![b'x'; MAX_BYTES + 1];
        let mut remaining = MAX_BYTES;
        assert_eq!(
            read_listing(bytes.as_slice(), &mut remaining).err(),
            Some(LIMIT)
        );
        assert!(read_listing(&b"type=file; f"[..], &mut remaining).is_err());
        let lines = "type=dir; a\r\n".repeat(MAX_ENTRIES + 1);
        assert_eq!(parse(&lines).err(), Some(LIMIT));
    }

    #[tokio::test]
    async fn dropping_listing_closes_idle_control_session() -> Result<(), Box<dyn std::error::Error>>
    {
        use tokio::io::AsyncReadExt;

        let listener = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("ftp://{}/", listener.local_addr()?);
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let mut socket = {
                let listing = list_directory(&url, None, None, true);
                tokio::select! {
                    result = listing => panic!("unexpected listing result: {:?}", result.err()),
                    accepted = listener.accept() => accepted?.0,
                }
            };
            assert_eq!(socket.read(&mut [0]).await?, 0);
            Ok::<_, std::io::Error>(())
        })
        .await??;
        Ok(())
    }

    #[test]
    fn listing_failures_keep_timeout_limit_and_unsafe_distinct() {
        struct TimedOut;
        impl std::io::Read for TimedOut {
            fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::ErrorKind::TimedOut.into())
            }
        }
        for (result, expected) in [
            (read_listing(TimedOut, &mut 32), "remoteTimeout"),
            (read_listing(&b"entry\r\n"[..], &mut 2), "remoteLimit"),
            (read_listing(&b"truncated"[..], &mut 32), "remoteUnsafe"),
        ] {
            assert_eq!(
                result.map_err(super::remote_error).err().as_deref(),
                Some(expected)
            );
        }
    }

    #[tokio::test]
    async fn failed_login_does_not_forward_echoed_secrets() -> Result<(), Box<dyn std::error::Error>>
    {
        let control = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("ftp://{}/", control.local_addr()?);
        let serve = async {
            let (socket, _) = control.accept().await?;
            let (reader, mut writer) = socket.into_split();
            let mut lines = BufReader::new(reader).lines();
            writer.write_all(b"220 Ready\r\n").await?;
            assert_eq!(lines.next_line().await?.as_deref(), Some("USER user"));
            writer.write_all(b"331 Password\r\n").await?;
            assert_eq!(lines.next_line().await?.as_deref(), Some("PASS secret"));
            writer.write_all(b"530 Denied: user:secret\r\n").await
        };
        let login = Some(("user".to_owned(), "secret".to_owned()));
        let (served, result) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(serve, list_directory(&url, None, login, false))
        })
        .await?;
        served?;
        assert_eq!(result.err().as_deref(), Some("remoteAuth"));
        Ok(())
    }

    #[tokio::test]
    async fn pasv_uses_control_peer_and_reads_missing_facts_after_transfer()
    -> Result<(), Box<dyn std::error::Error>> {
        let control = TcpListener::bind("127.0.0.1:0").await?;
        let data = TcpListener::bind("127.0.0.1:0").await?;
        let url = format!("ftp://{}/dir/", control.local_addr()?);
        let [hi, lo] = data.local_addr()?.port().to_be_bytes();
        let pasv = format!("227 Passive (192,0,2,1,{hi},{lo})\r\n");
        let serve = async {
            let (socket, _) = control.accept().await?;
            let (reader, mut writer) = socket.into_split();
            let mut lines = BufReader::new(reader).lines();
            writer.write_all(b"220-Ready\r\n220 OK\r\n").await?;
            for (command, response) in [
                ("USER user", "331 Password\r\n"),
                ("PASS secret", "230 OK\r\n"),
                ("TYPE I", "200 OK\r\n"),
                ("EPSV", "502 Unsupported\r\n"),
                ("PASV", pasv.as_str()),
                ("MLSD /dir/", "150 Opening\r\n"),
                ("SIZE /dir/a b", "213 12345678901\r\n"),
                ("MDTM /dir/a b", "213 20261220121212.123\r\n"),
                ("EPSV", "502 Unsupported\r\n"),
                ("PASV", pasv.as_str()),
                ("MLSD /dir/0 #", "150 Opening\r\n"),
            ] {
                assert_eq!(lines.next_line().await?.as_deref(), Some(command));
                writer.write_all(response.as_bytes()).await?;
                if command.starts_with("MLSD") {
                    let (mut stream, _) = data.accept().await?;
                    let listing = if command == "MLSD /dir/" {
                        concat!(
                            "type=file; a b\r\n",
                            "type=cdir; .\r\ntype=pdir; ..\r\n",
                            "type=OS.unix=slink; link\r\n",
                            "Type=Dir; 0 #\r\n"
                        )
                    } else {
                        "type=file;size=7;modify=20261220121212; a b\r\n"
                    };
                    stream.write_all(listing.as_bytes()).await?;
                    stream.shutdown().await?;
                    writer.write_all(b"226 Done\r\n").await?;
                }
            }
            Ok::<_, std::io::Error>(())
        };
        let login = Some(("user".to_owned(), "secret".to_owned()));
        let (served, entries) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            tokio::join!(serve, list_directory(&url, None, login, true))
        })
        .await?;
        served?;
        let entries = entries?;
        assert_eq!(entries.len(), 2);
        assert!(entries[0].nested);
        assert_eq!(entries[0].url, format!("{url}0%20%23/a%20b"));
        assert_eq!(entries[0].identity, "path:/dir/0 #/a b");
        assert!(!entries[1].nested);
        assert_eq!(entries[1].url, format!("{url}a%20b"));
        assert_eq!(entries[1].size, 12_345_678_901);
        assert_eq!(entries[1].revision, "20261220121212.123:12345678901");
        assert_eq!(entries[1].identity, "path:/dir/a b");
        Ok(())
    }
}
