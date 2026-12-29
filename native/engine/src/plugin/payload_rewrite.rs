//! 宿主自身下载（更新、组件、插件包）的地址改写：按下载任务同一套 resolver 规则定案。

use std::collections::HashMap;
use std::sync::Arc;

use super::{PluginManager, ResolveRequest, ResolveResult};
use crate::egress::{EgressRewrite, PayloadRewriter, RewriteFuture};
use crate::logger::{log_info, log_warn};

impl PayloadRewriter for PluginManager {
    fn rewrite(self: Arc<Self>, url: String) -> RewriteFuture {
        Box::pin(async move { rewrite(self, &url).await })
    }
}

async fn rewrite(plugins: Arc<PluginManager>, url: &str) -> Option<EgressRewrite> {
    let manager = Arc::clone(&plugins);
    let source = url.to_owned();
    // resolver 只在插件专用 runtime 上执行（同下载任务的 resolve worker）；panic 由 JoinError 隔离。
    let joined = plugins
        .runtime_handle()
        .spawn(async move {
            let identity = manager.unattended_resolver(&source).await?;
            let request = ResolveRequest {
                task_id: String::new(),
                url: source,
                auth_ref: String::new(),
                cookies: String::new(),
                referrer: String::new(),
                user_agent: String::new(),
                extra_headers: HashMap::new(),
                resolver_item: String::new(),
            };
            let outcome = manager.resolve(&identity, request).await;
            Some((identity, outcome))
        })
        .await;
    let host = host_of(url);
    let (identity, outcome) = match joined {
        Ok(Some(found)) => found,
        Ok(None) => return None,
        Err(error) => {
            log_warn!("[egress] resolver task for {host} failed: {error}");
            return None;
        }
    };
    match outcome {
        Ok(Some(result)) => match single_direct_link(result) {
            Some((rewritten, headers)) if rewritten != url => {
                log_info!(
                    "[egress] plugin {identity} rewrote host download {host} -> {}",
                    host_of(&rewritten)
                );
                Some(EgressRewrite {
                    plugin: identity,
                    url: rewritten,
                    headers,
                })
            }
            Some(_) => None,
            None => {
                log_info!(
                    "[egress] plugin {identity} result for {host} is not a single https link; using original"
                );
                None
            }
        },
        Ok(None) => None,
        Err(error) => {
            log_warn!(
                "[egress] plugin {identity} resolve for {host} failed: {error:#}; using original"
            );
            None
        }
    }
}

/// 只接受单一 https 直链（可带请求头）；其余形态对宿主自身下载没有意义。
fn single_direct_link(result: ResolveResult) -> Option<(String, Vec<(String, String)>)> {
    if result.manifest.is_some()
        || !result.variants.is_empty()
        || result
            .audio_url
            .as_deref()
            .is_some_and(|audio| !audio.is_empty())
        || result.request.is_some()
    {
        return None;
    }
    let url = result.url.trim();
    let https = url::Url::parse(url)
        .is_ok_and(|parsed| parsed.scheme() == "https" && parsed.host_str().is_some());
    if !https {
        return None;
    }
    let mut headers: Vec<(String, String)> = result
        .extra_headers
        .unwrap_or_default()
        .into_iter()
        .collect();
    headers.sort();
    Some((url.to_owned(), headers))
}

/// 日志只记主机名：完整地址可能带签名参数。
fn host_of(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|parsed| parsed.host_str().map(str::to_owned))
        .unwrap_or_else(|| "<invalid url>".to_owned())
}

#[cfg(test)]
mod tests {
    use super::single_direct_link;
    use crate::plugin::ResolveResult;

    fn link(url: &str) -> ResolveResult {
        ResolveResult {
            url: url.to_owned(),
            ..ResolveResult::default()
        }
    }

    #[test]
    fn only_a_single_https_link_counts_as_a_rewrite() {
        assert_eq!(
            single_direct_link(link(" https://mirror.example/a.zip ")),
            Some(("https://mirror.example/a.zip".to_owned(), Vec::new()))
        );
        assert_eq!(
            single_direct_link(link("http://mirror.example/a.zip")),
            None
        );
        assert_eq!(single_direct_link(link("")), None);
        let mut with_audio = link("https://mirror.example/a.zip");
        with_audio.audio_url = Some("https://mirror.example/a.m4a".to_owned());
        assert_eq!(single_direct_link(with_audio), None);
        let mut with_manifest = link("https://mirror.example/a.zip");
        with_manifest.manifest = Some(crate::plugin::runtime::ResolveManifest::default());
        assert_eq!(single_direct_link(with_manifest), None);
    }
}
