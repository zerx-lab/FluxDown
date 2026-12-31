//! 本机网卡枚举：找出对端能连到的 IPv4 地址，区分物理网卡与虚拟网卡。
//!
//! 只看默认路由不够：TUN 模式的代理 / VPN 会接管默认路由，探测到的是隧道自己的地址
//! （如 `198.18.0.1`），局域网里的对端连不上。

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};

use if_addrs::{IfAddr, IfOperStatus};

use super::discovery;

/// 一块有可用 IPv4 地址的网卡。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalInterface {
    /// 系统网卡名（macOS / Linux 如 `en0`，Windows 为「以太网」这类显示名）。
    pub name: String,
    pub addrs: Vec<Ipv4Addr>,
    /// VPN / 代理隧道、容器与虚拟机网卡、蜂窝网络：局域网里的对端通常连不到。
    pub is_virtual: bool,
}

/// 枚举网卡：物理网卡在前，同类里默认路由所在的在前。枚举失败时记日志并返回空列表。
pub async fn interfaces() -> Vec<LocalInterface> {
    match tokio::task::spawn_blocking(enumerate).await {
        Ok(Ok(interfaces)) => interfaces,
        Ok(Err(error)) => {
            tracing::warn!(%error, "could not list network interfaces");
            Vec::new()
        }
        Err(error) => {
            tracing::warn!(%error, "listing network interfaces was aborted");
            Vec::new()
        }
    }
}

/// [`interfaces`] 的同步版本。
pub(crate) fn enumerate() -> io::Result<Vec<LocalInterface>> {
    struct Raw {
        name: String,
        p2p: bool,
        addrs: Vec<(Ipv4Addr, u8)>,
    }
    let mut raws: Vec<Raw> = Vec::new();
    for iface in if_addrs::get_if_addrs()? {
        let IfAddr::V4(v4) = &iface.addr else {
            continue;
        };
        let down = matches!(
            iface.oper_status,
            IfOperStatus::Down | IfOperStatus::NotPresent | IfOperStatus::LowerLayerDown
        );
        if down || v4.ip.is_loopback() || v4.ip.is_unspecified() || v4.ip.is_link_local() {
            continue;
        }
        let addr = (v4.ip, v4.prefixlen);
        match raws.iter_mut().find(|raw| raw.name == iface.name) {
            Some(raw) => {
                raw.p2p |= iface.is_p2p();
                raw.addrs.push(addr);
            }
            None => raws.push(Raw {
                p2p: iface.is_p2p(),
                name: iface.name,
                addrs: vec![addr],
            }),
        }
    }
    let mut interfaces: Vec<LocalInterface> = raws
        .into_iter()
        .map(|raw| LocalInterface {
            is_virtual: raw.p2p || is_virtual(&raw.name, &raw.addrs),
            name: raw.name,
            addrs: raw.addrs.into_iter().map(|(ip, _)| ip).collect(),
        })
        .collect();
    let egress = default_egress();
    interfaces.sort_by_key(|iface| {
        let on_default_route = egress.is_some_and(|ip| iface.addrs.contains(&ip));
        (iface.is_virtual, !on_default_route)
    });
    Ok(interfaces)
}

fn default_egress() -> Option<Ipv4Addr> {
    discovery::local_direct_addrs("8.8.8.8", 1)
        .first()?
        .parse::<SocketAddr>()
        .ok()
        .and_then(|addr| match addr.ip() {
            IpAddr::V4(ip) => Some(ip),
            IpAddr::V6(_) => None,
        })
}

/// 对外自报的地址（`ip:port`）：选定的网卡；未选或所选网卡已不在时取全部物理网卡，一块物理网卡
/// 都没有才用虚拟网卡。没有网卡信息时退回按默认路由探测。
#[must_use]
pub fn advertised_addrs(
    interfaces: &[LocalInterface],
    selected: Option<&str>,
    port: u16,
) -> Vec<String> {
    if interfaces.is_empty() {
        return discovery::default_route_addrs(port);
    }
    let chosen = selected.and_then(|name| interfaces.iter().find(|iface| iface.name == name));
    let only_virtual = interfaces.iter().all(|iface| iface.is_virtual);
    interfaces
        .iter()
        .filter(|iface| match chosen {
            Some(chosen) => iface.name == chosen.name,
            None => only_virtual || !iface.is_virtual,
        })
        .flat_map(|iface| &iface.addrs)
        .map(|ip| format!("{ip}:{port}"))
        .collect()
}

/// `198.18.0.0/15`：代理 TUN 模式的 fake-IP 网段，任何对端都连不到。
pub(crate) fn is_fake_ip(ip: Ipv4Addr) -> bool {
    let [a, b, ..] = ip.octets();
    a == 198 && (b == 18 || b == 19)
}

fn is_virtual(name: &str, addrs: &[(Ipv4Addr, u8)]) -> bool {
    // CGNAT 网段 100.64.0.0/10 在本机网卡上基本是 Tailscale；/32 是隧道（WireGuard 等）的写法。
    let tunnel_addr = |&(ip, prefix): &(Ipv4Addr, u8)| {
        let [a, b, ..] = ip.octets();
        prefix == 32 || is_fake_ip(ip) || (a == 100 && (64..128).contains(&b))
    };
    addrs.iter().all(tunnel_addr) || is_virtual_name(&name.to_lowercase())
}

/// 按名称判断（已转小写）。`br0`、`br-lan`、`bond0`、`ovs_eth0` 是 NAS / 路由器的真实局域网口，
/// 不能算虚拟网卡。
fn is_virtual_name(name: &str) -> bool {
    const PREFIXES: &[&str] = &[
        // 隧道
        "utun", "tun", "tap", "wg", "ppp", "ipsec", "zt", "feth", // 容器与虚拟机
        "docker", "veth", "virbr", "vmnet", "vmenet", "vboxnet", "vnet", "lxc", "lxd", "incus",
        "podman", "cni", "flannel", "cali", "kube", // 蜂窝网络
        "wwan", "rmnet", "ccmni", "pdp_ip",
    ];
    const KEYWORDS: &[&str] = &[
        "vethernet",
        "virtualbox",
        "vmware",
        "tailscale",
        "zerotier",
        "wireguard",
        "openvpn",
        "vpn",
        "nordlynx",
        "hamachi",
        "clash",
        "mihomo",
        "sing-box",
        "singbox",
        "wintun",
        "xray",
        "v2ray",
    ];
    // Docker 自定义网络是 `br-` 加 12 位 hex；macOS 虚拟机共享网络从 `bridge100` 起编号
    // （`bridge0` 是雷雳网桥）。
    let docker_bridge = name
        .strip_prefix("br-")
        .is_some_and(|id| id.len() == 12 && id.bytes().all(|byte| byte.is_ascii_hexdigit()));
    let vm_bridge = name
        .strip_prefix("bridge")
        .and_then(|index| index.parse::<u32>().ok())
        .is_some_and(|index| index >= 100);
    name == "meta"
        || docker_bridge
        || vm_bridge
        || PREFIXES.iter().any(|prefix| name.starts_with(prefix))
        || KEYWORDS.iter().any(|keyword| name.contains(keyword))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn iface(name: &str, addr: [u8; 4], is_virtual: bool) -> LocalInterface {
        LocalInterface {
            name: name.to_owned(),
            addrs: vec![Ipv4Addr::from(addr)],
            is_virtual,
        }
    }

    #[test]
    fn tunnels_containers_and_vm_networks_are_virtual() {
        let lan = [(Ipv4Addr::new(192, 168, 1, 5), 24)];
        for name in [
            "utun4",
            "tun0",
            "wg0",
            "docker0",
            "br-0a1b2c3d4e5f",
            "bridge100",
            "vEthernet (WSL)",
            "VMware Network Adapter VMnet8",
            "Meta",
            "Mihomo",
            "rmnet_data0",
        ] {
            assert!(is_virtual(name, &lan), "{name}");
        }
        for name in [
            "en0",
            "eth0",
            "wlan0",
            "br0",
            "br-lan",
            "bridge0",
            "bond0",
            "ovs_eth0",
            "以太网",
            "WLAN",
        ] {
            assert!(!is_virtual(name, &lan), "{name}");
        }
    }

    #[test]
    fn tunnel_address_ranges_are_virtual_whatever_the_name() {
        for (addr, prefix) in [
            ([198, 18, 0, 1], 30),
            ([198, 19, 0, 1], 16),
            ([100, 100, 1, 2], 10),
            ([10, 8, 0, 2], 32),
        ] {
            assert!(
                is_virtual("eth9", &[(Ipv4Addr::from(addr), prefix)]),
                "{addr:?}"
            );
        }
        // 相邻网段是普通地址；一块网卡只要还有普通地址就不算虚拟。
        assert!(!is_virtual("eth9", &[(Ipv4Addr::new(198, 20, 0, 1), 24)]));
        assert!(!is_virtual("eth9", &[(Ipv4Addr::new(100, 128, 0, 1), 24)]));
        assert!(!is_virtual(
            "eth9",
            &[
                (Ipv4Addr::new(198, 18, 0, 1), 30),
                (Ipv4Addr::new(192, 168, 1, 5), 24),
            ]
        ));
    }

    #[test]
    fn automatic_choice_skips_virtual_interfaces() {
        let interfaces = [
            iface("en0", [192, 168, 1, 5], false),
            iface("en7", [10, 0, 0, 5], false),
            iface("utun4", [198, 18, 0, 1], true),
        ];
        let physical = ["192.168.1.5:17800", "10.0.0.5:17800"];
        assert_eq!(advertised_addrs(&interfaces, None, 17800), physical);
        // 所选网卡已不在（拔掉 / 断开）：回到自动。
        assert_eq!(advertised_addrs(&interfaces, Some("en9"), 17800), physical);
        assert_eq!(
            advertised_addrs(&interfaces, Some("en7"), 17800),
            ["10.0.0.5:17800"]
        );
        // 用户可以明确选虚拟网卡（经组网软件互联）。
        assert_eq!(
            advertised_addrs(&interfaces, Some("utun4"), 17800),
            ["198.18.0.1:17800"]
        );
        // 只有虚拟网卡时仍给出它的地址。
        assert_eq!(
            advertised_addrs(&interfaces[2..], None, 17800),
            ["198.18.0.1:17800"]
        );
    }
}
