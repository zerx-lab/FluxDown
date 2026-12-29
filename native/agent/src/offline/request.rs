//! 离线任务的取源请求上下文：把新建表单 / 外部捕获的请求（Cookie、请求头、来源页、UA、
//! HTTP Basic、方法与请求体）规范化成云端 `POST /api/v1/offline/tasks` 的 `request`。
//!
//! 合并规则与本机下载一致（引擎 `http_request.rs` / `download_manager/egress.rs::apply_site_auth`）：
//! - 请求头里的 `Cookie` / `Referer` / `User-Agent` 优先于同义字段；`Referer` 只接受 http(s) 地址；
//! - 没有任何 UA 时取全局 UA 设置（`global_user_agent`），再没有才由离线节点用默认 UA；
//! - `httpUser` 非空时注入的 `Authorization: Basic …` 覆盖同名头；留空且没有 Authorization 头时
//!   由调用方按下载地址查已保存的站点凭据（[`Prepared::needs_site_auth`]）。
//!
//! 非法 / 逐跳专属的头直接丢弃（只记头名）；超出云端上限时报错而不截断——截掉 Cookie 等于
//! 悄悄让离线节点不带凭据取源。离线节点只重放 GET / POST：其他方法拒绝，HEAD / OPTIONS / 非法
//! 方法串按 GET（同引擎 `parse_captured_method`）。

use std::collections::{BTreeMap, HashMap};

use base64::Engine as _;
use fluxdown_protocol::{
    ApplicationErrorCode, CreateTaskRequest, ErrorReason, OfflineHttpRequestDto, OfflineSourceDto,
    RequestBody, RpcErrorData,
};
use serde::Serialize;

/// 与云端校验同口径的上限（见 FluxCloud `offline/tasks/source.rs`）。
const MAX_HEADERS: usize = 32;
const MAX_HEADER_NAME_BYTES: usize = 64;
const MAX_HEADER_VALUE_BYTES: usize = 8192;
const MAX_HEADERS_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 64 * 1024;
const MAX_CONTENT_TYPE_BYTES: usize = 256;
const FORM_CONTENT_TYPE: &str = "application/x-www-form-urlencoded";

/// 由离线节点自己决定（分片、连接、编码、请求体长度）或只属于本机这一跳的头。
const FORBIDDEN_HEADERS: [&str; 19] = [
    "host",
    "content-length",
    "content-type",
    "transfer-encoding",
    "connection",
    "keep-alive",
    "proxy-connection",
    "proxy-authorization",
    "upgrade",
    "te",
    "trailer",
    "expect",
    "range",
    "if-range",
    "if-match",
    "if-none-match",
    "if-modified-since",
    "if-unmodified-since",
    "accept-encoding",
];

/// 云端 `POST /api/v1/offline/tasks` 正文。
#[derive(Serialize)]
pub(super) struct CreateBody<'a> {
    pub source: &'a OfflineSourceDto,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub request: Option<SourceRequest>,
}

/// 取源请求上下文（云端加密保存，只出现在离线节点的取源租约里）。
#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SourceRequest {
    /// 缺省 = GET。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub method: Option<&'static str>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub body: Option<SourceBody>,
}

/// 只输出头名：头值与请求体都可能是凭据。
impl std::fmt::Debug for SourceRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SourceRequest")
            .field("method", &self.method)
            .field("headers", &self.headers.keys().collect::<Vec<_>>())
            .field("body", &self.body.as_ref().map(|body| body.base64.len()))
            .finish()
    }
}

#[derive(Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct SourceBody {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub content_type: Option<String>,
    /// 标准 base64。
    pub base64: String,
}

/// 合并后、规范化前的取源上下文。
pub(super) struct SourceContext {
    pub method: Option<String>,
    pub body: Option<RequestBody>,
    pub cookies: String,
    pub referrer: String,
    pub user_agent: String,
    pub headers: HashMap<String, String>,
    pub http_user: String,
    pub http_password: String,
}

impl SourceContext {
    /// 只有新建表单（没有外部捕获）。
    pub fn from_form(form: Option<OfflineHttpRequestDto>) -> Self {
        let form = form.unwrap_or_default();
        Self {
            method: None,
            body: None,
            cookies: form.cookies,
            referrer: form.referrer,
            user_agent: form.user_agent,
            headers: form.headers.into_iter().collect(),
            http_user: form.http_user,
            http_password: form.http_password,
        }
    }

    /// 外部捕获与表单合并后的请求（`capture::merge_offline_request`）。
    pub fn from_task_request(request: CreateTaskRequest) -> Self {
        Self {
            method: request.method,
            body: request.body,
            cookies: request.cookies,
            referrer: request.referrer,
            user_agent: request.user_agent,
            headers: request.headers.unwrap_or_default(),
            http_user: request.http_user,
            http_password: request.http_password,
        }
    }

    /// GET 类请求（没有请求体、方法缺省或按 GET 处理）：只有这种原请求可以换成插件解析出的地址。
    pub fn is_plain_get(&self) -> bool {
        self.body.is_none() && matches!(is_post(self.method.as_deref()), Ok(false))
    }
}

/// 规范化后的请求上下文，尚未做总量校验。
pub(super) struct Prepared {
    method: Option<&'static str>,
    headers: Vec<(String, String)>,
    body: Option<SourceBody>,
    /// 用户没填 HTTP Basic 且没有 Authorization 头：调用方据此查已保存的站点凭据。
    pub needs_site_auth: bool,
}

/// 按模块文档的规则合并字段与请求头。
pub(super) fn prepare(
    context: SourceContext,
    global_user_agent: &str,
) -> Result<Prepared, RpcErrorData> {
    let post = is_post(context.method.as_deref())?;
    // 浏览器扩展捕获的原始请求体不带类型，类型在捕获的请求头里（头本身属于禁用名单，不随头发送）。
    let captured_content_type = context
        .headers
        .iter()
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("content-type"))
        .map(|(_, value)| value.as_str());
    let body = match context.body {
        Some(body) if post => encode_body(body, captured_content_type)?,
        _ => None,
    };
    let mut headers = Vec::with_capacity(context.headers.len() + 4);
    for (name, value) in context.headers {
        let name = name.trim();
        let value = value.trim_matches([' ', '\t']);
        if !header_name_ok(name) || value.is_empty() || !header_value_ok(value) {
            // 非法名字可能是误填的整行头（含值），只记合法名。
            let shown = if is_token(name) { name } else { "<invalid>" };
            tracing::debug!(header = shown, "offline source request: header dropped");
            continue;
        }
        if value.len() > MAX_HEADER_VALUE_BYTES {
            return Err(request_invalid());
        }
        set_header(&mut headers, name, value.to_owned());
    }
    if header(&headers, "referer").is_some_and(|value| !is_http_referrer(value)) {
        remove_header(&mut headers, "referer");
    }
    if header(&headers, "cookie").is_none() {
        fill_field(&mut headers, "Cookie", &context.cookies)?;
    }
    if header(&headers, "referer").is_none() && is_http_referrer(&context.referrer) {
        fill_field(&mut headers, "Referer", &context.referrer)?;
    }
    if header(&headers, "user-agent").is_none() {
        let user_agent = if context.user_agent.trim().is_empty() {
            global_user_agent
        } else {
            &context.user_agent
        };
        fill_field(&mut headers, "User-Agent", user_agent)?;
    }
    let mut prepared = Prepared {
        method: post.then_some("POST"),
        headers,
        body,
        needs_site_auth: false,
    };
    // 与引擎 TaskCreate 的 HTTP Basic 规则一致：只检查 is_empty，不修剪凭据。
    if context.http_user.is_empty() {
        prepared.needs_site_auth = header(&prepared.headers, "authorization").is_none();
    } else {
        prepared.apply_basic_auth(&context.http_user, &context.http_password);
    }
    Ok(prepared)
}

impl Prepared {
    /// 注入 `Authorization: Basic …`（覆盖同名头）。
    pub fn apply_basic_auth(&mut self, user: &str, password: &str) {
        let token = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"));
        set_header(&mut self.headers, "Authorization", format!("Basic {token}"));
        self.needs_site_auth = false;
    }

    /// 总量校验；纯 GET 且没有任何头时返回 `None`（云端不必保存请求上下文）。
    pub fn finish(self) -> Result<Option<SourceRequest>, RpcErrorData> {
        let total: usize = self
            .headers
            .iter()
            .map(|(name, value)| name.len() + value.len())
            .sum();
        if self.headers.len() > MAX_HEADERS || total > MAX_HEADERS_BYTES {
            return Err(request_invalid());
        }
        if self.method.is_none() && self.headers.is_empty() {
            return Ok(None);
        }
        Ok(Some(SourceRequest {
            method: self.method,
            headers: self.headers.into_iter().collect(),
            body: self.body,
        }))
    }
}

/// 请求上下文超出云端上限或无法重放（例如 PUT、请求体不是合法 base64）。
fn request_invalid() -> RpcErrorData {
    let mut data = RpcErrorData::new(ApplicationErrorCode::InvalidArgument, false)
        .with_reason(ErrorReason::OfflineSourceInvalid);
    data.field = Some("request".to_owned());
    data
}

/// `true` = POST；GET / HEAD / OPTIONS / 缺省 / 非法方法串都按 GET；其他合法方法拒绝。
fn is_post(method: Option<&str>) -> Result<bool, RpcErrorData> {
    let method = method.map(str::trim).unwrap_or_default();
    if method.eq_ignore_ascii_case("POST") {
        return Ok(true);
    }
    let get_like = method.is_empty()
        || ["GET", "HEAD", "OPTIONS"]
            .iter()
            .any(|known| method.eq_ignore_ascii_case(known))
        || !is_token(method);
    if get_like {
        Ok(false)
    } else {
        Err(request_invalid())
    }
}

fn encode_body(
    body: RequestBody,
    captured_content_type: Option<&str>,
) -> Result<Option<SourceBody>, RpcErrorData> {
    let engine = base64::engine::general_purpose::STANDARD;
    let (bytes, content_type) = match body {
        RequestBody::FormData { fields } => (
            form_urlencode(fields).into_bytes(),
            Some(FORM_CONTENT_TYPE.to_owned()),
        ),
        RequestBody::Urlencoded { raw } => (raw.into_bytes(), Some(FORM_CONTENT_TYPE.to_owned())),
        RequestBody::Raw {
            bytes_b64,
            content_type,
        } => {
            let bytes = engine
                .decode(bytes_b64.trim())
                .map_err(|_| request_invalid())?;
            let content_type = content_type
                .as_deref()
                .or(captured_content_type)
                .map(str::trim)
                .filter(|value| {
                    !value.is_empty()
                        && value.len() <= MAX_CONTENT_TYPE_BYTES
                        && header_value_ok(value)
                })
                .map(str::to_owned);
            (bytes, content_type)
        }
    };
    if bytes.is_empty() {
        return Ok(None);
    }
    if bytes.len() > MAX_BODY_BYTES {
        return Err(request_invalid());
    }
    Ok(Some(SourceBody {
        content_type,
        base64: engine.encode(bytes),
    }))
}

/// `application/x-www-form-urlencoded` 编码（WHATWG URL 规范的 urlencoded serializer）。
/// 字段按名排序，结果与 `HashMap` 的迭代顺序无关；同名字段保持出现顺序。
fn form_urlencode(fields: HashMap<String, Vec<String>>) -> String {
    let mut fields: Vec<_> = fields.into_iter().collect();
    fields.sort_by(|a, b| a.0.cmp(&b.0));
    let mut out = String::new();
    for (name, values) in &fields {
        for value in values {
            if !out.is_empty() {
                out.push('&');
            }
            push_form_component(&mut out, name);
            out.push('=');
            push_form_component(&mut out, value);
        }
    }
    out
}

fn push_form_component(out: &mut String, text: &str) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for byte in text.bytes() {
        match byte {
            b'*' | b'-' | b'.' | b'_' | b'0'..=b'9' | b'A'..=b'Z' | b'a'..=b'z' => {
                out.push(char::from(byte));
            }
            b' ' => out.push('+'),
            _ => {
                out.push('%');
                out.push(char::from(HEX[usize::from(byte >> 4)]));
                out.push(char::from(HEX[usize::from(byte & 0x0F)]));
            }
        }
    }
}

/// 同义字段补成请求头（字段已去首尾空白；超长报错）。
fn fill_field(
    headers: &mut Vec<(String, String)>,
    name: &str,
    value: &str,
) -> Result<(), RpcErrorData> {
    let value = value.trim();
    if value.is_empty() || !header_value_ok(value) {
        return Ok(());
    }
    if value.len() > MAX_HEADER_VALUE_BYTES {
        return Err(request_invalid());
    }
    headers.push((name.to_owned(), value.to_owned()));
    Ok(())
}

/// RFC 9110 token（tchar）。
fn is_token(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
}

/// 合法 token、不超长，且不在禁用名单里。
fn header_name_ok(name: &str) -> bool {
    name.len() <= MAX_HEADER_NAME_BYTES
        && is_token(name)
        && !FORBIDDEN_HEADERS
            .iter()
            .any(|forbidden| name.eq_ignore_ascii_case(forbidden))
}

/// 头值不含控制字符（HTAB 除外）与 DEL；允许 UTF-8 / obs-text。
fn header_value_ok(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte == b'\t' || (byte >= 0x20 && byte != 0x7F))
}

/// 与引擎 `downloader::is_valid_referrer` 同口径：只接受 http(s) 地址。
fn is_http_referrer(referrer: &str) -> bool {
    let referrer = referrer.trim();
    ["http://", "https://"].iter().any(|scheme| {
        referrer.len() > scheme.len()
            && referrer
                .get(..scheme.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(scheme))
    })
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(existing, _)| existing.eq_ignore_ascii_case(name))
        .map(|(_, value)| value.as_str())
}

fn remove_header(headers: &mut Vec<(String, String)>, name: &str) {
    headers.retain(|(existing, _)| !existing.eq_ignore_ascii_case(name));
}

/// 名字大小写不敏感唯一：后写覆盖先写。
fn set_header(headers: &mut Vec<(String, String)>, name: &str, value: String) {
    remove_header(headers, name);
    headers.push((name.to_owned(), value));
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::collections::{BTreeMap, HashMap};

    use base64::Engine as _;
    use fluxdown_protocol::{ApplicationErrorCode, OfflineHttpRequestDto, RequestBody};

    use super::{
        MAX_BODY_BYTES, MAX_HEADER_VALUE_BYTES, MAX_HEADERS, MAX_HEADERS_BYTES, SourceContext,
        SourceRequest, prepare,
    };

    fn form(headers: &[(&str, &str)]) -> OfflineHttpRequestDto {
        OfflineHttpRequestDto {
            headers: headers
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect::<BTreeMap<_, _>>(),
            ..OfflineHttpRequestDto::default()
        }
    }

    fn finish(context: SourceContext, global_ua: &str) -> Option<SourceRequest> {
        prepare(context, global_ua).unwrap().finish().unwrap()
    }

    fn context(method: Option<&str>, body: Option<RequestBody>) -> SourceContext {
        SourceContext {
            method: method.map(str::to_owned),
            body,
            ..SourceContext::from_form(None)
        }
    }

    #[test]
    fn headers_win_over_fields_and_fields_fill_gaps() {
        let mut dto = form(&[
            ("cookie", "sid=header"),
            ("User-Agent", "HeaderUA"),
            ("Referer", "about:client"),
        ]);
        dto.cookies = "sid=field".to_owned();
        dto.user_agent = "FieldUA".to_owned();
        dto.referrer = " https://example.com/page ".to_owned();
        let request = finish(SourceContext::from_form(Some(dto)), "GlobalUA").unwrap();
        let expected: BTreeMap<String, String> = [
            ("cookie", "sid=header"),
            ("User-Agent", "HeaderUA"),
            // 非 http(s) 的 Referer 头让位给表单来源页。
            ("Referer", "https://example.com/page"),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .collect();
        assert_eq!(request.headers, expected);
        assert_eq!(request.method, None);
    }

    #[test]
    fn user_agent_falls_back_to_field_then_global_setting() {
        let mut dto = OfflineHttpRequestDto {
            user_agent: "FieldUA".to_owned(),
            ..OfflineHttpRequestDto::default()
        };
        let request = finish(SourceContext::from_form(Some(dto.clone())), "GlobalUA").unwrap();
        assert_eq!(request.headers["User-Agent"], "FieldUA");
        dto.user_agent = "  ".to_owned();
        let request = finish(SourceContext::from_form(Some(dto)), " GlobalUA ").unwrap();
        assert_eq!(request.headers["User-Agent"], "GlobalUA");
        // 什么都没有：不发请求上下文，离线节点用默认 UA。
        assert!(finish(SourceContext::from_form(None), "").is_none());
    }

    #[test]
    fn forbidden_and_malformed_headers_are_dropped() {
        let request = finish(
            SourceContext::from_form(Some(form(&[
                ("Host", "evil.test"),
                ("Range", "bytes=0-1"),
                ("Accept-Encoding", "gzip"),
                ("Proxy-Authorization", "Basic x"),
                ("Bad Name", "v"),
                ("X-Ctl", "a\r\nInjected: 1"),
                ("X-Empty", "   "),
                ("X-Token", "  abc\t"),
            ]))),
            "",
        )
        .unwrap();
        assert_eq!(
            request.headers.into_iter().collect::<Vec<_>>(),
            vec![("X-Token".to_owned(), "abc".to_owned())]
        );
    }

    #[test]
    fn http_basic_overrides_header_and_controls_site_auth_lookup() {
        let mut dto = form(&[("authorization", "Bearer old")]);
        dto.http_user = "user".to_owned();
        dto.http_password = "p:w".to_owned();
        let prepared = prepare(SourceContext::from_form(Some(dto)), "").unwrap();
        assert!(!prepared.needs_site_auth);
        let request = prepared.finish().unwrap().unwrap();
        let expected = format!(
            "Basic {}",
            base64::engine::general_purpose::STANDARD.encode("user:p:w")
        );
        assert_eq!(request.headers.get("Authorization"), Some(&expected));
        assert!(!request.headers.contains_key("authorization"));

        let captured = prepare(
            SourceContext::from_form(Some(form(&[("Authorization", "Bearer t")]))),
            "",
        )
        .unwrap();
        assert!(!captured.needs_site_auth);

        let mut bare = prepare(SourceContext::from_form(None), "").unwrap();
        assert!(bare.needs_site_auth);
        bare.apply_basic_auth("saved", "pw");
        assert!(bare.finish().unwrap().unwrap().headers["Authorization"].starts_with("Basic "));
    }

    #[test]
    fn post_bodies_are_encoded_once_and_get_bodies_ignored() {
        let fields = HashMap::from([
            ("b".to_owned(), vec!["x y".to_owned(), "&=".to_owned()]),
            ("a".to_owned(), vec!["中".to_owned()]),
        ]);
        let request = finish(
            context(Some(" post "), Some(RequestBody::FormData { fields })),
            "",
        )
        .unwrap();
        assert_eq!(request.method, Some("POST"));
        let body = request.body.unwrap();
        assert_eq!(
            body.content_type.as_deref(),
            Some("application/x-www-form-urlencoded")
        );
        let decoded = base64::engine::general_purpose::STANDARD
            .decode(body.base64)
            .unwrap();
        assert_eq!(decoded, b"a=%E4%B8%AD&b=x+y&b=%26%3D");

        let raw = RequestBody::Raw {
            bytes_b64: base64::engine::general_purpose::STANDARD.encode(b"{\"k\":1}"),
            content_type: Some("application/json\r\nX: 1".to_owned()),
        };
        let request = finish(context(Some("POST"), Some(raw)), "").unwrap();
        // 带控制字符的 Content-Type 丢弃，请求体照常。
        assert_eq!(request.body.unwrap().content_type, None);

        let urlencoded = RequestBody::Urlencoded {
            raw: "id=1".to_owned(),
        };
        let request = finish(context(Some("HEAD"), Some(urlencoded)), "");
        assert!(request.is_none(), "GET-like requests never carry a body");
    }

    #[test]
    fn raw_bodies_take_the_captured_content_type_header() {
        let raw = || RequestBody::Raw {
            bytes_b64: base64::engine::general_purpose::STANDARD.encode(b"a=1"),
            content_type: None,
        };
        let mut captured = context(Some("POST"), Some(raw()));
        captured.headers = HashMap::from([(
            "content-type".to_owned(),
            " text/plain;charset=UTF-8 ".to_owned(),
        )]);
        let request = finish(captured, "").unwrap();
        assert_eq!(
            request.body.unwrap().content_type.as_deref(),
            Some("text/plain;charset=UTF-8")
        );
        assert!(
            !request
                .headers
                .keys()
                .any(|name| name.eq_ignore_ascii_case("content-type"))
        );

        // 请求体自带类型时以它为准。
        let mut explicit = context(
            Some("POST"),
            Some(RequestBody::Raw {
                bytes_b64: base64::engine::general_purpose::STANDARD.encode(b"{}"),
                content_type: Some("application/json".to_owned()),
            }),
        );
        explicit.headers = HashMap::from([("Content-Type".to_owned(), "text/plain".to_owned())]);
        let request = finish(explicit, "").unwrap();
        assert_eq!(
            request.body.unwrap().content_type.as_deref(),
            Some("application/json")
        );
    }

    #[test]
    fn unreplayable_or_oversized_requests_are_rejected() {
        let rejected = |context: SourceContext| {
            let error = prepare(context, "")
                .and_then(super::Prepared::finish)
                .unwrap_err();
            assert_eq!(error.code, ApplicationErrorCode::InvalidArgument);
            assert_eq!(error.field.as_deref(), Some("request"));
        };
        rejected(context(Some("PUT"), None));
        rejected(context(
            Some("POST"),
            Some(RequestBody::Raw {
                bytes_b64: "!!".to_owned(),
                content_type: None,
            }),
        ));
        rejected(context(
            Some("POST"),
            Some(RequestBody::Urlencoded {
                raw: "x".repeat(MAX_BODY_BYTES + 1),
            }),
        ));
        rejected(SourceContext::from_form(Some(form(&[(
            "X-Big",
            &"v".repeat(MAX_HEADER_VALUE_BYTES + 1),
        )]))));
        let big_cookie = OfflineHttpRequestDto {
            cookies: "c".repeat(MAX_HEADER_VALUE_BYTES + 1),
            ..OfflineHttpRequestDto::default()
        };
        rejected(SourceContext::from_form(Some(big_cookie)));
        let many: Vec<(String, String)> = (0..=MAX_HEADERS)
            .map(|i| (format!("X-H{i}"), "v".to_owned()))
            .collect();
        let refs: Vec<(&str, &str)> = many.iter().map(|(n, v)| (n.as_str(), v.as_str())).collect();
        rejected(SourceContext::from_form(Some(form(&refs))));
        let wide: Vec<(String, String)> = (0..3)
            .map(|i| (format!("X-W{i}"), "w".repeat(MAX_HEADERS_BYTES / 3 + 1)))
            .collect();
        let refs: Vec<(&str, &str)> = wide.iter().map(|(n, v)| (n.as_str(), v.as_str())).collect();
        rejected(SourceContext::from_form(Some(form(&refs))));
        // 非法方法串与引擎一致按 GET。
        assert!(finish(context(Some("GE T"), None), "").is_none());
    }

    #[test]
    fn debug_output_hides_values() {
        let request = finish(
            SourceContext::from_form(Some(form(&[("Cookie", "secret=1")]))),
            "",
        )
        .unwrap();
        let printed = format!("{request:?}");
        assert!(printed.contains("Cookie"));
        assert!(!printed.contains("secret=1"));
    }
}
