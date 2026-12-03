//! 连接期 SSRF 校验（设计 §3.2 第二层）。
//!
//! 两类流量，两套判定：
//! - **用户来源**（下载地址、磁力 / 种子里的对端）：DNS 解析后、`connect` 前检查目标 IP，命中
//!   「核心拒绝清单 ∪ `profile.denyExtra`」即拒绝；`profile.allowPlatform` 对它**不**生效。
//! - **worker 自身的控制 / 上传流量**（节点 API、预签名 PUT）：同一拒绝清单，但
//!   `profile.allowPlatform`（DNS、同区对象存储内网 VIP）可例外放行。
//!
//! 解析结果里被拒的地址直接剔除，只会连接放行的地址，因此不存在「检查后再解析」的 DNS rebinding 窗口。

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;

use ipnet::IpNet;
use reqwest::dns::{Addrs, Name, Resolve, Resolving};

/// 核心拒绝清单（所有厂商共用）：私有、回环、链路本地（含 `169.254.169.254` 元数据）、CGNAT
/// （含阿里云 `100.100.100.200`）、组播、保留与未指定地址。
pub const CORE_DENY: &[&str] = &[
    "0.0.0.0/8",
    "10.0.0.0/8",
    "100.64.0.0/10",
    "127.0.0.0/8",
    "169.254.0.0/16",
    "172.16.0.0/12",
    "192.0.0.0/24",
    "192.168.0.0/16",
    "198.18.0.0/15",
    "224.0.0.0/4",
    "240.0.0.0/4",
    "::/128",
    "::1/128",
    "fc00::/7",
    "fe80::/10",
    "ff00::/8",
];

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum PolicyError {
    #[error("无效的网段 {0:?}")]
    InvalidCidr(String),
}

fn parse_nets(items: &[String]) -> Result<Vec<IpNet>, PolicyError> {
    items
        .iter()
        .map(|item| {
            item.trim()
                .parse::<IpNet>()
                .map_err(|_| PolicyError::InvalidCidr(item.clone()))
        })
        .collect()
}

/// 把嵌入 IPv4 的 IPv6 形式还原成 IPv4：IPv4 映射 / 兼容、NAT64 `64:ff9b::/96`、6to4 `2002::/16`。
/// 这些形式不还原就能把内网地址伪装成公网 IPv6 绕过清单。
fn embedded_v4(ip: IpAddr) -> Option<Ipv4Addr> {
    let IpAddr::V6(v6) = ip else {
        return None;
    };
    let octets = v6.octets();
    // ::ffff:a.b.c.d（IPv4 映射）与 ::a.b.c.d（IPv4 兼容；`::` 与 `::1` 落入 0.0.0.0/8，同样被拒）。
    let mapped = octets[..10].iter().all(|b| *b == 0) && octets[10] == 0xff && octets[11] == 0xff;
    if mapped || octets[..12].iter().all(|b| *b == 0) {
        return Some(Ipv4Addr::new(
            octets[12], octets[13], octets[14], octets[15],
        ));
    }
    // 64:ff9b::/96
    if octets[..12] == [0x00, 0x64, 0xff, 0x9b, 0, 0, 0, 0, 0, 0, 0, 0] {
        return Some(Ipv4Addr::new(
            octets[12], octets[13], octets[14], octets[15],
        ));
    }
    // 2002:AABB:CCDD::/48
    if octets[0] == 0x20 && octets[1] == 0x02 {
        return Some(Ipv4Addr::new(octets[2], octets[3], octets[4], octets[5]));
    }
    None
}

/// 拒绝清单：核心常量 ∪ `profile.denyExtra`。
#[derive(Clone, Debug)]
pub struct DenyList {
    nets: Vec<IpNet>,
}

impl DenyList {
    /// # Errors
    /// `extra` 含无法解析的网段。
    pub fn new(extra: &[String]) -> Result<Self, PolicyError> {
        let mut nets: Vec<IpNet> = CORE_DENY
            .iter()
            .map(|text| {
                text.parse::<IpNet>()
                    .map_err(|_| PolicyError::InvalidCidr((*text).to_owned()))
            })
            .collect::<Result<_, _>>()?;
        nets.extend(parse_nets(extra)?);
        Ok(Self { nets })
    }

    /// 全部网段的 CIDR 文本（BT 对端用同一份清单走防吸血的手动封禁层）。
    pub fn cidrs(&self) -> impl Iterator<Item = String> + '_ {
        self.nets.iter().map(ToString::to_string)
    }

    #[must_use]
    pub fn is_denied(&self, ip: IpAddr) -> bool {
        if self.nets.iter().any(|net| net.contains(&ip)) {
            return true;
        }
        embedded_v4(ip).is_some_and(|v4| self.nets.iter().any(|net| net.contains(&IpAddr::V4(v4))))
    }
}

/// 一次运行期使用的完整策略。
#[derive(Clone, Debug)]
pub struct Policy {
    deny: DenyList,
    allow_platform: Vec<IpNet>,
    /// 仅供库调用方（测试）注入的用户来源例外；二进制入口恒为空。
    source_allow: Vec<IpNet>,
}

impl Policy {
    /// # Errors
    /// `deny_extra` / `allow_platform` 含无法解析的网段。
    pub fn new(
        deny_extra: &[String],
        allow_platform: &[String],
        source_allow: Vec<IpNet>,
    ) -> Result<Self, PolicyError> {
        Ok(Self {
            deny: DenyList::new(deny_extra)?,
            allow_platform: parse_nets(allow_platform)?,
            source_allow,
        })
    }

    /// 拒绝清单（核心常量 ∪ `denyExtra`）。
    #[must_use]
    pub fn deny_list(&self) -> &DenyList {
        &self.deny
    }

    /// 用户来源能否连接该地址。`allowPlatform` 不参与。
    #[must_use]
    pub fn source_allows(&self, ip: IpAddr) -> bool {
        self.source_allow.iter().any(|net| net.contains(&ip)) || !self.deny.is_denied(ip)
    }

    /// worker 自身的控制 / 上传流量能否连接该地址。
    #[must_use]
    pub fn control_allows(&self, ip: IpAddr) -> bool {
        self.allow_platform.iter().any(|net| net.contains(&ip)) || !self.deny.is_denied(ip)
    }

    /// 控制流量的 URL 预检：主机是 IP 字面量时 reqwest 不走 DNS 解析器，须在发送前判定。
    ///
    /// # Errors
    /// 字面量地址被拒绝。
    pub fn check_control_url(&self, url: &url::Url) -> Result<(), BlockedAddress> {
        match url.host() {
            Some(url::Host::Ipv4(ip)) if !self.control_allows(IpAddr::V4(ip)) => {
                Err(BlockedAddress(IpAddr::V4(ip)))
            }
            Some(url::Host::Ipv6(ip)) if !self.control_allows(IpAddr::V6(ip)) => {
                Err(BlockedAddress(IpAddr::V6(ip)))
            }
            _ => Ok(()),
        }
    }
}

#[derive(Debug, thiserror::Error)]
#[error("目标地址 {0} 被连接期校验拒绝")]
pub struct BlockedAddress(pub IpAddr);

/// 控制流量 client 用的 DNS 解析器：系统解析后剔除被拒地址，全部被拒则解析失败。
#[derive(Clone, Debug)]
pub struct ControlResolver {
    policy: Arc<Policy>,
}

impl ControlResolver {
    #[must_use]
    pub fn new(policy: Arc<Policy>) -> Self {
        Self { policy }
    }
}

impl Resolve for ControlResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let policy = Arc::clone(&self.policy);
        Box::pin(async move {
            let host = name.as_str().to_owned();
            let resolved: Vec<SocketAddr> = tokio::net::lookup_host((host.as_str(), 0))
                .await
                .map_err(|error| Box::new(error) as Box<dyn std::error::Error + Send + Sync>)?
                .filter(|addr| policy.control_allows(addr.ip()))
                .collect();
            if resolved.is_empty() {
                let message = format!("{host} 解析出的地址全部被连接期校验拒绝");
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    message,
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            Ok(Box::new(resolved.into_iter()) as Addrs)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(text: &str) -> IpAddr {
        text.parse().unwrap()
    }

    fn policy(extra: &[&str], allow: &[&str]) -> Policy {
        let extra: Vec<String> = extra.iter().map(|s| (*s).to_owned()).collect();
        let allow: Vec<String> = allow.iter().map(|s| (*s).to_owned()).collect();
        Policy::new(&extra, &allow, Vec::new()).unwrap()
    }

    #[test]
    fn core_list_denies_private_loopback_linklocal_cgnat_multicast() {
        let p = policy(&[], &[]);
        for denied in [
            "10.1.2.3",
            "172.16.0.1",
            "172.31.255.255",
            "192.168.1.1",
            "127.0.0.1",
            "169.254.169.254",
            "100.64.0.1",
            "100.100.100.200",
            "100.127.255.255",
            "224.0.0.1",
            "239.255.255.250",
            "0.0.0.0",
            "255.255.255.255",
            "::1",
            "::",
            "fe80::1",
            "fd00::1",
            "ff02::1",
        ] {
            assert!(!p.source_allows(ip(denied)), "{denied} 应被拒绝");
        }
    }

    #[test]
    fn public_addresses_pass() {
        let p = policy(&[], &[]);
        for allowed in [
            "8.8.8.8",
            "1.1.1.1",
            "172.15.255.255",
            "172.32.0.1",
            "100.63.255.255",
            "100.128.0.1",
            "93.184.216.34",
            "2606:4700:4700::1111",
        ] {
            assert!(p.source_allows(ip(allowed)), "{allowed} 应放行");
        }
    }

    #[test]
    fn embedded_ipv4_forms_cannot_smuggle_private_targets() {
        let p = policy(&[], &[]);
        for denied in [
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "::ffff:10.0.0.1",
            "::10.0.0.1",
            "64:ff9b::a00:1",
            "2002:a00:1::1",
            "2002:7f00:1::",
        ] {
            assert!(!p.source_allows(ip(denied)), "{denied} 应被还原后拒绝");
        }
        assert!(p.source_allows(ip("::ffff:8.8.8.8")));
        assert!(p.source_allows(ip("64:ff9b::808:808")));
    }

    #[test]
    fn deny_extra_extends_the_core_list() {
        let p = policy(&["203.0.113.0/24", "2001:db8::/32"], &[]);
        assert!(!p.source_allows(ip("203.0.113.9")));
        assert!(!p.source_allows(ip("2001:db8::1")));
        assert!(p.source_allows(ip("203.0.114.1")));
    }

    #[test]
    fn allow_platform_exempts_control_traffic_only() {
        let p = policy(&[], &["100.118.0.0/16", "100.100.2.136/32"]);
        assert!(p.control_allows(ip("100.118.3.4")));
        assert!(p.control_allows(ip("100.100.2.136")));
        assert!(!p.source_allows(ip("100.118.3.4")));
        assert!(!p.source_allows(ip("100.100.2.136")));
        // 例外只覆盖列出的网段，其余内网仍拒绝。
        assert!(!p.control_allows(ip("10.0.0.5")));
        assert!(!p.control_allows(ip("100.100.100.200")));
    }

    #[test]
    fn source_allow_is_an_explicit_injection_for_embedders() {
        let allow: Vec<IpNet> = vec!["127.0.0.0/8".parse().unwrap()];
        let p = Policy::new(&[], &[], allow).unwrap();
        assert!(p.source_allows(ip("127.0.0.1")));
        assert!(!p.source_allows(ip("10.0.0.1")));
    }

    #[test]
    fn invalid_cidr_is_reported() {
        let bad = vec!["not-a-cidr".to_owned()];
        assert_eq!(
            Policy::new(&bad, &[], Vec::new()).unwrap_err(),
            PolicyError::InvalidCidr("not-a-cidr".to_owned())
        );
    }

    #[test]
    fn control_url_literals_are_prechecked() {
        let p = policy(&[], &["100.118.0.0/16"]);
        let blocked = url::Url::parse("http://169.254.169.254/latest").unwrap();
        assert!(p.check_control_url(&blocked).is_err());
        let platform = url::Url::parse("https://100.118.0.9/bucket").unwrap();
        assert!(p.check_control_url(&platform).is_ok());
        let named = url::Url::parse("https://api.example.test/").unwrap();
        assert!(p.check_control_url(&named).is_ok());
    }
}
