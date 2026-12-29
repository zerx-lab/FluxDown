//! 按规则为请求选择出口的接口。

use crate::client_cache;
use crate::error::DownloadError;
use crate::proxy_config::rules::ProxyRuleSet;
use crate::tls::HttpVersion;
use reqwest::Client;
use std::sync::Arc;
use url::Url;

/// 逐请求规则路由器。
pub struct EgressRouter {
    rules: Arc<ProxyRuleSet>,
    /// 任务出口已由该规则决定时为其下标；命中同一条规则的请求沿用发送方自己的 client。
    base_rule: Option<usize>,
    user_agent: String,
    ignore_tls_errors: bool,
    /// 规则 client 的 HTTP 版本，与发送方 client 一致（HLS 为 `Any`，见 [`Self::with_http`]）。
    http: HttpVersion,
}

impl std::fmt::Debug for EgressRouter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EgressRouter")
            .field("base_rule", &self.base_rule)
            .field("rules", &self.rules.len())
            .finish()
    }
}

impl EgressRouter {
    pub fn new(
        rules: Arc<ProxyRuleSet>,
        base_rule: Option<usize>,
        user_agent: &str,
        ignore_tls_errors: bool,
    ) -> Self {
        Self {
            rules,
            base_rule,
            user_agent: user_agent.to_owned(),
            ignore_tls_errors,
            http: HttpVersion::Http1,
        }
    }

    pub(crate) fn rules(&self) -> &Arc<ProxyRuleSet> {
        &self.rules
    }

    pub(crate) fn base_rule(&self) -> Option<usize> {
        self.base_rule
    }

    pub(crate) fn with_base(&self, index: usize) -> Self {
        Self {
            rules: Arc::clone(&self.rules),
            base_rule: Some(index),
            user_agent: self.user_agent.clone(),
            ignore_tls_errors: self.ignore_tls_errors,
            http: self.http,
        }
    }

    /// 同一路由，但规则 client 改用 `http` 版本（换了任务 client 的 HTTP 版本时同步使用）。
    pub(crate) fn with_http(&self, http: HttpVersion) -> Self {
        Self {
            rules: Arc::clone(&self.rules),
            base_rule: self.base_rule,
            user_agent: self.user_agent.clone(),
            ignore_tls_errors: self.ignore_tls_errors,
            http,
        }
    }

    /// 该请求应使用的规则 client；`None` = 沿用发送方自己的 client（CDN 钉定、网卡、
    /// Auto 路径 client 均保持不变）。构建失败返回 `Err`，**不回退到任务出口**，
    /// 否则规则会被静默绕过。
    pub(crate) async fn client_for(&self, url: &Url) -> Result<Option<Client>, DownloadError> {
        let Some(rule) = self.rules.first_match_url(url) else {
            return Ok(None);
        };
        if Some(rule.index()) == self.base_rule {
            return Ok(None);
        }
        let egress = rule.egress().clone();
        if !egress.needs_detection()
            && let Some(client) = client_cache::lookup(
                &egress.resolve(),
                &self.user_agent,
                self.ignore_tls_errors,
                self.http,
            )
        {
            return Ok(Some(client));
        }
        let ua = self.user_agent.clone();
        let tls = self.ignore_tls_errors;
        let http = self.http;
        let client = tokio::task::spawn_blocking(move || {
            client_cache::get(&egress.resolve(), &ua, tls, http)
        })
        .await
        .map_err(|e| DownloadError::Other(format!("proxy rule client task failed: {e}")))??;
        Ok(Some(client))
    }
}
