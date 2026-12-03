//! 本机 SOCKS5 出口：引擎的 HTTP / FTP / HLS 下载与探测请求都经它发出，连接期校验由它统一执行。
//!
//! 引擎没有暴露 DNS / 连接钩子，但它支持下载代理。worker 把全局代理固定为本监听器的
//! `socks5h://`：域名交给这里解析，解析结果剔除 [`Policy::source_allows`] 拒绝的地址后，
//! 只连放行的 IP；重定向每一跳、IP 字面量主机都会再次经过这里，因此没有绕过路径。
//! 只监听 `127.0.0.1`，不做认证。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;

use crate::ssrf::Policy;

const SOCKS_VERSION: u8 = 5;
const CMD_CONNECT: u8 = 1;
const ATYP_IPV4: u8 = 1;
const ATYP_DOMAIN: u8 = 3;
const ATYP_IPV6: u8 = 4;
const REPLY_OK: u8 = 0;
const REPLY_NOT_ALLOWED: u8 = 2;
const REPLY_HOST_UNREACHABLE: u8 = 4;
const REPLY_REFUSED: u8 = 5;
const REPLY_COMMAND_UNSUPPORTED: u8 = 7;
const REPLY_ATYP_UNSUPPORTED: u8 = 8;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(10);

/// 已启动的监听器。
pub struct SocksEgress {
    addr: SocketAddr,
    denied: Arc<AtomicU64>,
}

impl SocksEgress {
    /// 绑定 `127.0.0.1:0` 并在后台接受连接，直到 `cancel` 触发。
    ///
    /// # Errors
    /// 绑定本机端口失败。
    pub async fn start(policy: Arc<Policy>, cancel: CancellationToken) -> std::io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let addr = listener.local_addr()?;
        let denied = Arc::new(AtomicU64::new(0));
        let denied_in_loop = Arc::clone(&denied);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = cancel.cancelled() => break,
                    accepted = listener.accept() => match accepted {
                        Ok((stream, _)) => {
                            let policy = Arc::clone(&policy);
                            let denied = Arc::clone(&denied_in_loop);
                            let cancel = cancel.clone();
                            tokio::spawn(async move {
                                tokio::select! {
                                    () = cancel.cancelled() => {}
                                    result = serve(stream, &policy, &denied) => {
                                        if let Err(error) = result {
                                            tracing::debug!(%error, "socks egress connection ended");
                                        }
                                    }
                                }
                            });
                        }
                        Err(error) => {
                            tracing::warn!(%error, "socks egress accept failed");
                            tokio::time::sleep(Duration::from_millis(200)).await;
                        }
                    },
                }
            }
        });
        Ok(Self { addr, denied })
    }

    #[must_use]
    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// 因连接期校验被拒绝的连接累计次数（任务失败时据此区分「来源被拦」与普通网络错误）。
    #[must_use]
    pub fn denied_count(&self) -> u64 {
        self.denied.load(Ordering::Relaxed)
    }

    /// 供 reqwest / 引擎使用的代理 URL（`socks5h`：目标域名由本监听器解析）。
    #[must_use]
    pub fn proxy_url(&self) -> String {
        format!("socks5h://127.0.0.1:{}", self.addr.port())
    }
}

/// 目标：IP 字面量或域名。
#[derive(Debug, PartialEq, Eq)]
enum Target {
    Ip(IpAddr, u16),
    Domain(String, u16),
}

async fn serve(mut stream: TcpStream, policy: &Policy, denied: &AtomicU64) -> std::io::Result<()> {
    let target = match tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake(&mut stream)).await {
        Ok(Ok(target)) => target,
        Ok(Err(error)) => return Err(error),
        Err(_) => return Err(std::io::ErrorKind::TimedOut.into()),
    };
    let candidates = match resolve_allowed(&target, policy).await {
        Ok(addrs) => addrs,
        Err(reply) => {
            if reply == REPLY_NOT_ALLOWED {
                denied.fetch_add(1, Ordering::Relaxed);
            }
            reply_with(&mut stream, reply).await?;
            return Ok(());
        }
    };
    let mut upstream = None;
    let mut last_reply = REPLY_HOST_UNREACHABLE;
    for addr in candidates {
        match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(addr)).await {
            Ok(Ok(connected)) => {
                upstream = Some(connected);
                break;
            }
            Ok(Err(error)) => {
                last_reply = if error.kind() == std::io::ErrorKind::ConnectionRefused {
                    REPLY_REFUSED
                } else {
                    REPLY_HOST_UNREACHABLE
                };
            }
            Err(_) => last_reply = REPLY_HOST_UNREACHABLE,
        }
    }
    let Some(mut upstream) = upstream else {
        reply_with(&mut stream, last_reply).await?;
        return Ok(());
    };
    reply_with(&mut stream, REPLY_OK).await?;
    tokio::io::copy_bidirectional(&mut stream, &mut upstream).await?;
    Ok(())
}

/// 方法协商 + CONNECT 请求。只支持无认证与 CONNECT。
async fn handshake(stream: &mut TcpStream) -> std::io::Result<Target> {
    let mut head = [0u8; 2];
    stream.read_exact(&mut head).await?;
    if head[0] != SOCKS_VERSION {
        return Err(invalid("not a socks5 client"));
    }
    let mut methods = vec![0u8; usize::from(head[1])];
    stream.read_exact(&mut methods).await?;
    if !methods.contains(&0) {
        stream.write_all(&[SOCKS_VERSION, 0xff]).await?;
        return Err(invalid("no acceptable auth method"));
    }
    stream.write_all(&[SOCKS_VERSION, 0]).await?;

    let mut request = [0u8; 4];
    stream.read_exact(&mut request).await?;
    if request[0] != SOCKS_VERSION {
        return Err(invalid("bad request version"));
    }
    if request[1] != CMD_CONNECT {
        reply_with(stream, REPLY_COMMAND_UNSUPPORTED).await?;
        return Err(invalid("only CONNECT is supported"));
    }
    let target = match request[3] {
        ATYP_IPV4 => {
            let mut raw = [0u8; 4];
            stream.read_exact(&mut raw).await?;
            let port = read_port(stream).await?;
            Target::Ip(IpAddr::from(raw), port)
        }
        ATYP_IPV6 => {
            let mut raw = [0u8; 16];
            stream.read_exact(&mut raw).await?;
            let port = read_port(stream).await?;
            Target::Ip(IpAddr::from(raw), port)
        }
        ATYP_DOMAIN => {
            let mut len = [0u8; 1];
            stream.read_exact(&mut len).await?;
            let mut raw = vec![0u8; usize::from(len[0])];
            stream.read_exact(&mut raw).await?;
            let port = read_port(stream).await?;
            let host = String::from_utf8(raw).map_err(|_| invalid("domain is not utf-8"))?;
            Target::Domain(host, port)
        }
        _ => {
            reply_with(stream, REPLY_ATYP_UNSUPPORTED).await?;
            return Err(invalid("unsupported address type"));
        }
    };
    Ok(target)
}

async fn read_port(stream: &mut TcpStream) -> std::io::Result<u16> {
    let mut raw = [0u8; 2];
    stream.read_exact(&mut raw).await?;
    Ok(u16::from_be_bytes(raw))
}

fn invalid(message: &'static str) -> std::io::Error {
    std::io::Error::new(std::io::ErrorKind::InvalidData, message)
}

/// 应答（`BND.ADDR` 恒为 `0.0.0.0:0`，客户端不使用它）。
async fn reply_with(stream: &mut TcpStream, code: u8) -> std::io::Result<()> {
    stream
        .write_all(&[SOCKS_VERSION, code, 0, ATYP_IPV4, 0, 0, 0, 0, 0, 0])
        .await
}

/// 解析目标并只保留策略放行的地址；返回值是 SOCKS 失败应答码。
async fn resolve_allowed(target: &Target, policy: &Policy) -> Result<Vec<SocketAddr>, u8> {
    let resolved: Vec<SocketAddr> = match target {
        Target::Ip(ip, port) => vec![SocketAddr::new(*ip, *port)],
        Target::Domain(host, port) => {
            match tokio::time::timeout(
                RESOLVE_TIMEOUT,
                tokio::net::lookup_host((host.as_str(), *port)),
            )
            .await
            {
                Ok(Ok(addrs)) => addrs.collect(),
                Ok(Err(_)) | Err(_) => return Err(REPLY_HOST_UNREACHABLE),
            }
        }
    };
    if resolved.is_empty() {
        return Err(REPLY_HOST_UNREACHABLE);
    }
    let allowed: Vec<SocketAddr> = resolved
        .into_iter()
        .filter(|addr| policy.source_allows(addr.ip()))
        .collect();
    if allowed.is_empty() {
        tracing::warn!(?target, "source connection blocked by SSRF policy");
        return Err(REPLY_NOT_ALLOWED);
    }
    Ok(allowed)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn connect_via(proxy: SocketAddr, request: &[u8]) -> (TcpStream, [u8; 10]) {
        let mut client = TcpStream::connect(proxy).await.unwrap();
        client.write_all(&[5, 1, 0]).await.unwrap();
        let mut method = [0u8; 2];
        client.read_exact(&mut method).await.unwrap();
        assert_eq!(method, [5, 0]);
        client.write_all(request).await.unwrap();
        let mut reply = [0u8; 10];
        client.read_exact(&mut reply).await.unwrap();
        (client, reply)
    }

    fn ipv4_connect(ip: Ipv4Addr, port: u16) -> Vec<u8> {
        let mut request = vec![5, 1, 0, 1];
        request.extend_from_slice(&ip.octets());
        request.extend_from_slice(&port.to_be_bytes());
        request
    }

    #[tokio::test]
    async fn blocked_target_gets_not_allowed_and_allowed_target_is_relayed() {
        let echo = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let echo_port = echo.local_addr().unwrap().port();
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = echo.accept().await {
                let mut buf = [0u8; 4];
                if stream.read_exact(&mut buf).await.is_ok() {
                    stream.write_all(&buf).await.expect("echo write");
                }
            }
        });

        // 默认策略：回环被拒。
        let deny_all = Arc::new(Policy::new(&[], &[], Vec::new()).unwrap());
        let cancel = CancellationToken::new();
        let socks = SocksEgress::start(deny_all, cancel.clone()).await.unwrap();
        let proxy = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), socks.port());
        let (_client, reply) =
            connect_via(proxy, &ipv4_connect(Ipv4Addr::LOCALHOST, echo_port)).await;
        assert_eq!(reply[1], REPLY_NOT_ALLOWED);
        let metadata = ipv4_connect(Ipv4Addr::new(100, 100, 100, 200), 80);
        let (_client, reply) = connect_via(proxy, &metadata).await;
        assert_eq!(reply[1], REPLY_NOT_ALLOWED);
        cancel.cancel();

        // 注入例外后放行并双向转发。
        let allow = vec!["127.0.0.0/8".parse().unwrap()];
        let permissive = Arc::new(Policy::new(&[], &[], allow).unwrap());
        let cancel = CancellationToken::new();
        let socks = SocksEgress::start(permissive, cancel.clone())
            .await
            .unwrap();
        let proxy = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), socks.port());
        let (mut client, reply) =
            connect_via(proxy, &ipv4_connect(Ipv4Addr::LOCALHOST, echo_port)).await;
        assert_eq!(reply[1], REPLY_OK);
        client.write_all(b"ping").await.unwrap();
        let mut echoed = [0u8; 4];
        client.read_exact(&mut echoed).await.unwrap();
        assert_eq!(&echoed, b"ping");
        cancel.cancel();
    }

    #[tokio::test]
    async fn domain_resolving_to_blocked_address_is_refused() {
        let policy = Policy::new(&[], &[], Vec::new()).unwrap();
        let target = Target::Domain("localhost".to_owned(), 80);
        assert_eq!(
            resolve_allowed(&target, &policy).await,
            Err(REPLY_NOT_ALLOWED)
        );
    }
}
