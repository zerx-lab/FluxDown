//! 本机 SOCKS5 出口：引擎的 HTTP / FTP / HLS 下载、BT tracker / 对端 / DHT 与探测请求都经它发出，
//! 连接期校验由它统一执行。
//!
//! 引擎没有暴露 DNS / 连接钩子，但它支持下载代理。worker 把全局代理固定为本监听器的
//! `socks5h://`：域名交给这里解析，解析结果剔除 [`Policy::source_allows`] 拒绝的地址后，
//! 只连放行的 IP；重定向每一跳、IP 字面量主机都会再次经过这里，因此没有绕过路径。
//!
//! 支持 CONNECT 与 UDP ASSOCIATE：
//! - CONNECT：TCP 连接（HTTP / FTP / HLS、BT 对端、HTTP tracker）。
//! - UDP ASSOCIATE：UDP tracker 与 DHT 的数据报。每个出站数据报的目的地址（IP 字面量或域名
//!   解析结果）都过 [`Policy::source_allows`]，被拒的数据报直接丢弃并计入
//!   [`SocksEgress::udp_denied_count`]；回包只认「我们发过去的对端」（类 NAT 过滤），
//!   外部主机不能往中继的上游端口注入数据报。关联随控制 TCP 连接结束而结束。
//!
//! 只监听 `127.0.0.1`，不做认证。

use std::collections::HashMap;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream, UdpSocket};
use tokio::sync::{Semaphore, mpsc};
use tokio_util::sync::CancellationToken;

use crate::ssrf::Policy;

const SOCKS_VERSION: u8 = 5;
const CMD_CONNECT: u8 = 1;
const CMD_UDP_ASSOCIATE: u8 = 3;
const ATYP_IPV4: u8 = 1;
const ATYP_DOMAIN: u8 = 3;
const ATYP_IPV6: u8 = 4;
const REPLY_OK: u8 = 0;
const REPLY_GENERAL_FAILURE: u8 = 1;
/// 约定：`0x02` 只在 [`resolve_allowed`] 因 SSRF 策略拒绝了解析出的全部候选地址时回，别的失败用别的应答码；
/// 取源任务据此（`http_source::is_policy_blocked`）沿自己请求的错误链认出「来源被拦」。
const REPLY_NOT_ALLOWED: u8 = 2;
const REPLY_HOST_UNREACHABLE: u8 = 4;
const REPLY_REFUSED: u8 = 5;
const REPLY_COMMAND_UNSUPPORTED: u8 = 7;
const REPLY_ATYP_UNSUPPORTED: u8 = 8;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const RESOLVE_TIMEOUT: Duration = Duration::from_secs(10);

const UDP_BUFFER: usize = 65_535;
/// 上游回包只认最近这段时间里我们主动发过去的地址。
const UDP_SOLICITED_TTL: Duration = Duration::from_secs(120);
const UDP_SOLICITED_CAP: usize = 8192;
/// 域名目标的并发解析上限；超出的数据报直接丢弃（UDP 本来就不保证送达）。
const UDP_RESOLVE_PERMITS: usize = 16;
const UDP_RESOLVED_QUEUE: usize = 64;

/// 已启动的监听器。
pub struct SocksEgress {
    addr: SocketAddr,
    denied: Arc<AtomicU64>,
    udp_denied: Arc<AtomicU64>,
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
        let udp_denied = Arc::new(AtomicU64::new(0));
        let udp_denied_in_loop = Arc::clone(&udp_denied);
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = cancel.cancelled() => break,
                    accepted = listener.accept() => match accepted {
                        Ok((stream, _)) => {
                            let policy = Arc::clone(&policy);
                            let denied = Arc::clone(&denied_in_loop);
                            let udp_denied = Arc::clone(&udp_denied_in_loop);
                            let cancel = cancel.clone();
                            tokio::spawn(async move {
                                tokio::select! {
                                    () = cancel.cancelled() => {}
                                    result = serve(stream, &policy, &denied, &udp_denied) => {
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
        Ok(Self {
            addr,
            denied,
            udp_denied,
        })
    }

    #[must_use]
    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// 因连接期校验被拒绝的连接累计次数（整个节点的诊断计数，含 BT 对端；取源任务判定「来源被拦」不用它，
    /// 见 `http_source::is_policy_blocked`）。
    #[must_use]
    pub fn denied_count(&self) -> u64 {
        self.denied.load(Ordering::Relaxed)
    }

    /// 因 SSRF 策略被丢弃的 UDP 数据报累计数（UDP tracker / DHT 指向内网地址的包）。
    /// 不并入 [`Self::denied_count`]：真实的 DHT / tracker 响应里混有私网地址是常态，
    /// 它们不代表「来源被拦」。
    #[must_use]
    pub fn udp_denied_count(&self) -> u64 {
        self.udp_denied.load(Ordering::Relaxed)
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

/// SOCKS5 请求：只支持 CONNECT 与 UDP ASSOCIATE。
#[derive(Debug, PartialEq, Eq)]
enum Request {
    Connect(Target),
    UdpAssociate,
}

async fn serve(
    mut stream: TcpStream,
    policy: &Arc<Policy>,
    denied: &AtomicU64,
    udp_denied: &Arc<AtomicU64>,
) -> std::io::Result<()> {
    let request = match tokio::time::timeout(HANDSHAKE_TIMEOUT, handshake(&mut stream)).await {
        Ok(Ok(request)) => request,
        Ok(Err(error)) => return Err(error),
        Err(_) => return Err(std::io::ErrorKind::TimedOut.into()),
    };
    let target = match request {
        Request::Connect(target) => target,
        Request::UdpAssociate => return serve_udp(stream, policy, udp_denied).await,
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

/// 方法协商 + 请求。只支持无认证、CONNECT 与 UDP ASSOCIATE。
async fn handshake(stream: &mut TcpStream) -> std::io::Result<Request> {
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
    let command = request[1];
    if command != CMD_CONNECT && command != CMD_UDP_ASSOCIATE {
        reply_with(stream, REPLY_COMMAND_UNSUPPORTED).await?;
        return Err(invalid("only CONNECT and UDP ASSOCIATE are supported"));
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
    if command == CMD_UDP_ASSOCIATE {
        // DST.ADDR / DST.PORT 只是客户端期望的发送源；客户端以首个到达的数据报为准，这里忽略。
        return Ok(Request::UdpAssociate);
    }
    Ok(Request::Connect(target))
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

/// 带 `BND.ADDR` / `BND.PORT` 的应答（UDP ASSOCIATE 用它告诉客户端中继地址）。
async fn reply_bound(stream: &mut TcpStream, code: u8, bound: SocketAddr) -> std::io::Result<()> {
    let mut reply = vec![SOCKS_VERSION, code, 0];
    match bound.ip().to_canonical() {
        IpAddr::V4(ip) => {
            reply.push(ATYP_IPV4);
            reply.extend_from_slice(&ip.octets());
        }
        IpAddr::V6(ip) => {
            reply.push(ATYP_IPV6);
            reply.extend_from_slice(&ip.octets());
        }
    }
    reply.extend_from_slice(&bound.port().to_be_bytes());
    stream.write_all(&reply).await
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

/// 解析一个 SOCKS5 UDP 数据报头：`RSV(2) FRAG(1) ATYP DST.ADDR DST.PORT DATA`。
/// 分片（`FRAG != 0`）、未知地址类型、被截断的头都返回 `None`。
fn parse_udp_datagram(datagram: &[u8]) -> Option<(Target, &[u8])> {
    let head = datagram.get(..4)?;
    if *head.get(2)? != 0 {
        return None;
    }
    let rest = datagram.get(4..)?;
    match *head.get(3)? {
        ATYP_IPV4 => {
            let raw = <[u8; 4]>::try_from(rest.get(..4)?).ok()?;
            let port = u16::from_be_bytes(<[u8; 2]>::try_from(rest.get(4..6)?).ok()?);
            Some((Target::Ip(IpAddr::from(raw), port), rest.get(6..)?))
        }
        ATYP_IPV6 => {
            let raw = <[u8; 16]>::try_from(rest.get(..16)?).ok()?;
            let port = u16::from_be_bytes(<[u8; 2]>::try_from(rest.get(16..18)?).ok()?);
            Some((Target::Ip(IpAddr::from(raw), port), rest.get(18..)?))
        }
        ATYP_DOMAIN => {
            let len = usize::from(*rest.first()?);
            if len == 0 {
                return None;
            }
            let name = rest.get(1..=len)?;
            let port_at = len.checked_add(1)?;
            let port_end = port_at.checked_add(2)?;
            let port = u16::from_be_bytes(<[u8; 2]>::try_from(rest.get(port_at..port_end)?).ok()?);
            let host = std::str::from_utf8(name).ok()?.to_owned();
            Some((Target::Domain(host, port), rest.get(port_end..)?))
        }
        _ => None,
    }
}

/// 把上游回包封成发给客户端的 SOCKS5 UDP 数据报（源地址恒为 IP，不用域名）。
fn udp_datagram_from(source: SocketAddr, payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(22 + payload.len());
    out.extend_from_slice(&[0, 0, 0]);
    match source.ip().to_canonical() {
        IpAddr::V4(ip) => {
            out.push(ATYP_IPV4);
            out.extend_from_slice(&ip.octets());
        }
        IpAddr::V6(ip) => {
            out.push(ATYP_IPV6);
            out.extend_from_slice(&ip.octets());
        }
    }
    out.extend_from_slice(&source.port().to_be_bytes());
    out.extend_from_slice(payload);
    out
}

fn canonical(addr: SocketAddr) -> SocketAddr {
    SocketAddr::new(addr.ip().to_canonical(), addr.port())
}

/// UDP ASSOCIATE：开一个只绑定回环的中继端口，按 SOCKS5 UDP 头转发，直到控制连接结束。
async fn serve_udp(
    mut control: TcpStream,
    policy: &Arc<Policy>,
    udp_denied: &Arc<AtomicU64>,
) -> std::io::Result<()> {
    let mut relay = match UdpRelay::bind(policy, udp_denied).await {
        Ok(relay) => relay,
        Err(error) => {
            reply_with(&mut control, REPLY_GENERAL_FAILURE).await?;
            return Err(error);
        }
    };
    let bound = relay.client_socket.local_addr()?;
    reply_bound(&mut control, REPLY_OK, bound).await?;
    relay.run(&mut control).await
}

/// 域名目标解析后的放行地址，连同待发送的载荷交回中继循环。
struct Resolved {
    addrs: Vec<SocketAddr>,
    payload: Vec<u8>,
}

struct UdpRelay {
    policy: Arc<Policy>,
    udp_denied: Arc<AtomicU64>,
    /// 回环上的入口：客户端把 SOCKS5 UDP 数据报发到这里，回包也从这里发回。
    client_socket: UdpSocket,
    up4: UdpSocket,
    up6: Option<UdpSocket>,
    /// 首个发来数据报的客户端地址；之后只认它。
    client: Option<SocketAddr>,
    /// 我们主动发往的对端及最近一次发送时间：回包白名单。
    solicited: HashMap<SocketAddr, Instant>,
}

impl UdpRelay {
    async fn bind(policy: &Arc<Policy>, udp_denied: &Arc<AtomicU64>) -> std::io::Result<Self> {
        let client_socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let up4 = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
        let up6 = match UdpSocket::bind((Ipv6Addr::UNSPECIFIED, 0)).await {
            Ok(socket) => Some(socket),
            Err(error) => {
                tracing::debug!(%error, "udp relay has no ipv6 upstream socket");
                None
            }
        };
        Ok(Self {
            policy: Arc::clone(policy),
            udp_denied: Arc::clone(udp_denied),
            client_socket,
            up4,
            up6,
            client: None,
            solicited: HashMap::new(),
        })
    }

    async fn run(&mut self, control: &mut TcpStream) -> std::io::Result<()> {
        let mut from_client = vec![0u8; UDP_BUFFER];
        let mut from_v4 = vec![0u8; UDP_BUFFER];
        let mut from_v6 = vec![0u8; UDP_BUFFER];
        let mut control_byte = [0u8; 1];
        let (resolved_tx, mut resolved_rx) = mpsc::channel::<Resolved>(UDP_RESOLVED_QUEUE);
        let permits = Arc::new(Semaphore::new(UDP_RESOLVE_PERMITS));
        loop {
            tokio::select! {
                read = control.read(&mut control_byte) => match read {
                    Ok(0) | Err(_) => return Ok(()),
                    Ok(_) => {}
                },
                received = self.client_socket.recv_from(&mut from_client) => {
                    if let Some((len, source)) = usable(received)?
                        && let Some(datagram) = from_client.get(..len)
                    {
                        self.outbound(source, datagram, &resolved_tx, &permits).await;
                    }
                }
                received = self.up4.recv_from(&mut from_v4) => {
                    if let Some((len, source)) = usable(received)?
                        && let Some(payload) = from_v4.get(..len)
                    {
                        self.inbound(source, payload).await;
                    }
                }
                received = recv_from_opt(self.up6.as_ref(), &mut from_v6) => {
                    if let Some((len, source)) = usable(received)?
                        && let Some(payload) = from_v6.get(..len)
                    {
                        self.inbound(source, payload).await;
                    }
                }
                Some(resolved) = resolved_rx.recv() => {
                    for addr in resolved.addrs {
                        if self.send_upstream(addr, &resolved.payload).await {
                            break;
                        }
                    }
                }
            }
        }
    }

    /// 客户端 -> 上游：解析 SOCKS5 UDP 头，目的地址过策略后才发出。
    async fn outbound(
        &mut self,
        source: SocketAddr,
        datagram: &[u8],
        resolved: &mpsc::Sender<Resolved>,
        permits: &Arc<Semaphore>,
    ) {
        match self.client {
            Some(client) if client != source => return,
            Some(_) => {}
            None => self.client = Some(source),
        }
        let Some((target, payload)) = parse_udp_datagram(datagram) else {
            tracing::debug!("udp relay dropped a malformed or fragmented datagram");
            return;
        };
        match target {
            Target::Ip(ip, port) => {
                if !self.policy.source_allows(ip) {
                    self.udp_denied.fetch_add(1, Ordering::Relaxed);
                    tracing::debug!(%ip, port, "udp datagram blocked by SSRF policy");
                    return;
                }
                self.send_upstream(SocketAddr::new(ip, port), payload).await;
            }
            Target::Domain(host, port) => {
                let Ok(permit) = Arc::clone(permits).try_acquire_owned() else {
                    tracing::debug!(%host, "udp relay is resolving too many names, datagram dropped");
                    return;
                };
                let policy = Arc::clone(&self.policy);
                let udp_denied = Arc::clone(&self.udp_denied);
                let sender = resolved.clone();
                let payload = payload.to_vec();
                tokio::spawn(async move {
                    let _permit = permit;
                    let target = Target::Domain(host, port);
                    match resolve_allowed(&target, &policy).await {
                        Ok(addrs) => {
                            if sender.try_send(Resolved { addrs, payload }).is_err() {
                                tracing::debug!(?target, "udp relay queue full, datagram dropped");
                            }
                        }
                        Err(REPLY_NOT_ALLOWED) => {
                            udp_denied.fetch_add(1, Ordering::Relaxed);
                        }
                        Err(_) => {}
                    }
                });
            }
        }
    }

    /// 上游 -> 客户端：只转发我们主动发过去的对端的回包。
    async fn inbound(&self, source: SocketAddr, payload: &[u8]) {
        let source = canonical(source);
        let solicited = self
            .solicited
            .get(&source)
            .is_some_and(|at| at.elapsed() < UDP_SOLICITED_TTL);
        if !solicited {
            tracing::debug!(%source, "udp relay dropped an unsolicited datagram");
            return;
        }
        let Some(client) = self.client else {
            return;
        };
        let datagram = udp_datagram_from(source, payload);
        if let Err(error) = self.client_socket.send_to(&datagram, client).await {
            tracing::debug!(%error, "udp relay failed to answer the client");
        }
    }

    fn socket_for(&self, addr: SocketAddr) -> Option<&UdpSocket> {
        match addr {
            SocketAddr::V4(_) => Some(&self.up4),
            SocketAddr::V6(_) => self.up6.as_ref(),
        }
    }

    /// 发出一个数据报；成功后把对端记入回包白名单。返回是否已发出。
    async fn send_upstream(&mut self, addr: SocketAddr, payload: &[u8]) -> bool {
        let addr = canonical(addr);
        let Some(socket) = self.socket_for(addr) else {
            tracing::debug!(%addr, "udp relay has no upstream socket for this address family");
            return false;
        };
        let sent = socket.send_to(payload, addr).await;
        match sent {
            Ok(_) => {
                self.remember(addr);
                true
            }
            Err(error) => {
                tracing::debug!(%addr, %error, "udp relay send failed");
                false
            }
        }
    }

    fn remember(&mut self, addr: SocketAddr) {
        let now = Instant::now();
        if self.solicited.len() >= UDP_SOLICITED_CAP && !self.solicited.contains_key(&addr) {
            self.solicited
                .retain(|_, at| now.duration_since(*at) < UDP_SOLICITED_TTL);
            if self.solicited.len() >= UDP_SOLICITED_CAP {
                let oldest = self
                    .solicited
                    .iter()
                    .min_by_key(|(_, at)| **at)
                    .map(|(addr, _)| *addr);
                if let Some(oldest) = oldest {
                    self.solicited.remove(&oldest);
                }
            }
        }
        self.solicited.insert(addr, now);
    }
}

async fn recv_from_opt(
    socket: Option<&UdpSocket>,
    buf: &mut [u8],
) -> std::io::Result<(usize, SocketAddr)> {
    match socket {
        Some(socket) => socket.recv_from(buf).await,
        None => std::future::pending().await,
    }
}

/// UDP 套接字上的瞬时错误（对端 ICMP 不可达等）不结束关联；其余错误才结束。
fn usable(
    received: std::io::Result<(usize, SocketAddr)>,
) -> std::io::Result<Option<(usize, SocketAddr)>> {
    use std::io::ErrorKind;
    match received {
        Ok(found) => Ok(Some(found)),
        Err(error)
            if matches!(
                error.kind(),
                ErrorKind::ConnectionReset
                    | ErrorKind::ConnectionAborted
                    | ErrorKind::Interrupted
                    | ErrorKind::WouldBlock
            ) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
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

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    const UDP_WAIT: Duration = Duration::from_secs(3);
    const UDP_QUIET: Duration = Duration::from_millis(300);

    fn permissive() -> Result<Arc<Policy>, Box<dyn std::error::Error>> {
        let allow = vec!["127.0.0.0/8".parse()?];
        Ok(Arc::new(Policy::new(&[], &[], allow)?))
    }

    fn client_datagram(ip: Ipv4Addr, port: u16, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![0, 0, 0, ATYP_IPV4];
        out.extend_from_slice(&ip.octets());
        out.extend_from_slice(&port.to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    fn domain_datagram(host: &str, port: u16, payload: &[u8]) -> Vec<u8> {
        let mut out = vec![
            0,
            0,
            0,
            ATYP_DOMAIN,
            u8::try_from(host.len()).unwrap_or(u8::MAX),
        ];
        out.extend_from_slice(host.as_bytes());
        out.extend_from_slice(&port.to_be_bytes());
        out.extend_from_slice(payload);
        out
    }

    /// 起一个 UDP ASSOCIATE 关联：返回控制连接、中继地址与本地客户端套接字。
    async fn associate(
        socks: &SocksEgress,
    ) -> Result<(TcpStream, SocketAddr, UdpSocket), Box<dyn std::error::Error>> {
        let proxy = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), socks.port());
        let (control, reply) = connect_via(proxy, &[5, 3, 0, 1, 0, 0, 0, 0, 0, 0]).await;
        assert_eq!(reply[1], REPLY_OK);
        assert_eq!(reply[3], ATYP_IPV4);
        let relay = SocketAddr::new(
            IpAddr::from([reply[4], reply[5], reply[6], reply[7]]),
            u16::from_be_bytes([reply[8], reply[9]]),
        );
        let client = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        Ok((control, relay, client))
    }

    async fn wait_for_udp_denied(socks: &SocksEgress, want: u64) {
        let deadline = Instant::now() + UDP_WAIT;
        while socks.udp_denied_count() < want && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(socks.udp_denied_count(), want);
    }

    /// 收到一个数据报后原样回给发送方的 UDP 回显。
    fn spawn_udp_echo(echo: UdpSocket) {
        tokio::spawn(async move {
            let mut buf = [0u8; 64];
            if let Ok((len, from)) = echo.recv_from(&mut buf).await
                && let Some(data) = buf.get(..len)
                && let Err(error) = echo.send_to(data, from).await
            {
                tracing::debug!(%error, "test echo failed");
            }
        });
    }

    async fn recv_reply(
        client: &UdpSocket,
    ) -> Result<(Target, Vec<u8>), Box<dyn std::error::Error>> {
        let mut buf = vec![0u8; 256];
        let (len, _) = tokio::time::timeout(UDP_WAIT, client.recv_from(&mut buf)).await??;
        let datagram = buf.get(..len).ok_or("short datagram")?;
        let (target, payload) = parse_udp_datagram(datagram).ok_or("bad reply header")?;
        Ok((target, payload.to_vec()))
    }

    #[tokio::test]
    async fn udp_associate_relays_allowed_datagrams_and_returns_replies() -> TestResult {
        let echo = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let echo_port = echo.local_addr()?.port();
        spawn_udp_echo(echo);
        let cancel = CancellationToken::new();
        let socks = SocksEgress::start(permissive()?, cancel.clone()).await?;
        let (_control, relay, client) = associate(&socks).await?;
        client
            .send_to(
                &client_datagram(Ipv4Addr::LOCALHOST, echo_port, b"ping"),
                relay,
            )
            .await?;
        let (target, payload) = recv_reply(&client).await?;
        assert_eq!(
            target,
            Target::Ip(IpAddr::V4(Ipv4Addr::LOCALHOST), echo_port)
        );
        assert_eq!(payload, b"ping");
        assert_eq!(socks.udp_denied_count(), 0);
        cancel.cancel();
        Ok(())
    }

    #[tokio::test]
    async fn udp_associate_drops_datagrams_to_denied_destinations() -> TestResult {
        let echo = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let echo_port = echo.local_addr()?.port();
        let cancel = CancellationToken::new();
        let deny_all = Arc::new(Policy::new(&[], &[], Vec::new())?);
        let socks = SocksEgress::start(deny_all, cancel.clone()).await?;
        let (_control, relay, client) = associate(&socks).await?;
        for (ip, port) in [
            (Ipv4Addr::LOCALHOST, echo_port),
            (Ipv4Addr::new(169, 254, 169, 254), 53),
            (Ipv4Addr::new(10, 0, 0, 1), 6881),
        ] {
            client
                .send_to(&client_datagram(ip, port, b"x"), relay)
                .await?;
        }
        wait_for_udp_denied(&socks, 3).await;
        let mut buf = [0u8; 16];
        assert!(
            tokio::time::timeout(UDP_QUIET, echo.recv_from(&mut buf))
                .await
                .is_err(),
            "被拒绝的数据报不应到达目标"
        );
        // UDP 的拒绝不并入「来源被拦」计数。
        assert_eq!(socks.denied_count(), 0);
        cancel.cancel();
        Ok(())
    }

    #[tokio::test]
    async fn udp_domain_targets_are_resolved_through_the_policy() -> TestResult {
        // 默认策略：localhost 解析到回环，整包被丢弃。
        let blocked_echo = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let blocked_port = blocked_echo.local_addr()?.port();
        let cancel = CancellationToken::new();
        let deny_all = Arc::new(Policy::new(&[], &[], Vec::new())?);
        let socks = SocksEgress::start(deny_all, cancel.clone()).await?;
        let (_control, relay, client) = associate(&socks).await?;
        client
            .send_to(&domain_datagram("localhost", blocked_port, b"x"), relay)
            .await?;
        wait_for_udp_denied(&socks, 1).await;
        let mut buf = [0u8; 16];
        assert!(
            tokio::time::timeout(UDP_QUIET, blocked_echo.recv_from(&mut buf))
                .await
                .is_err()
        );
        cancel.cancel();

        // 放行回环后：域名由中继解析，回包的源地址是 IP。
        let echo = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let echo_port = echo.local_addr()?.port();
        spawn_udp_echo(echo);
        let cancel = CancellationToken::new();
        let socks = SocksEgress::start(permissive()?, cancel.clone()).await?;
        let (_control, relay, client) = associate(&socks).await?;
        client
            .send_to(&domain_datagram("localhost", echo_port, b"named"), relay)
            .await?;
        let (target, payload) = recv_reply(&client).await?;
        assert_eq!(
            target,
            Target::Ip(IpAddr::V4(Ipv4Addr::LOCALHOST), echo_port)
        );
        assert_eq!(payload, b"named");
        cancel.cancel();
        Ok(())
    }

    #[tokio::test]
    async fn udp_associate_drops_replies_from_unsolicited_sources() -> TestResult {
        let echo = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let spoofer = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let echo_port = echo.local_addr()?.port();
        tokio::spawn(async move {
            let mut buf = [0u8; 64];
            if let Ok((_, from)) = echo.recv_from(&mut buf).await {
                // 先让一个我们从没发过包的地址抢答，再由真正的对端回包。
                if let Err(error) = spoofer.send_to(b"spoofed", from).await {
                    tracing::debug!(%error, "test spoof failed");
                }
                if let Err(error) = echo.send_to(b"real", from).await {
                    tracing::debug!(%error, "test echo failed");
                }
            }
        });
        let cancel = CancellationToken::new();
        let socks = SocksEgress::start(permissive()?, cancel.clone()).await?;
        let (_control, relay, client) = associate(&socks).await?;
        client
            .send_to(
                &client_datagram(Ipv4Addr::LOCALHOST, echo_port, b"hi"),
                relay,
            )
            .await?;
        let (_, payload) = recv_reply(&client).await?;
        assert_eq!(payload, b"real");
        let mut buf = [0u8; 256];
        assert!(
            tokio::time::timeout(UDP_QUIET, client.recv_from(&mut buf))
                .await
                .is_err(),
            "不该再有第二个数据报"
        );
        cancel.cancel();
        Ok(())
    }

    #[tokio::test]
    async fn udp_association_ends_with_its_control_connection() -> TestResult {
        let echo = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).await?;
        let echo_port = echo.local_addr()?.port();
        let cancel = CancellationToken::new();
        let socks = SocksEgress::start(permissive()?, cancel.clone()).await?;
        let (control, relay, client) = associate(&socks).await?;
        drop(control);
        tokio::time::sleep(Duration::from_millis(200)).await;
        client
            .send_to(
                &client_datagram(Ipv4Addr::LOCALHOST, echo_port, b"late"),
                relay,
            )
            .await?;
        let mut buf = [0u8; 16];
        assert!(
            tokio::time::timeout(UDP_QUIET, echo.recv_from(&mut buf))
                .await
                .is_err(),
            "控制连接关闭后中继必须停止转发"
        );
        cancel.cancel();
        Ok(())
    }

    #[test]
    fn udp_header_parsing_rejects_fragments_and_truncation() {
        let target_ip = Ipv4Addr::new(1, 2, 3, 4);
        let ok = client_datagram(target_ip, 6969, b"hi");
        assert_eq!(
            parse_udp_datagram(&ok),
            Some((Target::Ip(IpAddr::V4(target_ip), 6969), &b"hi"[..]))
        );
        let mut fragmented = ok.clone();
        fragmented[2] = 1;
        assert_eq!(parse_udp_datagram(&fragmented), None);
        for cut in 0..10 {
            assert_eq!(parse_udp_datagram(&ok[..cut]), None, "cut = {cut}");
        }

        let named = domain_datagram("tracker.example", 80, b"x");
        assert_eq!(
            parse_udp_datagram(&named),
            Some((Target::Domain("tracker.example".to_owned(), 80), &b"x"[..]))
        );
        // 域名长度 + 端口放不进剩余字节。
        assert_eq!(parse_udp_datagram(&named[..named.len() - 3]), None);
        assert_eq!(parse_udp_datagram(&[0, 0, 0, ATYP_DOMAIN, 0, 0, 80]), None);
        assert_eq!(parse_udp_datagram(&[0, 0, 0, 9, 1, 2, 3, 4, 0, 80]), None);
    }

    #[test]
    fn udp_reply_header_round_trips_and_unmaps_v4_sources() -> TestResult {
        let v6: SocketAddr = "[2001:db8::1]:6881".parse()?;
        let encoded = udp_datagram_from(v6, b"data");
        assert_eq!(
            parse_udp_datagram(&encoded),
            Some((Target::Ip(v6.ip(), 6881), &b"data"[..]))
        );
        let mapped: SocketAddr = "[::ffff:1.2.3.4]:80".parse()?;
        let encoded = udp_datagram_from(mapped, b"");
        assert_eq!(
            parse_udp_datagram(&encoded),
            Some((
                Target::Ip(IpAddr::V4(Ipv4Addr::new(1, 2, 3, 4)), 80),
                &b""[..]
            ))
        );
        Ok(())
    }
}
