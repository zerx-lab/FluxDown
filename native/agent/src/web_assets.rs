//! 嵌入式 Web SPA 托管 —— 构建期由 `build.rs` 把 `web/dist` 全量 `include_bytes!`
//! 进二进制，运行期无需任何外部目录（单文件分发：下载 → 运行 → 打开浏览器）。
//!
//! 与旧的 `ServeDir` 磁盘托管的差异：
//! - **ETag 取代 Last-Modified**：嵌入资源没有 mtime，改用构建期算好的内容哈希，
//!   `If-None-Match` 命中回 304（语义更强，且不受解包时间戳影响）。
//! - **不支持 Range**：SPA 资源全是小文件整取，不宣告 `Accept-Ranges`。
//! - 未命中的路径一律回 `index.html`（HTTP 200），保持 SPA 前端路由可直接刷新，
//!   与旧的 `ServeDir::fallback(ServeFile)` 行为一致。
//!
//! `FLUXDOWN_WEBROOT` 仍可把托管切回磁盘目录（见 `config`），本模块只负责内嵌路径。

use std::borrow::Cow;
use std::io::Read as _;

use axum::body::Body;
use axum::http::header::{
    ACCEPT_ENCODING, ACCESS_CONTROL_ALLOW_ORIGIN, ALLOW, CACHE_CONTROL, CONTENT_ENCODING,
    CONTENT_LENGTH, CONTENT_TYPE, ETAG, IF_NONE_MATCH, VARY,
};
use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::response::{IntoResponse, Response};

/// 一个嵌入资源。字段全部由 `build.rs` 生成，运行期只读。
pub(crate) struct EmbeddedAsset {
    /// URL 路径（`/` 分隔，无前导斜杠），例如 `assets/index-Cn5SIYx8.js`。
    pub path: &'static str,
    /// `gzip` 为真时是压缩后的字节。
    pub bytes: &'static [u8],
    pub gzip: bool,
    pub content_type: &'static str,
    /// 带引号的强 ETag，直接作为响应头值。
    pub etag: &'static str,
}

// 生成表按 path 升序（`BTreeMap` 遍历序），运行期二分查找。
// 未启用 `web-ui` feature 时不嵌入任何资源（`build.rs` 也不扫描 `web/dist`）。
#[cfg(feature = "web-ui")]
include!(concat!(env!("OUT_DIR"), "/web_assets.rs"));
#[cfg(not(feature = "web-ui"))]
pub(crate) static EMBEDDED_ASSETS: &[EmbeddedAsset] = &[];

/// SPA 入口文件。任何未命中的路径都回退到它。
const INDEX: &str = "index.html";

/// 是否有嵌入的 Web UI（构建时 `web/dist` 缺失则为 false）。
pub(crate) fn is_embedded() -> bool {
    !EMBEDDED_ASSETS.is_empty()
}

/// 嵌入资源数量与总字节数（启动日志用）。
pub(crate) fn stats() -> (usize, usize) {
    (
        EMBEDDED_ASSETS.len(),
        EMBEDDED_ASSETS.iter().map(|a| a.bytes.len()).sum(),
    )
}

/// SPA 兜底 handler：挂在 `Router::fallback`，接管所有未被 API 路由命中的请求。
pub(crate) async fn handler(method: Method, uri: Uri, headers: HeaderMap) -> Response {
    if !matches!(method, Method::GET | Method::HEAD) {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(ALLOW, HeaderValue::from_static("GET, HEAD"))],
        )
            .into_response();
    }
    let Some(asset) = resolve(uri.path()) else {
        return not_embedded();
    };
    respond(asset, &method, &headers)
}

/// `FLUXDOWN_WEBROOT` 磁盘托管：语义与嵌入托管一致（GET/HEAD、目录 `index.html`、
/// 未命中回退 `index.html`），但不做 ETag/缓存分档——磁盘覆盖用于自定义 / 调试前端，
/// 一律 `no-cache`。目录缺失或缺 `index.html` 时回 503 提示页。
pub(crate) async fn disk_handler(root: std::path::PathBuf, method: Method, uri: Uri) -> Response {
    if !matches!(method, Method::GET | Method::HEAD) {
        return (
            StatusCode::METHOD_NOT_ALLOWED,
            [(ALLOW, HeaderValue::from_static("GET, HEAD"))],
        )
            .into_response();
    }
    let index = root.join(INDEX);
    let candidate = disk_candidate(&root, uri.path()).unwrap_or_else(|| index.clone());
    let target = match tokio::fs::metadata(&candidate).await {
        Ok(meta) if meta.is_file() => candidate,
        Ok(meta) if meta.is_dir() => {
            let nested = candidate.join(INDEX);
            if tokio::fs::metadata(&nested)
                .await
                .is_ok_and(|m| m.is_file())
            {
                nested
            } else {
                index
            }
        }
        _ => index,
    };
    let bytes = match tokio::fs::read(&target).await {
        Ok(bytes) => bytes,
        Err(_) => return not_embedded(),
    };
    let content_type = disk_content_type(&target);
    let length = HeaderValue::from(bytes.len());
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(bytes)
    };
    (
        [
            (CONTENT_TYPE, HeaderValue::from_static(content_type)),
            (CACHE_CONTROL, HeaderValue::from_static("no-cache")),
            (CONTENT_LENGTH, length),
        ],
        body,
    )
        .into_response()
}

/// URL 路径 → 位于 `root` 之下的磁盘路径；含 `..` / 反斜杠 / 盘符 / NUL 等逃逸迹象 → `None`。
fn disk_candidate(root: &std::path::Path, raw_path: &str) -> Option<std::path::PathBuf> {
    let decoded = percent_decode(raw_path.trim_start_matches('/'))?;
    if decoded.is_empty() {
        return None;
    }
    let mut path = root.to_path_buf();
    for segment in decoded.split('/') {
        if segment.is_empty() || segment == "." {
            continue;
        }
        if segment == ".." || segment.contains(['\\', ':', '\0']) {
            return None;
        }
        path.push(segment);
    }
    Some(path)
}

fn disk_content_type(path: &std::path::Path) -> &'static str {
    match path
        .extension()
        .and_then(|ext| ext.to_str())
        .map(str::to_ascii_lowercase)
        .as_deref()
    {
        Some("html" | "htm") => "text/html; charset=utf-8",
        Some("js" | "mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json" | "map") => "application/json",
        Some("webmanifest") => "application/manifest+json",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("jpg" | "jpeg") => "image/jpeg",
        Some("gif") => "image/gif",
        Some("webp") => "image/webp",
        Some("avif") => "image/avif",
        Some("ico") => "image/x-icon",
        Some("woff") => "font/woff",
        Some("woff2") => "font/woff2",
        Some("ttf") => "font/ttf",
        Some("otf") => "font/otf",
        Some("wasm") => "application/wasm",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

/// URL 路径 → 资源。未命中回退 `index.html`（SPA 前端路由）。
fn resolve(raw_path: &str) -> Option<&'static EmbeddedAsset> {
    let decoded = percent_decode(raw_path.trim_start_matches('/'));
    let hit = decoded.as_deref().and_then(|p| {
        if p.is_empty() {
            return None;
        }
        // 目录形式（`/foo/`）先试其 index.html，再落 SPA 兜底。
        let direct = lookup(p);
        if direct.is_some() {
            return direct;
        }
        p.ends_with('/')
            .then(|| lookup(&format!("{p}{INDEX}")))
            .flatten()
    });
    hit.or_else(|| lookup(INDEX))
}

fn lookup(path: &str) -> Option<&'static EmbeddedAsset> {
    EMBEDDED_ASSETS
        .binary_search_by(|a| a.path.cmp(path))
        .ok()
        .map(|i| &EMBEDDED_ASSETS[i])
}

fn respond(asset: &'static EmbeddedAsset, method: &Method, headers: &HeaderMap) -> Response {
    let etag = HeaderValue::from_static(asset.etag);
    let cache = HeaderValue::from_static(cache_control(asset));
    if headers
        .get(IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| etag_matches(v, asset.etag))
    {
        return (
            StatusCode::NOT_MODIFIED,
            [(ETAG, etag), (CACHE_CONTROL, cache)],
        )
            .into_response();
    }
    // 不支持 gzip 的客户端极少（部分脚本与老代理），现场解压即可，不为它们再嵌一份原文。
    let (body, encoding) = match (asset.gzip, asset.gzip && accepts_gzip(headers)) {
        (false, _) => (Cow::Borrowed(asset.bytes), None),
        (true, true) => (Cow::Borrowed(asset.bytes), Some("gzip")),
        (true, false) => {
            let mut raw = Vec::new();
            if let Err(error) = flate2::read::GzDecoder::new(asset.bytes).read_to_end(&mut raw) {
                tracing::error!(path = asset.path, %error, "embedded web asset is corrupt");
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
            (Cow::Owned(raw), None)
        }
    };
    let mut response = (
        [
            (CONTENT_TYPE, HeaderValue::from_static(asset.content_type)),
            (ETAG, etag),
            (CACHE_CONTROL, cache),
            (CONTENT_LENGTH, HeaderValue::from(body.len())),
        ],
        // HEAD 只给长度，不写出正文。
        match body {
            _ if method == Method::HEAD => Body::empty(),
            Cow::Borrowed(bytes) => Body::from(bytes),
            Cow::Owned(bytes) => Body::from(bytes),
        },
    )
        .into_response();
    let headers = response.headers_mut();
    if let Some(encoding) = encoding {
        headers.insert(CONTENT_ENCODING, HeaderValue::from_static(encoding));
    }
    if asset.gzip {
        headers.insert(VARY, HeaderValue::from_static("accept-encoding"));
    }
    response
}

/// `Accept-Encoding` 是否接受 gzip：列出 `gzip` 或 `*`，且权重不为 0。
fn accepts_gzip(headers: &HeaderMap) -> bool {
    let accepted = headers
        .get_all(ACCEPT_ENCODING)
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .filter_map(|item| {
            let mut parts = item.split(';').map(str::trim);
            let name = parts.next()?;
            let refused = parts.any(|p| {
                p.strip_prefix("q=")
                    .and_then(|q| q.parse::<f32>().ok())
                    .is_some_and(|q| q <= 0.0)
            });
            Some((name, !refused))
        });
    let mut any = false;
    for (name, allowed) in accepted {
        if name.eq_ignore_ascii_case("gzip") {
            return allowed;
        }
        any |= name == "*" && allowed;
    }
    any
}

/// 构建时没有嵌入前端（开发构建未先跑 `bun run build`）时的自解释页面：
/// 503 而非 404，明确区分「服务器活着但没有 UI」与「路径不存在」。
fn not_embedded() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [(
            CONTENT_TYPE,
            HeaderValue::from_static("text/plain; charset=utf-8"),
        )],
        "FluxDown Server: Web UI is not embedded in this build.\n\
         Build it with `cd web && bun run build` then rebuild the server,\n\
         or point FLUXDOWN_WEBROOT at an existing web build directory.\n\
         \n\
         本构建未嵌入 Web 界面：先在 web/ 执行 `bun run build` 再重新编译服务器，\n\
         或用 FLUXDOWN_WEBROOT 指向已构建好的前端目录。\n\
         \n\
         The REST API / WebSocket endpoints are unaffected.\n",
    )
        .into_response()
}

/// `If-None-Match` 匹配：`*` 或列表中任一 tag 相等（忽略 `W/` 弱前缀）。
fn etag_matches(header: &str, etag: &str) -> bool {
    let header = header.trim();
    if header == "*" {
        return true;
    }
    header
        .split(',')
        .map(|t| t.trim().trim_start_matches("W/"))
        .any(|t| t == etag)
}

/// 缓存分档只依据两条与「文件名清单 / 目录前缀」无关的事实，新增任何资产都
/// 自动落到正确的档位：
/// 1. **HTML 文档一律 revalidate**——它引用的是带哈希的 chunk 名，浏览器若拿
///    到旧 HTML 就会去请求已被新版本删掉的 chunk（白屏）。
/// 2. **文件名自带内容哈希的资产**（Vite/Rollup `[name]-[hash].[ext]`）URL 随
///    内容变，可以 immutable 永久缓存。
///
/// 认不出哈希就退回短缓存 + ETag revalidate：误判成「非哈希」只多一次 304，
/// 误判成「哈希」会把用户钉死在旧版本上一年，所以 [`is_content_hashed`] 从严。
fn cache_control(asset: &EmbeddedAsset) -> &'static str {
    if asset.content_type.starts_with("text/html") {
        "no-cache"
    } else if is_content_hashed(asset.path) || is_runtime_hashed(asset.path) {
        "public, max-age=31536000, immutable"
    } else {
        "public, max-age=86400"
    }
}

/// 文件名末段是否是 Rollup/Vite 的内容哈希：去掉全部扩展名后，最后一个 `-`
/// 分段为 8–24 位 `[A-Za-z0-9_]` 且**数字、大写、小写三者齐备**。
///
/// 三者齐备是刻意的收紧条件：真哈希（`Cn5SIYx8`）几乎必然三样都有，而人手写
/// 的后缀（`MiSans-Semibold`、`chunk-vendor`）不会。代价是极少数纯字母哈希被
/// 判为非哈希——那只是少一层缓存，方向安全。
fn is_content_hashed(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let tail = name
        .split('.')
        .next()
        .unwrap_or(name)
        .rsplit('-')
        .next()
        .unwrap_or_default();
    (8..=24).contains(&tail.len())
        && tail.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
        && tail.bytes().any(|b| b.is_ascii_digit())
        && tail.bytes().any(|b| b.is_ascii_uppercase())
        && tail.bytes().any(|b| b.is_ascii_lowercase())
}

/// 插件界面运行时（`plugin-ui/`）的命名：哈希是文件名或目录名里以 `.` 分隔的一段
/// （`nsh.701abc669b.wasm`、`browser.81f6cef1c8/dom.js`），8–16 位小写字母与数字且含数字。
fn is_runtime_hashed(path: &str) -> bool {
    path.strip_prefix("plugin-ui/").is_some_and(|rest| {
        rest.split(['/', '.']).any(|part| {
            (8..=16).contains(&part.len())
                && part
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
                && part.bytes().any(|b| b.is_ascii_digit())
        })
    })
}

/// 百分号解码。非法转义或解出非 UTF-8 → `None`（当作未命中走 SPA 兜底）。
fn percent_decode(raw: &str) -> Option<Cow<'_, str>> {
    if !raw.contains('%') {
        return Some(Cow::Borrowed(raw));
    }
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' {
            let hi = bytes.get(i + 1).and_then(|b| (*b as char).to_digit(16))?;
            let lo = bytes.get(i + 2).and_then(|b| (*b as char).to_digit(16))?;
            out.push((hi * 16 + lo) as u8);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok().map(Cow::Owned)
}

/// 插件界面运行时所在的 URL 前缀（`web/public/plugin-ui/`）。
pub(crate) fn is_plugin_ui(path: &str) -> bool {
    path.starts_with("/plugin-ui/")
}

/// 插件界面跑在不透明源的 sandbox iframe 里，模块与 wasm 请求带 `Origin: null`。
/// 该目录只有公开的静态运行时，不带凭据，因此放开跨源读取。
pub(crate) fn allow_any_origin(response: &mut Response) {
    response
        .headers_mut()
        .insert(ACCESS_CONTROL_ALLOW_ORIGIN, HeaderValue::from_static("*"));
}

/// SPA 响应的安全头：禁止被嵌入其他站点（点击劫持）、插件 iframe 不得跳转到外部地址
/// （跳转不受 iframe 自身 CSP 约束，会绕过插件声明的联网主机）、禁止 MIME 嗅探、不外泄 Referer。
pub(crate) fn with_security_headers(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert("x-frame-options", HeaderValue::from_static("DENY"));
    headers.insert(
        "content-security-policy",
        HeaderValue::from_static("frame-ancestors 'none'; frame-src 'self'"),
    );
    headers.insert(
        "x-content-type-options",
        HeaderValue::from_static("nosniff"),
    );
    headers.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    response
}

#[cfg(test)]
mod tests {
    use super::{
        EmbeddedAsset, cache_control, etag_matches, is_content_hashed, percent_decode, respond,
        with_security_headers,
    };
    use axum::http::{HeaderMap, HeaderValue, Method, header};
    use axum::response::{IntoResponse, Response};
    use std::io::Write as _;

    const TEXT: &str = "export const answer = 42;";

    fn packed() -> &'static EmbeddedAsset {
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        encoder.write_all(TEXT.as_bytes()).expect("compress");
        Box::leak(Box::new(EmbeddedAsset {
            path: "a.js",
            bytes: encoder.finish().expect("compress").leak(),
            gzip: true,
            content_type: "text/javascript; charset=utf-8",
            etag: "\"1-1\"",
        }))
    }

    fn get(
        asset: &'static EmbeddedAsset,
        method: &Method,
        accept: Option<&'static str>,
    ) -> Response {
        let mut headers = HeaderMap::new();
        if let Some(accept) = accept {
            headers.insert(header::ACCEPT_ENCODING, HeaderValue::from_static(accept));
        }
        respond(asset, method, &headers)
    }

    async fn body(response: Response) -> Vec<u8> {
        axum::body::to_bytes(response.into_body(), usize::MAX)
            .await
            .expect("body")
            .to_vec()
    }

    #[tokio::test]
    async fn compressed_assets_follow_accept_encoding() {
        let asset = packed();
        for accept in ["gzip", "br, GZIP;q=0.5", "*", "deflate, *;q=0.1"] {
            let response = get(asset, &Method::GET, Some(accept));
            assert_eq!(
                response.headers()[header::CONTENT_ENCODING],
                "gzip",
                "{accept}"
            );
            assert_eq!(response.headers()[header::VARY], "accept-encoding");
            assert_eq!(body(response).await, asset.bytes, "{accept}");
        }
        for accept in [
            None,
            Some("br"),
            Some("gzip;q=0"),
            Some("gzip;q=0, *"),
            Some("*;q=0"),
        ] {
            let response = get(asset, &Method::GET, accept);
            assert!(
                !response.headers().contains_key(header::CONTENT_ENCODING),
                "{accept:?}"
            );
            assert_eq!(response.headers()[header::VARY], "accept-encoding");
            assert_eq!(body(response).await, TEXT.as_bytes(), "{accept:?}");
        }
    }

    #[tokio::test]
    async fn head_reports_the_length_of_the_matching_get() {
        for (accept, length) in [(Some("gzip"), packed().bytes.len()), (None, TEXT.len())] {
            let response = get(packed(), &Method::HEAD, accept);
            assert_eq!(
                response.headers()[header::CONTENT_LENGTH],
                length.to_string()
            );
            assert!(body(response).await.is_empty());
        }
    }

    #[test]
    fn plugin_runtime_files_are_frozen_except_the_manifest() {
        const WASM: &str = "application/wasm";
        for path in [
            "plugin-ui/nsh.701abc669b.wasm",
            "plugin-ui/nsh-math~diff.93f8c55438.wasm",
            "plugin-ui/frame.yhwp2b3y.js",
            "plugin-ui/browser.81f6cef1c8/dom.js",
        ] {
            assert!(
                cache_control(&asset(path, WASM)).contains("immutable"),
                "{path}"
            );
        }
        for path in [
            "plugin-ui/manifest.json",
            "plugin-ui/facades/animation.js",
            "img/a.81f6cef1c8.png",
        ] {
            assert!(
                !cache_control(&asset(path, WASM)).contains("immutable"),
                "{path}"
            );
        }
    }

    #[test]
    fn spa_responses_forbid_framing_and_sniffing() {
        let response = with_security_headers(axum::http::StatusCode::OK.into_response());
        let headers = response.headers();
        assert_eq!(headers["x-frame-options"], "DENY");
        assert_eq!(
            headers["content-security-policy"],
            "frame-ancestors 'none'; frame-src 'self'"
        );
        assert_eq!(headers["x-content-type-options"], "nosniff");
    }

    fn asset(path: &'static str, content_type: &'static str) -> EmbeddedAsset {
        EmbeddedAsset {
            path,
            bytes: b"",
            gzip: false,
            content_type,
            etag: "\"0-0\"",
        }
    }

    #[test]
    fn percent_decode_handles_escapes_and_rejects_malformed() {
        assert_eq!(
            percent_decode("assets/a.js").as_deref(),
            Some("assets/a.js")
        );
        assert_eq!(
            percent_decode("fonts/Mi%20Sans.ttf").as_deref(),
            Some("fonts/Mi Sans.ttf")
        );
        // 截断的转义序列不能被当成字面量放过——否则 `%2e%2e` 类构造会绕过键匹配。
        assert_eq!(percent_decode("a%2").as_deref(), None);
        assert_eq!(percent_decode("a%zz").as_deref(), None);
        // 解出非 UTF-8 字节序列同样拒绝。
        assert_eq!(percent_decode("%ff%fe").as_deref(), None);
    }

    #[test]
    fn etag_matches_star_list_and_weak_prefix() {
        let tag = "\"deadbeef-10\"";
        assert!(etag_matches("*", tag));
        assert!(etag_matches(tag, tag));
        assert!(etag_matches("\"other\", \"deadbeef-10\"", tag));
        assert!(etag_matches("W/\"deadbeef-10\"", tag));
        assert!(!etag_matches("\"deadbeef-11\"", tag));
        assert!(!etag_matches("", tag));
    }

    #[test]
    fn cache_control_never_freezes_html_and_only_freezes_hashed_names() {
        const HTML: &str = "text/html; charset=utf-8";
        const JS: &str = "text/javascript; charset=utf-8";
        // HTML 判定看 Content-Type 而非文件名：多入口构建的 about.html 同样
        // 必须 revalidate，否则它引用的旧 chunk 在新版本里已经不存在。
        assert_eq!(cache_control(&asset("index.html", HTML)), "no-cache");
        assert_eq!(cache_control(&asset("pages/about.html", HTML)), "no-cache");
        // 带内容哈希的 chunk 可以永久缓存，且与所在目录无关（assetsDir 可配）。
        assert!(cache_control(&asset("assets/index-Cn5SIYx8.js", JS)).contains("immutable"));
        assert!(cache_control(&asset("static/app-CFGyPd1g.js", JS)).contains("immutable"));
        // 固定名资产（字体）只能短缓存 + ETag，否则改版后换不掉。
        assert!(
            !cache_control(&asset("fonts/MiSans-Regular.ttf", "font/ttf")).contains("immutable")
        );
    }

    #[test]
    fn content_hash_detection_errs_toward_short_cache() {
        assert!(is_content_hashed("assets/index-Cn5SIYx8.js"));
        assert!(is_content_hashed("index-CFGyPd1g.css"));
        // 人写的后缀缺数字/大小写混排，绝不能被当成哈希冻一年。
        assert!(!is_content_hashed("fonts/MiSans-Semibold.ttf"));
        assert!(!is_content_hashed("chunk-vendor.js"));
        assert!(!is_content_hashed("favicon.svg"));
        assert!(!is_content_hashed("index.html"));
        // 多重扩展名（sourcemap）按第一个点之前判定，仍能认出哈希。
        assert!(is_content_hashed("assets/index-Cn5SIYx8.js.map"));
    }
}
