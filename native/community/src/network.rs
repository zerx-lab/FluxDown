//! 本机网络：打开节点的套接字，得知它们的公网地址，并请路由器开放端口。
//!
//! 默认路由由代理或 VPN 接管时不使用社区：用户可能正在用它隐藏自己的地址。

use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::time::Duration;

use fluxlink_path::PortMappingRequest;
use fluxlink_path::portmap::{GatewayPortMapper, PortMapDiscoveryConfig};
use fluxlink_sock::{
    DefaultNetworkPolicy, InterfaceAddr, InterfaceInfo, InterfaceKind, NetworkPolicy,
    collect_local_interfaces,
};
use tokio::time::timeout;

use crate::{Reach, stun};

const DNS_LIMIT: Duration = Duration::from_secs(3);
const GATEWAY_LIMIT: Duration = Duration::from_secs(3);
const LEASE_SECS: u32 = 3600;
/// 只用来让系统选路，不发送数据。
const ANYWHERE_V4: SocketAddr = SocketAddr::new(IpAddr::V4(Ipv4Addr::new(223, 5, 5, 5)), 53);
const ANYWHERE_V6: SocketAddr = SocketAddr::new(
    IpAddr::V6(Ipv6Addr::new(0x2400, 0x3200, 0, 0, 0, 0, 0, 1)),
    53,
);

/// 默认路由所在的物理网卡。
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Place {
    v4: Option<Ipv4Addr>,
    v6: Option<Ipv6Addr>,
    gateway: Option<IpAddr>,
    index: u32,
}

struct Everything;

impl NetworkPolicy for Everything {
    fn allow_interface(&self, _: &InterfaceInfo) -> bool {
        true
    }

    fn allow_candidate_addr(&self, _: &InterfaceInfo, _: &InterfaceAddr) -> bool {
        true
    }
}

fn source_towards(target: SocketAddr) -> Option<IpAddr> {
    let any: IpAddr = if target.is_ipv4() {
        Ipv4Addr::UNSPECIFIED.into()
    } else {
        Ipv6Addr::UNSPECIFIED.into()
    };
    let socket = UdpSocket::bind((any, 0)).ok()?;
    socket.connect(target).ok()?;
    Some(socket.local_addr().ok()?.ip())
}

fn holds(iface: &InterfaceInfo, ip: IpAddr) -> bool {
    iface.addrs.iter().any(|addr| match addr {
        InterfaceAddr::V4(own) => IpAddr::V4(*own) == ip,
        InterfaceAddr::V6 { addr, .. } => IpAddr::V6(*addr) == ip,
    })
}

/// 离线，或默认路由不在物理网卡上时为 `None`。会阻塞几十毫秒。
/// 给了 `bind` 时只看持有它的物理网卡。
pub(crate) fn place(bind: Option<Ipv4Addr>) -> Option<Place> {
    let interfaces = collect_local_interfaces(&Everything);
    let (v4, v6) = match bind {
        Some(ip) => (Some(ip.into()), None),
        None => (source_towards(ANYWHERE_V4), source_towards(ANYWHERE_V6)),
    };
    let owner = |ip: IpAddr| interfaces.iter().find(|iface| holds(iface, ip));
    // 任何一族进了隧道都不算：用户的下载可能走的正是那一族。
    for ip in [v4, v6].into_iter().flatten() {
        if owner(ip).is_none_or(|iface| iface.kind != InterfaceKind::Physical) {
            return None;
        }
    }
    let link = owner(v4.or(v6)?)?;
    let v4 = v4.and_then(|ip| match ip {
        IpAddr::V4(ip) => DefaultNetworkPolicy::is_usable_host_v4(ip).then_some(ip),
        IpAddr::V6(_) => None,
    });
    let v6 = v6.and_then(|ip| match ip {
        IpAddr::V6(ip) => DefaultNetworkPolicy::is_global_unicast_v6(ip).then_some(ip),
        IpAddr::V4(_) => None,
    });
    (v4.is_some() || v6.is_some()).then(|| Place {
        v4,
        v6,
        gateway: link.gateways.iter().copied().find(IpAddr::is_ipv4),
        index: link.index,
    })
}

/// 打开的套接字和其他设备连到它们的办法。
pub(crate) struct Network {
    pub(crate) sockets: Vec<UdpSocket>,
    pub(crate) reach: Reach,
    /// 不时从数据套接字向它发一个包，NAT 才会保留映射。
    pub(crate) keepalive: Option<(tokio::net::UdpSocket, SocketAddr)>,
    /// 在 NAT 后面，值得请路由器开放端口的地址。
    pub(crate) mappable: Option<SocketAddr>,
}

fn open(ip: IpAddr) -> io::Result<(UdpSocket, tokio::net::UdpSocket, SocketAddr)> {
    let socket = UdpSocket::bind((ip, 0))?;
    socket.set_nonblocking(true)?;
    let asking = tokio::net::UdpSocket::from_std(socket.try_clone()?)?;
    let local = socket.local_addr()?;
    Ok((socket, asking, local))
}

async fn resolve(servers: &[(String, u16)], v6: bool) -> Vec<SocketAddr> {
    let lookups = servers.iter().map(|(host, port)| async move {
        let found = timeout(DNS_LIMIT, tokio::net::lookup_host((host.as_str(), *port)));
        found.await.ok()?.ok()?.find(|addr| addr.is_ipv6() == v6)
    });
    let found = futures_util::future::join_all(lookups).await;
    found.into_iter().flatten().collect()
}

pub(crate) async fn open_all(place: &Place, servers: &[(String, u16)]) -> io::Result<Network> {
    let mut network = Network {
        sockets: Vec::new(),
        reach: Reach::default(),
        keepalive: None,
        mappable: None,
    };
    if let Some(ip) = place.v4 {
        let (socket, asking, local) = open(ip.into())?;
        let servers = resolve(servers, false).await;
        let answers = stun::survey(&asking, &servers).await;
        let heard: Vec<_> = servers
            .into_iter()
            .zip(answers)
            .filter_map(|(server, mapped)| Some((server, mapped?)))
            .collect();
        let reach = &mut network.reach;
        if let Some(&(server, public)) = heard.first() {
            reach.endpoints.push(public);
            if public == local {
                (reach.inbound, reach.stable_mapping) = (true, true);
            } else {
                // 同一台服务器的多次应答说明不了对其他目标的行为。
                let others = heard.iter().any(|(other, _)| other.ip() != server.ip());
                reach.stable_mapping = others && heard.iter().all(|(_, seen)| *seen == public);
                network.keepalive = Some((asking, server));
                network.mappable = Some(local);
            }
        }
        if !reach.endpoints.contains(&local) {
            // 控制面只把局域网地址交给同一公网出口的设备。
            reach.endpoints.push(local);
        }
        network.sockets.push(socket);
    }
    if let Some(ip) = place.v6 {
        let (socket, asking, local) = open(ip.into())?;
        let servers = resolve(servers, true).await;
        let answers = stun::survey(&asking, &servers).await;
        if answers.iter().any(Option::is_some) {
            network.reach.ipv6 = true;
            network.reach.endpoints.push(local);
            network.sockets.push(socket);
        }
    }
    Ok(network)
}

/// 请路由器开放一个端口，返回公网地址。丢弃 [`GatewayPortMapper`] 即撤销。会阻塞数秒。
pub(crate) fn map_port(
    place: &Place,
    local: SocketAddr,
) -> Option<(GatewayPortMapper, SocketAddr)> {
    let config = PortMapDiscoveryConfig {
        timeout: GATEWAY_LIMIT,
        gateway: place.gateway,
        scope_id: place.index,
        lease_secs: LEASE_SECS,
        ..PortMapDiscoveryConfig::default()
    };
    let mapper = GatewayPortMapper::new(config).ok()?;
    let request = PortMappingRequest {
        local_addr: local,
        lease_secs: LEASE_SECS,
    };
    match mapper.map(request) {
        Ok(lease) => Some((mapper, lease.external_addr)),
        Err(error) => {
            tracing::debug!(%error, "the router did not open a port");
            None
        }
    }
}
