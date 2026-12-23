//! 站点代理规则的逐请求路由：任务出口（沿用发送方自己的 client）与规则出口之间的切换。
//!
//! - [`EgressRouter`] 挂在 `RequestSpec.egress` 上，`http_request` 每一跳（含重定向、
//!   HLS/DASH 分片、探测）都会先问它：命中了与任务出口不同的规则，就换用该规则的 client。
//! - [`apply`] 在插件 resolver 改写最终链接之后重新匹配一次，必要时整体改道。

use std::sync::Arc;

use crate::client_cache;
use crate::events::EngineEvent;
use crate::job::DownloadParams;
use crate::logger::log_info;
use crate::tls::HttpVersion;

/// 在 resolver 补丁定下最终链接之后重新匹配规则。返回 `true` 表示本任务出口由规则
/// 决定（调用方据此跳过 PAC 修正）。
pub(crate) async fn apply(params: &mut DownloadParams) -> bool {
    let Some(router) = params.spec.egress.clone() else {
        return false;
    };
    let Some(rule) = router.rules().first_match(&params.url) else {
        return router.base_rule().is_some();
    };
    if Some(rule.index()) == router.base_rule() {
        return true;
    }
    let index = rule.index();
    let egress = rule.egress().clone();
    let ua = params.run_meta.user_agent.clone();
    let tls = params.run_meta.ignore_tls_errors;
    let built = tokio::task::spawn_blocking(move || {
        let proxy = egress.resolve();
        client_cache::get(&proxy, &ua, tls, HttpVersion::Http1).map(|client| (proxy, client))
    })
    .await;
    let (proxy, client) = match built {
        Ok(Ok(pair)) => pair,
        Ok(Err(e)) => {
            log_info!(
                "[proxy-rules] task {} 构建规则 #{} 出口 client 失败: {e:#}",
                params.task_id,
                index + 1
            );
            return router.base_rule().is_some();
        }
        Err(e) => {
            log_info!(
                "[proxy-rules] task {} 规则 #{} 出口构建任务异常: {e}",
                params.task_id,
                index + 1
            );
            return router.base_rule().is_some();
        }
    };
    let Some(rule) = router.rules().first_match(&params.url) else {
        return router.base_rule().is_some();
    };
    let label = rule.route_label(&proxy);
    let goes_through_proxy = proxy.mode != crate::proxy_config::ProxyMode::None;
    params.client = client;
    params.proxy_config = proxy;
    params.auto_proxy = None;
    if goes_through_proxy {
        crate::pac_route::route_through_proxy(params);
    }
    params.spec.egress = Some(Arc::new(router.with_base(index)));
    if let Err(error) = params.db.set_task_auto_route(&params.task_id, label).await {
        log_info!(
            "[proxy-rules] task {} auto_route 落库失败: {error:#}",
            params.task_id
        );
    }
    params.sink.emit(EngineEvent::TaskRouteChanged {
        task_id: params.task_id.clone(),
        route: label.to_string(),
    });
    log_info!(
        "[proxy-rules] task {} 最终链接命中规则 #{}，出口 {} endpoint={}",
        params.task_id,
        index + 1,
        label,
        params.proxy_config.log_endpoint()
    );
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::egress_router::EgressRouter;
    use crate::proxy_config::ProxyConfig;
    use crate::proxy_config::rules::ProxyRuleSet;
    use url::Url;

    fn rules(json: &str) -> Arc<ProxyRuleSet> {
        Arc::new(ProxyRuleSet::compile(json, &ProxyConfig::default()))
    }

    const RULES: &str = r#"[
        {"id":"a","match":"domain","pattern":"direct.test","action":"direct"},
        {"id":"b","match":"domain","pattern":"proxied.test","action":"custom","proxy":"http://127.0.0.1:9"}
    ]"#;

    #[tokio::test]
    async fn unmatched_and_base_rule_keep_the_senders_client() {
        let router = EgressRouter::new(rules(RULES), Some(1), "ua", false);
        let miss = Url::parse("https://other.test/x").unwrap();
        assert!(router.client_for(&miss).await.unwrap().is_none());
        let base = Url::parse("https://proxied.test/x").unwrap();
        assert!(router.client_for(&base).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn other_rule_switches_client() {
        let router = EgressRouter::new(rules(RULES), Some(1), "ua", false);
        let hit = Url::parse("https://direct.test/x").unwrap();
        assert!(router.client_for(&hit).await.unwrap().is_some());
        let none_base = EgressRouter::new(rules(RULES), None, "ua", false);
        let hit = Url::parse("https://proxied.test/x").unwrap();
        assert!(none_base.client_for(&hit).await.unwrap().is_some());
    }

    #[test]
    fn with_base_keeps_rules_and_updates_base() {
        let router = EgressRouter::new(rules(RULES), None, "ua", false).with_base(1);
        assert_eq!(router.base_rule(), Some(1));
        assert_eq!(router.rules().len(), 2);
    }
}
