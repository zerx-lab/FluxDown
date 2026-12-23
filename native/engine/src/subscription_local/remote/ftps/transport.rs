//! Bridge the synchronous rustls / RFC 3659 reader to cancellable Tokio sockets.

use std::io::{self, Read, Write};
use std::net::SocketAddr;
use std::sync::Arc;

use rustls::pki_types::ServerName;
use rustls::{ClientConfig, ClientConnection, StreamOwned};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::runtime::Handle;
use tokio_util::sync::CancellationToken;
use url::Url;

use super::super::tunnel::{Stream, endpoint, tunnel};
use super::{AUTH, CANCELLED, CONNECTION, INVALID, Outcome, Request, TLS};
use crate::tls::{HttpVersion, client_config};

pub(super) struct Tunnel {
    socket: Box<dyn Stream>,
    cancel: CancellationToken,
}

fn wait<T>(
    cancel: &CancellationToken,
    operation: impl Future<Output = io::Result<T>>,
) -> io::Result<T> {
    Handle::current().block_on(async {
        tokio::select! {
            biased;
            () = cancel.cancelled() => Err(io::ErrorKind::ConnectionAborted.into()),
            result = operation => result,
        }
    })
}

impl Read for Tunnel {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        wait(&self.cancel, self.socket.read(buf))
    }
}

impl Write for Tunnel {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        wait(&self.cancel, self.socket.write(buf))
    }

    fn flush(&mut self) -> io::Result<()> {
        wait(&self.cancel, self.socket.flush())
    }
}

pub(super) type Channel = StreamOwned<ClientConnection, Tunnel>;

pub(super) struct Endpoint {
    host: String,
    pub(super) port: u16,
    route: Request,
    peer: Option<SocketAddr>,
    tls: Arc<ClientConfig>,
    cancel: CancellationToken,
}

impl Endpoint {
    pub(super) fn new(root: &Url, route: Request, cancel: CancellationToken) -> Outcome<Self> {
        let host = root.host_str().ok_or(INVALID)?.trim_matches(['[', ']']);
        // Share only this session's resumption cache (some FTPS servers require
        // data-channel session reuse). Never advertise HTTP ALPN to FTP peers.
        let mut config = client_config(HttpVersion::Http1, false).map_err(|_| TLS)?;
        config.alpn_protocols.clear();
        Ok(Self {
            host: host.to_owned(),
            port: root.port().unwrap_or(21),
            route,
            peer: None,
            tls: Arc::new(config),
            cancel,
        })
    }

    pub(super) fn control(&mut self) -> Outcome<Tunnel> {
        self.connect(self.port)
    }

    pub(super) fn data(&mut self, port: u16) -> Outcome<Tunnel> {
        self.connect(port)
    }

    fn connect(&mut self, port: u16) -> Outcome<Tunnel> {
        if self.cancel.is_cancelled() {
            return Err(CANCELLED);
        }
        let (host, routed_port) =
            endpoint(&self.route, &self.host, port).map_err(|_| CONNECTION)?;
        // Pin data connections to the control peer (or the same proxy). Only
        // the port can change. No PASV host or second direct DNS resolution.
        let tcp = if let Some(mut peer) = self.peer {
            peer.set_port(routed_port);
            wait(&self.cancel, TcpStream::connect(peer))
        } else {
            wait(&self.cancel, TcpStream::connect((host, routed_port)))
        }
        .map_err(|_| CONNECTION)?;
        self.peer = Some(tcp.peer_addr().map_err(|_| CONNECTION)?);
        tcp.set_nodelay(true).map_err(|_| CONNECTION)?;
        let socket = Handle::current().block_on(async {
            tokio::select! {
                biased;
                () = self.cancel.cancelled() => Err(CANCELLED),
                result = tunnel(tcp, &self.route, &self.host, port) => {
                    result.map_err(|err| match err.as_str() {
                        TLS => TLS,
                        AUTH => AUTH,
                        _ => CONNECTION,
                    })
                }
            }
        })?;
        Ok(Tunnel {
            socket,
            cancel: self.cancel.clone(),
        })
    }

    pub(super) fn secure(&self, mut tunnel: Tunnel) -> Outcome<Channel> {
        let name = ServerName::try_from(self.host.as_str())
            .map_err(|_| INVALID)?
            .to_owned();
        let mut conn = ClientConnection::new(self.tls.clone(), name).map_err(|_| TLS)?;
        conn.complete_io(&mut tunnel).map_err(|_| TLS)?;
        if conn.is_handshaking() {
            return Err(TLS);
        }
        Ok(StreamOwned::new(conn, tunnel))
    }
}
