//! Async tunnels retain cancellation during proxy DNS, authentication and CONNECT.
use std::{
    io::{self, Read, Write},
    net::{IpAddr, SocketAddr},
    pin::Pin,
    sync::Arc,
    task::{Context, Poll, ready},
    time::Duration,
};

use base64::{Engine, engine::general_purpose::STANDARD};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::{TcpStream, ToSocketAddrs, lookup_host},
};

use super::Request;
use crate::proxy_config::{ProxyConfig, ProxyType, host_matches_no_proxy};

const CONNECTION: &str = "remoteConnection";
pub(super) const PROXY_AUTH: &str = "remoteProxyAuth";
/// 建连上限；系统默认的等待太长，自动代理模式来不及换线路。
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
type Result<T, E = String> = std::result::Result<T, E>;

pub(super) trait Stream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> Stream for T {}

fn proxy<'a>(req: &'a Request, host: &str) -> Option<&'a ProxyConfig> {
    req.proxy
        .as_ref()
        .filter(|p| p.is_active() && !host_matches_no_proxy(host, &p.no_proxy_list))
}

pub(super) fn endpoint<'a>(req: &'a Request, host: &'a str, port: u16) -> Result<(&'a str, u16)> {
    match proxy(req, host) {
        Some(p) if p.host.is_empty() || p.port == 0 => Err(CONNECTION.into()),
        Some(p) => Ok((p.host.trim_matches(['[', ']']), p.port)),
        None => Ok((host, port)),
    }
}

pub(super) async fn dial(peer: impl ToSocketAddrs) -> io::Result<TcpStream> {
    tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(peer)).await?
}

pub(super) async fn tunnel(
    socket: TcpStream,
    req: &Request,
    host: &str,
    port: u16,
) -> Result<Box<dyn Stream>> {
    let Some(p) = proxy(req, host) else {
        return Ok(Box::new(socket));
    };
    let mut stream: Box<dyn Stream> = if p.proxy_type == ProxyType::Https {
        let mut tls = Tls::new(socket, &p.host)?;
        std::future::poll_fn(|cx| tls.handshake(cx))
            .await
            .map_err(|_| "remoteTls")?;
        Box::new(tls)
    } else {
        Box::new(socket)
    };
    match p.proxy_type {
        ProxyType::Socks4 | ProxyType::Socks4a => socks4(&mut stream, p, host, port).await,
        ProxyType::Socks5 => socks5(&mut stream, p, host, port).await,
        ProxyType::Http | ProxyType::Https => http(&mut stream, p, host, port).await,
    }
    .map_err(proxy_error)?;
    Ok(stream)
}

fn invalid() -> io::Error {
    io::ErrorKind::InvalidData.into()
}

fn proxy_error(error: io::Error) -> &'static str {
    if error.kind() == io::ErrorKind::PermissionDenied {
        PROXY_AUTH
    } else {
        CONNECTION
    }
}

async fn socks4(s: &mut dyn Stream, p: &ProxyConfig, host: &str, port: u16) -> io::Result<()> {
    let remote = p.proxy_type == ProxyType::Socks4a;
    if p.username.contains('\0') || !host.is_ascii() || host.contains('\0') {
        return Err(invalid());
    }
    let ip = if remote {
        [0, 0, 0, 1]
    } else {
        lookup_host((host, port))
            .await?
            .find_map(|addr| match addr {
                SocketAddr::V4(v4) => Some(v4.ip().octets()),
                SocketAddr::V6(_) => None,
            })
            .ok_or_else(invalid)?
    };
    let mut request = vec![4, 1];
    request.extend_from_slice(&port.to_be_bytes());
    request.extend_from_slice(&ip);
    request.extend_from_slice(p.username.as_bytes());
    request.push(0);
    if remote {
        request.extend_from_slice(host.as_bytes());
        request.push(0);
    }
    s.write_all(&request).await?;
    let mut reply = [0; 8];
    s.read_exact(&mut reply).await?;
    if reply[..2] != [0, 90] {
        return Err(invalid());
    }
    Ok(())
}

async fn socks5(s: &mut dyn Stream, p: &ProxyConfig, host: &str, port: u16) -> io::Result<()> {
    let auth = !p.username.is_empty();
    s.write_all(if auth { &[5, 2, 0, 2] } else { &[5, 1, 0] })
        .await?;
    let mut method = [0; 2];
    s.read_exact(&mut method).await?;
    match method {
        [5, 0] => {}
        [5, 2] if auth => {
            let mut login = vec![1];
            for field in [&p.username, &p.password] {
                login.push(u8::try_from(field.len()).map_err(|_| invalid())?);
                login.extend_from_slice(field.as_bytes());
            }
            s.write_all(&login).await?;
            s.read_exact(&mut method).await?;
            if method != [1, 0] {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
        }
        _ => return Err(invalid()),
    }
    let mut request = vec![5, 1, 0];
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => {
            request.push(1);
            request.extend_from_slice(&ip.octets());
        }
        Ok(IpAddr::V6(ip)) => {
            request.push(4);
            request.extend_from_slice(&ip.octets());
        }
        Err(_) => {
            request.push(3);
            request.push(u8::try_from(host.len()).map_err(|_| invalid())?);
            request.extend_from_slice(host.as_bytes());
        }
    }
    request.extend_from_slice(&port.to_be_bytes());
    s.write_all(&request).await?;
    let mut header = [0; 4];
    s.read_exact(&mut header).await?;
    if header[..3] != [5, 0, 0] {
        return Err(invalid());
    }
    let len = match header[3] {
        1 => 4,
        4 => 16,
        3 => usize::from(s.read_u8().await?),
        _ => return Err(invalid()),
    };
    s.read_exact(&mut [0; 257][..len + 2]).await?;
    Ok(())
}

async fn http(s: &mut dyn Stream, p: &ProxyConfig, host: &str, port: u16) -> io::Result<()> {
    let target = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let mut request = format!("CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n");
    if !p.username.is_empty() {
        request.push_str("Proxy-Authorization: Basic ");
        STANDARD.encode_string(format!("{}:{}", p.username, p.password), &mut request);
        request.push_str("\r\n");
    }
    request.push_str("\r\n");
    s.write_all(request.as_bytes()).await?;
    s.flush().await?;
    // Do not consume an SSH greeting coalesced with the CONNECT response.
    let mut response = Vec::with_capacity(256);
    while !response.ends_with(b"\r\n\r\n") {
        if response.len() >= 64 * 1024 {
            return Err(invalid());
        }
        response.push(s.read_u8().await?);
    }
    let mut fields = response.split(|b| *b == b' ' || *b == b'\r');
    let version = fields.next().ok_or_else(invalid)?;
    if version != b"HTTP/1.0" && version != b"HTTP/1.1" {
        return Err(invalid());
    }
    match fields.next() {
        Some(b"200") => Ok(()),
        Some(b"407") => Err(io::ErrorKind::PermissionDenied.into()),
        _ => Err(invalid()),
    }
}

// rustls owns the TLS buffers. Drive them on actual socket readiness instead of
// blocking a worker or leaving a detached forwarding task after cancellation.
struct Tls {
    socket: TcpStream,
    client: rustls::ClientConnection,
}
struct Nonblocking<'a>(&'a TcpStream);
impl Read for Nonblocking<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.try_read(buf)
    }
}
impl Write for Nonblocking<'_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0.try_write(buf)
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
impl Tls {
    fn new(socket: TcpStream, host: &str) -> Result<Self> {
        let config = crate::tls::client_config(crate::tls::HttpVersion::Http1, false)
            .map_err(|_| "remoteTls")?;
        let name =
            rustls::pki_types::ServerName::try_from(host.trim_matches(['[', ']']).to_owned())
                .map_err(|_| "remoteTls")?;
        let client =
            rustls::ClientConnection::new(Arc::new(config), name).map_err(|_| "remoteTls")?;
        Ok(Self { socket, client })
    }
    fn handshake(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        while self.client.is_handshaking() {
            ready!(self.drain(cx))?;
            ready!(self.receive(cx))?;
        }
        self.drain(cx)
    }
    fn drain(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        while self.client.wants_write() {
            ready!(self.socket.poll_write_ready(cx))?;
            match self.client.write_tls(&mut Nonblocking(&self.socket)) {
                Ok(0) => return Poll::Ready(Err(io::ErrorKind::WriteZero.into())),
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                Err(e) => return Poll::Ready(Err(e)),
            }
        }
        Poll::Ready(Ok(()))
    }
    fn receive(&mut self, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        loop {
            ready!(self.socket.poll_read_ready(cx))?;
            match self.client.read_tls(&mut Nonblocking(&self.socket)) {
                Ok(0) => return Poll::Ready(Err(io::ErrorKind::UnexpectedEof.into())),
                Ok(_) => {
                    self.client.process_new_packets().map_err(|_| invalid())?;
                    return Poll::Ready(Ok(()));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
                Err(e) => return Poll::Ready(Err(e)),
            }
        }
    }
}
impl AsyncRead for Tls {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        loop {
            ready!(self.drain(cx))?;
            match self.client.reader().read(buf.initialize_unfilled()) {
                Ok(n) => {
                    buf.advance(n);
                    return Poll::Ready(Ok(()));
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => ready!(self.receive(cx))?,
                Err(e) => return Poll::Ready(Err(e)),
            }
        }
    }
}
impl AsyncWrite for Tls {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        ready!(self.drain(cx))?;
        let n = self.client.writer().write(buf)?;
        if let Poll::Ready(Err(error)) = self.drain(cx) {
            return Poll::Ready(Err(error));
        }
        Poll::Ready(Ok(n))
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.drain(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.client.send_close_notify();
        ready!(self.drain(cx))?;
        Pin::new(&mut self.socket).poll_shutdown(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy_config::ProxyMode;

    #[test]
    fn invalid_manual_proxy_fails_closed_and_no_proxy_bypasses() {
        let mut req = Request {
            root: "sftp://example.org/".into(),
            login: None,
            fingerprint: None,
            auto: None,
            proxy: Some(ProxyConfig {
                mode: ProxyMode::Manual,
                host: "proxy.example".into(),
                port: 8080,
                no_proxy_list: "direct.example".into(),
                ..Default::default()
            }),
        };
        assert_eq!(
            endpoint(&req, "example.org", 22).unwrap(),
            ("proxy.example", 8080)
        );
        assert_eq!(
            endpoint(&req, "direct.example", 990).unwrap(),
            ("direct.example", 990)
        );
        req.proxy.as_mut().unwrap().port = 0;
        assert!(endpoint(&req, "example.org", 22).is_err());
    }

    #[tokio::test]
    async fn connect_distinguishes_proxy_auth_from_network_rejection() -> io::Result<()> {
        for (code, expected) in [(407, PROXY_AUTH), (403, CONNECTION), (502, CONNECTION)] {
            let (mut client, mut server) = tokio::io::duplex(256);
            let reply = format!("HTTP/1.1 {code} sensitive reply\r\n\r\n");
            server.write_all(reply.as_bytes()).await?;
            let error = http(&mut client, &ProxyConfig::default(), "example.org", 22)
                .await
                .unwrap_err();
            assert_eq!(proxy_error(error), expected);
        }
        Ok(())
    }

    #[tokio::test]
    async fn http_connect_preserves_coalesced_server_banner() -> io::Result<()> {
        let (mut client, mut server) = tokio::io::duplex(256);
        server
            .write_all(b"HTTP/1.1 200 Connection established\r\n\r\nSSH-2.0-host\r\n")
            .await?;
        http(&mut client, &ProxyConfig::default(), "example.org", 22).await?;
        let mut banner = [0; 14];
        client.read_exact(&mut banner).await?;
        assert_eq!(&banner, b"SSH-2.0-host\r\n");
        Ok(())
    }
}
