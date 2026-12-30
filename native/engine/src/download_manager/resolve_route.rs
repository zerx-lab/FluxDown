use std::sync::Arc;

use futures_util::FutureExt;

use super::{DownloadProtocol, ProtocolProxies, ProxyConfig, is_bt_url, is_ed2k_url};
use crate::plugin::call_egress::{EgressOutcome, EgressPlan, PlanTask, plan_call};
use crate::plugin::{PluginError, PluginManager, ResolveRequest, ResolveResult, ResolveVariant};

pub(super) struct ResolverRoutes {
    pub overrides: Arc<ProtocolProxies>,
    replan: Option<(ProxyConfig, DownloadProtocol)>,
}

impl ResolverRoutes {
    pub fn new(
        global: &ProxyConfig,
        overrides: Arc<ProtocolProxies>,
        url: &str,
        task: PlanTask<'_>,
        has_audio: bool,
    ) -> (Result<EgressPlan, PluginError>, Self) {
        let protocol = DownloadProtocol::for_http_family(url, has_audio);
        let use_protocol = task.proxy_url.is_empty()
            && !global
                .rules
                .as_ref()
                .is_some_and(|rules| rules.first_match(url).is_some())
            && overrides.has_http_family_override()
            && !is_bt_url(url)
            && !is_ed2k_url(url);
        let initial = if use_protocol {
            protocol_plan(global, &overrides, url, task, protocol)
        } else {
            Ok(plan_call(global, url, task))
        };
        (
            initial,
            Self {
                overrides,
                replan: use_protocol.then(|| (global.clone(), protocol)),
            },
        )
    }

    pub fn retry_protocol(&self, url: &str, result: &ResolveResult) -> Option<DownloadProtocol> {
        let (_, initial) = self.replan.as_ref()?;
        let actual = result_protocol(url, result)?;
        (self.overrides.raw(*initial) != self.overrides.raw(actual)).then_some(actual)
    }

    pub async fn retry_plan(
        &self,
        url: &str,
        protocol: DownloadProtocol,
    ) -> Result<EgressPlan, PluginError> {
        let (global, _) = self.replan.as_ref().ok_or_else(|| {
            PluginError::Runtime("Missing protocol proxy context for resolver".to_owned())
        })?;
        let global = global.clone();
        let overrides = self.overrides.clone();
        let url = url.to_owned();
        tokio::task::spawn_blocking(move || {
            protocol_plan(&global, &overrides, &url, PlanTask::default(), protocol)
        })
        .await
        .map_err(|error| PluginError::Runtime(format!("Plan protocol proxy: {error}")))?
    }

    pub fn may_retry(&self) -> bool {
        self.replan.is_some()
    }
}

fn protocol_plan(
    global: &ProxyConfig,
    overrides: &ProtocolProxies,
    subject: &str,
    task: PlanTask<'_>,
    protocol: DownloadProtocol,
) -> Result<EgressPlan, PluginError> {
    let proxy = overrides
        .route(protocol)
        .map_err(|error| PluginError::Runtime(error.to_string()))?;
    Ok(match proxy {
        Some(proxy) => EgressPlan::fixed(proxy, true, global.rules.clone()),
        None => plan_call(global, subject, task),
    })
}

pub(super) async fn attempt(
    manager: &PluginManager,
    identity: &str,
    req: ResolveRequest,
    plan: Result<EgressPlan, PluginError>,
    policy: Option<Arc<crate::plugin::call_egress::ResolveUserAgent>>,
) -> (Result<Option<ResolveResult>, PluginError>, EgressOutcome) {
    let plan = match plan {
        Ok(plan) => plan,
        Err(error) => return (Err(error), EgressOutcome::default()),
    };
    match std::panic::AssertUnwindSafe(manager.resolve_scoped(identity, req, Some(plan), policy))
        .catch_unwind()
        .await
    {
        Ok(result) => result,
        Err(panic) => {
            let message = panic
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("resolver panicked");
            (
                Err(PluginError::Runtime(message.to_owned())),
                EgressOutcome::default(),
            )
        }
    }
}

fn result_protocol(source: &str, result: &ResolveResult) -> Option<DownloadProtocol> {
    let url = if result.url.is_empty() {
        source
    } else {
        &result.url
    };
    (result.manifest.is_none() && !is_bt_url(url) && !is_ed2k_url(url))
        .then(|| DownloadProtocol::for_http_family(url, result.audio_url.is_some()))
}

pub(super) struct VariantChoice {
    label: String,
    container: String,
    width: i64,
    height: i64,
    required_bandwidth: Option<i64>,
}

impl VariantChoice {
    pub fn new(variants: &[ResolveVariant], index: usize) -> Option<Self> {
        let variant = variants.get(index)?;
        let mut choice = Self {
            label: variant.label.clone(),
            container: variant.container.clone(),
            width: variant.width,
            height: variant.height,
            required_bandwidth: None,
        };
        if variants
            .iter()
            .filter(|variant| choice.matches(variant))
            .nth(1)
            .is_some()
        {
            choice.required_bandwidth = Some(variant.bandwidth);
        }
        Some(choice)
    }

    fn matches(&self, variant: &ResolveVariant) -> bool {
        self.label == variant.label
            && self.container == variant.container
            && self.width == variant.width
            && self.height == variant.height
            && self
                .required_bandwidth
                .is_none_or(|bandwidth| bandwidth == variant.bandwidth)
    }

    fn matching_index(&self, variants: &[ResolveVariant]) -> Option<usize> {
        let mut matches = variants
            .iter()
            .enumerate()
            .filter(|(_, variant)| self.matches(variant));
        let index = matches.next()?.0;
        matches.next().is_none().then_some(index)
    }
}

/// Accepts only the same uniquely identifiable variant on the second pass; a
/// result from another protocol could be bound to yet another exit and must not
/// reach the download.
pub(super) fn accept_retry(
    source: &str,
    mut result: Option<ResolveResult>,
    choice: Option<&VariantChoice>,
    protocol: DownloadProtocol,
    overrides: &ProtocolProxies,
) -> Result<Option<ResolveResult>, PluginError> {
    if let Some(resolved) = &mut result {
        if let Some(choice) = choice {
            let Some(index) = choice
                .matching_index(&resolved.variants)
                .and_then(|index| i32::try_from(index).ok())
            else {
                return Err(PluginError::InvalidOutput(
                    "Resolver changed or ambiguously matched the selected variant after switching protocol proxy"
                        .to_owned(),
                ));
            };
            let variants = std::mem::take(&mut resolved.variants);
            super::apply_chosen_variant(resolved, variants, index);
        } else if !resolved.variants.is_empty() {
            return Err(PluginError::InvalidOutput(
                "Resolver returned unexpected variants after switching protocol proxy".to_owned(),
            ));
        }
        if result_protocol(source, resolved)
            .is_some_and(|actual| overrides.raw(actual) == overrides.raw(protocol))
        {
            return Ok(result);
        }
    }
    Err(PluginError::InvalidOutput(
        "Resolver changed the download route after switching protocol proxy".to_owned(),
    ))
}

/// 收尾时由引擎合并 / 转封装的结果（独立音轨、HLS、DASH）按全局输出容器改写展示用容器，
/// 独立音轨的文件名换成最终扩展名，使选择框与落盘文件一致。格式取决于码流
/// （`auto` / `original`）时清空容器、不改文件名。重试结果须先经同一改写再做变体匹配。
pub(super) fn align_output_container(result: &mut ResolveResult, container: &str) {
    let ext = crate::media_output::predicted_ext(container);
    let top_pair = result.audio_url.as_deref().is_some_and(|a| !a.is_empty());
    for variant in &mut result.variants {
        let pair = match variant.audio_url.as_deref() {
            Some(audio) => !audio.is_empty(),
            None => top_pair,
        };
        if !pair && !engine_finalized(&variant.url) {
            continue;
        }
        variant.container = ext.unwrap_or_default().to_owned();
        if pair
            && let Some(ext) = ext
            && let Some(name) = &mut variant.file_name
        {
            *name = with_extension(name, ext);
        }
    }
    if top_pair
        && let Some(ext) = ext
        && let Some(name) = &mut result.file_name
    {
        *name = with_extension(name, ext);
    }
}

fn engine_finalized(url: &str) -> bool {
    crate::url_kind::is_hls_url(url) || crate::url_kind::is_dash_url(url)
}

/// 换扩展名：末段 `.xxx`（1–5 位字母数字）视为扩展名，否则直接追加。
fn with_extension(name: &str, ext: &str) -> String {
    match name.rsplit_once('.') {
        Some((stem, old))
            if !stem.is_empty()
                && (1..=5).contains(&old.len())
                && old.chars().all(|c| c.is_ascii_alphanumeric()) =>
        {
            format!("{stem}.{ext}")
        }
        _ => format!("{name}.{ext}"),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ProxyConfig, ResolveResult, ResolveVariant, ResolverRoutes, VariantChoice, accept_retry,
        align_output_container, with_extension,
    };
    use crate::protocol_proxy::{DownloadProtocol, ProtocolProxies};
    use std::sync::Arc;

    fn overrides(http: &str, hls: &str) -> ProtocolProxies {
        ProtocolProxies::from_config(
            &[
                ("proxy_protocol_http".to_owned(), http.to_owned()),
                ("proxy_protocol_hls".to_owned(), hls.to_owned()),
            ]
            .into(),
        )
    }

    fn resolved(url: &str) -> ResolveResult {
        ResolveResult {
            url: url.to_owned(),
            ..ResolveResult::default()
        }
    }

    fn variant(url: &str, bandwidth: i64) -> ResolveVariant {
        ResolveVariant {
            label: "1080p".to_owned(),
            url: url.to_owned(),
            bandwidth,
            width: 1920,
            height: 1080,
            container: "mp4".to_owned(),
            ..ResolveVariant::default()
        }
    }

    fn pair_variant(label: &str, audio: Option<&str>, name: &str) -> ResolveVariant {
        ResolveVariant {
            label: label.to_owned(),
            url: format!("https://cdn.test/{label}.mp4"),
            audio_url: audio.map(str::to_owned),
            file_name: Some(name.to_owned()),
            container: "mp4".to_owned(),
            ..ResolveVariant::default()
        }
    }

    #[test]
    fn merged_variants_follow_output_container() {
        let mut res = ResolveResult {
            variants: vec![
                pair_variant("1080p", Some("https://cdn.test/a.m4a"), "Mix｜開車.mp4"),
                // 仅音频：显式空音轨 = 普通下载，保持插件给的容器与文件名。
                pair_variant("audio", Some(""), "Mix｜開車.m4a"),
                ResolveVariant {
                    label: "hls".to_owned(),
                    url: "https://cdn.test/master.m3u8".to_owned(),
                    file_name: Some("live.mp4".to_owned()),
                    container: "mp4".to_owned(),
                    ..ResolveVariant::default()
                },
            ],
            ..ResolveResult::default()
        };
        align_output_container(&mut res, "mkv");
        assert_eq!(res.variants[0].container, "mkv");
        assert_eq!(res.variants[0].file_name.as_deref(), Some("Mix｜開車.mkv"));
        assert_eq!(res.variants[1].container, "mp4");
        assert_eq!(res.variants[1].file_name.as_deref(), Some("Mix｜開車.m4a"));
        // HLS 的文件名由下载器归一（.ts → 收尾改名），只改展示容器。
        assert_eq!(res.variants[2].container, "mkv");
        assert_eq!(res.variants[2].file_name.as_deref(), Some("live.mp4"));
    }

    #[test]
    fn undetermined_container_is_cleared_and_top_level_pair_renamed() {
        let mut res = ResolveResult {
            audio_url: Some("https://cdn.test/a.m4a".to_owned()),
            file_name: Some("clip.webm".to_owned()),
            variants: vec![pair_variant("720p", None, "clip.webm")],
            ..ResolveResult::default()
        };
        align_output_container(&mut res, "auto");
        assert_eq!(res.variants[0].container, "");
        assert_eq!(res.variants[0].file_name.as_deref(), Some("clip.webm"));
        align_output_container(&mut res, "bogus");
        assert_eq!(res.variants[0].container, "mp4");
        assert_eq!(res.file_name.as_deref(), Some("clip.mp4"));
    }

    #[test]
    fn extension_replacement_keeps_dotted_titles() {
        assert_eq!(with_extension("a.b.webm", "mkv"), "a.b.mkv");
        assert_eq!(with_extension("Vol.1 第二集", "mp4"), "Vol.1 第二集.mp4");
        assert_eq!(with_extension(".hidden", "mp4"), ".hidden.mp4");
        assert_eq!(with_extension("noext", "mkv"), "noext.mkv");
    }

    #[test]
    fn does_not_retry_when_protocols_share_exit() {
        let overrides = overrides("socks5://proxy.test:1080", "socks5://proxy.test:1080");
        let routes = ResolverRoutes {
            overrides: Arc::new(overrides),
            replan: Some((ProxyConfig::default(), DownloadProtocol::Http)),
        };

        assert_eq!(
            routes.retry_protocol(
                "https://source.test/video",
                &resolved("https://cdn.test/live.m3u8")
            ),
            None
        );
    }

    #[test]
    fn retry_accepts_same_variant_after_protocol_switch() {
        let overrides = overrides("socks5://http.test:1080", "socks5://hls.test:1080");
        let mut first = resolved("");
        let lower_quality = |url| ResolveVariant {
            label: "720p".to_owned(),
            ..variant(url, 500)
        };
        first.variants = vec![
            lower_quality("https://cdn.test/old-720.m3u8"),
            variant("https://cdn.test/old.m3u8", 1_000),
        ];
        let choice = VariantChoice::new(&first.variants, 1).expect("selected variant");
        let mut replacement = resolved("");
        replacement.variants = vec![
            variant("https://cdn.test/new.m3u8", 1_500),
            lower_quality("https://cdn.test/new-720.m3u8"),
        ];

        let accepted = accept_retry(
            "https://source.test/video",
            Some(replacement),
            Some(&choice),
            DownloadProtocol::Hls,
            &overrides,
        )
        .unwrap()
        .unwrap();

        assert_eq!(accepted.url, "https://cdn.test/new.m3u8");
        assert!(accepted.variants.is_empty());
    }

    #[test]
    fn retry_rejects_variant_mismatch() {
        let overrides = overrides("socks5://http.test:1080", "socks5://hls.test:1080");
        let choice = VariantChoice::new(&[variant("https://cdn.test/old.m3u8", 1_000)], 0)
            .expect("selected variant");
        let mut replacement = resolved("");
        replacement.variants = vec![ResolveVariant {
            label: "720p".to_owned(),
            ..variant("https://cdn.test/new.m3u8", 1_000)
        }];

        assert!(
            accept_retry(
                "https://source.test/video",
                Some(replacement),
                Some(&choice),
                DownloadProtocol::Hls,
                &overrides,
            )
            .is_err()
        );
    }

    #[test]
    fn retry_rejects_a_different_exit() {
        let overrides = overrides("socks5://http.test:1080", "socks5://hls.test:1080");

        assert!(
            accept_retry(
                "https://source.test/video",
                Some(resolved("https://cdn.test/video.mp4")),
                None,
                DownloadProtocol::Hls,
                &overrides,
            )
            .is_err()
        );
    }

    #[test]
    fn protocol_switch_is_selected_for_the_replacement_plan() {
        let overrides = overrides("socks5://http.test:1080", "socks5://hls.test:1080");
        let routes = ResolverRoutes {
            overrides: Arc::new(overrides),
            replan: Some((ProxyConfig::default(), DownloadProtocol::Http)),
        };

        assert_eq!(
            routes.retry_protocol(
                "https://source.test/video",
                &resolved("https://cdn.test/live.m3u8")
            ),
            Some(DownloadProtocol::Hls)
        );
    }

    #[tokio::test]
    async fn retry_plan_uses_resolved_protocol_override() {
        let routes = ResolverRoutes {
            overrides: Arc::new(overrides(
                "socks5://http.test:1080",
                "socks5://hls.test:1080",
            )),
            replan: Some((ProxyConfig::default(), DownloadProtocol::Http)),
        };

        let plan = routes
            .retry_plan("https://source.test/video", DownloadProtocol::Hls)
            .await
            .unwrap();

        assert_eq!(plan.steps[0].proxy.host, "hls.test");
    }
}
