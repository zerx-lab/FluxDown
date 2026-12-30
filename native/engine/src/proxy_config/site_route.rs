//! 单个地址的出口：订阅预览（逐跳）与目录来源共用，路线与订阅轮询一致。
//! 预览能通过的地址订阅后也要能更新，所以探测不到系统代理时同样直连，不另立更严的判定。

use super::{ProxyConfig, ProxyMode, host_matches_no_proxy, proxy_bypass_list};
use url::Url;

/// `proxy_url`（订阅自带代理）优先于站点规则，站点规则优先于全局设置。
///
/// 返回值已解析为 `Manual` / `None`；只有全局的 `Auto` 原样返回：先直连，连不上时由调用方
/// 换用 [`crate::auto_proxy::resolve_candidates`] 的候选。
pub(crate) async fn route_for(proxy_url: &str, global: &ProxyConfig, url: &Url) -> ProxyConfig {
    global.warm_system_proxy(proxy_url).await;
    if !proxy_url.is_empty() {
        return ProxyConfig::from_proxy_url(proxy_url).resolve();
    }
    if let Some(rule) = global
        .rules
        .as_ref()
        .and_then(|rules| rules.first_match_url(url))
    {
        return rule.egress().resolve();
    }
    if global.mode == ProxyMode::Auto {
        return global.clone();
    }
    global.resolve()
}

/// 该地址按 `proxy` 是否走代理。
pub(crate) fn uses_proxy(proxy: &ProxyConfig, url: &Url) -> bool {
    proxy.mode == ProxyMode::Manual
        && !url.host_str().is_some_and(|host| {
            host_matches_no_proxy(host, &proxy_bypass_list(&proxy.no_proxy_list))
        })
}
