//! 提交前把链接交插件解析成最终的单个来源（`daemon.plugin.resolveSource`），供不在本机下载的
//! 场景（云端离线下载）使用。
//!
//! 只读：不建任务、不写库、不弹选择——插件按无人值守规则选定（[`PluginManager::unattended_resolver`]），
//! 画质变体静默取插件给的默认项。结果里的取源上下文（Cookie / Referer / UA / 请求头）是请求参数
//! 与插件改写合并后的最终值；无法脱离本机使用的结果（清单、一次性链接、改写请求方法 / 请求体、
//! 仍是分段清单）报 [`Unsupported`]，由调用方拒绝而不是交出一个注定失败的来源。

use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use super::{PluginManager, ResolveRequest, ResolveResult};
use crate::intercept::RequestPatch;
use crate::logger::{log_info, log_warn};

/// 待解析的链接与浏览器 / 表单给出的取源上下文。
#[derive(Debug, Clone, Default)]
pub struct SourceResolveRequest {
    pub url: String,
    pub cookies: String,
    pub referrer: String,
    pub user_agent: String,
    pub extra_headers: HashMap<String, String>,
}

/// 解析出的最终来源。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ResolvedSource {
    pub url: String,
    pub audio_url: Option<String>,
    pub file_name: Option<String>,
    pub total_bytes: Option<i64>,
    pub cookies: String,
    pub referrer: String,
    pub user_agent: String,
    pub headers: BTreeMap<String, String>,
}

/// 插件结果无法交给本机以外下载方的原因。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Unsupported {
    /// 多文件清单，需要逐项二段解析。
    Manifest,
    /// 一次性 / 防探测链接。
    Ephemeral,
    /// 改写了请求方法或请求体。
    Request,
    /// 结果仍是 HLS / DASH 分段清单。
    Segmented,
}

/// [`resolve_source`] 的结果。
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SourceResolveOutcome {
    /// 没有插件处理该链接（或插件放行不改写）。
    Unmatched,
    Resolved {
        plugin_id: String,
        source: ResolvedSource,
    },
    Unsupported {
        plugin_id: String,
        reason: Unsupported,
    },
    Failed {
        plugin_id: String,
        error: String,
    },
}

/// HLS / DASH 分段清单地址（忽略查询串与片段）。
#[must_use]
pub fn is_segmented_url(url: &str) -> bool {
    crate::hls_downloader::is_hls_url(url) || crate::dash_downloader::is_dash_url(url)
}

/// 在插件专用 runtime 上选插件并解析（同下载任务的 resolve worker；panic 由 `JoinError` 隔离）。
pub async fn resolve_source(
    plugins: Arc<PluginManager>,
    request: SourceResolveRequest,
) -> SourceResolveOutcome {
    let manager = Arc::clone(&plugins);
    let host = host_of(&request.url);
    let joined = plugins
        .runtime_handle()
        .spawn(async move {
            let identity = manager.unattended_resolver(&request.url).await?;
            let call = ResolveRequest {
                task_id: String::new(),
                url: request.url.clone(),
                auth_ref: String::new(),
                cookies: request.cookies.clone(),
                referrer: request.referrer.clone(),
                user_agent: request.user_agent.clone(),
                extra_headers: request.extra_headers.clone(),
                resolver_item: String::new(),
            };
            let outcome = manager.resolve(&identity, call).await;
            Some((identity, request, outcome))
        })
        .await;
    let (plugin_id, request, outcome) = match joined {
        Ok(Some(found)) => found,
        Ok(None) => return SourceResolveOutcome::Unmatched,
        Err(error) => {
            log_warn!("[resolve-source] resolver task for {host} failed: {error}");
            return SourceResolveOutcome::Failed {
                plugin_id: String::new(),
                error: error.to_string(),
            };
        }
    };
    match outcome {
        Ok(Some(result)) => match settle(&request, result) {
            Ok(Some(source)) => {
                log_info!(
                    "[resolve-source] plugin {plugin_id} resolved {host} -> {}{}",
                    host_of(&source.url),
                    if source.audio_url.is_some() {
                        " (+audio)"
                    } else {
                        ""
                    }
                );
                SourceResolveOutcome::Resolved { plugin_id, source }
            }
            Ok(None) => SourceResolveOutcome::Unmatched,
            Err(reason) => {
                log_info!(
                    "[resolve-source] plugin {plugin_id} result for {host} unusable off-host: {reason:?}"
                );
                SourceResolveOutcome::Unsupported { plugin_id, reason }
            }
        },
        Ok(None) => SourceResolveOutcome::Unmatched,
        Err(error) => {
            log_warn!("[resolve-source] plugin {plugin_id} resolve for {host} failed: {error:#}");
            SourceResolveOutcome::Failed {
                plugin_id,
                error: error.to_string(),
            }
        }
    }
}

/// 把插件结果收敛成单个来源：变体静默取默认项，请求改写合并进取源上下文。
/// `Ok(None)` = 插件没有给出地址（视同放行不改写）。
fn settle(
    request: &SourceResolveRequest,
    mut result: ResolveResult,
) -> Result<Option<ResolvedSource>, Unsupported> {
    if result.manifest.is_some() {
        return Err(Unsupported::Manifest);
    }
    if result.ephemeral {
        return Err(Unsupported::Ephemeral);
    }
    collapse_variants(&mut result);
    let patch = RequestPatch {
        replace_headers: result.extra_headers.take(),
        ..result.request.take().unwrap_or_default()
    };
    if patch.ephemeral == Some(true) {
        return Err(Unsupported::Ephemeral);
    }
    let rewrites_method = patch
        .method
        .as_deref()
        .is_some_and(|method| !method.trim().eq_ignore_ascii_case("GET"));
    if rewrites_method || patch.body.is_some() || patch.clear_body {
        return Err(Unsupported::Request);
    }
    let url = patch
        .url
        .clone()
        .filter(|url| !url.trim().is_empty())
        .unwrap_or(result.url)
        .trim()
        .to_owned();
    if url.is_empty() {
        return Ok(None);
    }
    let audio_url = result
        .audio_url
        .map(|audio| audio.trim().to_owned())
        .filter(|audio| !audio.is_empty());
    if is_segmented_url(&url) || audio_url.as_deref().is_some_and(is_segmented_url) {
        return Err(Unsupported::Segmented);
    }
    let file_name = patch
        .file_name
        .clone()
        .or(result.file_name)
        .filter(|name| !name.trim().is_empty());
    let total_bytes = patch
        .total_bytes
        .or(result.total_bytes)
        .filter(|bytes| *bytes > 0);
    let headers = merged_headers(&request.extra_headers, &patch, &url);
    Ok(Some(ResolvedSource {
        audio_url,
        file_name,
        total_bytes,
        cookies: patch.cookies.unwrap_or_else(|| request.cookies.clone()),
        referrer: patch.referrer.unwrap_or_else(|| request.referrer.clone()),
        user_agent: patch
            .user_agent
            .unwrap_or_else(|| request.user_agent.clone()),
        headers,
        url,
    }))
}

/// 变体静默收敛：取 `default_variant_index`（越界按 0），选中变体的非空字段覆盖顶层
/// （同下载任务二段解析的静默收敛）。
fn collapse_variants(result: &mut ResolveResult) {
    let variants = std::mem::take(&mut result.variants);
    let index = usize::try_from(result.default_variant_index)
        .ok()
        .filter(|index| *index < variants.len())
        .unwrap_or(0);
    if let Some(variant) = variants.into_iter().nth(index) {
        result.url = variant.url;
        if variant.audio_url.is_some() {
            result.audio_url = variant.audio_url;
        }
        if variant.file_name.is_some() {
            result.file_name = variant.file_name;
        }
        if variant.total_bytes.is_some() {
            result.total_bytes = variant.total_bytes;
        }
    }
}

/// 请求头合并顺序同下载任务应用补丁：整表替换 → 逐个设置 → 删除 → 该地址所属站点的附加头。
/// 名字不分大小写，后写者覆盖。
fn merged_headers(
    base: &HashMap<String, String>,
    patch: &RequestPatch,
    url: &str,
) -> BTreeMap<String, String> {
    let mut headers: Vec<(String, String)> = match &patch.replace_headers {
        Some(replaced) => replaced
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        None => base.iter().map(|(k, v)| (k.clone(), v.clone())).collect(),
    };
    let mut set = |name: &str, value: &str| {
        headers.retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
        headers.push((name.to_owned(), value.to_owned()));
    };
    if let Some(extra) = &patch.set_headers {
        for (name, value) in extra {
            set(name, value);
        }
    }
    if let Some(origins) = &patch.origin_headers
        && let Some(site) = crate::auth::site_key(url)
    {
        for rule in origins.iter().filter(|rule| rule.origin == site) {
            for (name, value) in &rule.headers {
                set(name, value);
            }
        }
    }
    if let Some(removed) = &patch.remove_headers {
        headers.retain(|(name, _)| !removed.iter().any(|r| r.eq_ignore_ascii_case(name)));
    }
    headers.into_iter().collect()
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
    use std::collections::HashMap;

    use super::{ResolvedSource, SourceResolveRequest, Unsupported, settle};
    use crate::downloader::OriginHeaders;
    use crate::intercept::RequestPatch;
    use crate::plugin::{ResolveManifest, ResolveResult, ResolveVariant};

    fn request() -> SourceResolveRequest {
        SourceResolveRequest {
            url: "https://www.bilibili.com/video/BV1".to_owned(),
            cookies: "SESSDATA=1".to_owned(),
            referrer: String::new(),
            user_agent: "UA/1".to_owned(),
            extra_headers: HashMap::from([("Accept".to_owned(), "*/*".to_owned())]),
        }
    }

    fn variant(url: &str, audio: Option<&str>) -> ResolveVariant {
        ResolveVariant {
            label: url.to_owned(),
            url: url.to_owned(),
            audio_url: audio.map(str::to_owned),
            ..ResolveVariant::default()
        }
    }

    #[test]
    fn default_variant_wins_and_request_patch_merges_into_context() {
        let result = ResolveResult {
            variants: vec![
                variant(
                    "https://cdn.example/360.m4s",
                    Some("https://cdn.example/a1.m4s"),
                ),
                variant(
                    "https://cdn.example/1080.m4s",
                    Some("https://cdn.example/a2.m4s"),
                ),
            ],
            default_variant_index: 1,
            file_name: Some("视频.mp4".to_owned()),
            request: Some(RequestPatch {
                referrer: Some("https://www.bilibili.com/".to_owned()),
                set_headers: Some(HashMap::from([("accept".to_owned(), "video/*".to_owned())])),
                origin_headers: Some(vec![
                    OriginHeaders {
                        origin: "https://cdn.example".to_owned(),
                        headers: HashMap::from([("X-Sign".to_owned(), "s".to_owned())]),
                    },
                    OriginHeaders {
                        origin: "https://other.example".to_owned(),
                        headers: HashMap::from([("X-Other".to_owned(), "o".to_owned())]),
                    },
                ]),
                ..RequestPatch::default()
            }),
            ..ResolveResult::default()
        };
        let source = settle(&request(), result).unwrap().unwrap();
        assert_eq!(
            source,
            ResolvedSource {
                url: "https://cdn.example/1080.m4s".to_owned(),
                audio_url: Some("https://cdn.example/a2.m4s".to_owned()),
                file_name: Some("视频.mp4".to_owned()),
                total_bytes: None,
                cookies: "SESSDATA=1".to_owned(),
                referrer: "https://www.bilibili.com/".to_owned(),
                user_agent: "UA/1".to_owned(),
                headers: [
                    ("X-Sign".to_owned(), "s".to_owned()),
                    ("accept".to_owned(), "video/*".to_owned()),
                ]
                .into_iter()
                .collect(),
            }
        );
    }

    #[test]
    fn out_of_range_default_falls_back_to_first_variant() {
        let result = ResolveResult {
            variants: vec![variant("https://cdn.example/only.mp4", None)],
            default_variant_index: 7,
            ..ResolveResult::default()
        };
        let source = settle(&request(), result).unwrap().unwrap();
        assert_eq!(source.url, "https://cdn.example/only.mp4");
        assert_eq!(source.audio_url, None);
    }

    #[test]
    fn replaced_header_table_drops_request_headers() {
        let result = ResolveResult {
            url: "https://cdn.example/f.zip".to_owned(),
            extra_headers: Some(HashMap::from([("Referer".to_owned(), "r".to_owned())])),
            ..ResolveResult::default()
        };
        let source = settle(&request(), result).unwrap().unwrap();
        assert_eq!(
            source.headers.into_iter().collect::<Vec<_>>(),
            vec![("Referer".to_owned(), "r".to_owned())]
        );
    }

    #[test]
    fn results_unusable_off_host_are_rejected() {
        let manifest = ResolveResult {
            manifest: Some(ResolveManifest::default()),
            ..ResolveResult::default()
        };
        assert_eq!(settle(&request(), manifest), Err(Unsupported::Manifest));
        let ephemeral = ResolveResult {
            url: "https://cdn.example/once".to_owned(),
            ephemeral: true,
            ..ResolveResult::default()
        };
        assert_eq!(settle(&request(), ephemeral), Err(Unsupported::Ephemeral));
        let post = ResolveResult {
            url: "https://cdn.example/f".to_owned(),
            request: Some(RequestPatch {
                method: Some("POST".to_owned()),
                ..RequestPatch::default()
            }),
            ..ResolveResult::default()
        };
        assert_eq!(settle(&request(), post), Err(Unsupported::Request));
        let hls = ResolveResult {
            url: "https://cdn.example/master.M3U8?token=1#t".to_owned(),
            ..ResolveResult::default()
        };
        assert_eq!(settle(&request(), hls), Err(Unsupported::Segmented));
        let dash_audio = ResolveResult {
            url: "https://cdn.example/v.mp4".to_owned(),
            audio_url: Some("https://cdn.example/a.mpd".to_owned()),
            ..ResolveResult::default()
        };
        assert_eq!(settle(&request(), dash_audio), Err(Unsupported::Segmented));
    }

    #[test]
    fn empty_url_and_blank_audio_mean_pass_through_and_single_track() {
        assert_eq!(settle(&request(), ResolveResult::default()), Ok(None));
        let result = ResolveResult {
            url: " https://cdn.example/f.zip ".to_owned(),
            audio_url: Some("  ".to_owned()),
            total_bytes: Some(0),
            ..ResolveResult::default()
        };
        let source = settle(&request(), result).unwrap().unwrap();
        assert_eq!(source.url, "https://cdn.example/f.zip");
        assert_eq!(source.audio_url, None);
        assert_eq!(source.total_bytes, None);
    }
}
