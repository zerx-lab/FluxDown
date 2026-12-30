//! Read-only SFTP with pinned host keys and component-by-component confinement.
use super::{Entry, Request, tunnel};
use bytes::Bytes;
use futures_util::{StreamExt, stream};
use russh::{
    client,
    keys::{HashAlg, PublicKeyOrCertificate},
};
use russh_sftp::{
    client::{RawSftpSession, error::Error as SftpError},
    protocol::{FileAttributes, OpenFlags, StatusCode},
};
use std::{
    collections::{HashSet, VecDeque},
    io,
    net::Shutdown,
    sync::{Arc, Mutex},
    time::Duration,
};
use std::{
    pin::Pin,
    sync::atomic::{AtomicBool, Ordering},
    task::{Context, Poll, ready},
};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::{net::TcpStream, sync::mpsc::Sender};
use url::Url;

const INVALID: &str = "remoteUnsafe";
const CONNECTION: &str = "remoteConnection";
const CHANGED: &str = "remoteChanged";
const LIMIT: &str = "remoteLimit";
const MAX_ENTRIES: usize = 10_000;
const MAX_BYTES: usize = 4 * 1024 * 1024;
const MAX_DEPTH: usize = 8;
const MAX_DIRS: usize = 128;
const METADATA_CONCURRENCY: usize = 16;
type Result<T, E = String> = std::result::Result<T, E>;

struct HostKey {
    expected: Option<String>,
    observed: Arc<Mutex<Option<(String, String)>>>,
}
impl client::Handler for HostKey {
    type Error = russh::Error;
    async fn check_server_key(
        &mut self,
        key: &PublicKeyOrCertificate,
    ) -> std::result::Result<bool, Self::Error> {
        let public = key.public_key();
        let fingerprint = public.fingerprint(HashAlg::Sha256).to_string();
        if let Ok(mut observed) = self.observed.lock() {
            *observed = Some((public.algorithm().to_string(), fingerprint.clone()));
        } else {
            return Ok(false);
        }
        // Certificate authorities are not an implicit alternate trust mechanism.
        Ok(key.certificate().is_none()
            && self
                .expected
                .as_ref()
                .is_some_and(|pin| pin == &fingerprint))
    }
}

// russh runs its transport in a task; shutdown also closes it when the caller's
// future is cancelled during handshake/authentication or while SFTP is idle.
struct SocketGuard(std::net::TcpStream);
impl Drop for SocketGuard {
    fn drop(&mut self) {
        if let Err(error) = self.0.shutdown(Shutdown::Both)
            && error.kind() != io::ErrorKind::NotConnected
        {
            tracing::debug!("SFTP socket cleanup failed");
        }
    }
}
struct Connection {
    sftp: RawSftpSession,
    _ssh: client::Handle<HostKey>,
    _socket: SocketGuard,
}

fn component(name: &str) -> bool {
    !name.is_empty()
        && !matches!(name, "." | "..")
        && !name.contains(['/', '\\', ':', char::REPLACEMENT_CHARACTER])
        && !name.chars().any(char::is_control)
        && !name
            .as_bytes()
            .windows(3)
            .any(|s| s[0] == b'%' && s[1].is_ascii_hexdigit() && s[2].is_ascii_hexdigit())
}

/// 列表里的一个名字；无法写进任务地址的返回 `None` 跳过，会指向其他目录的整份拒绝。
fn listed_name(raw: &[u8]) -> Result<Option<&str>> {
    if raw.is_empty() || raw.contains(&b'/') {
        return Err(INVALID.into());
    }
    Ok(std::str::from_utf8(raw).ok().filter(|name| component(name)))
}

fn decode_path(url: &Url) -> Result<String> {
    let mut decoded = Vec::with_capacity(url.path().len());
    let bytes = url.path().as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hex = bytes.get(i + 1..i + 3).ok_or(INVALID)?;
            let digit = |b: u8| (b as char).to_digit(16).map(|n| n as u8).ok_or(INVALID);
            let b = digit(hex[0])? * 16 + digit(hex[1])?;
            if matches!(b, b'/' | b'\\') {
                return Err(INVALID.into());
            }
            decoded.push(b);
            i += 3;
        } else {
            decoded.push(bytes[i]);
            i += 1;
        }
    }
    let path = String::from_utf8(decoded).map_err(|_| INVALID)?;
    if !path.starts_with('/')
        || path.contains("//")
        || (path != "/" && path.trim_matches('/').split('/').any(|s| !component(s)))
    {
        return Err(INVALID.into());
    }
    Ok(path)
}
fn root(req: &Request) -> Result<(Url, String)> {
    let url = Url::parse(&req.root).map_err(|_| INVALID)?;
    if url.scheme() != "sftp"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.path().ends_with('/')
    {
        return Err(INVALID.into());
    }
    let path = decode_path(&url)?;
    Ok((url, path.trim_end_matches('/').to_owned()))
}

async fn handshake(
    req: &Request,
    probe: bool,
) -> Result<(
    Option<client::Handle<HostKey>>,
    SocketGuard,
    Option<(String, String)>,
)> {
    if !probe && req.fingerprint.is_none() {
        return Err("sftpHostKeyRequired".into());
    }
    let (url, _) = root(req)?;
    let host = url.host_str().ok_or(INVALID)?.trim_matches(['[', ']']);
    let stream = tunnel::dial(tunnel::endpoint(req, host, url.port().unwrap_or(22))?)
        .await
        .map_err(|_| CONNECTION)?;
    let socket = stream.into_std().map_err(|_| CONNECTION)?;
    let guard = SocketGuard(socket.try_clone().map_err(|_| CONNECTION)?);
    let stream = TcpStream::from_std(socket).map_err(|_| CONNECTION)?;
    let stream = tunnel::tunnel(stream, req, host, url.port().unwrap_or(22)).await?;
    let observed = Arc::new(Mutex::new(None));
    let handler = HostKey {
        expected: if probe {
            None
        } else {
            req.fingerprint.as_ref().map(|p| p.value.clone())
        },
        observed: observed.clone(),
    };
    let config = client::Config {
        inactivity_timeout: Some(Duration::from_secs(30)),
        ..Default::default()
    };
    let session = client::connect_stream(Arc::new(config), stream, handler).await;
    let key = observed.lock().map_err(|_| CONNECTION)?.clone();
    if probe {
        return Ok((None, guard, key));
    }
    let (_, pin) = key.as_ref().ok_or(CONNECTION)?;
    if req.fingerprint.as_ref().map(|p| &p.value) != Some(pin) {
        return Err("sftpHostKeyChanged".into());
    }
    Ok((Some(session.map_err(|_| CONNECTION)?), guard, key))
}

pub(super) async fn probe(req: &Request) -> Result<(String, String)> {
    let (_, _guard, key) = handshake(req, true).await?;
    key.ok_or_else(|| CONNECTION.into())
}
// Limit the decrypted SFTP stream before deserialization: v3 extended attributes
// may be much larger than the filenames and are discarded by the decoder.
struct ListingStream<S> {
    inner: S,
    remaining: usize,
    exceeded: Arc<AtomicBool>,
}

impl<S: AsyncRead + Unpin> AsyncRead for ListingStream<S> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let limit = buf.remaining().min(self.remaining + 1);
        let mut chunk = ReadBuf::new(buf.initialize_unfilled_to(limit));
        ready!(Pin::new(&mut self.inner).poll_read(cx, &mut chunk))?;
        let n = chunk.filled().len();
        if n > self.remaining {
            self.exceeded.store(true, Ordering::Release);
            return Poll::Ready(Err(io::ErrorKind::InvalidData.into()));
        }
        self.remaining -= n;
        buf.advance(n);
        Poll::Ready(Ok(()))
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for ListingStream<S> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

async fn connect(req: &Request, budget: Option<Arc<AtomicBool>>) -> Result<Connection> {
    let (ssh, guard, _) = handshake(req, false).await?;
    let mut ssh = ssh.ok_or(CONNECTION)?;
    let (username, password) = req.login.as_ref().ok_or("remoteAuth")?;
    if username.is_empty()
        || username
            .chars()
            .chain(password.chars())
            .any(char::is_control)
    {
        return Err("remoteAuth".into());
    }
    req.fingerprint
        .as_ref()
        .ok_or("sftpHostKeyRequired")?
        .revalidate()
        .await?;
    if !ssh
        .authenticate_password(username, password)
        .await
        .map_err(|_| "remoteAuth")?
        .success()
    {
        return Err("remoteAuth".into());
    }
    let channel = ssh.channel_open_session().await.map_err(|_| CONNECTION)?;
    channel
        .request_subsystem(true, "sftp")
        .await
        .map_err(|_| CONNECTION)?;
    let stream = channel.into_stream();
    let config = russh_sftp::client::Config {
        max_packet_len: 256 * 1024,
        ..Default::default()
    };
    let sftp = match budget {
        Some(exceeded) => RawSftpSession::new_with_config(
            ListingStream {
                inner: stream,
                remaining: MAX_BYTES,
                exceeded,
            },
            config,
        ),
        None => RawSftpSession::new_with_config(stream, config),
    };
    if sftp.init().await.map_err(|_| CONNECTION)?.version != russh_sftp::protocol::VERSION {
        return Err(CONNECTION.into());
    }
    Ok(Connection {
        sftp,
        _ssh: ssh,
        _socket: guard,
    })
}
fn eof(error: &SftpError) -> bool {
    matches!(error, SftpError::Status(status) if status.status_code == StatusCode::Eof)
}
async fn check_canonical(sftp: &RawSftpSession, path: &str) -> Result<()> {
    let canonical = sftp.realpath(path).await.map_err(|_| INVALID)?;
    if canonical.files.len() != 1 || canonical.files[0].filename.as_bytes() != path.as_bytes() {
        return Err(INVALID.into());
    }
    Ok(())
}
async fn confined(sftp: &RawSftpSession, path: &str) -> Result<FileAttributes> {
    let mut current = String::new();
    let root_attrs = sftp.lstat("/").await.map_err(|_| INVALID)?.attrs;
    if !root_attrs.is_dir() {
        return Err(INVALID.into());
    }
    check_canonical(sftp, "/").await?;
    let mut attrs = root_attrs;
    for part in path
        .trim_start_matches('/')
        .split('/')
        .filter(|part| !part.is_empty())
    {
        if !component(part) || !attrs.is_dir() {
            return Err(INVALID.into());
        }
        current.push('/');
        current.push_str(part);
        attrs = sftp
            .lstat(current.clone())
            .await
            .map_err(|_| INVALID)?
            .attrs;
        if attrs.is_symlink() || !(attrs.is_dir() || attrs.is_regular()) {
            return Err(INVALID.into());
        }
        check_canonical(sftp, &current).await?;
    }
    Ok(attrs)
}
fn version(attrs: &FileAttributes) -> Result<(i64, String)> {
    if !attrs.is_regular() {
        return Err(INVALID.into());
    }
    let size = i64::try_from(attrs.size.ok_or(INVALID)?).map_err(|_| LIMIT)?;
    let mtime = attrs.mtime.ok_or(INVALID)?;
    Ok((size, format!("weak:{size}:{mtime}")))
}
fn verify(attrs: &FileAttributes, file: &Entry) -> Result<()> {
    let (size, revision) = version(attrs)?;
    if size != file.size || revision != file.revision {
        return Err(CHANGED.into());
    }
    Ok(())
}

fn eligible(attrs: &FileAttributes) -> Result<bool> {
    use russh_sftp::protocol::FileMode;
    let mode = FileMode::from_bits_truncate(attrs.permissions.ok_or(INVALID)?);
    if attrs.is_regular() || attrs.is_dir() {
        Ok(true)
    } else if attrs.is_symlink()
        || attrs.is_character()
        || attrs.is_block()
        || attrs.is_fifo()
        || mode == FileMode::SOCK
        || mode == FileMode::NAM
    {
        Ok(false)
    } else {
        Err(INVALID.into())
    }
}

async fn inspect_child(
    sftp: &RawSftpSession,
    child: String,
) -> Result<Option<(String, FileAttributes)>> {
    let attrs = sftp
        .lstat(child.as_str())
        .await
        .map_err(|_| CONNECTION)?
        .attrs;
    if !eligible(&attrs)? {
        return Ok(None);
    }
    check_canonical(sftp, &child).await?;
    Ok(Some((child, attrs)))
}

fn inspect_batch(
    sftp: &RawSftpSession,
    pending: Vec<String>,
) -> impl futures_util::Stream<Item = Result<Option<(String, FileAttributes)>>> + '_ {
    stream::iter(pending)
        .map(move |child| inspect_child(sftp, child))
        .buffered(METADATA_CONCURRENCY)
}

pub(super) async fn list(req: &Request, recursive: bool) -> Result<Vec<Entry>> {
    let exceeded = Arc::new(AtomicBool::new(false));
    let result = list_bounded(req, recursive, exceeded.clone()).await;
    if exceeded.load(Ordering::Acquire) {
        return Err(LIMIT.into());
    }
    result
}

async fn list_bounded(
    req: &Request,
    recursive: bool,
    exceeded: Arc<AtomicBool>,
) -> Result<Vec<Entry>> {
    let (base, root_path) = root(req)?;
    let connection = connect(req, Some(exceeded)).await?;
    let sftp = &connection.sftp;
    let mut queue = VecDeque::from([(root_path, base, 0usize)]);
    let mut directories = 1;
    let mut seen = HashSet::new();
    let mut entries = Vec::new();
    let mut count = 0;
    let mut bytes = 0;
    let mut skipped = 0usize;
    while let Some((path, url, depth)) = queue.pop_front() {
        if !confined(sftp, &path).await?.is_dir() {
            return Err(INVALID.into());
        }
        let handle = sftp
            .opendir(if path.is_empty() {
                "/".to_owned()
            } else {
                path.clone()
            })
            .await
            .map_err(|_| CONNECTION)?
            .handle;
        loop {
            let batch = match sftp.readdir(handle.clone()).await {
                Ok(batch) => batch,
                Err(error) if eof(&error) => break,
                Err(_) => return Err(CONNECTION.into()),
            };
            if batch.files.is_empty() {
                return Err(INVALID.into());
            }
            let mut pending = Vec::with_capacity(batch.files.len());
            for item in batch.files {
                let raw = item.filename.as_bytes();
                count += 1;
                bytes += raw.len() + item.longname.len();
                if count > MAX_ENTRIES || bytes > MAX_BYTES {
                    return Err(LIMIT.into());
                }
                if matches!(raw, b"." | b"..") {
                    continue;
                }
                let Some(name) = listed_name(raw)? else {
                    skipped += 1;
                    continue;
                };
                let child = format!("{path}/{name}");
                bytes += path.len() + url.as_str().len();
                if bytes > MAX_BYTES {
                    return Err(LIMIT.into());
                }
                if !seen.insert(child.clone()) {
                    return Err(INVALID.into());
                }
                pending.push(child);
            }
            // Only independent siblings overlap. No task survives cancellation or
            // the first error; request IDs and the read budget belong to one session.
            let mut metadata = inspect_batch(sftp, pending);
            while let Some(result) = metadata.next().await {
                let Some((child, attrs)) = result? else {
                    continue;
                };
                let (_, name) = child.rsplit_once('/').ok_or(INVALID)?;
                let mut child_url = url.clone();
                child_url
                    .path_segments_mut()
                    .map_err(|_| INVALID)?
                    .pop_if_empty()
                    .push(name);
                if attrs.is_dir() {
                    if recursive {
                        directories += 1;
                        if depth >= MAX_DEPTH || directories > MAX_DIRS {
                            return Err(LIMIT.into());
                        }
                        child_url.path_segments_mut().map_err(|_| INVALID)?.push("");
                        queue.push_back((child, child_url, depth + 1));
                    }
                } else {
                    let (size, revision) = version(&attrs)?;
                    entries.push(Entry {
                        name: name.into(),
                        url: child_url.into(),
                        size,
                        revision,
                        identity: format!("path:{child}"),
                        nested: depth > 0,
                    });
                }
            }
        }
        sftp.close(handle).await.map_err(|_| CONNECTION)?;
        if !confined(sftp, &path).await?.is_dir() {
            return Err(INVALID.into());
        }
    }
    if skipped > 0 {
        tracing::warn!(skipped, "SFTP listing skipped unsupported names");
    }
    Ok(entries)
}

fn file_path(req: &Request, target: &str) -> Result<String> {
    let (base, _) = root(req)?;
    let url = Url::parse(target).map_err(|_| INVALID)?;
    if url.as_str() != target
        || url.scheme() != base.scheme()
        || url.host_str() != base.host_str()
        || url.port() != base.port()
        || !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.path().starts_with(base.path())
        || url.path().ends_with('/')
    {
        return Err(INVALID.into());
    }
    decode_path(&url)
}

pub(super) async fn lookup(req: &Request, target: &str) -> Result<Entry> {
    let path = file_path(req, target)?;
    let relative = target.strip_prefix(&req.root).ok_or(INVALID)?;
    let connection = connect(req, None).await?;
    let (size, revision) = version(&confined(&connection.sftp, &path).await?)?;
    Ok(Entry {
        name: path.rsplit_once('/').ok_or(INVALID)?.1.into(),
        url: target.into(),
        size,
        revision,
        identity: format!("path:{path}"),
        nested: relative.contains('/'),
    })
}

pub(super) async fn transfer(
    req: &Request,
    file: &Entry,
    offset: u64,
    tx: Sender<Bytes>,
) -> Result<()> {
    if req.fingerprint.is_none() {
        return Err("sftpHostKeyRequired".into());
    }
    if offset != 0 {
        return Err("remoteRestartRequired".into());
    }
    let path = file_path(req, &file.url)?;
    let work = async {
        let connection = connect(req, None).await?;
        let sftp = &connection.sftp;
        verify(&confined(sftp, &path).await?, file)?;
        let handle = sftp
            .open(path.clone(), OpenFlags::READ, FileAttributes::default())
            .await
            .map_err(|_| CONNECTION)?
            .handle;
        verify(
            &sftp
                .fstat(handle.clone())
                .await
                .map_err(|_| CONNECTION)?
                .attrs,
            file,
        )?;
        let size = u64::try_from(file.size).map_err(|_| INVALID)?;
        let mut position = 0;
        while position < size {
            let data = sftp
                .read(
                    handle.clone(),
                    position,
                    (size - position).min(32 * 1024) as u32,
                )
                .await
                .map_err(|_| CHANGED)?
                .data;
            if data.is_empty() || data.len() as u64 > (size - position).min(32 * 1024) {
                return Err(CHANGED.into());
            }
            position += data.len() as u64;
            if tx.send(Bytes::from(data)).await.is_err() {
                return Ok(());
            }
        }
        match sftp.read(handle.clone(), size, 1).await {
            Err(error) if eof(&error) => {}
            _ => return Err(CHANGED.into()),
        }
        verify(
            &sftp
                .fstat(handle.clone())
                .await
                .map_err(|_| CONNECTION)?
                .attrs,
            file,
        )?;
        verify(&confined(sftp, &path).await?, file)?;
        sftp.close(handle).await.map_err(|_| CONNECTION)?;
        Ok(())
    };
    tokio::select! { result = work => result, _ = tx.closed() => Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn unknown_types_are_not_silently_filtered_as_special_files() {
        let mut attrs = FileAttributes {
            size: Some(10),
            mtime: Some(5),
            ..Default::default()
        };
        assert_eq!(eligible(&attrs), Err(INVALID.into()));
        attrs.permissions = Some(0o644);
        assert_eq!(eligible(&attrs), Err(INVALID.into()));
        attrs.set_symlink(true);
        assert_eq!(eligible(&attrs), Ok(false));
        attrs.set_regular(true);
        assert_eq!(eligible(&attrs), Ok(true));
    }

    #[test]
    fn unsupported_names_are_skipped_but_traversal_rejects_the_listing() {
        for name in [&b"backup-10:00.tar.gz"[..], b"a%20b", b"a\\b", b"\xff.bin"] {
            assert_eq!(listed_name(name), Ok(None));
        }
        assert_eq!(listed_name(b"ok.bin"), Ok(Some("ok.bin")));
        for name in [&b""[..], b"a/b", b"/", b"../a"] {
            assert!(listed_name(name).is_err());
        }
    }

    #[tokio::test]
    async fn sibling_checks_pipeline_and_reject_missing_type_out_of_order() -> io::Result<()> {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (client, mut peer) = tokio::io::duplex(512);
        let sftp = RawSftpSession::new(client);
        let server = async {
            let mut init = [0; 9];
            peer.read_exact(&mut init).await?;
            assert_eq!(init, [0, 0, 0, 5, 1, 0, 0, 0, 3]);
            peer.write_all(&[0, 0, 0, 5, 2, 0, 0, 0, 3]).await?;
            // A pipelined server waits for both LSTAT requests, then replies in
            // reverse order: second file has no type, first is a symlink.
            let mut ids = [0; 2];
            for id in &mut ids {
                let len = peer.read_u32().await?;
                assert_eq!(peer.read_u8().await?, 7);
                *id = peer.read_u32().await?;
                let mut path = vec![0; (len - 5) as usize];
                peer.read_exact(&mut path).await?;
            }
            for (id, mode) in [(ids[1], None), (ids[0], Some(0o120777))] {
                peer.write_u32(if mode.is_some() { 13 } else { 9 }).await?;
                peer.write_u8(105).await?;
                peer.write_u32(id).await?;
                peer.write_u32(if mode.is_some() { 4 } else { 0 }).await?;
                if let Some(mode) = mode {
                    peer.write_u32(mode).await?;
                }
            }
            Ok::<(), io::Error>(())
        };
        let scan = async {
            sftp.init().await.unwrap();
            let mut metadata = inspect_batch(&sftp, vec!["/link".into(), "/unknown".into()]);
            assert!(matches!(metadata.next().await, Some(Ok(None))));
            assert!(matches!(metadata.next().await, Some(Err(error)) if error == INVALID));
        };
        let (response, ()) =
            tokio::time::timeout(Duration::from_secs(2), async { tokio::join!(server, scan) })
                .await
                .unwrap();
        response
    }

    #[tokio::test]
    async fn listing_budget_includes_discarded_payload_across_reads() -> io::Result<()> {
        use tokio::io::AsyncReadExt;
        let exceeded = Arc::new(AtomicBool::new(false));
        let mut stream = ListingStream {
            inner: &b"firstsecondextra"[..],
            remaining: 11,
            exceeded: exceeded.clone(),
        };
        let mut first = [0; 5];
        let mut second = [0; 6];
        stream.read_exact(&mut first).await?;
        stream.read_exact(&mut second).await?;
        assert!(!exceeded.load(Ordering::Acquire));
        assert_eq!(
            stream.read_u8().await.unwrap_err().kind(),
            io::ErrorKind::InvalidData
        );
        assert!(exceeded.load(Ordering::Acquire));
        Ok(())
    }

    #[test]
    fn rejects_encoded_escapes_and_ambiguous_paths() {
        for path in ["/a%2fb", "/a%5cb", "/a%252fb", "/a%00b", "/a//b", "/a:b"] {
            assert!(decode_path(&Url::parse(&format!("sftp://host{path}")).unwrap()).is_err());
        }
        assert_eq!(
            decode_path(&Url::parse("sftp://host/a%20b/c").unwrap()).unwrap(),
            "/a b/c"
        );
    }
    #[tokio::test]
    async fn probe_and_changed_pin_reject_the_host_before_authentication() {
        use russh::client::Handler;
        let public = russh::keys::parse_public_key_base64(
            "AAAAC3NzaC1lZDI1NTE5AAAAILagOJFgwaMNhBWQINinKOXmqS4Gh5NgxgriXwdOoINJ",
        )
        .unwrap();
        let key = PublicKeyOrCertificate::from(public);
        let pin = "SHA256:ldyiXa1JQakitNU5tErauu8DvWQ1dZ7aXu+rm7KQuog";
        let mut handler = HostKey {
            expected: None,
            observed: Arc::default(),
        };
        assert!(!handler.check_server_key(&key).await.unwrap());
        assert_eq!(handler.observed.lock().unwrap().as_ref().unwrap().1, pin);
        handler.expected = Some(pin[..pin.len() - 1].into());
        assert!(!handler.check_server_key(&key).await.unwrap());
        handler.expected = Some(pin.into());
        assert!(handler.check_server_key(&key).await.unwrap());
    }
    #[tokio::test]
    async fn missing_pin_precedes_network_and_password() {
        let req = Request {
            root: "sftp://127.0.0.1:1/".into(),
            proxy: None,
            login: Some(("user".into(), "secret".into())),
            fingerprint: None,
            auto: None,
        };
        assert!(matches!(list(&req, false).await, Err(error) if error == "sftpHostKeyRequired"));
    }
}
