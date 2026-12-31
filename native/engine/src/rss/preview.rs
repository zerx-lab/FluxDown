use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::time::Duration;

use reqwest::redirect::Policy;
use url::{Host, Url};

use crate::egress::{Egress, client_builder};
use crate::proxy_config::{ProxyConfig, host_matches_no_proxy};
use crate::raster;

const TIMEOUT: Duration = Duration::from_secs(8);
static REQUESTS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(8);

/// The configured proxy would resolve the image target outside our validation path.
#[derive(Debug, thiserror::Error)]
#[error("image proxy cannot verify the destination")]
pub struct ProxyDestinationUnverifiable;

/// Loads a bounded PNG preview from a stored RSS image URL without subscription credentials.
pub async fn load(egress: &Egress, url: &str) -> anyhow::Result<Vec<u8>> {
    let _permit = REQUESTS.try_acquire()?;
    tokio::time::timeout(TIMEOUT, async {
        let bytes = fetch(egress, Url::parse(url)?).await?;
        Ok(raster::rss_thumbnail(bytes).await?)
    })
    .await?
}

async fn fetch(egress: &Egress, mut url: Url) -> anyhow::Result<Vec<u8>> {
    for _ in 0..5 {
        anyhow::ensure!(
            matches!(url.scheme(), "http" | "https")
                && url.username().is_empty()
                && url.password().is_none(),
            "invalid image URL"
        );
        ensure_public_host(&url)?;
        ensure_direct_route(egress, &url).await?;
        let builder = pin_public_host(&url, client_builder(&ProxyConfig::default(), "")?).await?;
        let mut response = builder.build()?.get(url.clone()).send().await?;
        if response.status().is_redirection() {
            let location = response
                .headers()
                .get(reqwest::header::LOCATION)
                .ok_or_else(|| anyhow::anyhow!("missing image redirect location"))?;
            let next = url.join(location.to_str()?)?;
            anyhow::ensure!(
                url.scheme() != "https" || next.scheme() == "https",
                "downgraded image redirect"
            );
            url = next;
            continue;
        }
        anyhow::ensure!(
            response.status().is_success(),
            "image request returned {}",
            response.status()
        );
        anyhow::ensure!(
            response
                .content_length()
                .is_none_or(|n| n <= raster::MAX_SOURCE_BYTES as u64),
            "image too large"
        );
        let mut bytes = Vec::new();
        while let Some(chunk) = response.chunk().await? {
            anyhow::ensure!(
                chunk.len() <= raster::MAX_SOURCE_BYTES - bytes.len(),
                "image too large"
            );
            bytes.extend_from_slice(&chunk);
        }
        return Ok(bytes);
    }
    anyhow::bail!("too many image redirects")
}

async fn ensure_direct_route(egress: &Egress, url: &Url) -> anyhow::Result<()> {
    let endpoint = egress.plan(url.as_str(), false).await?.proxy;
    if endpoint.is_some_and(|proxy| {
        !url.host_str()
            .is_some_and(|host| host_matches_no_proxy(host, &proxy.no_proxy))
    }) {
        return Err(ProxyDestinationUnverifiable.into());
    }
    Ok(())
}

/// Keeps the public addresses of a resolved image host.
fn vet_resolved(resolved: Vec<SocketAddr>) -> anyhow::Result<Vec<SocketAddr>> {
    // Dual-stack TUN proxies add an IPv6 fake-ip from their ULA pool.
    let all_fake = resolved.iter().any(|address| is_fake_ip(address.ip()))
        && resolved.iter().all(|address| match address.ip() {
            IpAddr::V6(ip) => ip.is_unique_local(),
            ip => is_fake_ip(ip),
        });
    let public: Vec<_> = resolved
        .into_iter()
        .filter(|address| public_ip(address.ip()))
        .collect();
    if public.is_empty() && all_fake {
        // TUN-mode proxies (Clash / Surge fake-ip) answer every domain from
        // 198.18.0.0/15 and pick the real destination themselves.
        return Err(ProxyDestinationUnverifiable.into());
    }
    anyhow::ensure!(!public.is_empty(), "no public image address");
    Ok(public)
}

fn is_fake_ip(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V4(ip) if matches!(ip.octets(), [198, 18 | 19, ..]))
}

fn is_teredo(ip: IpAddr) -> bool {
    matches!(ip, IpAddr::V6(ip) if matches!(ip.segments(), [0x2001, 0, ..]))
}

fn is_lan(ip: IpAddr) -> bool {
    match ip {
        // 100.64.0.0/10 is what overlay networks such as Tailscale hand out.
        IpAddr::V4(ip) => ip.is_private() || matches!(ip.octets(), [100, 64..=127, ..]),
        IpAddr::V6(ip) => ip.is_unique_local(),
    }
}

/// The address is on this machine or its private network.
pub(super) fn is_inside(ip: IpAddr) -> bool {
    let ip = ip.to_canonical();
    ip.is_loopback() || is_lan(ip)
}

/// A private service may redirect to another one. Another machine may not point
/// back at this one, and link-local (cloud metadata) stays out of reach.
fn inside_redirect(from: IpAddr, to: IpAddr) -> bool {
    let (from, to) = (from.to_canonical(), to.to_canonical());
    is_inside(from) && is_lan(to) || from.is_loopback() && to.is_loopback()
}

/// Literal counterpart of [`vet_untrusted`], checked before following.
pub(super) fn ensure_redirect_host(url: &Url, inside: Option<IpAddr>) -> anyhow::Result<()> {
    if let (Some(from), Some(to)) = (inside, literal_ip(url))
        && inside_redirect(from, to)
    {
        return Ok(());
    }
    ensure_public_host(url)
}

pub(super) fn literal_ip(url: &Url) -> Option<IpAddr> {
    match url.host()? {
        Host::Domain(_) => None,
        Host::Ipv4(ip) => Some(IpAddr::V4(ip)),
        Host::Ipv6(ip) => Some(IpAddr::V6(ip)),
    }
}

/// Call before routing; a forbidden literal is not a proxy error.
pub(super) fn ensure_public_host(url: &Url) -> anyhow::Result<()> {
    let public = match url.host() {
        Some(Host::Domain(_)) => true, // Checked after resolution and pinned before connecting.
        Some(Host::Ipv4(ip)) => public_ip(IpAddr::V4(ip)),
        Some(Host::Ipv6(ip)) => public_ip(IpAddr::V6(ip)),
        None => false,
    };
    anyhow::ensure!(public, "preview destination is not permitted");
    Ok(())
}

/// Addresses a subscription found in a page, or a redirect of a typed one, may
/// reach. TUN fake-ip answers do not name the real destination, so they are allowed
/// through; a private address only is when the redirect came from one (`inside`).
/// `strict` also refuses a mixed answer, for routes where the proxy, not this process,
/// picks the address; the Teredo answers of poisoned DNS lead nowhere and do not count.
pub(super) fn vet_untrusted(
    resolved: Vec<SocketAddr>,
    strict: bool,
    inside: Option<IpAddr>,
) -> anyhow::Result<Vec<SocketAddr>> {
    let count = resolved.iter().filter(|to| !is_teredo(to.ip())).count();
    let allowed: Vec<_> = resolved
        .into_iter()
        .filter(|address| {
            let ip = address.ip();
            public_ip(ip) || is_fake_ip(ip) || inside.is_some_and(|from| inside_redirect(from, ip))
        })
        .collect();
    anyhow::ensure!(
        !allowed.is_empty() && !(strict && allowed.len() != count),
        "destination is not permitted"
    );
    Ok(allowed)
}

/// Only for a confirmed direct route. Never let the connector re-resolve a vetted name.
async fn pin_public_host(
    url: &Url,
    builder: reqwest::ClientBuilder,
) -> anyhow::Result<reqwest::ClientBuilder> {
    let mut builder = builder
        .no_proxy()
        .redirect(Policy::none())
        .referer(false)
        .cookie_store(false);
    if let Some(Host::Domain(host)) = url.host() {
        let port = url
            .port_or_known_default()
            .ok_or_else(|| anyhow::anyhow!("missing preview port"))?;
        let resolved = tokio::net::lookup_host((host, port)).await?.collect();
        builder = builder.resolve_to_addrs(host, &vet_resolved(resolved)?);
    }
    Ok(builder)
}

pub(super) fn public_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => public_v4(ip),
        IpAddr::V6(ip) => {
            let [first, second, ..] = ip.segments();
            // NAT64 well-known prefix 64:ff9b::/96 (DNS64 / IPv6-only networks) wraps an
            // IPv4 target; validate that target. The local-use 64:ff9b:1::/48 stays rejected.
            if let [0x0064, 0xff9b, 0, 0, 0, 0, high, low] = ip.segments() {
                let [a, b] = high.to_be_bytes();
                let [c, d] = low.to_be_bytes();
                return public_v4(Ipv4Addr::new(a, b, c, d));
            }
            // Limit to global unicast; reject special assignments, tunneling, and documentation.
            first & 0xe000 == 0x2000
                && !(first == 0x2001 && (second <= 0x01ff || second == 0x0db8))
                && first != 0x2002
                && first != 0x3fff
        }
    }
}

fn public_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(matches!(a, 0 | 127 | 224..=255)
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_documentation()
        || (a == 100 && (64..=127).contains(&b))
        || (a == 192 && b == 0 && matches!(c, 0 | 2))
        || (a == 198 && matches!(b, 18 | 19)))
}

#[cfg(test)]
mod tests {
    use super::{
        Egress, ProxyDestinationUnverifiable, ensure_direct_route, load, public_ip, vet_resolved,
    };
    use crate::db::Db;

    #[tokio::test]
    async fn public_image_hosts_in_the_bypass_list_keep_the_direct_route() -> anyhow::Result<()> {
        let db = Db::connect("sqlite::memory:").await?;
        for (key, value) in [
            ("proxy_mode", "manual"),
            ("proxy_host", "127.0.0.1"),
            ("proxy_port", "8123"),
            ("proxy_no_list", ".example.org"),
        ] {
            db.set_config(key, value).await?;
        }
        let egress = Egress::new(db);
        ensure_direct_route(
            &egress,
            &url::Url::parse("https://images.example.org/cover.png")?,
        )
        .await?;
        let proxy_error = load(&egress, "https://images.example.com/cover.png")
            .await
            .expect_err("an image outside the bypass list must not use the proxy");
        assert!(proxy_error.is::<ProxyDestinationUnverifiable>());
        let private_error = load(&egress, "http://127.0.0.1/image.png")
            .await
            .expect_err("private targets must still be rejected");
        assert!(!private_error.is::<ProxyDestinationUnverifiable>());
        Ok(())
    }

    #[test]
    fn accepts_public_dual_stack_but_rejects_nonpublic_ipv6() -> anyhow::Result<()> {
        for address in [
            "1.1.1.1",
            "2606:4700:4700::1111",
            // NAT64 of 1.1.1.1 (RFC 6052 well-known prefix).
            "64:ff9b::101:101",
        ] {
            assert!(public_ip(address.parse()?), "{address}");
        }
        for address in [
            "127.0.0.1",
            "100.64.1.1",
            "::1",
            "::ffff:127.0.0.1",
            "64:ff9b::7f00:1",
            "fe80::1",
            "fc00::1",
            "2001:db8::1",
            "2002::1",
            // NAT64 of 10.0.0.1, and the local-use NAT64 prefix.
            "64:ff9b::a00:1",
            "64:ff9b:1::101:101",
            "3fff::1",
        ] {
            assert!(!public_ip(address.parse()?), "{address}");
        }
        Ok(())
    }

    #[test]
    fn tun_fake_ip_resolution_reports_an_unverifiable_proxy() -> anyhow::Result<()> {
        let fake: std::net::SocketAddr = "198.18.0.7:443".parse()?;
        let public: std::net::SocketAddr = "1.1.1.1:443".parse()?;
        let private: std::net::SocketAddr = "10.0.0.1:443".parse()?;

        let error = vet_resolved(vec![fake]).expect_err("fake-ip only");
        assert!(error.is::<ProxyDestinationUnverifiable>());
        assert_eq!(vet_resolved(vec![fake, public])?, vec![public]);
        // Dual-stack fake-ip: v2ray / sing-box and mihomo pools.
        for v6 in ["[fc00::7]:443", "[fdfe:dcba:9876::7]:443"] {
            let v6: std::net::SocketAddr = v6.parse()?;
            let error = vet_resolved(vec![v6, fake]).expect_err("fake-ip only");
            assert!(error.is::<ProxyDestinationUnverifiable>());
            let error = vet_resolved(vec![v6]).expect_err("a real private network");
            assert!(!error.is::<ProxyDestinationUnverifiable>());
        }
        let error = vet_resolved(vec![fake, private]).expect_err("no public address");
        assert!(!error.is::<ProxyDestinationUnverifiable>());
        let error = vet_resolved(Vec::new()).expect_err("nothing resolved");
        assert!(!error.is::<ProxyDestinationUnverifiable>());
        Ok(())
    }

    #[tokio::test]
    async fn local_destinations_never_receive_an_image_request() -> anyhow::Result<()> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        let egress = Egress::new(Db::connect("sqlite::memory:").await?);
        for host in ["127.0.0.1", "localhost", "[::ffff:127.0.0.1]"] {
            let result = load(&egress, &format!("http://{host}:{port}/image.png")).await;
            assert!(result.is_err(), "{host}");
        }
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), listener.accept())
                .await
                .is_err()
        );
        Ok(())
    }
}
