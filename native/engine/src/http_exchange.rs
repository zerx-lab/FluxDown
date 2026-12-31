//! 一次 HTTP 数据请求的响应校验：区间、校验器与错误分类。

use crate::db::Db;

use crate::error::DownloadError;
use crate::error::format_error_chain;
use crate::http_client::DEFAULT_BROWSER_UA;
use crate::http_client::DEFAULT_UA;
use crate::http_client::client_user_agent;
use crate::http_request::{RequestHop, RequestTrace};
use crate::http_resume::detect_content_encoding;
use crate::job::FileInfo;
use crate::job::ProbeKind;
use crate::logger::log_info;
use crate::logger::log_warn;
use crate::naming::extract_filename;
use crate::request_spec::RequestSpec;
use futures_util::StreamExt;
use reqwest::Client;
use std::error::Error;
use std::time::Duration;
use tokio_util::sync::CancellationToken;

/// 检测下载错误是否为服务器主动拒绝（403 Forbidden / 429 Too Many Requests）。
///
/// 这类错误通常意味着服务器限制了并发连接数，多段下载的额外连接被拒绝。
/// 与网络超时、连接重置等瞬时错误不同，重试这类错误毫无意义——应当立即
/// 通知 coordinator 进行降级处理。
pub(crate) fn is_server_rejection(e: &DownloadError) -> bool {
    match e {
        DownloadError::Request(req_err) => {
            if let Some(status) = req_err.status() {
                matches!(status.as_u16(), 403 | 429)
            } else {
                false
            }
        }
        _ => false,
    }
}

/// 检测下载错误是否为插件中止（见 [`DownloadError::PluginAbort`]）。
pub(crate) fn is_plugin_abort(e: &DownloadError) -> bool {
    matches!(e, DownloadError::PluginAbort(_))
}

/// 检测下载错误是否为本地磁盘写满 / 配额耗尽（ENOSPC、`ERROR_DISK_FULL`、EDQUOT）。
///
/// 这类错误在用户腾出空间之前不会自愈，段级退避重试只会空烧预算并拖慢失败上报；
/// 调用方应立即把它作为致命错误上抛。
pub(crate) fn is_disk_full(e: &DownloadError) -> bool {
    matches!(
        e,
        DownloadError::Io(io)
            if matches!(
                io.kind(),
                std::io::ErrorKind::StorageFull | std::io::ErrorKind::QuotaExceeded
            )
    )
}

/// 检测下载错误是否为 HTTP 416 Range Not Satisfiable。
///
/// BUG-HTTP-416-RETRY-EXHAUST：服务器对当前 Range 明确拒绝（典型于续传偏移
/// 越界——临时文件被外部截断，或服务器文件在两次探测间缩小）。重试同一
/// Range 必然拿到同样的 416，与瞬时网络错误不同；调用方应据此短路重试，
/// 而不是空烧完整的重试预算后才失败。
pub(crate) fn is_range_not_satisfiable(e: &DownloadError) -> bool {
    match e {
        DownloadError::Request(req_err) => {
            req_err.status() == Some(reqwest::StatusCode::RANGE_NOT_SATISFIABLE)
        }
        _ => false,
    }
}

/// 记录实际响应的命名证据（见 [`Db::record_task_response_naming`]）。写失败只会让完成期
/// 不精修推断名，不影响下载本身，故记日志后继续。
pub(crate) async fn record_naming_evidence(db: &Db, task_id: &str, disposition: &str, mime: &str) {
    if let Err(e) = db
        .record_task_response_naming(task_id, disposition, mime)
        .await
    {
        log_warn!(
            "[download] task {} failed to record response naming evidence: {} \
             (inferred file name will not be refined at completion)",
            task_id,
            e
        );
    }
}

/// 从一个实际 GET 响应提取命名证据（Content-Disposition 名 + Content-Type）并记录。
pub(crate) async fn record_response_naming(db: &Db, task_id: &str, resp: &reqwest::Response) {
    let (disposition, mime) = crate::naming::response_naming(resp.headers(), resp.url().as_str());
    record_naming_evidence(db, task_id, disposition.as_deref().unwrap_or(""), &mime).await;
}

/// 统一请求构建入口——下载路径上所有发出 HTTP 请求的地方都应通过此函数。
///
/// 返回的 [`crate::http_request::HttpRequest`] 在 `send` 时由引擎逐跳跟随重定向，
/// 每一跳按凭据作用域（[`crate::credential_scope`]）重建 Cookie / Authorization /
/// Referer 与按站点请求头；凭据锚点默认是 `url` 本身。
///
/// 参数 `method` 允许覆盖 `spec.method`——主要用于 probe 阶段（HEAD probe
/// 总是发送 HEAD，与 spec 自身的 method 无关）。下载阶段通常传 `spec.method.clone()`。
///
/// **请求体语义**：
///   - GET / HEAD：即使 `spec.body` 非空也不会被附加（HTTP 标准上 GET/HEAD 不应携带 body）
///   - 其他 method：按 `RequestBodyDecoded` 类型重建请求体
///
/// Referer 只接受真实的 http(s) URL：浏览器扩展捕获的 referrer 可能是 fetch 规范的
/// 占位符 "about:client"（JS 触发的下载没有真实来源页），部分 CDN（如 hembed）对
/// 非法 Referer 值直接回 403 —— 这类伪值等同于无。
pub(crate) fn build_request<'s>(
    client: &Client,
    url: &str,
    method: reqwest::Method,
    spec: &'s RequestSpec,
) -> crate::http_request::HttpRequest<'s> {
    crate::http_request::HttpRequest::new(client, url, method, spec)
}

/// 判定一个 206 响应的 `Content-Range` 起点（由 [`parse_content_range_start`] 解析）
/// 是否与本段请求的 Range 起点 `actual_start` 【错位】。
///
/// - `Some(s)`：服务器明确回了起点 `s` → 错位当且仅当 `s != actual_start`。
/// - `None`（Content-Range 缺失/不可解析）：
///     - `actual_start == 0`：本就要从 0 写，即便服务器发全量流也落在正确位置，
///       不算错位（段 #0 与从 0 起的续传对此免疫）→ `false`；
///     - `actual_start > 0`：请求文件中段却拿不到 Content-Range 佐证，无法确认服务器
///       是否从 0 全量发送 → 保守判定错位 → `true`（回退单流，牺牲多段并行换正确性）。
///
/// 注：合法 206 响应【必须】携带 Content-Range（RFC 9110 §15.3.7），故对合规服务器
/// 此函数在正常 Range 下恒返回 `false`，不影响多段吞吐；只有真正错位或破损的响应
/// 才触发回退。
pub(crate) fn is_range_response_misaligned(cr_start: Option<i64>, actual_start: i64) -> bool {
    match cr_start {
        Some(s) => s != actual_start,
        None => actual_start > 0,
    }
}

/// 单次 Range 响应的 validator 不一致是否构成【致命】版本变化。
///
/// - ETag 在两侧均非空且不同 → 致命：ETag 是强 validator，不同即不同版本，
///   任何情况下都不可容忍。
/// - 仅 Last-Modified 不同：响应 `Content-Range` 的总大小（分母，见
///   [`parse_content_range_total`]）与本任务已知总大小一致——需要校验起点
///   时（分段路径）起点也与请求偏移一致——判定为同一份内容在不同 CDN edge
///   间的时钟/格式差异，不致命；否则致命。
/// - 两侧均无差异 → 不致命。
///
/// `content_range_total` / `known_total`：`known_total <= 0` 表示总大小
/// 未知，此时无法佐证"同一份内容"，按致命处理。
/// `content_range_start` / `requested_start`：仅分段路径传 `Some` 校验起点；
/// 单流续传传 `None` 跳过——该路径的起点错位由
/// [`is_range_response_misaligned`] 另行处理，走安全的全量回退而非报错。
pub(crate) fn validator_mismatch_is_fatal(
    etag_mismatch: bool,
    last_modified_mismatch: bool,
    content_range_total: Option<i64>,
    known_total: i64,
    content_range_start: Option<i64>,
    requested_start: Option<i64>,
) -> bool {
    if etag_mismatch {
        return true;
    }
    if !last_modified_mismatch {
        return false;
    }
    if known_total <= 0 || content_range_total != Some(known_total) {
        return true;
    }
    if let Some(requested_start) = requested_start
        && content_range_start != Some(requested_start)
    {
        return true;
    }
    false
}

/// Cloudflare 判定请求为机器人并下发质询时附带的响应头（值为 `challenge`）。质询
/// 的状态码不固定：JetBrains 国内 CDN `download-cdn.clf.jetbrains.com.cn` 回的是
/// 404，单看状态码会被当成「文件不存在」。
pub(crate) const CF_MITIGATED_HEADER: &str = "cf-mitigated";

pub(crate) fn is_bot_challenge(headers: &reqwest::header::HeaderMap) -> bool {
    headers
        .get(CF_MITIGATED_HEADER)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("challenge"))
}

/// 去掉 extra_headers 里的浏览器 UA（回落到 client 的 DEFAULT_UA / 任务 UA）。
pub(crate) fn spec_without_browser_ua(spec: &RequestSpec) -> RequestSpec {
    if spec.pins.user_agent {
        return spec.clone();
    }
    RequestSpec {
        extra_headers: spec
            .extra_headers
            .iter()
            .filter(|(k, _)| !k.eq_ignore_ascii_case("user-agent"))
            .map(|(k, v)| (k.clone(), v.clone()))
            .collect(),
        // Falling back to the client UA is an explicit retry decision, not a
        // request to select another site default.
        site_user_agent_rules: None,
        ..spec.clone()
    }
}

// 创建和恢复任务时，捕获 UA 也可能是 client 默认值，仅删除请求头会重新发出它。
fn probe_ua_fallback(spec: &RequestSpec, url: &str) -> RequestSpec {
    if spec.initial_captured_user_agent
        && !spec.pins.user_agent
        && site_header_sets_user_agent(spec, url)
    {
        // 交回逐跳选择：本站用站点请求头里的 UA，跳往别站时用队列 / 全局 UA。
        let mut fallback = spec_without_browser_ua(spec);
        fallback.explicit_user_agent = false;
        return fallback;
    }
    if spec.initial_captured_user_agent
        && let Some(configured) = spec.initial_capture_fallback_ua.as_deref()
        && !configured.trim().is_empty()
        && !spec.pins.user_agent
    {
        let mut fallback = spec_without_browser_ua(spec);
        fallback
            .extra_headers
            .insert("User-Agent".into(), configured.to_owned());
        fallback
    } else if spec.explicit_user_agent {
        spec_with_neutral_ua(spec)
    } else {
        spec_without_browser_ua(spec)
    }
}

/// 用户是否在「按站点请求头」里为该地址设了 UA。
fn site_header_sets_user_agent(spec: &RequestSpec, url: &str) -> bool {
    spec.site_request_headers.as_ref().is_some_and(|rules| {
        reqwest::Url::parse(url)
            .ok()
            .and_then(|url| rules.headers_for(&url))
            .is_some_and(|headers| headers.contains_key(reqwest::header::USER_AGENT))
    })
}

/// 换成中性下载器 UA（[`DEFAULT_UA`]）并显式写进请求头：既覆盖扩展传入的浏览器
/// UA，也覆盖 client 级 UA（任务 / 队列 / 全局设置）——后者只删请求头无法摆脱，
/// 用户若选了 Chrome 预设，删掉请求头后回落的仍是浏览器 UA。
pub(crate) fn spec_with_neutral_ua(spec: &RequestSpec) -> RequestSpec {
    if spec.pins.user_agent {
        return spec.clone();
    }
    let mut s = spec_without_browser_ua(spec);
    s.extra_headers
        .insert("User-Agent".to_string(), DEFAULT_UA.to_string());
    // A bot challenge's neutral retry must not restore a configured browser UA.
    s.initial_capture_fallback_ua = None;
    s
}

/// 请求头是否已显式带中性下载器 UA（[`spec_with_neutral_ua`] 的产物）。
pub(crate) fn has_neutral_ua(spec: &RequestSpec) -> bool {
    crate::http_request::selected_user_agent(&spec.extra_headers) == Some(DEFAULT_UA)
}

/// 请求头里是否有未锁定的、非中性下载器 UA。空值不算：它不会覆盖 client 默认 UA。
pub(crate) fn has_unlocked_non_neutral_ua(spec: &RequestSpec) -> bool {
    !spec.pins.user_agent
        && crate::http_request::selected_user_agent(&spec.extra_headers)
            .is_some_and(|ua| ua != DEFAULT_UA)
}

/// 首次捕获的 UA 是否只经 client 默认值发出：插件整表替换请求头且没给 UA 时，请求头里
/// 看不到它，但站点收到的仍是浏览器 UA。
pub(crate) fn sends_captured_ua_from_client(spec: &RequestSpec) -> bool {
    spec.initial_captured_user_agent
        && spec.explicit_user_agent
        && !spec.pins.user_agent
        && crate::http_request::selected_user_agent(&spec.extra_headers).is_none()
}

/// The current request identity published by one active download generation.
/// Measurement reads the request snapshot without retaining the downloader or its held response.
#[derive(Debug)]
pub(crate) struct ActiveRequestIdentity {
    client_user_agent: String,
    current: std::sync::RwLock<ActiveRequestSnapshot>,
}

#[derive(Debug)]
pub(crate) struct ActiveRequestSnapshot {
    origin: Option<url::Origin>,
    spec: std::sync::Arc<RequestSpec>,
}

impl ActiveRequestIdentity {
    pub(crate) fn new(url: &str, user_agent: &str, spec: &RequestSpec) -> Self {
        Self {
            client_user_agent: client_user_agent(user_agent).to_owned(),
            current: std::sync::RwLock::new(ActiveRequestSnapshot {
                origin: request_origin(url),
                spec: std::sync::Arc::new(spec.clone()),
            }),
        }
    }

    pub(crate) fn current_for(
        &self,
        url: &reqwest::Url,
    ) -> Option<(std::sync::Arc<RequestSpec>, &str)> {
        let origin = url.origin();
        let current = self
            .current
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        (current.origin.as_ref() == Some(&origin))
            .then(|| (current.spec.clone(), self.client_user_agent.as_str()))
    }

    /// `url` is present when the worker may have changed its request origin.
    pub(crate) fn publish_spec(&self, spec: &RequestSpec, url: Option<&str>) {
        self.publish(std::sync::Arc::new(spec.clone()), url);
    }

    pub(crate) fn publish(&self, spec: std::sync::Arc<RequestSpec>, url: Option<&str>) {
        let origin = url.map(request_origin);
        let mut current = self
            .current
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(origin) = origin {
            current.origin = origin;
        }
        current.spec = spec;
    }
}

pub(crate) fn request_origin(url: &str) -> Option<url::Origin> {
    reqwest::Url::parse(url).ok().map(|url| url.origin())
}

/// 一次下载运行内共享的请求身份（HTTP 分段 / 单流，以及 HLS / DASH 的分片请求）。
///
/// 两种运行中切换对本次运行内其后的全部请求立即生效：
/// - 反机器人质询 / 浏览器 UA 被拒：经 [`Self::escape_bot_challenge`] 切到中性 UA 重发一次。
///   首个数据请求遇到无质询头的 403 时，站点 UA 可直接触发切换；hint 跳过探测时也允许
///   已捕获的 UA 触发切换，待 2xx 后才落库。站点 UA 触发的切换始终只用于本次运行。
/// - 凭据刷新：请求被拒（401 / 403 / 410）且有插件声明 `refresh` 阶段时，经
///   [`Self::refresh_after_rejection`] 单飞换发凭据（并发失败的请求合并为一次插件调用），
///   新凭据只活在本次运行内、不落库。
///
/// ```
/// use fluxdown_engine::{http_exchange::DownloadSpec, request_spec::RequestSpec};
///
/// let spec = DownloadSpec::new(RequestSpec::empty_get());
/// assert!(spec.current().extra_headers.is_empty());
/// ```
#[derive(Debug)]
pub struct DownloadSpec {
    state: std::sync::RwLock<SpecState>,
    active_identity: Option<std::sync::Arc<ActiveRequestIdentity>>,
    /// 本次运行的连接数硬上限（插件 `maxConnections`）；`None` = 不限。
    connection_cap: Option<usize>,
    refresher: Option<crate::intercept::Refresher>,
    /// 凭据刷新单飞闸门：持有期间其他被拒请求排队，拿到闸门后先看是否已被刷新。
    refresh_gate: tokio::sync::Mutex<RefreshLedger>,
    /// 已取得成功响应的最新身份代际 + 1（0 = 尚无）。见 [`Self::confirm`]。
    confirmed_generation: std::sync::atomic::AtomicU64,
    /// 本次下载跳过了探测（`hint_file_size != 0`）：已捕获的 UA 在首个数据 403 后换中性 UA
    /// 只在这时发生（站点规则 UA 不受此限）。
    probe_skipped: bool,
    /// 本次运行是否已见到 2xx 数据响应；见到之后 403 不再被当成「UA 被拒」。
    saw_success: std::sync::atomic::AtomicBool,
    /// 单 GET 探测保留的首响应（一次性 URL 的唯一一次请求）；取一次即空，
    /// 随 spec 一并释放（取消 / 跳过 / 失败时连接随之关闭）。
    held_response: std::sync::Mutex<Option<reqwest::Response>>,
    pub(crate) html_only: bool,
    pub(crate) expects_html: bool,
    pub(crate) accepts_html_attachment: bool,
    pub(crate) replacement_identity: Option<String>,
    observed_identity: tokio::sync::Mutex<Option<String>>,
}

#[derive(Debug)]
pub(crate) struct SpecState {
    current: std::sync::Arc<RequestSpec>,
    /// 每次替换 `current` 递增。
    generation: u64,
    /// 已切换为中性 UA（每次运行至多一次）。
    neutral: bool,
    /// 无质询头的 403 触发的切换：中性身份尚未被 2xx 确认、因此还没落库。
    unpersisted_ua: Option<std::sync::Arc<RequestSpec>>,
    /// 凭据刷新改写后的任务 URL（只替换发往 [`crate::intercept::Refresher::origin_url`] 的请求）。
    url: Option<String>,
}

#[derive(Default)]
pub(crate) struct RefreshLedger {
    /// 本次运行已成功刷新的次数（插件上下文 `refreshCount`）。
    total: u32,
    /// 连续的「换发后尚未取得过成功响应」的刷新次数；达到
    /// [`crate::intercept::refresh::MAX_UNCONFIRMED_REFRESHES`] 即停止刷新。
    unconfirmed: u32,
    declined_generation: Option<u64>,
    // 直播的资源数没有上限，只保留近期拒绝。普通 HTTP 仍按任务代际去重。
    declined_resources: std::collections::VecDeque<(reqwest::StatusCode, String)>,
}

impl std::fmt::Debug for RefreshLedger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RefreshLedger")
            .field("total", &self.total)
            .field("unconfirmed", &self.unconfirmed)
            .finish_non_exhaustive()
    }
}

impl RefreshLedger {
    fn declined(
        &self,
        generation: u64,
        status: reqwest::StatusCode,
        resource: Option<&str>,
    ) -> bool {
        self.declined_generation == Some(generation)
            && resource.is_none_or(|url| {
                self.declined_resources
                    .iter()
                    .any(|(code, prior)| *code == status && prior == url)
            })
    }

    fn remember(&mut self, generation: u64, status: reqwest::StatusCode, resource: Option<String>) {
        const CAPACITY: usize = 128;
        if self.declined_generation != Some(generation) {
            self.declined_resources.clear();
            self.declined_generation = Some(generation);
        }
        if let Some(url) = resource {
            if self.declined_resources.len() == CAPACITY {
                self.declined_resources.pop_front();
            }
            self.declined_resources.push_back((status, url));
        }
    }
}

/// 被拒请求经 [`DownloadSpec::refresh_rejected`] 处理后的去向。
#[derive(Debug)]
pub(crate) enum Rejection {
    /// 凭据已换发：重新取 [`DownloadSpec::request_for`] 后重发。
    Resend,
    /// 不属于可刷新的拒绝，响应原样交还。
    Unhandled(reqwest::Response),
    /// 插件没有换发凭据；响应已释放，留下与 `error_for_status` 相同的错误。
    Refused(reqwest::Error),
}

impl DownloadSpec {
    /// 以任务（或探测自适应后）的请求头起步。
    pub fn new(base: RequestSpec) -> Self {
        Self::from_shared(std::sync::Arc::new(base))
    }

    pub(crate) fn for_hls(mut base: RequestSpec) -> Self {
        let session = base.retained_session.take().unwrap_or_default();
        // 请求头里的 Cookie 优先于 `cookies`，与实际发送的一致。
        let login = base
            .extra_headers
            .iter()
            .find_map(|(name, value)| name.eq_ignore_ascii_case("cookie").then_some(value))
            .unwrap_or(&base.cookies);
        base.session_cookies = Some(session.resume(login, &base.origin_headers));
        Self::new(base)
    }

    pub(crate) fn from_shared(base: std::sync::Arc<RequestSpec>) -> Self {
        Self {
            state: std::sync::RwLock::new(SpecState {
                current: base,
                generation: 0,
                neutral: false,
                unpersisted_ua: None,
                url: None,
            }),
            active_identity: None,
            connection_cap: None,
            refresher: None,
            refresh_gate: tokio::sync::Mutex::new(RefreshLedger::default()),
            confirmed_generation: std::sync::atomic::AtomicU64::new(0),
            probe_skipped: false,
            saw_success: std::sync::atomic::AtomicBool::new(false),
            held_response: std::sync::Mutex::new(None),
            html_only: false,
            expects_html: false,
            accepts_html_attachment: false,
            replacement_identity: None,
            observed_identity: tokio::sync::Mutex::new(None),
        }
    }

    pub(crate) fn verifies_replacement(&self) -> bool {
        self.replacement_identity.is_some()
    }

    pub(crate) fn confirm_replacement_range(
        &self,
        response: &reqwest::Response,
        requested: Option<(i64, i64)>,
        total: i64,
    ) -> Result<(), DownloadError> {
        if self.verifies_replacement()
            && (response.status().is_server_error()
                || response.status().is_client_error()
                    && response.status() != reqwest::StatusCode::RANGE_NOT_SATISFIABLE)
        {
            response.error_for_status_ref()?;
        }
        if let Some(identity) = &self.replacement_identity
            && !requested.is_some_and(|(start, end)| {
                crate::http_resume::confirms_range(
                    identity,
                    response.url(),
                    response.status(),
                    response.headers(),
                    start,
                    end,
                    total,
                )
            })
        {
            return Err(DownloadError::UnverifiedSource);
        }
        Ok(())
    }

    /// A completed checkpoint has no missing range to prove the replacement
    /// during transfer. Request one byte before letting it reach finalization.
    pub(crate) async fn verify_completed_checkpoint(
        &self,
        client: &Client,
        db: &Db,
        task_id: &str,
        url: &str,
        total: i64,
        cancel: &CancellationToken,
    ) -> Result<(), DownloadError> {
        let build = identity_request(|target: &str, used: &RequestSpec| {
            build_request(client, target, reqwest::Method::GET, used).header("Range", "bytes=0-0")
        });
        let (response, ..) =
            send_single_request(self, url, None, &build, db, task_id, cancel).await?;
        self.confirm_replacement_range(&response, Some((0, 0)), total)?;
        let mut stream = response.bytes_stream();
        let mut remaining = 1;
        loop {
            let Some(chunk) =
                next_verified_range_chunk(&mut stream, cancel, CHUNK_STALL_TIMEOUT).await?
            else {
                return Err(DownloadError::UnverifiedSource);
            };
            if !chunk.is_empty() {
                return check_verified_range_chunk(
                    &mut remaining,
                    chunk.len(),
                    &mut stream,
                    cancel,
                    CHUNK_STALL_TIMEOUT,
                )
                .await;
            }
        }
    }

    pub(crate) async fn record_data_response(
        &self,
        db: &Db,
        task_id: &str,
        response: &reqwest::Response,
        get_like: bool,
        starts_from_zero: bool,
    ) -> Result<(), DownloadError> {
        if self.verifies_replacement() {
            return Ok(());
        }
        // A non-GET validator may describe a resource other than the response body.
        let identity = if get_like {
            crate::http_resume::response_identity(response.url(), response.headers())
        } else {
            None
        };
        let key = identity.as_deref().unwrap_or("!");
        let mut observed = self.observed_identity.lock().await;
        if !starts_from_zero
            && observed
                .as_deref()
                .is_some_and(|old| old == key || old == "!")
        {
            return Ok(());
        }
        db.record_http_resume_identity(task_id, key, starts_from_zero)
            .await?;
        *observed = Some(match identity {
            Some(identity) if starts_from_zero || observed.is_none() => identity,
            _ => "!".to_owned(),
        });
        Ok(())
    }

    pub(crate) fn with_active_identity(
        mut self,
        active_identity: Option<&std::sync::Arc<ActiveRequestIdentity>>,
    ) -> Self {
        if let Some(identity) = active_identity {
            let state = self
                .state
                .get_mut()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            identity.publish(state.current.clone(), None);
            self.active_identity = Some(identity.clone());
        }
        self
    }

    /// 标记本次下载跳过了探测（与 `hint_file_size != 0` 同一条件）。
    pub(crate) fn with_probe_skipped(mut self, skipped: bool) -> Self {
        self.probe_skipped = skipped;
        self
    }

    /// 挂上单 GET 探测保留的首响应（`None` = 无）。
    pub(crate) fn with_held_response(self, resp: Option<reqwest::Response>) -> Self {
        *self
            .held_response
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = resp;
        self
    }

    /// 是否仍持有未被消费的首响应。
    pub(crate) fn has_held_response(&self) -> bool {
        self.held_response
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .is_some()
    }

    /// 取走首响应（至多一次）：首个无 Range 的数据请求直接消费它，不再发新请求。
    pub(crate) fn take_held_response(&self) -> Option<reqwest::Response> {
        self.held_response
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
    }

    /// 设置连接数硬上限；`cap <= 0` 表示不限。
    pub(crate) fn with_connection_cap(mut self, cap: i32) -> Self {
        if cap > 0 {
            self.connection_cap = Some(cap as usize);
        }
        self
    }

    /// 挂上凭据刷新器（`None` = 无插件声明 `refresh`，被拒请求按原逻辑处理）。
    pub(crate) fn with_refresher(mut self, refresher: Option<crate::intercept::Refresher>) -> Self {
        self.refresher = refresher;
        self
    }

    /// 连接数硬上限（`None` = 不限）。
    pub(crate) fn connection_cap(&self) -> Option<usize> {
        self.connection_cap
    }

    fn read_state(&self) -> std::sync::RwLockReadGuard<'_, SpecState> {
        self.state
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn write_state(&self) -> std::sync::RwLockWriteGuard<'_, SpecState> {
        self.state
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    fn replace_current(&self, state: &mut SpecState, spec: RequestSpec, url: Option<&str>) {
        state.current = std::sync::Arc::new(spec);
        state.generation += 1;
        if let Some(identity) = &self.active_identity {
            identity.publish(state.current.clone(), url);
        }
    }

    /// HLS switches ALPN before spawning workers. This is not a credential refresh.
    pub(crate) fn update_transport(&mut self, transport: &RequestSpec) {
        let state = self
            .state
            .get_mut()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.current.egress.is_none() && transport.egress.is_none() {
            return;
        }
        std::sync::Arc::make_mut(&mut state.current).egress = transport.egress.clone();
        if let Some(identity) = &self.active_identity {
            identity.publish(state.current.clone(), state.url.as_deref());
        }
    }

    /// 当前应使用的请求身份（已含质询脱困 / 凭据刷新的结果）。
    pub fn current(&self) -> std::sync::Arc<RequestSpec> {
        self.read_state().current.clone()
    }

    /// 发往 `url` 的一次请求应使用的地址与身份，在同一把锁内取得：分两次读会在中途
    /// 刷新时把新凭据配上旧地址。每次（重）发请求前都重新调用。
    ///
    /// 仅当凭据刷新改写了任务 URL 且 `url` 是起跑时的任务 URL 时换地址（CDN 备选节点、
    /// 重定向终点等其他地址不受影响）。
    pub(crate) fn request_for<'u>(
        &self,
        url: &'u str,
    ) -> (std::borrow::Cow<'u, str>, std::sync::Arc<RequestSpec>) {
        let is_origin = self
            .refresher
            .as_ref()
            .is_some_and(|refresher| refresher.origin_url() == url);
        let state = self.read_state();
        let target = match &state.url {
            Some(rewritten) if is_origin => std::borrow::Cow::Owned(rewritten.clone()),
            _ => std::borrow::Cow::Borrowed(url),
        };
        (target, state.current.clone())
    }

    /// `resp` 是用 `used` 发出的下载请求的响应。需要换中性 UA 重发时返回新请求头；
    /// 否则 `None`，调用方照常按状态码处理。两种触发，都要求 `used` 未锁定 UA 且
    /// 还不是中性 UA（所以每个请求最多重发一次）：
    /// - 反机器人质询（`cf-mitigated: challenge`，状态码不限）：立即切换；非站点 UA 才落库。
    /// - 首个数据请求遇到普通 403：仅 GET/HEAD、无 refresh 插件、实际请求带非中性 UA；
    ///   站点规则 UA 始终允许切换（仅本次运行，不落库）；已捕获的 UA 仅在 hint 跳过探测时
    ///   生效（探测阶梯里「403 就剥浏览器 UA」不会跑），重发得到 2xx 后由
    ///   [`Self::persist_confirmed_ua`] 落库；插件替换请求头后不含 UA、捕获值只经 client
    ///   发出时（[`sends_captured_ua_from_client`]）不要求跳过探测。
    ///
    /// `trace` 记录整条跳转链实际选用的站点 UA，不能仅依据最终响应 URL 判断。
    ///
    /// 质询由 CDN 边缘拦截，源站没收到原请求，重发不额外消耗一次性 URL；无质询头的 403
    /// 无法区分来自边缘还是源站，不作此保证。
    pub(crate) async fn escape_bot_challenge(
        &self,
        used: &RequestSpec,
        resp: &reqwest::Response,
        trace: &RequestTrace,
        db: &Db,
        task_id: &str,
    ) -> Option<std::sync::Arc<RequestSpec>> {
        let challenge = is_bot_challenge(resp.headers());
        let ua_forbidden = resp.status() == reqwest::StatusCode::FORBIDDEN
            && self.refresher.is_none()
            && used.is_get_like()
            && !self.saw_success.load(std::sync::atomic::Ordering::Relaxed);
        if used.pins.user_agent
            // Origin headers still win after switching the task UA.
            || trace.last_origin_user_agent
            || resp.status().is_success()
            || !(challenge || ua_forbidden)
            || has_neutral_ua(used)
        {
            return None;
        }
        if !challenge
            && !trace.non_neutral_site_ua
            && !(self.probe_skipped && has_unlocked_non_neutral_ua(used))
            && !sends_captured_ua_from_client(used)
        {
            return None;
        }
        let (neutral, first) = {
            let mut state = self.write_state();
            if state.current.pins.user_agent || state.neutral {
                (state.current.clone(), false)
            } else {
                let mut adapted = spec_with_neutral_ua(&state.current);
                adapted.temporary_adapted_user_agent |=
                    used.temporary_adapted_user_agent || trace.site_ua;
                let persist_on_success = !challenge && !adapted.temporary_adapted_user_agent;
                self.replace_current(&mut state, adapted, None);
                state.neutral = true;
                if persist_on_success {
                    state.unpersisted_ua = Some(state.current.clone());
                }
                (state.current.clone(), true)
            }
        };
        if first {
            log_info!(
                "[download] task {} {} (status={}) on download request: switching \
                 to neutral downloader UA",
                task_id,
                if challenge {
                    "bot challenge"
                } else {
                    "browser UA rejected"
                },
                resp.status().as_u16()
            );
            if challenge {
                persist_adapted_spec(db, task_id, &neutral).await;
            }
        }
        Some(neutral)
    }

    /// 用 `used` 发出的请求已取得 2xx：若它就是无质询头 403 触发的中性身份，此刻落库
    /// （重发失败的切换不落库，续传仍带原浏览器 UA）。
    pub(crate) async fn persist_confirmed_ua(
        &self,
        used: &std::sync::Arc<RequestSpec>,
        db: &Db,
        task_id: &str,
    ) {
        if !has_neutral_ua(used) {
            return;
        }
        let pending = self
            .write_state()
            .unpersisted_ua
            .take_if(|pending| std::sync::Arc::ptr_eq(pending, used));
        if let Some(neutral) = pending {
            persist_adapted_spec(db, task_id, &neutral).await;
        }
    }

    /// 记录用 `used` 发出的请求取得了成功响应。此后该身份再被拒属于「凭据被正常
    /// 消耗」（如每请求一个令牌），不计入连续无效刷新上限。无刷新器时为空操作。
    pub(crate) fn confirm(&self, used: &std::sync::Arc<RequestSpec>) {
        self.saw_success
            .store(true, std::sync::atomic::Ordering::Relaxed);
        self.confirm_metadata(used);
    }

    /// 元数据响应也能确认凭据有效，但不禁止首个数据 403 触发 UA 自适应。
    pub(crate) fn confirm_metadata(&self, used: &std::sync::Arc<RequestSpec>) {
        if self.refresher.is_none() {
            return;
        }
        let state = self.read_state();
        if std::sync::Arc::ptr_eq(&state.current, used) {
            self.confirmed_generation
                .fetch_max(state.generation + 1, std::sync::atomic::Ordering::Relaxed);
        }
    }

    /// 处理用 `used` 发出的请求得到的响应。可刷新的拒绝先释放响应再等插件换发，
    /// 等待期间不占用服务器的连接名额。契约同 [`Self::refresh_after_rejection`]。
    pub(crate) async fn refresh_rejected(
        &self,
        used: &std::sync::Arc<RequestSpec>,
        resp: reqwest::Response,
    ) -> Result<Rejection, DownloadError> {
        let status = resp.status();
        if self.refresher.is_none() || !crate::intercept::refresh::is_refresh_status(status) {
            return Ok(Rejection::Unhandled(resp));
        }
        let refused = match resp.error_for_status() {
            Ok(resp) => return Ok(Rejection::Unhandled(resp)),
            Err(error) => error,
        };
        Ok(
            match self
                .refresh_after_rejection(used, status, refused.url())
                .await?
            {
                Some(_) => Rejection::Resend,
                None => Rejection::Refused(refused),
            },
        )
    }

    /// 用 `used` 发出的请求得到 `status`。可刷新（401 / 403 / 410 且有插件声明
    /// `refresh`）时返回应重发所用的新请求身份：
    /// - `used` 已不是当前身份（别的请求刚刷新过 / 已质询脱困）→ 直接返回当前身份，不调用插件；
    /// - 否则单飞调用插件，成功换发则返回新身份；
    /// - 等待插件期间若已质询脱困，保留新 UA（除非插件显式锁定 UA），仅换发其余凭据；
    /// - 插件不换发、连续换发后都没换来成功响应（达
    ///   [`crate::intercept::refresh::MAX_UNCONFIRMED_REFRESHES`] 次）或不可刷新 → `None`，
    ///   调用方按原错误处理。
    ///
    /// 调用方须保证同一个请求至多因刷新重发一次，并在请求成功时调用 [`Self::confirm`]。
    /// 插件以 `onFailure: "fail"` 出错时返回错误。
    pub(crate) async fn refresh_after_rejection(
        &self,
        used: &std::sync::Arc<RequestSpec>,
        status: reqwest::StatusCode,
        rejected_url: Option<&reqwest::Url>,
    ) -> Result<Option<std::sync::Arc<RequestSpec>>, DownloadError> {
        let Some(refresher) = self.refresher.as_ref() else {
            return Ok(None);
        };
        if !crate::intercept::refresh::is_refresh_status(status) {
            return Ok(None);
        }
        let mut ledger = self.refresh_gate.lock().await;
        let mut resource = refresher.resource_url(rejected_url);
        let (generation, mut url) = {
            let state = self.read_state();
            if !std::sync::Arc::ptr_eq(&state.current, used) {
                return Ok(Some(state.current.clone()));
            }
            if ledger.declined(state.generation, status, resource.as_deref()) {
                return Ok(None);
            }
            (state.generation, state.url.clone())
        };
        // 被拒的身份此前成功过：凭据是被正常用掉的，连续无效计数归零。
        if self
            .confirmed_generation
            .load(std::sync::atomic::Ordering::Relaxed)
            > generation
        {
            ledger.unconfirmed = 0;
        }
        if ledger.unconfirmed >= crate::intercept::refresh::MAX_UNCONFIRMED_REFRESHES {
            return Ok(None);
        }
        let mut spec = (**used).clone();
        // 分片地址只供插件识别，不可回写为任务地址。
        let target = resource
            .as_mut()
            .unwrap_or_else(|| url.get_or_insert_with(|| refresher.origin_url().to_owned()));
        let changed = refresher
            .refresh(target, &mut spec, status.as_u16(), ledger.total)
            .await?;
        let mut state = self.write_state();
        // The refresh gate excludes other refreshes, but not a concurrent neutral UA fallback.
        let ua_switched = state.generation != generation;
        if !changed {
            ledger.remember(generation, status, resource);
            return Ok(ua_switched.then(|| state.current.clone()));
        }
        ledger.total += 1;
        ledger.unconfirmed += 1;
        if ua_switched && !spec.pins.user_agent {
            // Keep the newer UA while applying the refreshed credentials. A plugin that
            // explicitly locks a UA still takes precedence over automatic adaptation.
            spec.extra_headers
                .retain(|name, _| !name.eq_ignore_ascii_case("user-agent"));
            spec.extra_headers
                .insert("User-Agent".to_string(), DEFAULT_UA.to_string());
            spec.site_user_agent_rules = None;
            spec.temporary_adapted_user_agent = state.current.temporary_adapted_user_agent;
        }
        if let Some(session) = &mut spec.session_cookies {
            session.advance();
        }
        ledger.declined_resources.clear();
        ledger.declined_generation = None;
        self.replace_current(
            &mut state,
            spec,
            Some(url.as_deref().unwrap_or(refresher.origin_url())),
        );
        state.url = url.filter(|url| url != refresher.origin_url());
        Ok(Some(state.current.clone()))
    }
}

/// 把请求头自适应结果写回任务的持久化请求头，使后续分段 worker 与续传（尤其免探测的 hint 续传）沿用。
///
/// 自适应只改 UA 与 Referer，因此只同步这两项，跳过插件锁定的字段和站点规则触发的临时 UA。
/// 其余请求头可能是插件按次运行叠加的改写，绝不写回持久化的基础上下文。
pub(crate) async fn persist_adapted_spec(db: &Db, task_id: &str, adapted: &RequestSpec) {
    let Ok(Some((cookies, current_referrer, headers_json))) =
        db.load_task_request_context(task_id).await
    else {
        return;
    };

    let mut headers = if headers_json.is_empty() {
        std::collections::HashMap::new()
    } else {
        match serde_json::from_str::<std::collections::HashMap<String, String>>(&headers_json) {
            Ok(h) => h,
            Err(e) => {
                // 已落库的请求头损坏：放弃自适应落库，绝不以残缺 map 覆写原值。
                log_warn!(
                    "[resolve] task {} persisted request headers are corrupt, skip persisting adapted context: {e:#}",
                    task_id
                );
                return;
            }
        }
    };

    let before_headers = headers.clone();
    let before_referrer = current_referrer.clone();

    // 捕获 UA 仍经 client 发出时它就是探测成功所用的身份，库里的值要留给恢复使用。
    if !adapted.pins.user_agent
        && !adapted.temporary_adapted_user_agent
        && !sends_captured_ua_from_client(adapted)
    {
        headers.retain(|k, _| !k.eq_ignore_ascii_case("user-agent"));
        if let Some(ua) = crate::http_request::selected_user_agent(&adapted.extra_headers)
            // Exposing the configured fallback removes the capture, as on main.
            // Do not turn a queue/global preference into a persisted task override.
            && !(adapted.initial_captured_user_agent
                && adapted.initial_capture_fallback_ua.as_deref() == Some(ua))
        {
            headers.insert("User-Agent".to_string(), ua.to_owned());
        }
    }

    let next_referrer = if !adapted.pins.referrer && !adapted.referrer.is_empty() {
        &adapted.referrer
    } else {
        &current_referrer
    };

    if headers == before_headers && *next_referrer == before_referrer {
        return;
    }

    let json = match serde_json::to_string(&headers) {
        Ok(j) => j,
        Err(e) => {
            log_warn!(
                "[resolve] task {} failed to serialize adapted request headers: {e:#}",
                task_id
            );
            return;
        }
    };

    if let Err(e) = db
        .set_task_request_context(task_id, &cookies, next_referrer, &json)
        .await
    {
        log_warn!(
            "[resolve] task {} failed to persist adapted request context: {}",
            task_id,
            e
        );
    }
}

// 前缀随原响应一起转交，重试换来的响应不会误用第一次读取的字节。
#[derive(Clone)]
pub(crate) struct InspectedPrefix(pub(crate) bytes::Bytes);

pub(crate) fn response_stream(
    mut resp: reqwest::Response,
) -> impl futures_util::Stream<Item = Result<bytes::Bytes, reqwest::Error>> + Unpin + Send {
    let prefix = resp.extensions_mut().remove::<InspectedPrefix>();
    futures_util::stream::iter(prefix.map(|p| Ok(p.0))).chain(resp.bytes_stream())
}

/// 文件名是否以 HTML 类扩展名结尾。
pub(crate) fn filename_looks_like_html(name: &str) -> bool {
    name.rsplit_once('.').is_some_and(|(_, ext)| {
        ["html", "htm", "xhtml"]
            .into_iter()
            .any(|candidate| ext.eq_ignore_ascii_case(candidate))
    })
}

pub(crate) const HTML_RESPONSE_CHANGED_MESSAGE: &str =
    "the server did not return a complete HTML page; nothing was saved";

pub(crate) fn is_html_attachment(
    headers: &reqwest::header::HeaderMap,
    name: &str,
    source: crate::naming::NameSource,
) -> bool {
    source == crate::naming::NameSource::Disposition
        && filename_looks_like_html(name)
        && headers
            .get(reqwest::header::CONTENT_DISPOSITION)
            .and_then(|value| value.as_bytes().split(|&byte| byte == b';').next())
            .is_some_and(|kind| kind.trim_ascii().eq_ignore_ascii_case(b"attachment"))
}

pub(crate) fn html_mime(content_type: &str) -> Option<&'static str> {
    let mime = content_type.split(';').next()?.trim();
    ["text/html", "application/xhtml+xml"]
        .into_iter()
        .find(|candidate| mime.eq_ignore_ascii_case(candidate))
}

pub(crate) enum HtmlEvidence {
    Mime(&'static str),
    DispositionName,
}

impl HtmlEvidence {
    pub(crate) fn content_type(&self) -> &'static str {
        match self {
            Self::Mime(mime) => mime,
            Self::DispositionName => "non-HTML or missing",
        }
    }

    pub(crate) fn detail(&self) -> &'static str {
        match self {
            Self::Mime(_) => "",
            Self::DispositionName => " (HTML response filename)",
        }
    }
}

pub(crate) fn html_disposition_evidence(
    name: &str,
    source: crate::naming::NameSource,
) -> Option<HtmlEvidence> {
    (source == crate::naming::NameSource::Disposition && filename_looks_like_html(name))
        .then_some(HtmlEvidence::DispositionName)
}

pub(crate) fn response_content_type(resp: &reqwest::Response) -> &str {
    resp.headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
}

impl DownloadSpec {
    pub(crate) fn check_html_response(
        &self,
        resp: &reqwest::Response,
        url: &str,
        method: &reqwest::Method,
    ) -> Result<(), DownloadError> {
        if self.html_only {
            let status = resp.status();
            if !status.is_success() || matches!(status.as_u16(), 204..=206) {
                return Err(DownloadError::Other(HTML_RESPONSE_CHANGED_MESSAGE.into()));
            }
            return Ok(());
        }
        if let Some(evidence) = self.unexpected_html_evidence(resp, url) {
            return Err(DownloadError::UnexpectedHtml(format!(
                "{UNEXPECTED_HTML_PREFIX}{}) for a non-HTML download{} — \
                 aborting to avoid corrupting saved file; {}",
                evidence.content_type(),
                evidence.detail(),
                html_response_hint(url, Some(resp.url()), method)
            )));
        }
        Ok(())
    }

    fn unexpected_html_evidence(
        &self,
        resp: &reqwest::Response,
        url: &str,
    ) -> Option<HtmlEvidence> {
        if self.expects_html {
            return None;
        }
        let mime = html_mime(response_content_type(resp)).map(HtmlEvidence::Mime);
        if mime.is_some() && !self.accepts_html_attachment {
            return mime;
        }
        if !resp
            .headers()
            .contains_key(reqwest::header::CONTENT_DISPOSITION)
        {
            return mime;
        }
        let name = extract_filename(resp.headers(), url, resp.url().as_str());
        if self.accepts_html_attachment
            && is_html_attachment(resp.headers(), &name.name, name.source)
        {
            return None;
        }
        mime.or_else(|| html_disposition_evidence(&name.name, name.source))
    }
}

/// HTML 安全网文案的成因提示（接在「server returned HTML page …」之后）。
///
/// 响应终点与请求地址不同时点出终点（只含 scheme / host / path：query 常带令牌），
/// 这通常是登录页或错误页——例如 OneDrive `download.aspx` 缺 Cookie 时 302 到
/// `Authenticate.aspx`；否则按请求方法给通用提示。终点以含 `://` 的独立词元出现，
/// `is_retriable_error` 的关键词判定会跳过它，路径里的偶然字样不改变重试判定。
pub(crate) fn html_response_hint(
    requested_url: &str,
    final_url: Option<&reqwest::Url>,
    method: &reqwest::Method,
) -> String {
    let redirected = final_url.filter(|url| {
        !reqwest::Url::parse(requested_url).is_ok_and(|requested| requested == **url)
    });
    if let Some(url) = redirected {
        // origin（scheme / host / port，不含 userinfo）+ path：query 与内嵌账号密码都不进文案。
        let landing = format!("{}{}", url.origin().ascii_serialization(), url.path());
        return format!(
            "the request was redirected to {landing} (usually a sign-in or error page): \
             the browser cookies or link token were not captured or are no longer valid"
        );
    }
    if *method == reqwest::Method::GET || *method == reqwest::Method::HEAD {
        "the URL may be a redirect/transit page, an expired one-time link, or a form-POST \
         endpoint accessed via GET"
            .to_string()
    } else {
        format!(
            "the server answered the submitted {method} request with a page instead of the file \
             (the form token may no longer be accepted)"
        )
    }
}

/// 单个 chunk 的读取超时（stall detection）。如果超过此时间没有收到任何数据，
/// 视为连接停滞，返回错误触发 retry 或让用户感知到真实状态。
/// 刻意比 segment_coordinator 的 5s 更宽（10s）：单流路径没有并行段兜底，
/// 这条连接是唯一数据流，掐早了只有整任务重试一条路；多段路径重连廉价且
/// 尾段抢救依赖快速回收，故用更激进的 5s。
pub(crate) const CHUNK_STALL_TIMEOUT: Duration = Duration::from_secs(10);

/// 等待响应头的上限。只覆盖「发出请求 → 收到响应头」阶段，不限制响应体速度，
/// 所以慢速但健康的连接不受影响；不设在共享 client 上，避免误伤大文件 body。
pub(crate) const RESPONSE_HEADER_TIMEOUT: Duration = Duration::from_secs(60);

/// 单流请求及身份重发：中性 UA 与插件凭据刷新各最多一次。保留的单 GET 探测
/// 响应已经成功，可直接复用，不发出第二个请求。返回响应、取得它的身份与经过的各跳，
/// 跳转链未知时为空。
pub(crate) async fn send_single_request(
    spec: &DownloadSpec,
    url: &str,
    held: Option<reqwest::Response>,
    build: &impl for<'s> Fn(&str, &'s RequestSpec) -> crate::http_request::HttpRequest<'s>,
    db: &Db,
    task_id: &str,
    cancel_token: &CancellationToken,
) -> Result<
    (
        reqwest::Response,
        std::sync::Arc<RequestSpec>,
        Vec<RequestHop>,
    ),
    DownloadError,
> {
    let mut held = held;
    let mut retried_ua = false;
    let mut refreshed = false;
    loop {
        let (target, used) = spec.request_for(url);
        let mut trace = RequestTrace::default();
        let resp = match held.take() {
            Some(held) => {
                // 探测没有留下跳转链；没有跳转时它就是全部。
                if reqwest::Url::parse(url).is_ok_and(|start| start == *held.url()) {
                    trace.hops.push((held.url().clone(), held.remote_addr()));
                }
                held
            }
            None => {
                let request = build(&target, &used).send_tracked(&mut trace);
                send_cancellable(request, cancel_token).await?
            }
        };
        if resp.status().is_success() {
            spec.confirm(&used);
            spec.persist_confirmed_ua(&used, db, task_id).await;
            return Ok((resp, used, trace.hops));
        }
        if !retried_ua
            && spec
                .escape_bot_challenge(&used, &resp, &trace, db, task_id)
                .await
                .is_some()
        {
            retried_ua = true;
            continue;
        }
        if refreshed {
            return Ok((resp, used, trace.hops));
        }
        match spec.refresh_rejected(&used, resp).await? {
            Rejection::Resend => refreshed = true,
            Rejection::Unhandled(resp) => return Ok((resp, used, trace.hops)),
            Rejection::Refused(error) => return Err(error.into()),
        }
    }
}

/// 「按目标地址与请求身份构造请求」闭包的签名提示：返回值只借用参数 `&RequestSpec`。
pub(crate) fn identity_request<F>(build: F) -> F
where
    F: for<'s> Fn(&str, &'s RequestSpec) -> crate::http_request::HttpRequest<'s>,
{
    build
}

/// 发送请求并与取消令牌、响应头超时竞速。服务器接受连接却迟迟不回头时，
/// 暂停/删除必须立即生效，超时则按停滞错误交给自动重试。
pub(crate) async fn send_cancellable(
    request: impl std::future::Future<Output = Result<reqwest::Response, DownloadError>>,
    cancel_token: &CancellationToken,
) -> Result<reqwest::Response, DownloadError> {
    tokio::select! {
        _ = cancel_token.cancelled() => Err(DownloadError::Cancelled),
        sent = tokio::time::timeout(RESPONSE_HEADER_TIMEOUT, request) => match sent {
            Ok(resp) => Ok(resp?),
            Err(_) => Err(DownloadError::Other(format!(
                "download stalled: no response headers received within {}s",
                RESPONSE_HEADER_TIMEOUT.as_secs()
            ))),
        },
    }
}

pub(crate) async fn next_verified_range_chunk<E>(
    stream: &mut (impl futures_util::Stream<Item = Result<bytes::Bytes, E>> + Unpin),
    cancel: &CancellationToken,
    timeout: Duration,
) -> Result<Option<bytes::Bytes>, DownloadError>
where
    DownloadError: From<E>,
{
    tokio::select! {
        _ = cancel.cancelled() => Err(DownloadError::Cancelled),
        next = tokio::time::timeout(timeout, stream.next()) => match next {
            Ok(chunk) => chunk.transpose().map_err(Into::into),
            Err(_) => Err(DownloadError::Other("download stalled waiting for verified Range body".into())),
        },
    }
}

/// Check body framing before committing the last chunk. Otherwise a body
/// with a trailing chunk could leave a falsely complete durable checkpoint.
pub(crate) async fn check_verified_range_chunk<E>(
    remaining: &mut i64,
    len: usize,
    stream: &mut (impl futures_util::Stream<Item = Result<bytes::Bytes, E>> + Unpin),
    cancel: &CancellationToken,
    timeout: Duration,
) -> Result<(), DownloadError>
where
    DownloadError: From<E>,
{
    *remaining -= len as i64;
    if *remaining < 0 {
        return Err(DownloadError::UnverifiedSource);
    }
    if *remaining == 0 {
        while let Some(chunk) = next_verified_range_chunk(stream, cancel, timeout).await? {
            if !chunk.is_empty() {
                return Err(DownloadError::UnverifiedSource);
            }
        }
    }
    Ok(())
}

/// Timeout for the probe requests (HEAD / GET Range:0-0).
/// 15 seconds is sufficient for most servers; the retry mechanism handles
/// transient failures without making users wait excessively.
pub(crate) const PROBE_TIMEOUT: Duration = Duration::from_secs(15);

/// 范围探测已给出决定性答复（206 + `Content-Range`）后，并发的 HEAD 最多再等
/// 这么久。206 自带大小、validator、`Content-Type` 与通常的 `Content-Disposition`，
/// HEAD 只是锦上添花；部分服务器 / 代理链路对 HEAD 不回包（实测 Hetzner 经
/// TUN 代理 HEAD 挂满 15s 超时，而 `Range: bytes=0-0` 1s 返回），不设上限会把
/// 整个探测拖到 [`PROBE_TIMEOUT`]。
pub(crate) const PROBE_HEAD_GRACE: Duration = Duration::from_secs(1);

/// 并发等待 HEAD 与 Range GET 两路探测。GET 先给出决定性答复（`get_conclusive`
/// 为真）时，HEAD 只再等 `head_grace`，超时即放弃（返回 `None`）；否则两路都
/// 等到各自完成（HEAD 是 GET 失败时的唯一元数据来源）。
pub(crate) async fn await_probe_pair<H, G>(
    head: H,
    get: G,
    get_conclusive: impl FnOnce(&G::Output) -> bool,
    head_grace: Duration,
) -> (Option<H::Output>, G::Output)
where
    H: Future,
    G: Future,
{
    let mut head = std::pin::pin!(head);
    let mut get = std::pin::pin!(get);
    let mut head_out = None;
    let get_out = loop {
        tokio::select! {
            h = &mut head, if head_out.is_none() => head_out = Some(h),
            g = &mut get => break g,
        }
    };
    if head_out.is_none() {
        head_out = if get_conclusive(&get_out) {
            tokio::time::timeout(head_grace, head).await.ok()
        } else {
            Some(head.await)
        };
    }
    (head_out, get_out)
}

/// Maximum retries for the probe phase (HEAD + GET).
///
/// A bot challenge (`cf-mitigated: challenge`, any status — Cloudflare rejects a
/// browser UA paired with the rustls TLS fingerprint) on any attempt switches the
/// next attempt to the neutral `DEFAULT_UA`, sent explicitly so it also overrides
/// a browser-like task/queue/global UA.  Otherwise, 3 attempts total:
///   1. Original headers (incl. browser UA from extension, or task/queue/global UA)
///   2. First adaptive retry:
///      - If server rejected (403/429) and a task UA was specified/restored: first
///        try that UA with an inferred origin Referer if missing. A newly captured
///        UA can be stripped immediately. Transport errors alone keep task UA.
///      - If server rejected (403/429) and request lacked browser UA: inject standard browser UA
///        and inferred origin Referer (handles NVIDIA / Akamai / CDNs that block non-browser UAs
///        or enforce same-origin anti-hotlinking).
///   3. Second adaptive retry:
///      - Original UA + Referer was rejected → stripped UA with inferred origin Referer
///        (Cloudflare with hotlink check; only when the request had no Referer)
///      - Default UA was rejected → default UA with inferred origin Referer
///        (rustls fingerprint vs Chrome UA conflict, but Referer is required)
pub(crate) const PROBE_MAX_RETRIES: u32 = 3;

/// Base delay for probe retries (used with exponential backoff on network errors).
pub(crate) const PROBE_RETRY_BASE_DELAY: Duration = Duration::from_secs(1);

/// 从 HTTP/HTTPS 目标 URL 推导出默认源站 Referer（例如 `https://cn.download.nvidia.com/...`
/// 推导为 `https://cn.download.nvidia.com/`）。供防盗链检查要求同源/合法来源页的 CDN 回落使用。
pub fn infer_origin_referrer(url: &str) -> Option<String> {
    if let Ok(parsed) = url::Url::parse(url)
        && matches!(parsed.scheme(), "http" | "https")
        && let Some(host) = parsed.host_str()
    {
        let port_part = if let Some(p) = parsed.port() {
            format!(":{}", p)
        } else {
            String::new()
        };
        return Some(format!("{}://{}{}/", parsed.scheme(), host, port_part));
    }
    None
}

/// 探测状态描述里的反机器人质询标记，形如 `404 bot-challenge`；既进用户可见的
/// 错误文案，也是 [`probe_rejection`] 的识别依据。
pub(crate) const BOT_CHALLENGE_TAG: &str = "bot-challenge";

/// 探测状态描述里的「端点只接受 POST」标记，形如 `405 post-only`（405 且 `Allow`
/// 列出 POST、不含 GET / HEAD）；[`probe_post_only`] 据此识别。
pub(crate) const POST_ONLY_TAG: &str = "post-only";

/// 探测发现端点只接受 POST（如 OneDrive `*.svc.ms/transform/zip` 打包下载）时的
/// 任务错误文案。客户端按全文匹配本地化（GPUI / Web / Android / iOS 镜像同一字符串），
/// 改动须同步各端。
pub const POST_ONLY_ENDPOINT_MESSAGE: &str =
    "This link only accepts POST requests (HTTP 405); start the download from the browser";

/// 探测失败中「服务端主动拒绝」的类别，决定下一轮请求头如何自适应。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ProbeRejection {
    /// 403 / 429：反爬 / 防盗链 / 限流，可能缺浏览器 UA 或 Referer。
    Forbidden,
    /// 反机器人质询（Cloudflare `cf-mitigated: challenge`）：浏览器 UA 与 rustls
    /// TLS 指纹不符，只有换成非浏览器 UA 才会放行。
    BotChallenge,
}

#[derive(Default)]
pub(crate) struct ProbeRejections {
    // At least one hop in a rejected chain used the UA from a site rule.
    site_ua: bool,
    // At least one rejecting hop did not use the built-in browser UA from a site rule.
    other_ua: bool,
    redirected: bool,
    origin_ua: bool,
    unscoped_ua: bool,
    missing_referrer_at: Option<reqwest::Url>,
}

impl ProbeRejections {
    pub(crate) fn scoped_retry(&self, spec: &RequestSpec, source: &str) -> Option<RequestSpec> {
        let target = self.missing_referrer_at.as_ref()?;
        let next = spec_with_inferred_referrer(spec, source);
        (next.referrer != spec.referrer
            && crate::credential_scope::referer_applies(&next.referrer, target))
        .then_some(next)
    }
}

/// 非 2xx 探测响应的状态描述：状态码，命中反机器人质询时追加 [`BOT_CHALLENGE_TAG`]，
/// 405 且只允许 POST 时追加 [`POST_ONLY_TAG`]。
pub(crate) fn probe_status_desc(
    resp: &reqwest::Response,
    trace: &RequestTrace,
    rejected: &mut ProbeRejections,
) -> String {
    let status = resp.status().as_u16();
    let challenge = is_bot_challenge(resp.headers());
    if challenge || matches!(status, 403 | 429) {
        rejected.site_ua |= trace.site_ua;
        rejected.other_ua |= !trace.last_site_browser_ua;
        rejected.origin_ua |= trace.last_origin_user_agent;
        rejected.unscoped_ua |= !trace.last_origin_user_agent;
        // HEAD 和 GET 可能跳到不同地址。HTTPS 可接收两种来源，优先保留它。
        if trace.last_origin_user_agent
            && !trace.last_has_referrer
            && rejected
                .missing_referrer_at
                .as_ref()
                .is_none_or(|url| url.scheme() == "http" && resp.url().scheme() == "https")
        {
            rejected.missing_referrer_at = Some(resp.url().clone());
        }
    }
    let tag = if challenge {
        BOT_CHALLENGE_TAG
    } else if resp.status() == reqwest::StatusCode::METHOD_NOT_ALLOWED
        && allows_only_post(resp.headers())
    {
        POST_ONLY_TAG
    } else {
        ""
    };
    let mut desc = status.to_string();
    if !tag.is_empty() {
        desc.push(' ');
        desc.push_str(tag);
    }
    desc
}

/// `Allow` 头列出 POST 且不含 GET / HEAD（OneDrive 打包端点回 `Allow: OPTIONS, POST`）。
pub(crate) fn allows_only_post(headers: &reqwest::header::HeaderMap) -> bool {
    let Some(allow) = headers
        .get(reqwest::header::ALLOW)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    let mut post = false;
    for method in allow.split(',').map(str::trim) {
        if method.eq_ignore_ascii_case("GET") || method.eq_ignore_ascii_case("HEAD") {
            return false;
        }
        post |= method.eq_ignore_ascii_case("POST");
    }
    post
}

/// 探测失败里是否有一路明确回了「只接受 POST」（[`POST_ONLY_TAG`]）。换请求头 / 重试
/// 都改变不了方法限制，命中即停止探测并给出 [`POST_ONLY_ENDPOINT_MESSAGE`]。
pub(crate) fn probe_post_only(e: &DownloadError) -> bool {
    let DownloadError::Other(msg) = e else {
        return false;
    };
    let Some(rest) = msg.strip_prefix("probes failed: ") else {
        return false;
    };
    rest.split(", ").any(|part| {
        part.split_once('=')
            .and_then(|(_, desc)| desc.trim().strip_suffix(POST_ONLY_TAG))
            .is_some_and(|status| status.trim() == "405")
    })
}

/// 判断探测失败是否为服务端明确拒绝及其类别；质询优先于 403 / 429。
/// 严格解析 probe failure 状态位或 HTTP 状态码，避免误判带 403/429 端口或 URL 的网络错误。
pub(crate) fn probe_rejection(e: &DownloadError) -> Option<ProbeRejection> {
    if is_server_rejection(e) {
        return Some(ProbeRejection::Forbidden);
    }
    let DownloadError::Other(msg) = e else {
        return None;
    };
    let rest = msg.strip_prefix("probes failed: ")?;
    let mut rejection = None;
    for part in rest.split(", ") {
        let Some((_probe_type, status_desc)) = part.split_once('=') else {
            continue;
        };
        let trimmed = status_desc.trim();
        if trimmed
            .strip_suffix(BOT_CHALLENGE_TAG)
            .is_some_and(|status| status.trim().parse::<u16>().is_ok())
        {
            return Some(ProbeRejection::BotChallenge);
        }
        if matches!(trimmed, "403" | "429") {
            rejection = Some(ProbeRejection::Forbidden);
        }
    }
    rejection
}

/// 为请求附加默认浏览器 UA（用于服务器拒绝非浏览器 UA / FluxDown 默认 UA 的场景）。
pub(crate) fn spec_with_browser_ua(spec: &RequestSpec) -> RequestSpec {
    let mut s = spec.clone();
    if !s.pins.user_agent {
        s.extra_headers
            .insert("User-Agent".to_string(), DEFAULT_BROWSER_UA.to_string());
    }
    s
}

/// 为请求附加推导来源页 Referer（用于 CDN 防盗链拒绝无 Referer 的场景）。
pub(crate) fn spec_with_inferred_referrer(spec: &RequestSpec, url: &str) -> RequestSpec {
    let mut s = spec.clone();
    fill_inferred_referrer(&mut s, url);
    s
}

/// 同时附加浏览器 UA 与推导 Referer（两者各自尊重锁定）。
pub(crate) fn spec_with_browser_ua_and_referrer(spec: &RequestSpec, url: &str) -> RequestSpec {
    let mut s = spec_with_browser_ua(spec);
    fill_inferred_referrer(&mut s, url);
    s
}

pub(crate) fn fill_inferred_referrer(s: &mut RequestSpec, url: &str) {
    if !s.pins.referrer
        && s.referrer.is_empty()
        && !s.site_request_headers.as_ref().is_some_and(|rules| {
            reqwest::Url::parse(url)
                .ok()
                .and_then(|url| rules.headers_for(&url))
                .is_some_and(|headers| headers.contains_key(reqwest::header::REFERER))
        })
        && let Some(ref_url) = infer_origin_referrer(url)
    {
        s.referrer = ref_url;
    }
}

/// 探测重试 / 请求头自适应阶梯；`kind` 决定单轮探测怎么发。非 GET 请求一律按
/// [`ProbeKind::Held`] 发：HEAD 不能携带请求体、POST + Range 未定义，而丢弃探测响应再
/// 提交一次会让服务端把同一表单处理两遍（OneDrive 打包下载会重新打包整个 zip）。
///
/// `path_signal`：每轮探测失败都上报其类别（断在传输层 / 拿到服务器应答）——
/// Auto 探测竞速（[`crate::auto_probe`]）据此不等本路径的退避重试跑完就放出
/// 备选路径，或在链路已证明可达时撤销错峰计时。
pub(crate) async fn adapt_probe_request(
    client: &Client,
    url: &str,
    spec: &RequestSpec,
    kind: ProbeKind,
    path_signal: Option<&crate::job::PathSignal>,
) -> Result<(FileInfo, Option<RequestSpec>, Option<reqwest::Response>), DownloadError> {
    let kind = if spec.is_get_like() {
        kind
    } else {
        ProbeKind::Held
    };
    // resolver 整表替换后，捕获 UA 仍可能通过任务 client 发出。
    let has_task_ua = spec.explicit_user_agent
        || crate::http_request::selected_user_agent(&spec.extra_headers).is_some();

    let preserve_task_ua = spec.explicit_user_agent && !spec.initial_captured_user_agent;

    let mut last_err = None;
    let mut current_adapted: Option<RequestSpec> = None;
    let mut temporary_ua = spec.temporary_adapted_user_agent;

    let max_attempts = if spec.is_get_like() {
        PROBE_MAX_RETRIES
    } else {
        1
    };
    for attempt in 0..max_attempts {
        let attempt_spec = if attempt == 0 {
            spec
        } else if let Some(ref adapted) = current_adapted {
            adapted
        } else {
            spec
        };

        let final_attempt = attempt + 1 == max_attempts;
        let mut rejected = ProbeRejections::default();
        let attempted = match kind {
            ProbeKind::HeadAndRange => {
                resolve_file_info_once(client, url, attempt_spec, final_attempt, &mut rejected)
                    .await
                    .map(|info| (info, None))
            }
            ProbeKind::Held => {
                resolve_file_info_held_once(client, url, attempt_spec, &mut rejected)
                    .await
                    .map(|(info, resp)| (info, Some(resp)))
            }
        };
        match attempted {
            Ok((info, held)) => return Ok((info, current_adapted, held)),
            Err(e) => {
                log_info!(
                    "[resolve] probe attempt {}/{} failed: {}",
                    attempt + 1,
                    max_attempts,
                    e
                );
                if let Some(signal) = path_signal {
                    signal.observe(&e);
                }
                if probe_post_only(&e) {
                    log_info!("[resolve] endpoint only accepts POST; stopping probes");
                    return Err(DownloadError::Other(POST_ONLY_ENDPOINT_MESSAGE.to_string()));
                }
                let rejection = probe_rejection(&e);
                temporary_ua |= rejected.site_ua;
                // 各拒绝跳都由 originHeaders 固定 UA 时，改通用 UA 不会改变请求。
                // 只在确实缺少且可补上 Referer 时再请求一次。
                if rejected.origin_ua && !rejected.unscoped_ua && attempt + 1 < max_attempts {
                    if rejection != Some(ProbeRejection::Forbidden) {
                        return Err(e);
                    }
                    let Some(mut next) = rejected.scoped_retry(attempt_spec, url) else {
                        return Err(e);
                    };
                    next.temporary_adapted_user_agent |= temporary_ua;
                    current_adapted = Some(next);
                    last_err = Some(e);
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    continue;
                }
                last_err = Some(e);
                // 仅在可能触发去重时才快照刚发出的请求身份（锁定了 UA / Referer）。
                let sent_identity = (spec.pins.user_agent || spec.pins.referrer).then(|| {
                    (
                        attempt_spec.extra_headers.clone(),
                        attempt_spec.referrer.clone(),
                        attempt_spec.cookies.clone(),
                        attempt_spec.explicit_user_agent,
                    )
                });

                if attempt + 1 < max_attempts {
                    if rejection == Some(ProbeRejection::BotChallenge) {
                        // 反机器人质询（Cloudflare）：浏览器 UA × rustls 指纹冲突，无论 UA
                        // 来自扩展请求头还是任务 / 队列 / 全局设置，都换成中性 UA。
                        log_info!("[resolve] bot challenge: switching to neutral downloader UA");
                        let base = current_adapted.as_ref().unwrap_or(spec);
                        current_adapted = Some(spec_with_neutral_ua(base));
                    } else if rejection.is_some() {
                        // 403 / 429 等服务端拒绝：根据当前请求头生成自适应候选。
                        if has_task_ua {
                            let inferred = spec_with_inferred_referrer(attempt_spec, url);
                            let original_ua_still_sent = crate::http_request::selected_user_agent(
                                &attempt_spec.extra_headers,
                            )
                                == crate::http_request::selected_user_agent(&spec.extra_headers);
                            // 插件整表替换掉 UA 后，捕获值只经 client 发出，补 Referer 前
                            // 还没有以完整的浏览器身份试过。
                            let captured_ua_from_client = spec.initial_captured_user_agent
                                && crate::http_request::selected_user_agent(
                                    &attempt_spec.extra_headers,
                                )
                                .is_none();
                            if (preserve_task_ua || captured_ua_from_client)
                                && original_ua_still_sent
                                && inferred.referrer != attempt_spec.referrer
                            {
                                // A transport failure does not consume the original
                                // UA + inferred Referer candidate. Try it on the
                                // first rejection, regardless of the attempt number.
                                log_info!(
                                    "[resolve] server rejection (403/429): keeping explicit UA with inferred origin Referer"
                                );
                                current_adapted = Some(inferred);
                            } else {
                                // A rejected original identity may fall back, but
                                // never replace a task UA for transport errors alone.
                                let mut fallback = probe_ua_fallback(attempt_spec, url);
                                if attempt > 0 || preserve_task_ua {
                                    fill_inferred_referrer(&mut fallback, url);
                                }
                                current_adapted = Some(fallback);
                            }
                        } else {
                            // 场景 B（NVIDIA / Akamai 反盗链/爬虫）：默认 UA（FluxDown/*）或缺 Referer 被拒
                            // 逐跳 UA 可能不同，只有未重定向的探测才能按被拒的 UA 去重。
                            let browser_retry_is_duplicate = spec.pins.referrer
                                && rejected.site_ua
                                && !rejected.other_ua
                                && !rejected.redirected;
                            if attempt == 0 && !browser_retry_is_duplicate {
                                log_info!(
                                    "[resolve] server rejection (403/429): adapting with browser UA and inferred origin Referer"
                                );
                                current_adapted =
                                    Some(spec_with_browser_ua_and_referrer(spec, url));
                            } else if attempt <= 1 {
                                // 若组合仍被拒绝，回退为默认 UA + 推导 Referer（针对需要 Referer 但拦截 Chrome+rustls 指纹的 Cloudflare 等站点）
                                log_info!(
                                    "[resolve] server rejection: trying default UA with inferred origin Referer"
                                );
                                let mut fallback = spec_with_inferred_referrer(spec, url);
                                if temporary_ua {
                                    fallback.site_user_agent_rules = None;
                                }
                                current_adapted = Some(fallback);
                            }
                        }
                    } else if has_task_ua && !preserve_task_ua && attempt + 2 == max_attempts {
                        // 首次捕获的浏览器 UA 可以在最后一轮传输错误兜底时降级。
                        let base = current_adapted.as_ref().unwrap_or(spec);
                        current_adapted = Some(probe_ua_fallback(base, url));
                    }
                    if let Some(adapted) = &mut current_adapted {
                        adapted.temporary_adapted_user_agent |= temporary_ua;
                    }

                    // 锁定（插件指定 UA / Referer）后自适应阶梯可能原样重发：下一轮请求身份
                    // 与刚发出的相同则立即停止，不白耗一次性令牌。
                    if let Some((sent_headers, sent_referrer, sent_cookies, sent_explicit_ua)) =
                        sent_identity
                    {
                        let next = current_adapted.as_ref().unwrap_or(spec);
                        if rejection.is_some()
                            && next.extra_headers == sent_headers
                            && next.referrer == sent_referrer
                            && next.cookies == sent_cookies
                            // 从 client 里的捕获 UA 换到站点 UA 时，请求头表可以不变。
                            && next.explicit_user_agent == sent_explicit_ua
                            // Clearing a site-rule UA changes the wire identity even if
                            // the explicit headers and the pinned Referer are unchanged.
                            && !(rejected.site_ua && next.site_user_agent_rules.is_none())
                        {
                            log_info!(
                                "[resolve] pinned request identity rejected; not resending an identical probe"
                            );
                            return Err(last_err.unwrap_or_else(|| {
                                DownloadError::Other("probe failed after retries".to_string())
                            }));
                        }
                    }

                    // 服务端拒绝无需长时退避，短等待 200ms 即可切换新请求头重试；
                    // 网络抖动保持指数退避。
                    let delay = if rejection.is_some() {
                        Duration::from_millis(200)
                    } else {
                        PROBE_RETRY_BASE_DELAY * 2u32.saturating_pow(attempt)
                    };
                    tokio::time::sleep(delay).await;
                }
            }
        }
    }
    Err(last_err.unwrap_or_else(|| DownloadError::Other("probe failed after retries".to_string())))
}

/// 探测请求的传输层失败描述：保留完整根因链（reqwest 的 Display 只有
/// 「error sending request for url (…)」）。分类另由
/// [`crate::net_failure::classify`] 给出，以标签形式追加在最终错误文案上。
pub(crate) fn network_desc(e: &reqwest::Error) -> String {
    format!("network-error: {e}{}", format_error_chain(e.source()))
}

/// [`crate::http_request::HttpRequest::send`] 错误的描述：传输错误同 [`network_desc`]，
/// 重定向错误（跳数超限 / 非 http(s) 目标）原样。
pub(crate) fn send_error_desc(e: &DownloadError) -> String {
    match e {
        DownloadError::Request(e) => network_desc(e),
        other => other.to_string(),
    }
}

/// `final_attempt`：本轮是否为重试循环的最后一轮——只在最后一轮才把「两路探测都
/// 断在传输层」交给无 Range 的 plain GET 兜底（见下方 `(None, None)` 分支）。
/// 只处理 GET 类请求：非 GET 由 [`adapt_probe_request`] 改走 [`ProbeKind::Held`]。
pub(crate) async fn resolve_file_info_once(
    client: &Client,
    url: &str,
    spec: &RequestSpec,
    final_attempt: bool,
    rejected: &mut ProbeRejections,
) -> Result<FileInfo, DownloadError> {
    let cookies = spec.cookies.as_str();
    // --- Concurrent HEAD + GET probe ----------------------------------------
    // Fire both HEAD and GET Range:0-0 in parallel.  HEAD is faster when it
    // works, but many servers/CDNs omit Content-Disposition on HEAD.  By
    // running both concurrently we avoid the serial HEAD→GET penalty.
    //
    // IMPORTANT for Content-Encoding handling:
    // Many CDNs (Cloudflare, Akamai) add Content-Encoding: gzip to HEAD and
    // full-GET responses but **omit** it from 206 Partial Content responses.
    // This is correct per HTTP semantics: Range requests operate on the
    // *original* (identity) representation, not the compressed one.
    //
    // We therefore check Content-Encoding on the GET Range:0-0 response
    // **separately** from the merged headers.  If GET returned 206 without
    // Content-Encoding, Range requests are safe for multi-segment downloads
    // even when HEAD advertised compression.

    let mut head_trace = RequestTrace::default();
    let mut get_trace = RequestTrace::default();
    let head_fut = build_request(client, url, reqwest::Method::HEAD, spec)
        .timeout(PROBE_TIMEOUT)
        .send_tracked(&mut head_trace);

    let get_fut = build_request(client, url, reqwest::Method::GET, spec)
        .header("Range", "bytes=0-0")
        .timeout(PROBE_TIMEOUT)
        .send_tracked(&mut get_trace);

    let (head_result, get_result) = await_probe_pair(
        head_fut,
        get_fut,
        |get| {
            get.as_ref().is_ok_and(|r| {
                r.status() == reqwest::StatusCode::PARTIAL_CONTENT
                    && r.headers().contains_key(reqwest::header::CONTENT_RANGE)
            })
        },
        PROBE_HEAD_GRACE,
    )
    .await;
    rejected.redirected |= head_trace.redirected || get_trace.redirected;
    // 两路都没拿到任何 HTTP 响应（TLS 握手 EOF、连接重置、超时……）：这是链路
    // 抖动，不是服务器拒绝 HEAD / Range 的证据。
    let transport_only_failure = matches!(head_result, Some(Err(_))) && get_result.is_err();
    // GET 优先：Range 0-0 与数据连接同形。仅 HEAD 方法不受支持时，
    // 其响应不能证明 GET 可达；还要用普通 GET 区分网络故障与 Range 限制。
    let transport_class = match (&head_result, &get_result) {
        (Some(Err(head)), Err(get)) => crate::net_failure::classify_download_error(get)
            .or_else(|| crate::net_failure::classify_download_error(head)),
        (Some(Ok(head)), Err(get))
            if matches!(
                head.status(),
                reqwest::StatusCode::METHOD_NOT_ALLOWED | reqwest::StatusCode::NOT_IMPLEMENTED
            ) && !allows_only_post(head.headers())
                && !is_bot_challenge(head.headers()) =>
        {
            crate::net_failure::classify_download_error(get)
        }
        _ => None,
    };

    // Extract HEAD response (if successful)
    let mut head_status_desc = String::new();
    let head_data = match head_result {
        None => {
            log_info!(
                "[resolve] HEAD still pending {}ms after a conclusive ranged GET; \
                 proceeding with the GET metadata",
                PROBE_HEAD_GRACE.as_millis()
            );
            None
        }
        Some(Ok(r)) if r.status().is_success() => {
            let u = r.url().clone();
            let h = r.headers().clone();
            Some((h, u))
        }
        Some(Ok(r)) => {
            head_status_desc = probe_status_desc(&r, &head_trace, rejected);
            log_info!(
                "[resolve] HEAD failed: status={}, url={}, cookies_len={}",
                r.status(),
                crate::logger::sanitize_log_str(r.url().as_str()),
                cookies.len()
            );
            None
        }
        Some(Err(e)) => {
            head_status_desc = send_error_desc(&e);
            log_info!(
                "[resolve] HEAD network error: {}{}, cookies_len={}",
                e,
                format_error_chain(e.source()),
                cookies.len()
            );
            None
        }
    };

    // Extract GET response (if successful)
    let mut get_status_desc = String::new();
    let get_data = match get_result {
        Ok(r) if r.status().is_success() => {
            let u = r.url().clone();
            let h = r.headers().clone();
            let got_206 = r.status() == reqwest::StatusCode::PARTIAL_CONTENT;
            // Check Content-Encoding on the GET Range:0-0 response BEFORE
            // merging with HEAD.  This tells us whether Range responses
            // carry compression — the key signal for multi-segment safety.
            let get_range_compressed = got_206 && detect_content_encoding(&h).is_some();
            drop(r); // release connection immediately
            Some((h, u, got_206, get_range_compressed))
        }
        Ok(r) => {
            get_status_desc = probe_status_desc(&r, &get_trace, rejected);
            log_info!(
                "[resolve] GET failed: status={}, url={}, cookies_len={}",
                r.status(),
                crate::logger::sanitize_log_str(r.url().as_str()),
                cookies.len()
            );
            None
        }
        Err(e) => {
            get_status_desc = send_error_desc(&e);
            log_info!(
                "[resolve] GET network error: {}{}, cookies_len={}",
                e,
                format_error_chain(e.source()),
                cookies.len()
            );
            None
        }
    };

    // Track whether the GET Range:0-0 response itself carried compression.
    // false = either GET didn't succeed, returned 200 (not 206), or returned
    //         206 without Content-Encoding → Range requests are safe.
    // true  = GET returned 206 WITH Content-Encoding → rare but must disable
    //         multi-segment to avoid corrupt byte-range splicing.
    let range_response_compressed = get_data
        .as_ref()
        .is_some_and(|(_, _, _, compressed)| *compressed);

    // Merge results: HEAD as base, GET to fill in missing data.
    let (mut headers, mut final_url) = match (&head_data, &get_data) {
        (Some((hh, hu)), _) => (hh.clone(), hu.clone()),
        (None, Some((gh, gu, _, _))) => (gh.clone(), gu.clone()),
        (None, None) => {
            // 双探测仅因链路抖动失败：交回重试循环按退避重探。此时直接走 plain GET
            // 兜底，只要兜底请求恰好连上，整个任务就会被判成「不支持 Range」单连接
            // 下载（实测 python.org 经代理一次 TLS 握手 EOF 就让 89MB 单流跑完）。
            if transport_only_failure && !final_attempt {
                return Err(DownloadError::Other(crate::net_failure::append_tag(
                    format!("probes failed: HEAD={head_status_desc}, ranged GET={get_status_desc}"),
                    transport_class,
                )));
            }
            // 双探测（HEAD + Range GET）均失败。部分合法服务器（如飞牛 OS
            // multiple-download 端点）对下载 token 有并发/次数配额：HEAD 恒
            // 405，带 Range 的 GET 恒 400（配额已耗尽/不支持 Range），但一次
            // 【无 Range 的普通 GET】能正常 200。在判死这次探测前，再试一次
            // 普通 GET 作为最后的降级路径，避免把可下载的任务误判为失败。
            return resolve_file_info_plain_get_fallback(
                client,
                url,
                spec,
                &head_status_desc,
                &get_status_desc,
                transport_class,
                rejected,
            )
            .await;
        }
    };

    // If HEAD succeeded but lacks Content-Disposition, merge from GET.
    if head_data.is_some()
        && let Some((get_headers, get_url, got_206, _)) = &get_data
    {
        if !headers.contains_key(reqwest::header::CONTENT_DISPOSITION)
            && let Some(cd) = get_headers.get(reqwest::header::CONTENT_DISPOSITION)
        {
            headers.insert(reqwest::header::CONTENT_DISPOSITION, cd.clone());
        }
        if let Some(ct) = get_headers.get(reqwest::header::CONTENT_TYPE) {
            headers.insert(reqwest::header::CONTENT_TYPE, ct.clone());
        }
        // Prefer GET's final URL (may differ after redirect)
        final_url = get_url.clone();
        // If GET gave us 206, copy Content-Range for accurate file size
        if *got_206 && let Some(cr) = get_headers.get("content-range") {
            headers.insert(
                reqwest::header::HeaderName::from_static("content-range"),
                cr.clone(),
            );
        }
    }

    // --- Phase 3: Parse metadata from merged headers ------------------------
    // A 206 response from GET proves range support even without Accept-Ranges header.
    let got_206_from_get = get_data.as_ref().is_some_and(|(_, _, got, _)| *got);
    let mut supports_range = got_206_from_get
        || headers
            .get(reqwest::header::ACCEPT_RANGES)
            .and_then(|v| v.to_str().ok())
            .is_some_and(|v| v != "none");

    let mut range_206_missing_content_range = false;
    let total_bytes = if let Some(cr) = headers.get("content-range") {
        // e.g. "bytes 0-0/12345"
        cr.to_str()
            .ok()
            .and_then(|v| v.rsplit('/').next())
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0)
    } else if got_206_from_get {
        // F021: GET Range:0-0 返回 206 却缺失 Content-Range 头（违反 RFC 9110
        // 但现实存在的破损服务器/中间件）。此时 Content-Length=1 是【范围长度】
        // （0-0 这一个字节），不是文件总大小，绝不能拿来当 total_bytes，否则会
        // 被当成 1 字节文件处理并几乎必然触发后续 size mismatch。改为置 0
        // （未知大小），走下游 unknown-size 单流路径（读到 EOF、跳过 size 校验），
        // 语义正确且不会误判。
        log_info!(
            "[resolve] WARNING: GET returned 206 without Content-Range — Content-Length is \
             the range length (not file size); treating total_bytes as unknown (0)"
        );
        range_206_missing_content_range = true;
        0
    } else {
        headers
            .get(reqwest::header::CONTENT_LENGTH)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.parse::<i64>().ok())
            .unwrap_or(0)
    };
    // 缺 Content-Range 的 206 无法确认响应体起点：按范围返回的服务器与「发从 0
    // 全量流」的服务器在外观上无法区分，续传/分段都会错位。视为不支持 Range，
    // 从源头杜绝对该服务器发 Range。
    if range_206_missing_content_range {
        supports_range = false;
    }

    let content_type = headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    let resolved = extract_filename(&headers, url, final_url.as_str());
    let (file_name, name_source) = (resolved.name, resolved.source);
    log_info!(
        "[resolve] url={} → name={}, size={}, range={}, ct={}",
        crate::logger::sanitize_log_str(url),
        file_name,
        total_bytes,
        supports_range,
        content_type
    );

    let etag = headers
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    let last_modified = headers
        .get(reqwest::header::LAST_MODIFIED)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    // --- Content-Encoding handling -------------------------------------------
    //
    // The merged `headers` may carry Content-Encoding from the HEAD response.
    // However, this does NOT mean Range responses are also compressed.
    //
    // HTTP semantics (RFC 9110 §8.8.3): Range requests operate on the
    // "selected representation" which is typically the **identity** encoding.
    // Most CDNs (Cloudflare, Akamai, AWS CloudFront) correctly:
    //   - HEAD / full GET → Content-Encoding: gzip (if Accept-Encoding allows)
    //   - GET Range:bytes=X-Y → 206 with NO Content-Encoding (raw bytes)
    //
    // We use the GET Range:0-0 probe result (`range_response_compressed`) as
    // the authoritative signal for multi-segment safety:
    //
    //   GET 206 WITHOUT Content-Encoding → Range returns raw bytes → safe
    //   GET 206 WITH    Content-Encoding → rare; server compresses Range
    //                                      responses too → NOT safe
    //   Only HEAD available (GET failed)  → conservative; use HEAD's signal
    //
    // When Range responses ARE compressed, we disable multi-segment and let
    // `download_single` decompress the full-GET stream on-the-fly.
    //
    // When Range responses are NOT compressed (the common case), multi-segment
    // can proceed normally even if HEAD showed Content-Encoding.

    // Did *any* probe response (HEAD or GET) indicate compression?
    let content_encoding_compressed = detect_content_encoding(&headers).is_some();

    // Should we disable Range support due to compression?
    // Only if the GET Range:0-0 *itself* returned compressed content,
    // OR if we have no GET data and must rely on HEAD alone.
    let got_get_206 = get_data.as_ref().is_some_and(|(_, _, got, _)| *got);
    let disable_range_for_compression = if got_get_206 {
        // We have a 206 response — use its Content-Encoding as ground truth.
        range_response_compressed
    } else {
        // No 206 available (GET failed or returned 200) — fall back to the
        // merged headers (conservative: if HEAD says compressed, disable).
        content_encoding_compressed
    };

    if disable_range_for_compression {
        log_info!(
            "[resolve] WARNING: Range response itself carries Content-Encoding: {:?} — \
             byte ranges are invalid on compressed streams; disabling multi-segment",
            headers
                .get(reqwest::header::CONTENT_ENCODING)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("?")
        );
        supports_range = false;
    } else if content_encoding_compressed {
        // HEAD indicated compression but the GET 206 did NOT — Range requests
        // return raw (identity) bytes.  Multi-segment is safe.  The HEAD's
        // Content-Length may be the compressed size though — if we got a
        // Content-Range from the 206, that already gave us the real file size.
        log_info!(
            "[resolve] HEAD indicated Content-Encoding: {:?} but GET Range:0-0 \
             returned 206 without compression — Range requests use identity \
             encoding; multi-segment is safe (total_bytes={}, range={})",
            headers
                .get(reqwest::header::CONTENT_ENCODING)
                .and_then(|v| v.to_str().ok())
                .unwrap_or("?"),
            total_bytes,
            supports_range
        );
    }

    Ok(FileInfo {
        html_attachment: is_html_attachment(&headers, &file_name, name_source),
        file_name,
        name_source,
        total_bytes,
        supports_range,
        content_type,
        etag,
        last_modified,
        content_encoding_compressed,
    })
}

/// 拼接三次探测（HEAD / ranged GET / plain GET）全部失败时的诊断文案，
/// 形如 `"probes failed: HEAD=405, ranged GET=400, plain GET=400"`。抽成
/// 纯函数（不涉及网络 I/O）便于单元测试覆盖格式，不必依赖 mock HTTP server。
pub(crate) fn format_probe_failure(
    head_status_desc: &str,
    get_status_desc: &str,
    plain_status_desc: &str,
) -> String {
    format!(
        "probes failed: HEAD={}, ranged GET={}, plain GET={}",
        head_status_desc, get_status_desc, plain_status_desc
    )
}

/// 双探测（HEAD + Range GET）失败后的最后一次降级尝试：发一次【无 Range 头】
/// 的普通 GET，只读响应头后立即 drop response（绝不读 body），从中提取文件
/// 元数据。
///
/// 背景（例如飞牛 OS「多文件下载」multiple-download 端点）：一次性/限配额
/// 下载 token 只允许消耗有限次数的请求——HEAD 方法本身不被支持（恒 405），
/// 带 Range 的 GET 也被拒绝（恒 400，配额已耗尽或该端点根本不支持 Range），
/// 但不带 Range 的普通 GET 能正常返回 200。旧逻辑在双探测失败时直接判死
/// 任务，而这类服务器其实是可下载的——只是探测方式不对路。
///
/// 至少一路探测拿到了 HTTP 响应时，每轮最多发出这第 3 个请求（HEAD + ranged
/// GET + 这次的 plain GET）。两路都断在传输层（无任何响应）时只有最后一轮才
/// 兜底：前几轮交回重试循环退避重探——plain GET 恰好连上会让整个任务被判成
/// 「不支持 Range」单连接下载，链路抖动不能换来这种降级。
///
/// `prior_transport`：ranged GET 断在传输层，且 HEAD 没有应答或仅表明不支持 HEAD。
/// 普通 GET 也断在传输层时保留失败标签；普通 GET 有 HTTP 应答则服从其状态码。
pub(crate) async fn resolve_file_info_plain_get_fallback(
    client: &Client,
    url: &str,
    spec: &RequestSpec,
    head_status_desc: &str,
    get_status_desc: &str,
    prior_transport: Option<crate::net_failure::NetFailure>,
    rejected: &mut ProbeRejections,
) -> Result<FileInfo, DownloadError> {
    log_info!(
        "[resolve] both probes failed (HEAD={}, ranged GET={}), falling back to plain GET \
         (no Range header) — some servers (e.g. fnOS multiple-download) reject HEAD and \
         Range requests due to a limited-quota token but serve a normal GET",
        head_status_desc,
        get_status_desc
    );

    let mut trace = RequestTrace::default();
    let sent = build_request(client, url, reqwest::Method::GET, spec)
        .timeout(PROBE_TIMEOUT)
        .send_tracked(&mut trace)
        .await;
    rejected.redirected |= trace.redirected;
    let resp = match sent {
        Ok(r) if r.status().is_success() => r,
        Ok(r) => {
            let plain_status_desc = probe_status_desc(&r, &trace, rejected);
            log_info!(
                "[resolve] plain GET fallback also failed: status={}, url={}",
                r.status(),
                crate::logger::sanitize_log_str(r.url().as_str())
            );
            return Err(DownloadError::Other(format_probe_failure(
                head_status_desc,
                get_status_desc,
                &plain_status_desc,
            )));
        }
        Err(e) => {
            let plain_status_desc = send_error_desc(&e);
            log_info!(
                "[resolve] plain GET fallback network error: {}{}",
                e,
                format_error_chain(e.source())
            );
            let transport = prior_transport
                .and(crate::net_failure::classify_download_error(&e).or(prior_transport));
            return Err(DownloadError::Other(crate::net_failure::append_tag(
                format_probe_failure(head_status_desc, get_status_desc, &plain_status_desc),
                transport,
            )));
        }
    };

    let final_url = resp.url().clone();
    let headers = resp.headers().clone();
    // 只读响应头，立即 drop response——绝不读取 body，避免消耗一次性 token
    // 或对配额受限的连接造成额外压力。真正的下载阶段会重新发起独立请求。
    drop(resp);

    let total_bytes = headers
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0);

    let content_type = headers
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    let resolved = extract_filename(&headers, url, final_url.as_str());
    let (file_name, name_source) = (resolved.name, resolved.source);

    let etag = headers
        .get(reqwest::header::ETAG)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    let last_modified = headers
        .get(reqwest::header::LAST_MODIFIED)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    let content_encoding_compressed = detect_content_encoding(&headers).is_some();

    // supports_range 决策：这条降级路径【没有 206 佐证】——我们只拿到一次
    // 普通 200 响应，从未验证过服务器真的会诚实响应 Range 请求；而且走到
    // 这里之前，带 Range 的 GET 已经被服务器以 400 明确拒绝过（见调用方的
    // both-probes-failed 分支）。哪怕这次响应头里带了 `Accept-Ranges: bytes`，
    // 也不能采信：这类一次性/限配额 token 的 Accept-Ranges 广告与实际行为
    // 经常脱节，继续相信它会让多段下载阶段对同一个受限 token 再次发起 Range
    // 请求，大概率复现同样的 400，甚至提前耗尽配额导致连单流都下不成。因此
    // 这里保守地强制单流（false），宁可错过少数"这次探测恰好用坏了 token、
    // 其实支持 Range"的场景，也要保证已确认可用的普通 GET 单流路径不被多段
    // 探测拖下水。
    let supports_range = false;

    log_info!(
        "[resolve] plain GET fallback succeeded: name={}, size={}, range={}, ct={}",
        file_name,
        total_bytes,
        supports_range,
        content_type
    );

    Ok(FileInfo {
        html_attachment: is_html_attachment(&headers, &file_name, name_source),
        file_name,
        name_source,
        total_bytes,
        supports_range,
        content_type,
        etag,
        last_modified,
        content_encoding_compressed,
    })
}

/// 单请求探测的一轮：GET 类发一个 plain GET、非 GET 发原 method + body，成功则从响应头
/// 派生 [`FileInfo`] 并连同【未读 body 的响应】一起返回。
///
/// 与 `resolve_file_info_once` 的区别：没有 HEAD、没有 `Range: bytes=0-0`——一次性签名 URL
/// 的令牌在第一个 GET 就失效，表单端点每次提交都会重新处理，探测请求不能先于真实数据请求
/// 消耗它们。因此：
/// - Range 能力不在此实测：仅当 GET 类响应带 `Accept-Ranges: bytes`（与 coordinator 的裁决
///   同一判据）、未压缩且长度已知时才声明支持，下载器随后按 hint 语义「单流先起、证实后升
///   多段」；非 GET 恒不支持；
/// - 响应头等待用 `tokio::time::timeout` 而非 `RequestBuilder::timeout`（后者会把 body
///   读取也算进总时限，数据连接会被 15s 截断）。
pub(crate) async fn resolve_file_info_held_once(
    client: &Client,
    url: &str,
    spec: &RequestSpec,
    rejected: &mut ProbeRejections,
) -> Result<(FileInfo, reqwest::Response), DownloadError> {
    let (method, label) = if spec.is_get_like() {
        (reqwest::Method::GET, "plain GET")
    } else {
        (spec.method.clone(), spec.method.as_str())
    };
    let mut trace = RequestTrace::default();
    let sent = tokio::time::timeout(
        PROBE_TIMEOUT,
        build_request(client, url, method, spec).send_tracked(&mut trace),
    )
    .await;
    rejected.redirected |= trace.redirected;
    let resp = match sent {
        Err(_elapsed) => {
            // 15s 内没有任何响应头：建连黑洞或上游挂起，链路层面的超时。
            return Err(DownloadError::Other(crate::net_failure::append_tag(
                format!(
                    "probes failed: {label}=network-error: no response headers within {}s",
                    PROBE_TIMEOUT.as_secs()
                ),
                Some(crate::net_failure::NetFailure::Timeout),
            )));
        }
        Ok(Err(e)) => {
            log_info!(
                "[resolve] {} network error: {}{}",
                label,
                e,
                format_error_chain(e.source())
            );
            return Err(DownloadError::Other(crate::net_failure::append_tag(
                format!("probes failed: {label}={}", send_error_desc(&e)),
                crate::net_failure::classify_download_error(&e),
            )));
        }
        Ok(Ok(resp)) => resp,
    };
    // 无 Range 请求返回 206 时，仅接受覆盖完整文件的响应。其余情况不合规：响应体起点未知，无法当全量流写盘。
    let full_partial = resp.status() == reqwest::StatusCode::PARTIAL_CONTENT
        && spec.is_get_like()
        && crate::downloader::parse_content_range(resp.headers())
            .is_some_and(|(start, end, total)| {
                let length = resp.headers()
                    .get(reqwest::header::CONTENT_LENGTH)
                    .and_then(|v| v.to_str().ok())
                    .and_then(|v| v.parse::<i64>().ok())
                    .filter(|&n| n > 0)
                    .map(|n| n as u64);

                start == 0
                    && total.is_some()
                    && end.checked_add(1) == total
                    && length == total
            });

    if !resp.status().is_success() || (resp.status() == reqwest::StatusCode::PARTIAL_CONTENT && !full_partial) {
        let desc = probe_status_desc(&resp, &trace, rejected);
        log_info!(
            "[resolve] {} failed: status={}, url={}",
            label,
            resp.status(),
            crate::logger::sanitize_log_str(resp.url().as_str())
        );
        return Err(DownloadError::Other(format!(
            "probes failed: {label}={desc}"
        )));
    }

    Ok((held_file_info(url, spec, &resp), resp))
}

pub(crate) fn held_file_info(url: &str, spec: &RequestSpec, resp: &reqwest::Response) -> FileInfo {
    let label = spec.method.as_str();
    let headers = resp.headers();
    let total_bytes = headers
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<i64>().ok())
        .unwrap_or(0);
    let header_text = |name: reqwest::header::HeaderName| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_string()
    };
    let content_encoding_compressed = detect_content_encoding(headers).is_some();
    let accepts_ranges = headers
        .get(reqwest::header::ACCEPT_RANGES)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("bytes"));
    let supports_range =
        spec.is_get_like() && accepts_ranges && !content_encoding_compressed && total_bytes > 0;
    let resolved = extract_filename(headers, url, resp.url().as_str());
    log_info!(
        "[resolve] single {} url={} → name={}, size={}, range={}, ct={}",
        label,
        crate::logger::sanitize_log_str(url),
        resolved.name,
        total_bytes,
        supports_range,
        header_text(reqwest::header::CONTENT_TYPE)
    );
    FileInfo {
        html_attachment: is_html_attachment(headers, &resolved.name, resolved.source),
        file_name: resolved.name,
        name_source: resolved.source,
        total_bytes,
        supports_range,
        content_type: header_text(reqwest::header::CONTENT_TYPE),
        etag: header_text(reqwest::header::ETAG),
        last_modified: header_text(reqwest::header::LAST_MODIFIED),
        content_encoding_compressed,
    }
}

pub(crate) const UNEXPECTED_HTML_PREFIX: &str = "server returned HTML page (Content-Type: ";
