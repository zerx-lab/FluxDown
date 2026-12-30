//! Read-only FTPS. No command (especially PASS), peer reply or tunnel error is logged.

mod transport;

#[cfg(test)]
mod tests;

use std::io::{BufReader, Read, Write};

use bytes::Bytes;
use tokio::sync::mpsc::Sender;
use tokio_util::sync::CancellationToken;
use url::Url;

use super::tunnel::PROXY_AUTH;
use super::{Entry, Request};
use crate::ftp_downloader::{listing, url_decode};
use listing::{Control, Listing};
use transport::{Channel, Endpoint};

const INVALID: &str = "remoteUnsafe";
const CONNECTION: &str = "remoteConnection";
const TLS: &str = "remoteTls";
const CANCELLED: &str = "remoteCancelled";
const CHANGED: &str = "remoteChanged";
const AUTH: &str = "remoteAuth";
type Outcome<T> = Result<T, &'static str>;

fn directory(raw: &str) -> Outcome<Url> {
    let (authority, path) = raw
        .strip_prefix("ftps://")
        .and_then(|s| s.split_once('/'))
        .ok_or(INVALID)?;
    if raw.len() > listing::MAX_DIRECTORY_URL
        || !raw.ends_with('/')
        || authority.is_empty()
        || authority.contains(['@', '%'])
        || raw.contains(['?', '#', '\\'])
        || raw.chars().any(char::is_control)
        || path
            .split_terminator('/')
            .any(|part| !listing::safe_component(&url_decode(part)))
    {
        return Err(INVALID);
    }
    let root = Url::parse(raw).map_err(|_| INVALID)?;
    if root.as_str() != raw || root.host_str().is_none() || root.port() == Some(0) {
        return Err(INVALID);
    }
    Ok(root)
}

struct Target {
    url: String,
    parent: String,
}

impl Target {
    fn new(req: &Request, url: &str) -> Outcome<Self> {
        let parent = listing::validated_parent(directory(&req.root)?, url, true).ok_or(INVALID)?;
        Ok(Self {
            url: url.into(),
            parent,
        })
    }

    // MLSD lists a directory, but only the next component may consume the
    // traversal budget or trigger fallback SIZE/MDTM commands.
    fn line<'a>(&self, base: &Url, text: &'a str) -> Outcome<&'a str> {
        let segment = self
            .url
            .strip_prefix(base.as_str().trim_end_matches('/'))
            .and_then(|tail| tail.strip_prefix('/'))
            .and_then(|tail| tail.split('/').next())
            .ok_or(INVALID)?;
        let name = url_decode(segment);
        let mut matches = text
            .lines()
            .filter(|line| line.split_once(' ').is_some_and(|(_, part)| part == name));
        let line = matches.next().ok_or(CHANGED)?;
        if matches.next().is_some() {
            return Err(INVALID);
        }
        Ok(line)
    }
}

/// A transfer replays the same MLSD walk as discovery, but visits only the
/// requested branch. Lexical containment alone cannot detect replaced parents.
fn walk(
    root: Url,
    recursive: bool,
    target: Option<&str>,
    mut visit: impl FnMut(&mut Listing, &Url, usize, &mut usize) -> Outcome<()>,
) -> Outcome<Vec<Entry>> {
    let mut tree = Listing::new(recursive || target.is_some_and(|parent| parent != root.as_str()));
    tree.pending.push_back((root, 0));
    let mut remaining = listing::MAX_BYTES;
    while let Some((base, depth)) = tree.pending.pop_front() {
        visit(&mut tree, &base, depth, &mut remaining)?;
        if let Some(parent) = target {
            if base.as_str() == parent {
                return Ok(tree.entries);
            }
            tree.entries.clear();
            // Only explicit MLSD directories enter `pending`; never synthesize
            // the next path from the stored URL when a component disappears.
            tree.pending.retain(|(child, _)| {
                parent
                    .strip_prefix(child.as_str())
                    .is_some_and(|tail| tail.is_empty() || tail.starts_with('/'))
            });
            if tree.pending.len() != 1 {
                return Err(CHANGED);
            }
        }
    }
    Ok(tree.entries)
}

struct Session {
    endpoint: Endpoint,
    control: BufReader<Channel>,
}

impl Session {
    fn connect(endpoint: Endpoint, login: Option<(String, String)>) -> Outcome<Self> {
        let (user, password) = login
            .as_ref()
            .map_or(("anonymous", "anonymous@"), |(u, p)| {
                (u.as_str(), p.as_str())
            });
        if user.is_empty() || user.chars().chain(password.chars()).any(char::is_control) {
            return Err(AUTH);
        }
        let mut endpoint = endpoint;
        let socket = endpoint.control()?;
        let socket = if endpoint.port == 990 {
            socket
        } else {
            let mut plain = BufReader::new(socket);
            if Control::read_reply(&mut plain)?.0 != 220 {
                return Err(CONNECTION);
            }
            plain
                .get_mut()
                .write_all(b"AUTH TLS\r\n")
                .map_err(|_| CONNECTION)?;
            plain.get_mut().flush().map_err(|_| CONNECTION)?;
            if Control::read_reply(&mut plain)?.0 != 234 || !plain.buffer().is_empty() {
                return Err(TLS);
            }
            plain.into_inner()
        };
        let control = BufReader::new(endpoint.secure(socket)?);
        let mut session = Self { endpoint, control };
        if session.endpoint.port == 990 && Control::read_reply(&mut session.control)?.0 != 220 {
            return Err(CONNECTION);
        }
        let mut status = session.command(format_args!("USER {user}"))?.0;
        if status == 331 {
            status = session.command(format_args!("PASS {password}"))?.0;
        }
        if status != 230 {
            return Err(AUTH);
        }
        for command in ["PBSZ 0", "PROT P", "TYPE I"] {
            if session.command(format_args!("{command}"))?.0 != 200 {
                return Err(TLS);
            }
        }
        Ok(session)
    }

    fn command(&mut self, command: std::fmt::Arguments<'_>) -> Outcome<(u16, String)> {
        let stream = self.control.get_mut();
        write!(stream, "{command}\r\n").map_err(|_| CONNECTION)?;
        stream.flush().map_err(|_| CONNECTION)?;
        Control::read_reply(&mut self.control)
    }

    fn receive<T>(
        &mut self,
        command: std::fmt::Arguments<'_>,
        read: impl FnOnce(&mut Channel) -> Outcome<T>,
    ) -> Outcome<T> {
        let port = Control::negotiate_port(|cmd| self.command(format_args!("{cmd}")))?;
        let socket = self.endpoint.data(port)?;
        if !matches!(self.command(command)?.0, 125 | 150) {
            return Err(CHANGED);
        }
        let mut data = self.endpoint.secure(socket)?;
        let result = read(&mut data)?;
        data.conn.send_close_notify();
        data.flush().map_err(|_| CONNECTION)?;
        drop(data);
        if !matches!(Control::read_reply(&mut self.control)?.0, 226 | 250) {
            return Err(CONNECTION);
        }
        Ok(result)
    }

    fn scan(&mut self, root: Url, recursive: bool, target: Option<&Target>) -> Outcome<Vec<Entry>> {
        let parent = target.map(|target| target.parent.as_str());
        walk(root, recursive, parent, |tree, base, depth, remaining| {
            let path = url_decode(base.path());
            let text = self.receive(format_args!("MLSD {path}"), |data| {
                listing::read_listing(data, remaining)
            })?;
            let listing = match target {
                Some(target) => target.line(base, &text)?,
                None => &text,
            };
            tree.parse_listing(base, depth, &path, listing, |cmd, path| {
                let (status, value) = self.command(format_args!("{cmd} {path}"))?;
                if status != 213 {
                    return Err(CHANGED);
                }
                Ok(value)
            })
        })
    }
}

async fn run<T: Send + 'static>(
    req: &Request,
    operation: impl FnOnce(Session, Url, CancellationToken) -> Outcome<T> + Send + 'static,
) -> Result<T, String> {
    let root = directory(&req.root)?;
    let route = Request {
        auto: None,
        root: req.root.clone(),
        proxy: req.proxy.clone(),
        login: None,
        fingerprint: None,
    };
    let login = req.login.clone();
    let cancel = CancellationToken::new();
    let _guard = cancel.clone().drop_guard();
    tokio::task::spawn_blocking(move || {
        let endpoint = Endpoint::new(&root, route, cancel.clone())?;
        let session = Session::connect(endpoint, login)?;
        operation(session, root, cancel)
    })
    .await
    .map_err(|err| {
        if err.is_cancelled() {
            CANCELLED
        } else {
            CONNECTION
        }
    })?
    .map_err(|err| match err {
        listing::LIMIT => "remoteLimit",
        listing::CONNECTION => CONNECTION,
        AUTH | CHANGED | CONNECTION | CANCELLED | TLS | PROXY_AUTH => err,
        _ => INVALID,
    })
    .map_err(String::from)
}

pub(super) async fn list(req: &Request, recursive: bool) -> Result<Vec<Entry>, String> {
    run(req, move |mut session, root, _| {
        let mut entries = session.scan(root, recursive, None)?;
        entries.sort_unstable_by(|a, b| a.url.cmp(&b.url));
        Ok(entries)
    })
    .await
}

pub(super) async fn lookup(req: &Request, url: &str) -> Result<Entry, String> {
    let target = Target::new(req, url)?;
    run(req, move |mut session, root, _| {
        session
            .scan(root, false, Some(&target))?
            .pop()
            .ok_or(CHANGED)
    })
    .await
}

pub(super) async fn transfer(
    req: &Request,
    file: &Entry,
    offset: u64,
    tx: Sender<Bytes>,
) -> Result<(), String> {
    // MLSD Unique identifies an object, not its contents; even a fractional
    // Modify timestamp plus length is not a strong validator for REST.
    if offset != 0 {
        return Err("remoteRestartRequired".into());
    }
    let target = Target::new(req, &file.url)?;
    let path = url_decode(Url::parse(&file.url).map_err(|_| INVALID)?.path());
    let mut remaining = u64::try_from(file.size).map_err(|_| CHANGED)?;
    let revision = file.revision.clone();
    let identity = file.identity.clone();
    let size = file.size;
    let verify = move |session: &mut Session, root| {
        if session
            .scan(root, false, Some(&target))?
            .iter()
            .any(|current| {
                current.url == target.url
                    && current.size == size
                    && current.revision == revision
                    && current.identity == identity
            })
        {
            Ok(())
        } else {
            Err(CHANGED)
        }
    };
    let watch = tx.clone();
    tokio::select! {
        biased;
        () = watch.closed() => Err(CANCELLED.into()),
        result = run(req, move |mut session, root, cancel| {
            verify(&mut session, root.clone())?;
            session.receive(format_args!("RETR {path}"), |stream| {
                let runtime = tokio::runtime::Handle::current();
                while remaining > 0 {
                    let mut chunk = vec![0; remaining.min(64 * 1024) as usize];
                    stream.read_exact(&mut chunk).map_err(|_| CONNECTION)?;
                    remaining -= chunk.len() as u64;
                    runtime.block_on(async {
                        tokio::select! {
                            biased;
                            () = cancel.cancelled() => Err(CANCELLED),
                            result = tx.send(Bytes::from(chunk)) => result.map_err(|_| CANCELLED),
                        }
                    })?;
                }
                if stream.read(&mut [0]).map_err(|_| CONNECTION)? != 0 {
                    return Err(CHANGED);
                }
                Ok(())
            })?;
            verify(&mut session, root)
        }) => result,
    }
}
