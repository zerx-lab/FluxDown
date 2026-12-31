//! 一次下载请求的规格：方法、请求体、附加头与来源头。

mod session_cookies;
use crate::logger::log_info;
use crate::model::OfflineDeliverySource;
use crate::site_request_headers::BLOCKED_REQUEST_HEADERS;
use crate::site_request_headers::OriginHeaders;
#[doc(hidden)]
pub use session_cookies::SessionCookies;

/// 将浏览器扩展捕获的额外 HTTP 头应用到请求构建器上。
///
/// 使用 `req.headers(map)` 而非逐个 `req.header()`，确保**覆盖**语义：
/// 当 extra_headers 中包含 User-Agent、Accept 等已由 reqwest Client
/// 默认设置的头时，浏览器的真实值会替代默认值，而不是追加产生重复头。
/// 这是 IDM/NDM 的核心策略——原样复制浏览器的请求头。
///
/// 无效的 header name 或 value 会被静默跳过。
///
/// **Defense-in-depth filtering**: Even though the browser extension already
/// strips dangerous headers on the TypeScript side, we filter them again here
/// at the Rust boundary.  This protects against:
///   - A buggy or outdated extension version that forgets to filter,
///   - Manual API callers that bypass the extension entirely,
///   - Future protocol changes that add new dangerous headers.
///
/// Filtered headers:
///   - `accept-encoding` / `content-encoding` — reqwest has NO gzip/br/deflate
///     Cargo features enabled; forwarding these causes the server to send
///     compressed bytes that are written raw to disk → file corruption.
///   - `transfer-encoding` — hop-by-hop header; must not be forwarded.
///   - `host` — must match the actual request target, not the browser's.
///   - `content-length` — meaningless on a GET; can confuse intermediaries.
///   - `connection` — hop-by-hop header managed by the HTTP stack.
///   - `range` / `if-range` — 分段/续传维度由下载引擎独占管理。浏览器播放
///     媒体时对 `.m4s`/流分段发的 `Range: bytes=<seek偏移>-` 若被透传到整轨
///     或整段 GET，会与引擎自己的 Range 冲突：偏移越界即触发 416 Range Not
///     Satisfiable（B站 DASH 音频轨实测），或悄悄只下回一小片导致文件损坏。
pub(crate) fn apply_extra_headers_where(
    req: reqwest::RequestBuilder,
    extra_headers: &std::collections::HashMap<String, String>,
    keep: impl Fn(&str) -> bool,
) -> reqwest::RequestBuilder {
    if extra_headers.is_empty() {
        return req;
    }

    let mut map = reqwest::header::HeaderMap::with_capacity(extra_headers.len());
    for (name, value) in extra_headers {
        if !keep(name) {
            continue;
        }
        if let (Ok(header_name), Ok(header_value)) = (
            reqwest::header::HeaderName::from_bytes(name.as_bytes()),
            reqwest::header::HeaderValue::from_str(value),
        ) {
            if BLOCKED_REQUEST_HEADERS
                .iter()
                .any(|&blocked| header_name.as_str() == blocked)
            {
                log_info!(
                    "[extra-headers] filtered dangerous header: {}",
                    header_name.as_str()
                );
                continue;
            }
            map.insert(header_name, header_value);
        }
    }
    // req.headers(map) 内部用 insert 逐个替换同名头，
    // 确保浏览器的真实 User-Agent 等值覆盖 build_client 设的默认值。
    req.headers(map)
}

/// 浏览器对任何人都会发送的请求头；不在此列的一律按可能含凭据处理。
const PUBLIC_REQUEST_HEADERS: &[&str] = &[
    "accept",
    "accept-language",
    "cache-control",
    "dnt",
    "origin",
    "pragma",
    "priority",
    "referer",
    "te",
    "upgrade-insecure-requests",
    "user-agent",
];

impl RequestSpec {
    /// 请求是否可能带有账号身份：这样取得的内容不能当作公开文件。
    #[must_use]
    pub fn carries_credentials(&self) -> bool {
        !self.is_get_like()
            || self.body.is_some()
            || !self.cookies.trim().is_empty()
            || self.site_request_headers.is_some()
            || !self.origin_headers.is_empty()
            || self.offline_delivery.is_some()
            || self.extra_headers.keys().any(|name| {
                let name = name.trim().to_ascii_lowercase();
                !name.starts_with("sec-") && !PUBLIC_REQUEST_HEADERS.contains(&name.as_str())
            })
    }
}

/// 插件显式指定、引擎自适应逻辑不得改动的请求身份字段。
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RequestPins {
    pub user_agent: bool,
    pub referrer: bool,
}

/// 解码后的请求体——`reqwest::RequestBuilder` 可直接消费的形式。
#[derive(Debug, Clone)]
pub enum RequestBodyDecoded {
    /// 表单字段对——`reqwest::form()` 会编码为 `application/x-www-form-urlencoded`。
    Form(Vec<(String, String)>),
    /// 已经序列化好的 url-encoded 字符串，原样作为 body 发送。
    Urlencoded(String),
    /// 原始字节流。`content_type` 为 `None` 时不主动设置 Content-Type 头。
    Raw {
        bytes: Vec<u8>,
        content_type: Option<String>,
    },
}

/// 完整 HTTP 请求事务规格——`build_request` 的唯一输入来源。
///
/// 字段含义：
///   - `method`：浏览器原始 method；缺省视为 GET
///   - `cookies`：`Cookie:` 头的完整字符串（"k1=v1; k2=v2"）
///   - `referrer`：浏览器原始 Referer
///   - `extra_headers`：扩展捕获的其他请求头（UA/Accept/Sec-Fetch-* 等），
///     由 `apply_extra_headers` 过滤危险头后注入
///   - `body`：仅非 GET 有意义；GET 请求即使携带也会被忽略（见 build_request）
#[derive(Debug, Clone, Default)]
pub struct RequestSpec {
    pub method: reqwest::Method,
    pub cookies: String,
    /// `cookies` 与 Authorization 归属的地址；`None` = 归属请求地址自身。直链音轨沿用画面的
    /// 身份时设为画面地址，跨站的音轨地址因此收不到画面站点的登录状态。运行期字段，不落库。
    pub credential_origin: Option<String>,
    /// HLS 任务的会话，和捕获的请求身份一起换代，不进入持久化快照。
    #[doc(hidden)]
    pub session_cookies: Option<SessionCookies>,
    /// 同一任务上次运行留下的 HLS 会话；只有 HLS 下载会取用，其他协议忽略。
    #[doc(hidden)]
    pub retained_session: Option<SessionCookies>,
    pub referrer: String,
    pub extra_headers: std::collections::HashMap<String, String>,
    pub body: Option<RequestBodyDecoded>,
    /// 插件锁定的 UA / Referer：自适应改写（换 UA、补 Referer、质询脱困）跳过被锁字段。
    pub pins: RequestPins,
    /// 按站点附加的请求头（插件下发，不落库）。
    pub origin_headers: Vec<OriginHeaders>,
    /// Scoped Cloud delivery credentials, restored only for their issued URLs.
    pub offline_delivery: Option<std::sync::Arc<[OfflineDeliverySource]>>,
    /// Host-local download defaults; shared for this attempt and never persisted with the task.
    pub site_user_agent_rules: Option<std::sync::Arc<crate::site_user_agent::Rules>>,
    /// A fallback caused by a site UA rule must not become an explicit UA on resume.
    pub temporary_adapted_user_agent: bool,
    /// 插件声明的单个 HTTP 数据请求的 Range 跨度上限（字节，插件 `maxRangeBytes`）；
    /// `None` = 不限。与 `origin_headers` 同属插件按次运行叠加的改写，不落库。
    /// 读取请用 [`RequestSpec::range_window_cap`]。
    pub max_range_bytes: Option<i64>,
    /// Host-local request header defaults, captured for this run. Never persisted on a task.
    pub site_request_headers:
        Option<std::sync::Arc<crate::site_request_headers::SiteRequestHeaders>>,
    /// A per-task UA stored separately from the captured headers takes precedence over site defaults.
    pub explicit_user_agent: bool,
    /// On the first download of an extension capture, its header may also be
    /// the client default. Unlike a task override or restored identity it can
    /// be replaced after transport-only probe failures. Never persisted.
    pub initial_captured_user_agent: bool,
    /// Queue/global UA behind the initial captured client identity. Runtime only.
    pub initial_capture_fallback_ua: Option<String>,
    /// 站点代理规则的逐请求路由器。任务「跟随全局」且存在启用规则时由 manager / RSS
    /// 设置；`DownloadSpec` 的刷新是克隆后修补，会保留该字段。`None` = 规则不参与。
    pub egress: Option<std::sync::Arc<crate::egress_router::EgressRouter>>,
}

/// 浏览器扩展/Native Messaging 捕获的原始请求体——引擎侧的传输无关表示。
/// 捕获请求的宿主从 Native Messaging wire 格式转换为此类型后再调用
/// [`RequestSpec::from_captured`]，使得 `downloader` / `download_manager`
/// 不直接依赖 Native Messaging 协议。
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum CapturedRequestBody {
    FormData {
        fields: std::collections::HashMap<String, Vec<String>>,
    },
    Urlencoded {
        raw: String,
    },
    /// `bytes_b64`：base64 编码的原始字节(XHR/fetch 直接发送 ArrayBuffer 场景)。
    Raw {
        #[serde(rename = "bytesB64")]
        bytes_b64: String,
        #[serde(rename = "contentType", default)]
        content_type: Option<String>,
    },
}

/// 把传输表示的请求体解码为可直接发送的形式。base64 非法时返回错误文案。
pub(crate) fn decode_captured_body(
    body: CapturedRequestBody,
) -> Result<RequestBodyDecoded, String> {
    use base64::Engine;
    match body {
        CapturedRequestBody::FormData { fields } => {
            let mut pairs: Vec<(String, String)> = Vec::new();
            for (k, vs) in fields {
                for v in vs {
                    pairs.push((k.clone(), v));
                }
            }
            Ok(RequestBodyDecoded::Form(pairs))
        }
        CapturedRequestBody::Urlencoded { raw } => Ok(RequestBodyDecoded::Urlencoded(raw)),
        CapturedRequestBody::Raw {
            bytes_b64,
            content_type,
        } => base64::engine::general_purpose::STANDARD
            .decode(&bytes_b64)
            .map(|bytes| RequestBodyDecoded::Raw {
                bytes,
                content_type,
            })
            .map_err(|e| format!("请求体 base64 解码失败: {e}")),
    }
}

/// [`decode_captured_body`] 的逆：表单按 key 聚合（同 key 的值保持出现顺序）。
pub(crate) fn encode_decoded_body(body: &RequestBodyDecoded) -> CapturedRequestBody {
    use base64::Engine;
    match body {
        RequestBodyDecoded::Form(pairs) => {
            let mut fields: std::collections::HashMap<String, Vec<String>> =
                std::collections::HashMap::new();
            for (k, v) in pairs {
                fields.entry(k.clone()).or_default().push(v.clone());
            }
            CapturedRequestBody::FormData { fields }
        }
        RequestBodyDecoded::Urlencoded(raw) => CapturedRequestBody::Urlencoded { raw: raw.clone() },
        RequestBodyDecoded::Raw {
            bytes,
            content_type,
        } => CapturedRequestBody::Raw {
            bytes_b64: base64::engine::general_purpose::STANDARD.encode(bytes),
            content_type: content_type.clone(),
        },
    }
}

impl RequestSpec {
    /// 默认 GET、无 cookies/headers/body——用于 download_manager 内部的"裸"
    /// HTTP 请求场景(如 BT/HLS 元数据获取,无浏览器会话上下文)。
    pub fn empty_get() -> Self {
        Self::default()
    }

    /// 生效的 Range 跨度上限：仅 GET-like 请求（非 GET 强制单流且不发 Range）且值为正时 `Some`。
    /// 设置后每个 HTTP 数据请求（分段 worker 与单流 / 回退单流）的 Range 都不超过它。
    pub fn range_window_cap(&self) -> Option<i64> {
        self.max_range_bytes
            .filter(|cap| *cap > 0 && self.is_get_like())
    }

    /// GET / HEAD 请求——可以多段下载、可以做 HEAD probe。
    /// 其他 method(POST/PUT/PATCH/DELETE/...)一律强制单流,跳过 HEAD probe。
    pub fn is_get_like(&self) -> bool {
        self.method == reqwest::Method::GET || self.method == reqwest::Method::HEAD
    }

    /// 从浏览器扩展/Native Messaging 捕获的原始字段构造。
    ///
    /// `method` 解析失败(非法字符串)时回退为 GET 并记录日志,确保单一坏请求
    /// 不会让整个下载链路崩溃。
    /// `body` 解码失败(base64 错误等)时回退为 None。
    ///
    /// **OPTIONS 重映射为 GET(纵深防御)**:OPTIONS 是 CORS 预检请求,
    /// 永远不可能是真实的下载事务——扩展若把预检误当下载请求捕获
    /// (旧版本存在此 bug:预检先于真实 GET 发出,而无 body 的 GET 不会
    /// 覆盖缓存记录),原样回放 OPTIONS 会拿到 404/HTML,且非 GET 会被
    /// 强制单流,丢失多线程吞吐。此处统一降级为 GET:预检必无 body,
    /// 降级后与"扩展未捕获到 method"的默认路径完全等价。
    #[allow(clippy::too_many_arguments)]
    pub fn from_captured(
        method: Option<&str>,
        cookies: String,
        referrer: String,
        extra_headers: std::collections::HashMap<String, String>,
        body: Option<CapturedRequestBody>,
    ) -> Self {
        let method = parse_captured_method(method);

        let body = body.and_then(|b| match decode_captured_body(b) {
            Ok(decoded) => Some(decoded),
            Err(e) => {
                log_info!("[request-spec] {}", e);
                None
            }
        });

        Self {
            method,
            cookies,
            referrer,
            extra_headers,
            body,
            ..Self::default()
        }
    }
}

/// 扩展捕获的 method 字符串 → 请求方法：大小写 / 空白容忍，非法回退 GET，
/// OPTIONS（CORS 预检）重映射为 GET（理由见 [`RequestSpec::from_captured`]）。
pub(crate) fn parse_captured_method(method: Option<&str>) -> reqwest::Method {
    method
        .and_then(|s| {
            let upper = s.trim().to_ascii_uppercase();
            reqwest::Method::from_bytes(upper.as_bytes()).ok()
        })
        .map(|m| {
            if m == reqwest::Method::OPTIONS {
                log_info!(
                    "[request-spec] captured method OPTIONS is a CORS preflight, not a real \
                     download transaction — remapping to GET"
                );
                reqwest::Method::GET
            } else {
                m
            }
        })
        .unwrap_or(reqwest::Method::GET)
}

/// `tasks.request_method` 列值：GET / HEAD（含回退为 GET 的情形）记空串，其余记
/// 规范化后的方法名。只记方法不记请求体——请求体常带凭据（OneDrive 打包下载的
/// `pacToken`），只在引擎内存保留供同进程重放；引擎重启后据此明确拒绝恢复，而非改发 GET。
pub(crate) fn persisted_request_method(method: Option<&str>) -> String {
    let method = parse_captured_method(method);
    if method == reqwest::Method::GET || method == reqwest::Method::HEAD {
        String::new()
    } else {
        method.as_str().to_owned()
    }
}

/// Referer 合法性检查：仅接受非空且以 `http://` / `https://` 开头的值。
///
/// 浏览器（downloads API / fetch 规范）在 JS 触发下载等场景会给出
/// `about:client` 之类的占位符 referrer，这不是真实来源页 URL；
/// 将其原样发给服务器会被部分 CDN 的防盗链判为非法请求（HTTP 403）。
///
/// # Examples
///
/// ```
/// use fluxdown_engine::request_spec::is_valid_referrer;
///
/// assert!(is_valid_referrer("https://example.com/page"));
/// assert!(is_valid_referrer("http://example.com"));
/// assert!(!is_valid_referrer("about:client"));
/// assert!(!is_valid_referrer("来源页面"));
/// assert!(!is_valid_referrer(""));
/// ```
pub fn is_valid_referrer(referrer: &str) -> bool {
    let r = referrer.trim();
    ["http://", "https://"].iter().any(|scheme| {
        r.len() > scheme.len()
            && r.get(..scheme.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(scheme))
    })
}
