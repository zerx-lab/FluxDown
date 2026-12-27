//! 出口必须能核实的请求（网页发现订阅、目录来源）用的代理判定：判定不了就失败，不改走直连。
use super::{ProxyConfig, ProxyMode, host_matches_no_proxy, proxy_bypass_list};
use url::Url;

// Resolve anew for each hop. A rule owns its own bypass semantics, while a
// subscription-specific proxy bypasses site rules altogether.
pub(crate) async fn strict_route<E: Send + 'static>(
    proxy_url: &str,
    global: &ProxyConfig,
    url: &Url,
    probe: fn() -> Result<ProxyConfig, E>,
    interrupted: E,
) -> Result<ProxyConfig, E> {
    let rule_system = if !proxy_url.is_empty() {
        let proxy = ProxyConfig::from_proxy_url(proxy_url);
        if proxy.mode != ProxyMode::System {
            return Ok(proxy);
        }
        false
    } else if let Some(rule) = global
        .rules
        .as_ref()
        .and_then(|rules| rules.first_match_url(url))
    {
        if !rule.egress().needs_detection() {
            return Ok(rule.egress().resolve());
        }
        true
    } else {
        if global.mode != ProxyMode::System {
            return Ok(global.clone());
        }
        false
    };
    // Unlike normal background polling, fail closed if a proxy may be required
    // but its routing cannot be verified. Never substitute a direct request.
    let mut config = tokio::task::spawn_blocking(probe)
        .await
        .map_err(|_| interrupted)??;
    if rule_system {
        config.no_proxy_list.clear();
    }
    Ok(config)
}

/// 该地址按 `proxy` 是否走代理。
pub(crate) fn uses_proxy(proxy: &ProxyConfig, url: &Url) -> bool {
    proxy.mode == ProxyMode::Manual
        && !url.host_str().is_some_and(|host| {
            host_matches_no_proxy(host, &proxy_bypass_list(&proxy.no_proxy_list))
        })
}
