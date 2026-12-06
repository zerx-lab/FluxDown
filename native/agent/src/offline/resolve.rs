//! 提交前的来源识别：云端离线节点只会按链接逐字节取源，既不能执行本机插件，也不能合并 HLS /
//! DASH 分段流。建任务前在本机把这两类来源挡下或换成可取的形态：
//! - 路径后缀是 `.m3u8` / `.m3u` / `.mpd` 的 http 来源直接拒绝（云端同口径兜底）；
//! - 非捕获的 http 来源先交 daemon 的插件无人值守解析（`daemon.plugin.resolveSource`）：命中且
//!   成功的结果（最终地址、可选音频轨、取源上下文）替换来源；命中但失败、或结果无法脱离本机
//!   使用（多文件清单 / 一次性链接 / 改写请求 / 仍是分段流）的拒绝。
//!
//! 解析结果里的 Cookie / 请求头都是凭据：只并入取源请求上下文，不进日志。

use std::collections::HashMap;

use fluxdown_protocol::{ApplicationErrorCode, ErrorReason, ResolveSourceResponse, RpcErrorData};

use super::request::SourceContext;

/// 云端无法合并的 HLS / DASH 分段清单的路径后缀（小写）。
const SEGMENTED_SUFFIXES: [&str; 3] = [".m3u8", ".m3u", ".mpd"];

/// 来源路径（忽略 query / fragment，大小写不敏感）以 HLS / DASH 清单后缀结尾。无法解析的地址不
/// 在此判定，交由云端校验。
pub(super) fn is_segmented_manifest(url: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    let path = parsed.path().to_ascii_lowercase();
    SEGMENTED_SUFFIXES
        .iter()
        .any(|suffix| path.ends_with(suffix))
}

/// 来源需要云端不具备的能力（分段流媒体、插件的一次性链接等），只能用本机下载。
pub(super) fn source_unsupported() -> RpcErrorData {
    let mut data = RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false)
        .with_reason(ErrorReason::OfflineSourceUnsupported);
    data.field = Some("source".to_owned());
    data
}

/// 插件命中并成功解析后的来源。
pub(super) struct Resolved {
    pub url: String,
    /// 视频 + 音频分轨来源的音频地址。
    pub audio_url: Option<String>,
    /// 插件给出的文件名（用户没填任务名时作任务名）。
    pub file_name: Option<String>,
}

/// 落实 `daemon.plugin.resolveSource` 的结果：未命中返回 `Ok(None)`（按原链接继续，上下文不变）；
/// 命中且成功时把解析返回的 Cookie / Referer / UA / 请求头覆盖合并进 `context`。
pub(super) fn apply(
    response: ResolveSourceResponse,
    context: &mut SourceContext,
) -> Result<Option<Resolved>, RpcErrorData> {
    let ResolveSourceResponse {
        matched,
        plugin_id,
        url,
        audio_url,
        file_name,
        total_bytes: _,
        cookies,
        referrer,
        user_agent,
        headers,
        unsupported,
        error,
    } = response;
    if !matched {
        return Ok(None);
    }
    if !error.trim().is_empty() {
        // 失败说明可能带链接 / 令牌：只记插件身份。
        tracing::info!(plugin = %plugin_id, "offline: plugin could not resolve the source");
        return Err(source_unsupported());
    }
    if let Some(reason) = unsupported {
        tracing::info!(plugin = %plugin_id, ?reason, "offline: plugin result cannot leave this device");
        return Err(source_unsupported());
    }
    // 解析后的地址超长、协议不对或仍是分段清单，云端同样无法取。
    let url = super::http_source_url(Some(&url)).map_err(|_| source_unsupported())?;
    let audio_url = audio_url
        .as_deref()
        .map(str::trim)
        .filter(|audio| !audio.is_empty())
        .map(|audio| super::http_source_url(Some(audio)).map_err(|_| source_unsupported()))
        .transpose()?;
    if !cookies.trim().is_empty() {
        context.cookies = cookies;
        drop_header(&mut context.headers, "cookie");
    }
    if !referrer.trim().is_empty() {
        context.referrer = referrer;
        drop_header(&mut context.headers, "referer");
    }
    if !user_agent.trim().is_empty() {
        context.user_agent = user_agent;
        drop_header(&mut context.headers, "user-agent");
    }
    for (name, value) in headers {
        drop_header(&mut context.headers, &name);
        context.headers.insert(name, value);
    }
    Ok(Some(Resolved {
        url,
        audio_url,
        file_name,
    }))
}

/// 请求头名字不分大小写：去掉同名的旧头，免得新旧两条并存时由哈希顺序决定谁生效。
fn drop_header(headers: &mut HashMap<String, String>, name: &str) {
    let name = name.trim();
    headers.retain(|existing, _| !existing.trim().eq_ignore_ascii_case(name));
}
