//! MCP（Model Context Protocol）兼容端点（`POST /mcp`）。
//!
//! 让 AI 客户端（Claude Desktop / Cursor / Cline 等）把 FluxDown 当作 MCP
//! server：以自然语言驱动「新建下载 / 查询任务 / 暂停恢复 / 删除 / 列队列 /
//! 管理 RSS 订阅」。
//!
//! # 传输层
//!
//! 采用 MCP 官方 **Streamable HTTP** 传输的无状态子集（规范 2025-06-18）：
//! 客户端把 JSON-RPC 2.0 请求 `POST` 到单一端点，服务端对**请求**返回
//! `application/json` 单条响应，对**通知**（无 `id`）返回 `202 Accepted` 空体。
//! 本 server 是纯请求/响应工具服务，不推送服务端消息，故不需要 SSE 流，
//! 也不维护会话（无 `Mcp-Session-Id`）——每个请求自包含，与规范
//! 2026-07-28 的无状态方向一致。
//!
//! # 鉴权
//!
//! 由 HTTP 层用 [`crate::auth::check_management_auth`] 强制 token
//! （`Authorization: Bearer <token>` 或 `X-FluxDown-Token`）。规范允许内部
//! 部署用静态 Bearer token 代替 OAuth 2.1，与管理 API 同一把 token。
//!
//! # 与 [`crate::jsonrpc`] 的关系
//!
//! 两者都是「JSON-RPC over HTTP，薄薄一层，全走 [`ApiHost`]」的同构实现：
//! `jsonrpc` 面向 aria2 客户端（方法名 `aria2.*`），`mcp` 面向 AI 客户端
//! （方法名 `tools/call` 等）。不共享方法集，各自独立派发。

use std::collections::HashSet;

use serde::Deserialize;
use serde_json::{Value, json};

use crate::service::{ApiError, ApiHost};
use fluxdown_protocol::daemon::{
    CreateTaskRequest, RssSourceDto, SelectionKind, SelectionOutcome, SelectionResolutionDto,
    VerifyTaskHashRequest,
};

/// 服务端声明支持的 MCP 协议版本（初始化时若客户端未指定则回退到此值）。
const PROTOCOL_VERSION: &str = "2025-06-18";

/// 处理一个 `/mcp` 请求体。
///
/// 返回 `Some(response)` 表示应以 `200 application/json` 回该 JSON-RPC 响应；
/// 返回 `None` 表示这是一条**通知**（无 `id`），应回 `202 Accepted` 空体。
///
/// `app_version` 注入 `initialize` 的 `serverInfo.version`。
///
/// 鉴权由 HTTP 层在调用本函数前完成（token 校验失败直接 401/403，不进此函数）。
pub(crate) async fn handle_mcp(
    host: &dyn ApiHost,
    app_version: &str,
    body: &[u8],
) -> Option<Value> {
    let parsed: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => return Some(rpc_err(&Value::Null, -32700, &format!("parse error: {e}"))),
    };

    let Value::Object(_) = parsed else {
        // MCP 2025-06-18 移除了 JSON-RPC 批量；只接受单个对象。
        return Some(rpc_err(
            &Value::Null,
            -32600,
            "invalid request: expected a single object",
        ));
    };

    // 无 `id` = 通知（如 notifications/initialized）：`?` 早退 None，不产生响应体。
    let id = parsed.get("id")?.clone();
    let method = parsed.get("method").and_then(|m| m.as_str()).unwrap_or("");
    let params = parsed.get("params").cloned().unwrap_or(Value::Null);

    let resp = match method {
        "initialize" => rpc_ok(&id, initialize_result(&params, app_version)),
        "ping" => rpc_ok(&id, json!({})),
        "tools/list" => rpc_ok(&id, json!({ "tools": tool_definitions() })),
        "tools/call" => tools_call(&id, &params, host).await,
        other => rpc_err(&id, -32601, &format!("Method not found: {other}")),
    };
    Some(resp)
}

/// `initialize` 结果：回显客户端请求的协议版本（不识别则回退默认值），
/// 声明仅提供 `tools` 能力。
fn initialize_result(params: &Value, app_version: &str) -> Value {
    let version = params
        .get("protocolVersion")
        .and_then(|v| v.as_str())
        .unwrap_or(PROTOCOL_VERSION);
    json!({
        "protocolVersion": version,
        "capabilities": { "tools": { "listChanged": false } },
        "serverInfo": { "name": "FluxDown", "version": app_version },
    })
}

/// 全部工具的 JSON Schema 定义（`tools/list` 响应）。
fn tool_definitions() -> Value {
    // 复用的字符串参数 schema 片段。
    let str_prop = |desc: &str| json!({ "type": "string", "description": desc });
    json!([
        {
            "name": "download_add",
            "description": "Create a download task from an HTTP/HTTPS or FTP URL, a magnet link, or the HTTP/HTTPS URL of a .torrent file, whose contents are then downloaded over BitTorrent. Only `url` is required; every other field overrides a global default for this task alone. Returns `{ taskId }` — pass it to download_get, download_pause, download_resume or download_remove.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": str_prop("Source to download: an HTTP/HTTPS or FTP URL, a magnet link, or the HTTP/HTTPS URL of a .torrent file (path ending in `.torrent`). Required."),
                    "fileName": str_prop("Name to save the file as. Empty = infer it from the URL or the Content-Disposition header."),
                    "saveDir": str_prop("Absolute path of the destination directory. Empty = the global default download directory."),
                    "segments": { "type": "integer", "description": "Number of parallel connections used to fetch the file. 0 = pick a count automatically from the file size." },
                    "proxyUrl": str_prop("Proxy for this task only, e.g. `http://host:port` or `socks5://host:port`. Empty = the global proxy setting."),
                    "cookies": str_prop("Cookie header to send, in `name=value; name2=value2` form. Use for links behind a login."),
                    "referrer": str_prop("Referer header to send. Required by sites that block hotlinking."),
                    "userAgent": str_prop("User-Agent header to send. Empty = the global user agent."),
                    "queueId": str_prop("Named queue to place the task in; see queue_list. Empty = the default queue."),
                    "checksum": str_prop("Expected checksum in `algo=hexhash` form, e.g. `sha256=ab12...`. Empty = skip verification."),
                    "autoSelect": { "type": "boolean", "default": false, "description": "Skip selection prompts and use all torrent files, the highest-bandwidth HLS stream and plugin defaults. Use for unattended downloads." }
                },
                "required": ["url"],
                "additionalProperties": false
            }
        },
        {
            "name": "download_list",
            "description": "List download tasks with their progress, size and status. Returns `{ tasks, count }`. Call this first to discover task IDs before using any per-task tool.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "status": {
                        "type": "string",
                        "enum": ["all", "pending", "downloading", "paused", "completed", "error", "preparing"],
                        "description": "Return only tasks in this state. Omit it, or pass `all`, to return every task."
                    }
                }
            }
        },
        {
            "name": "download_get",
            "description": "Return `{ task, pendingSelection }` by task ID. pendingSelection is null unless the task is waiting for a choice. See download_selection_resolve to answer it.",
            "inputSchema": {
                "type": "object",
                "properties": { "taskId": str_prop("ID of the task, as returned by download_add or download_list. Required.") },
                "required": ["taskId"]
            }
        },
        {
            "name": "download_selection_list",
            "description": "Return pending choices as `{ selections, count }`. Without a connected selection consumer, FluxDown applies defaults immediately.",
            "inputSchema": {
                "type": "object",
                "properties": { "taskId": str_prop("Limit results to this task. Omit to list all pending choices.") }
            }
        },
        {
            "name": "download_selection_resolve",
            "description": "Answer an HLS, variant or BitTorrent choice from download_get or download_selection_list. Use the advertised index values. Answer fileExists and plugin requests in the FluxDown window. Returns `{ resolved: requestId }`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "taskId": str_prop("Task ID from the pending selection."),
                    "requestId": str_prop("Request ID from the pending selection."),
                    "optionIndex": { "type": "integer", "description": "Required for hls or variant. Use an index from kind.options." },
                    "fileIndices": { "type": "array", "items": { "type": "integer" }, "description": "BitTorrent only. Use indices from kind.files. Omit or pass [] for all files." },
                    "saveDir": str_prop("BitTorrent only. Override the destination directory."),
                    "customName": str_prop("BitTorrent only. Override the file or root directory name.")
                },
                "required": ["taskId", "requestId"],
                "additionalProperties": false
            }
        },
        {
            "name": "download_pause",
            "description": "Pause one running or queued download. Partial data is kept on disk so the task can be resumed later. Returns `{ paused: taskId }`.",
            "inputSchema": {
                "type": "object",
                "properties": { "taskId": str_prop("ID of the task to pause, as returned by download_add or download_list. Required.") },
                "required": ["taskId"]
            }
        },
        {
            "name": "download_resume",
            "description": "Resume one paused download, continuing from the bytes already fetched. Returns `{ resumed: taskId }`.",
            "inputSchema": {
                "type": "object",
                "properties": { "taskId": str_prop("ID of the paused task to resume, as returned by download_list. Required.") },
                "required": ["taskId"]
            }
        },
        {
            "name": "download_pause_all",
            "description": "Pause every task that is pending, preparing or downloading, in one call. Tasks that are already paused, completed or failed are left alone. Takes no arguments; returns `{ pausedAll: true }`.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "download_resume_all",
            "description": "Resume every paused task in one call. Takes no arguments; returns `{ resumedAll: true }`.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "download_remove",
            "description": "Remove one task from the list, optionally deleting the data already written to disk. Returns `{ removed: taskId, deletedFiles }`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "taskId": str_prop("ID of the task to remove, as returned by download_list. Required."),
                    "deleteFiles": { "type": "boolean", "description": "Also delete the downloaded file(s) from disk. Defaults to false, which drops the task but keeps the data." }
                },
                "required": ["taskId"]
            }
        },
        {
            "name": "download_verify",
            "description": "Read a completed task's single downloaded file from disk and compare its digest to an expected value. Tasks with multiple downloaded files are not supported. Saves only the actual digest without changing the task's download checksum, and returns `{ fileHash, matches }`, where matches can be false. This is not BitTorrent piece verification.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "taskId": str_prop("ID of the completed task, as returned by download_list."),
                    "algorithm": str_prop("Digest algorithm: md5, sha1, sha256 or sha512 (case-insensitive; SHA-256-style names are also accepted)."),
                    "expectedHex": str_prop("Expected digest as bare hexadecimal of the selected algorithm's length. Case and surrounding whitespace are ignored.")
                },
                "required": ["taskId", "algorithm", "expectedHex"]
            }
        },
        {
            "name": "queue_list",
            "description": "List the named download queues and their settings — concurrency limit, speed limit and default directory. Takes no arguments; returns `{ queues }`. Use a queue's ID as the `queueId` of download_add or rss_add.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "rss_list",
            "description": "List the RSS subscriptions with their configuration and runtime state — unread count, last fetch time and last failure reason. Takes no arguments; returns `{ sources }`.",
            "inputSchema": { "type": "object", "properties": {} }
        },
        {
            "name": "rss_add",
            "description": "Subscribe to an RSS feed and start polling it on a schedule. Only `url` is required; omitted options fall back to engine defaults. Returns `{ sourceId }`.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "url": str_prop("Address of the RSS feed to poll. Required."),
                    "name": str_prop("Display name for the subscription. Empty = backfilled from the feed title."),
                    "queueId": str_prop("Named queue for tasks created from this feed; see queue_list. Empty = the default queue."),
                    "saveDir": str_prop("Absolute destination directory for tasks created from this feed. Empty = the queue's directory, falling back to the global default."),
                    "intervalMinutes": { "type": "integer", "description": "Minutes between feed fetches. 0 = the engine default of 30." },
                    "autoDownload": { "type": "boolean", "description": "Automatically create a download task for each new item that matches the feed's rules. Defaults to true; false only collects items for manual picking." }
                },
                "required": ["url"]
            }
        },
        {
            "name": "rss_remove",
            "description": "Delete an RSS subscription along with the items it collected. Download tasks already created from it are kept. Returns `{ removed: sourceId }`.",
            "inputSchema": {
                "type": "object",
                "properties": { "sourceId": str_prop("ID of the subscription to delete, as returned by rss_list or rss_add. Required.") },
                "required": ["sourceId"]
            }
        }
    ])
}

/// 派发 `tools/call`：解析 `{ name, arguments }`，执行工具，包装为 MCP 工具结果。
async fn tools_call(id: &Value, params: &Value, host: &dyn ApiHost) -> Value {
    let name = params.get("name").and_then(|v| v.as_str()).unwrap_or("");
    let args = params.get("arguments").unwrap_or(&Value::Null);

    match call_tool(name, args, host).await {
        Ok(payload) => rpc_ok(id, tool_result(&payload, false)),
        Err(msg) => rpc_ok(id, tool_result(&Value::String(msg), true)),
    }
}

/// `download_add` 接受的参数，与 [`tool_definitions`] 里该工具的 `inputSchema` 一一对应。
///
/// 管理 API 的 [`CreateTaskRequest`] 还带 HTTP method / body / headers、站点凭据、
/// `ignoreTlsErrors`、种子字节等。MCP 不声明这些字段，因此这里拒绝未知字段，
/// 而不是把整份建任务 DTO 反序列化后静默执行。
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct DownloadAddArgs {
    url: String,
    #[serde(default)]
    auto_select: bool,
    #[serde(default)]
    file_name: String,
    #[serde(default)]
    save_dir: String,
    #[serde(default)]
    segments: i32,
    #[serde(default)]
    proxy_url: String,
    #[serde(default)]
    cookies: String,
    #[serde(default)]
    referrer: String,
    #[serde(default)]
    user_agent: String,
    #[serde(default)]
    queue_id: String,
    #[serde(default)]
    checksum: String,
}

impl DownloadAddArgs {
    /// 映射为建任务请求。未在 MCP schema 中声明的字段保持默认，不从参数带入。
    fn into_create_task(self) -> CreateTaskRequest {
        CreateTaskRequest {
            url: self.url,
            file_name: self.file_name,
            save_dir: self.save_dir,
            segments: self.segments,
            cookies: self.cookies,
            referrer: self.referrer,
            proxy_url: self.proxy_url,
            user_agent: self.user_agent,
            queue_id: self.queue_id,
            checksum: self.checksum,
            ignore_tls_errors: false,
            headers: None,
            torrent_b64: None,
            method: None,
            body: None,
            audio_url: None,
            start_paused: false,
            http_user: String::new(),
            http_password: String::new(),
            save_site_auth: false,
        }
    }
}

/// 是否为 `.torrent` 的 HTTP(S) 链接：只看路径后缀，忽略 query / fragment 与大小写。
/// 引擎把这类链接当普通文件下载，要下载种子的内容须先取回种子再建 BT 任务。
fn is_torrent_url(url: &str) -> bool {
    let url = url.trim().to_ascii_lowercase();
    let path = url.split(['?', '#']).next().unwrap_or_default();
    (path.starts_with("http://") || path.starts_with("https://")) && path.ends_with(".torrent")
}

/// 执行单个工具，返回结构化载荷（`Ok`）或错误消息（`Err`）。
///
/// 载荷会被 [`tool_result`] 序列化为文本内容返回给客户端。
async fn call_tool(name: &str, args: &Value, host: &dyn ApiHost) -> Result<Value, String> {
    match name {
        "download_add" => {
            let req: DownloadAddArgs = serde_json::from_value(args.clone())
                .map_err(|e| format!("invalid arguments: {e}"))?;
            if req.url.trim().is_empty() {
                return Err("url is required".to_string());
            }
            let task_id = if is_torrent_url(&req.url) {
                let unattended = req.auto_select;
                host.create_task_from_torrent_url(req.into_create_task(), unattended)
                    .await
            } else if req.auto_select {
                host.create_task_unattended(req.into_create_task(), true)
                    .await
            } else {
                host.create_task(req.into_create_task()).await
            }
            .map_err(|e| e.to_string())?;
            Ok(json!({ "taskId": task_id }))
        }
        "download_list" => {
            let mut tasks = host.list_tasks().await.map_err(|e| e.to_string())?;
            if let Some(code) = args
                .get("status")
                .and_then(|v| v.as_str())
                .and_then(status_code)
            {
                tasks.retain(|t| t.status == code);
            }
            Ok(json!({ "tasks": tasks, "count": tasks.len() }))
        }
        "download_get" => {
            let task_id = require_task_id(args)?;
            let task = host
                .get_task(task_id)
                .await
                .map_err(|e| e.to_string())?
                .ok_or_else(|| format!("task not found: {task_id}"))?;
            let pending = host
                .pending_selections()
                .into_iter()
                .find(|s| s.task_id == task_id);
            Ok(json!({ "task": task, "pendingSelection": pending }))
        }
        "download_selection_list" => {
            let mut selections = host.pending_selections();
            if args.get("taskId").is_some() {
                let task_id = require_task_id(args)?;
                selections.retain(|s| s.task_id == task_id);
            }
            Ok(json!({ "selections": selections, "count": selections.len() }))
        }
        "download_selection_resolve" => resolve_selection(args, host).await,
        "download_pause" => {
            let task_id = require_task_id(args)?;
            host.pause_task(task_id).await.map_err(|e| e.to_string())?;
            Ok(json!({ "paused": task_id }))
        }
        "download_resume" => {
            let task_id = require_task_id(args)?;
            host.continue_task(task_id)
                .await
                .map_err(|e| e.to_string())?;
            Ok(json!({ "resumed": task_id }))
        }
        "download_pause_all" => {
            host.pause_all().await.map_err(|e| e.to_string())?;
            Ok(json!({ "pausedAll": true }))
        }
        "download_resume_all" => {
            host.continue_all().await.map_err(|e| e.to_string())?;
            Ok(json!({ "resumedAll": true }))
        }
        "download_remove" => {
            let task_id = require_task_id(args)?;
            let delete_files = args
                .get("deleteFiles")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            host.delete_task(task_id, delete_files)
                .await
                .map_err(|e| e.to_string())?;
            Ok(json!({ "removed": task_id, "deletedFiles": delete_files }))
        }
        "download_verify" => {
            let task_id = require_task_id(args)?;
            let req = VerifyTaskHashRequest::deserialize(args)
                .map_err(|e| format!("invalid arguments: {e}"))?;
            let result = host
                .verify_task_hash(task_id, req)
                .await
                .map_err(|e| e.to_string())?;
            Ok(json!(result))
        }
        "queue_list" => {
            let queues = host.list_queues().await.map_err(|e| e.to_string())?;
            Ok(json!({ "queues": queues }))
        }
        "rss_list" => {
            let sources = host.list_rss_sources().await.map_err(|e| e.to_string())?;
            Ok(json!({ "sources": sources }))
        }
        "rss_add" => {
            // args 与 RssSourceDto 同为 camelCase，直接反序列化；未给的字段走
            // serde 默认值，再由引擎归一（间隔 0 → 30 分钟等）。
            let req: RssSourceDto = serde_json::from_value(args.clone())
                .map_err(|e| format!("invalid arguments: {e}"))?;
            if req.url.trim().is_empty() {
                return Err("url is required".to_string());
            }
            let source_id = host
                .create_rss_source(req)
                .await
                .map_err(|e| e.to_string())?;
            Ok(json!({ "sourceId": source_id }))
        }
        "rss_remove" => {
            let source_id = require_source_id(args)?;
            host.delete_rss_source(source_id)
                .await
                .map_err(|e| e.to_string())?;
            Ok(json!({ "removed": source_id }))
        }
        other => Err(format!("unknown tool: {other}")),
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct SelectionArgs {
    task_id: String,
    request_id: String,
    option_index: Option<i32>,
    #[serde(default)]
    file_indices: Vec<i32>,
    save_dir: Option<String>,
    custom_name: Option<String>,
}

impl SelectionArgs {
    fn option_index(&self, mut indices: impl Iterator<Item = i32>) -> Result<i32, String> {
        if !self.file_indices.is_empty() || self.save_dir.is_some() || self.custom_name.is_some() {
            return Err("fileIndices, saveDir and customName are for bt only".to_owned());
        }
        let index = self.option_index.ok_or("optionIndex is required")?;
        if !indices.any(|i| i == index) {
            return Err(format!("invalid optionIndex: {index}"));
        }
        Ok(index)
    }

    fn outcome(self, kind: &SelectionKind) -> Result<SelectionOutcome, String> {
        match kind {
            SelectionKind::Hls { options } => Ok(SelectionOutcome::Hls {
                index: self.option_index(options.iter().map(|o| o.index))?,
            }),
            SelectionKind::Variant { options } => Ok(SelectionOutcome::Variant {
                index: self.option_index(options.iter().map(|o| o.index))?,
            }),
            SelectionKind::Bt { files, .. } => {
                if self.option_index.is_some() {
                    return Err("use fileIndices instead of optionIndex for bt".to_owned());
                }
                let mut indices = self.file_indices;
                if indices.is_empty() {
                    indices = files.iter().map(|f| f.index).collect();
                } else {
                    let mut available: HashSet<_> = files.iter().map(|f| f.index).collect();
                    if let Some(index) = indices.iter().find(|&i| !available.contains(i)) {
                        return Err(format!("invalid file index: {index}"));
                    }
                    indices.retain(|i| available.remove(i));
                }
                Ok(SelectionOutcome::Bt {
                    indices,
                    save_dir: self.save_dir,
                    custom_name: self.custom_name,
                })
            }
            SelectionKind::FileExists { .. } | SelectionKind::Plugin { .. } => {
                Err("unsupported selection kind: answer it in the FluxDown window".to_owned())
            }
        }
    }
}

async fn resolve_selection(args: &Value, host: &dyn ApiHost) -> Result<Value, String> {
    const GONE: &str = "selection not found or already resolved";
    let args: SelectionArgs =
        serde_json::from_value(args.clone()).map_err(|e| format!("invalid arguments: {e}"))?;
    let pending = host
        .pending_selections()
        .into_iter()
        .find(|s| s.request_id == args.request_id)
        .ok_or(GONE)?;
    if pending.task_id != args.task_id {
        return Err("selection does not belong to this taskId".to_owned());
    }
    let resolution = SelectionResolutionDto {
        request_id: pending.request_id.clone(),
        outcome: args.outcome(&pending.kind)?,
    };
    host.resolve_selection(resolution)
        .await
        .map_err(|error| match error {
            ApiError::NotFound | ApiError::Conflict(_) => GONE.to_owned(),
            other => other.to_string(),
        })?;
    Ok(json!({ "resolved": pending.request_id }))
}

/// 从 `arguments` 取出非空 `taskId`。
fn require_task_id(args: &Value) -> Result<&str, String> {
    match args.get("taskId").and_then(|v| v.as_str()) {
        Some(id) if !id.is_empty() => Ok(id),
        _ => Err("taskId is required".to_string()),
    }
}

/// 从 `arguments` 取出非空 `sourceId`。
fn require_source_id(args: &Value) -> Result<&str, String> {
    match args.get("sourceId").and_then(|v| v.as_str()) {
        Some(id) if !id.is_empty() => Ok(id),
        _ => Err("sourceId is required".to_string()),
    }
}

/// 状态名 → 状态码（未知名返回 `None`，即不过滤）。
/// `all` 显式返回 `None`（不过滤）。
fn status_code(name: &str) -> Option<i32> {
    match name {
        "pending" => Some(0),
        "downloading" => Some(1),
        "paused" => Some(2),
        "completed" => Some(3),
        "error" => Some(4),
        "preparing" => Some(5),
        _ => None,
    }
}

/// 包装为 MCP 工具结果：结构化载荷序列化为 JSON 文本放入 `content`。
///
/// 用文本内容（而非仅 `structuredContent`）保证所有 MCP 客户端都能显示。
fn tool_result(payload: &Value, is_error: bool) -> Value {
    let text = serde_json::to_string_pretty(payload).unwrap_or_else(|_| payload.to_string());
    json!({
        "content": [ { "type": "text", "text": text } ],
        "isError": is_error,
    })
}

fn rpc_ok(id: &Value, result: Value) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": result })
}

fn rpc_err(id: &Value, code: i64, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "error": { "code": code, "message": message } })
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use async_trait::async_trait;
    use fluxdown_protocol::daemon::{
        DownloadRequest, QueueDto, SelectionRequestDto, TaskDto, VerifyTaskHashResponse,
    };
    use std::sync::Mutex;

    /// 记录调用的假宿主。
    #[derive(Default)]
    struct FakeHost {
        tasks: Vec<TaskDto>,
        pending: Mutex<Vec<SelectionRequestDto>>,
        resolutions: Mutex<Vec<SelectionResolutionDto>>,
        resolution_error: Mutex<Option<ApiError>>,
        rss_sources: Vec<RssSourceDto>,
        calls: Mutex<Vec<String>>,
    }

    impl FakeHost {
        fn record(&self, s: &str) {
            self.calls.lock().unwrap().push(s.to_string());
        }
    }

    fn sample_task(id: &str, status: i32) -> TaskDto {
        TaskDto {
            properties: Default::default(),
            task_id: id.to_string(),
            url: "https://example.com/f.zip".to_string(),
            file_name: "f.zip".to_string(),
            save_dir: "/tmp".to_string(),
            status,
            downloaded_bytes: 0,
            total_bytes: 0,
            error_message: String::new(),
            offline_failure_revision: None,
            created_at: "1700000000".to_string(),
            proxy_url: String::new(),
            queue_id: String::new(),
            checksum: String::new(),
            ignore_tls_errors: false,
            file_missing: false,
            is_directory: false,
            duplicate_download: false,
            completed_at: String::new(),
            file_hash: String::new(),
            referrer: String::new(),
            group_id: String::new(),
            rss_source_id: String::new(),
            origin_url: String::new(),
            auto_route: String::new(),
            source_bytes: Default::default(),
            queue_order: 0,
            uploaded_bytes: 0,
            uploaded_at_completion: 0,
            seeding_status: 0,
            seeding_message: String::new(),
            seeding_time_secs: 0,
            seed_ratio_limit_milli: -2,
            seed_post_ratio_limit_milli: -2,
            seed_time_limit_minutes: -2,
            seed_inactive_time_limit_minutes: -2,
            seed_upload_limit_bps: 0,
            bt_sequential: false,
            bt_first_last_pieces_first: false,
            bt_download_limit_bps: 0,
            bt_super_seeding: false,
            record_flv: false,
            request_method: String::new(),
        }
    }

    /// 只给必填 `url` 与两个可读字段，其余走 serde 默认值——与真实客户端的
    /// 最小载荷一致。
    fn sample_rss_source(id: &str) -> RssSourceDto {
        serde_json::from_value(json!({
            "sourceId": id,
            "url": "https://example.com/feed.xml",
            "name": "示例订阅",
        }))
        .unwrap()
    }

    #[async_trait]
    impl ApiHost for FakeHost {
        async fn list_tasks(&self) -> Result<Vec<TaskDto>, ApiError> {
            Ok(self.tasks.clone())
        }
        async fn get_task(&self, id: &str) -> Result<Option<TaskDto>, ApiError> {
            Ok(self.tasks.iter().find(|t| t.task_id == id).cloned())
        }
        async fn create_task(&self, req: CreateTaskRequest) -> Result<String, ApiError> {
            self.record(&format!("create:{}:{}", req.url, req.segments));
            Ok("new-task-id".to_string())
        }
        async fn create_task_unattended(
            &self,
            req: CreateTaskRequest,
            unattended: bool,
        ) -> Result<String, ApiError> {
            self.record(&format!("unattended:{}:{unattended}", req.url));
            Ok("new-task-id".to_owned())
        }
        async fn create_task_from_torrent_url(
            &self,
            req: CreateTaskRequest,
            unattended: bool,
        ) -> Result<String, ApiError> {
            self.record(&format!("torrent:{}:{}:{unattended}", req.url, req.cookies));
            Ok("new-task-id".to_owned())
        }
        fn pending_selections(&self) -> Vec<SelectionRequestDto> {
            self.pending.lock().unwrap().clone()
        }
        async fn resolve_selection(
            &self,
            resolution: SelectionResolutionDto,
        ) -> Result<(), ApiError> {
            self.pending
                .lock()
                .unwrap()
                .retain(|s| s.request_id != resolution.request_id);
            self.resolutions.lock().unwrap().push(resolution);
            if let Some(error) = self.resolution_error.lock().unwrap().take() {
                return Err(error);
            }
            Ok(())
        }
        async fn delete_task(&self, id: &str, files: bool) -> Result<(), ApiError> {
            self.record(&format!("delete:{id}:{files}"));
            Ok(())
        }
        async fn pause_task(&self, id: &str) -> Result<(), ApiError> {
            self.record(&format!("pause:{id}"));
            Ok(())
        }
        async fn continue_task(&self, id: &str) -> Result<(), ApiError> {
            self.record(&format!("continue:{id}"));
            Ok(())
        }
        async fn verify_task_hash(
            &self,
            id: &str,
            req: VerifyTaskHashRequest,
        ) -> Result<VerifyTaskHashResponse, ApiError> {
            self.record(&format!(
                "verify:{id}:{}:{}",
                req.algorithm, req.expected_hex
            ));
            let actual = "d41d8cd98f00b204e9800998ecf8427e";
            match id {
                "done" => Ok(VerifyTaskHashResponse {
                    file_hash: format!("md5={actual}"),
                    matches: req.expected_hex.trim().eq_ignore_ascii_case(actual),
                }),
                "busy" => Err(ApiError::Conflict(
                    "a hash is already being computed for this task".to_string(),
                )),
                _ => Err(ApiError::NotFound),
            }
        }
        async fn pause_all(&self) -> Result<(), ApiError> {
            self.record("pause_all");
            Ok(())
        }
        async fn continue_all(&self) -> Result<(), ApiError> {
            self.record("continue_all");
            Ok(())
        }
        async fn list_queues(&self) -> Result<Vec<QueueDto>, ApiError> {
            Ok(vec![])
        }
        async fn list_rss_sources(&self) -> Result<Vec<RssSourceDto>, ApiError> {
            Ok(self.rss_sources.clone())
        }
        async fn create_rss_source(&self, req: RssSourceDto) -> Result<String, ApiError> {
            self.record(&format!("rss_create:{}:{}", req.url, req.interval_minutes));
            Ok("new-source-id".to_string())
        }
        async fn delete_rss_source(&self, id: &str) -> Result<(), ApiError> {
            self.record(&format!("rss_delete:{id}"));
            Ok(())
        }
        async fn submit_external(
            &self,
            _requests: Vec<DownloadRequest>,
        ) -> Result<Value, ApiError> {
            Ok(Value::Null)
        }
    }

    async fn call(host: &dyn ApiHost, body: &str) -> Option<Value> {
        handle_mcp(host, "9.9.9", body.as_bytes()).await
    }

    async fn invoke(host: &FakeHost, name: &str, args: Value, is_error: bool) -> Value {
        let params = json!({ "name": name, "arguments": args });
        let resp = tools_call(&json!(1), &params, host).await;
        let result = &resp["result"];
        assert_eq!(result["isError"], is_error, "{result}");
        serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap()
    }

    fn selection_host() -> FakeHost {
        let pending = serde_json::from_value(json!([
            {
                "taskId": "video", "requestId": "quality", "deadlineUnixMs": 4102444800000_i64,
                "kind": { "type": "hls", "options": [
                    { "index": 3, "width": 3840, "height": 2160, "bandwidth": 16000000 },
                    { "index": 7, "width": 1920, "height": 1080, "bandwidth": 5000000 }
                ] },
                "defaultChoice": { "kind": "hls", "index": 3 }
            },
            {
                "taskId": "torrent", "requestId": "files", "deadlineUnixMs": i64::MAX,
                "kind": { "type": "bt", "saveDir": "/data", "files": [
                    { "index": 0, "path": "a.txt", "size": 10 },
                    { "index": 4, "path": "b.txt", "size": 20 }
                ] },
                "defaultChoice": { "kind": "bt", "indices": [] }
            }
        ]))
        .unwrap();
        FakeHost {
            tasks: vec![sample_task("video", 5), sample_task("torrent", 5)],
            pending: Mutex::new(pending),
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn selections_list_and_filter_by_task() {
        let host = selection_host();
        let pending = host.pending_selections();
        let all = invoke(&host, "download_selection_list", json!({}), false).await;
        assert_eq!(all, json!({ "selections": pending, "count": 2 }));
        let filtered = invoke(
            &host,
            "download_selection_list",
            json!({"taskId": "torrent"}),
            false,
        )
        .await;
        assert_eq!(filtered, json!({ "selections": [pending[1]], "count": 1 }));
    }

    #[tokio::test]
    async fn download_get_exposes_hls_until_answered_once() {
        let host = selection_host();
        let task = json!({"taskId": "video"});
        let detail = invoke(&host, "download_get", task.clone(), false).await;
        assert_eq!(detail["task"]["status"], 5);
        assert_eq!(
            detail["pendingSelection"],
            json!(host.pending_selections()[0])
        );
        let choice = json!({"taskId": "video", "requestId": "quality", "optionIndex": 7});
        let answer = invoke(&host, "download_selection_resolve", choice.clone(), false).await;
        assert_eq!(answer, json!({"resolved": "quality"}));
        let detail = invoke(&host, "download_get", task, false).await;
        assert_eq!(detail.get("pendingSelection"), Some(&Value::Null));
        let error = invoke(&host, "download_selection_resolve", choice, true).await;
        assert_eq!(error, "selection not found or already resolved");
        assert_eq!(
            *host.resolutions.lock().unwrap(),
            [SelectionResolutionDto {
                request_id: "quality".to_owned(),
                outcome: SelectionOutcome::Hls { index: 7 },
            }]
        );
    }

    #[tokio::test]
    async fn bt_selection_forwards_subset_and_defaults_to_all() {
        for (args, expected) in [
            (
                json!({"fileIndices": [4], "saveDir": "/new", "customName": "docs"}),
                SelectionOutcome::Bt {
                    indices: vec![4],
                    save_dir: Some("/new".into()),
                    custom_name: Some("docs".into()),
                },
            ),
            (
                json!({"fileIndices": [0, 0]}),
                SelectionOutcome::Bt {
                    indices: vec![0],
                    save_dir: None,
                    custom_name: None,
                },
            ),
            (
                json!({"fileIndices": []}),
                SelectionOutcome::Bt {
                    indices: vec![0, 4],
                    save_dir: None,
                    custom_name: None,
                },
            ),
            (
                json!({}),
                SelectionOutcome::Bt {
                    indices: vec![0, 4],
                    save_dir: None,
                    custom_name: None,
                },
            ),
        ] {
            let host = selection_host();
            let mut choice = args;
            choice["taskId"] = json!("torrent");
            choice["requestId"] = json!("files");
            invoke(&host, "download_selection_resolve", choice, false).await;
            assert_eq!(
                *host.resolutions.lock().unwrap(),
                [SelectionResolutionDto {
                    request_id: "files".to_owned(),
                    outcome: expected,
                }]
            );
        }
    }

    #[tokio::test]
    async fn variant_uses_advertised_index() {
        let host = selection_host();
        host.pending.lock().unwrap()[0].kind = serde_json::from_value(json!({
            "type": "variant", "options": [{
                "index": 8, "label": "HD", "container": "mp4", "bandwidth": 3000000,
                "width": 1280, "height": 720, "totalBytes": 1024
            }]
        }))
        .unwrap();
        let args = json!({"taskId": "video", "requestId": "quality", "optionIndex": 8});
        invoke(&host, "download_selection_resolve", args, false).await;
        assert_eq!(
            host.resolutions.lock().unwrap()[0].outcome,
            SelectionOutcome::Variant { index: 8 }
        );
    }

    #[tokio::test]
    async fn window_only_selections_stay_pending() {
        let host = selection_host();
        for kind in [
            json!({"type": "plugin", "site": "example.com", "url": "https://example.com", "candidates": []}),
            json!({"type": "fileExists", "fileName": "a.mp4", "saveDir": "/data",
                   "renamePreview": "a (1).mp4", "actions": ["rename"]}),
        ] {
            host.pending.lock().unwrap()[0].kind = serde_json::from_value(kind).unwrap();
            let args = json!({"taskId": "video", "requestId": "quality"});
            let error = invoke(&host, "download_selection_resolve", args, true).await;
            assert!(
                error
                    .as_str()
                    .unwrap()
                    .contains("answer it in the FluxDown window")
            );
        }
        assert!(host.resolutions.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn invalid_selections_never_reach_host() {
        let host = selection_host();
        for args in [
            json!({"taskId": "video", "requestId": "quality", "optionIndex": 1}),
            json!({"taskId": "video", "requestId": "quality"}),
            json!({"taskId": "torrent", "requestId": "files", "fileIndices": [4, 1]}),
            json!({"taskId": "torrent", "requestId": "files", "optionIndex": 4}),
            json!({"taskId": "torrent", "requestId": "files", "fileIndicies": [4]}),
            json!({"taskId": "torrent", "requestId": "quality", "optionIndex": 7}),
            json!({"taskId": "video", "requestId": "unknown", "optionIndex": 7}),
        ] {
            invoke(&host, "download_selection_resolve", args, true).await;
        }
        assert!(host.resolutions.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn stale_snapshot_reports_selection_gone() {
        for error in [
            ApiError::Conflict("already resolved".into()),
            ApiError::NotFound,
        ] {
            let host = selection_host();
            *host.resolution_error.lock().unwrap() = Some(error);
            let args = json!({"taskId": "torrent", "requestId": "files"});
            let message = invoke(&host, "download_selection_resolve", args, true).await;
            assert_eq!(message, "selection not found or already resolved");
        }
    }

    #[tokio::test]
    async fn download_add_only_uses_unattended_when_requested() {
        let host = FakeHost::default();
        for auto in [true, false] {
            let args = json!({"url": "https://example.com/video", "autoSelect": auto});
            let result = invoke(&host, "download_add", args, false).await;
            assert_eq!(result["taskId"], "new-task-id");
        }
        assert_eq!(
            *host.calls.lock().unwrap(),
            [
                "unattended:https://example.com/video:true",
                "create:https://example.com/video:0",
            ]
        );
    }

    #[tokio::test]
    async fn download_add_imports_torrent_urls_instead_of_saving_the_file() {
        let host = FakeHost::default();
        for (url, auto) in [
            ("https://example.com/a.torrent", false),
            ("http://example.com/B.TORRENT?key=1#top", true),
            // 只有域名、query 或扩展名中段含 .torrent 的链接仍是普通下载。
            ("https://www.torrents.example/a.iso", false),
            ("https://example.com/a.iso?from=b.torrent", false),
            ("https://example.com/a.torrent.zip", false),
            ("ftp://example.com/a.torrent", false),
            ("magnet:?xt=urn:btih:abc&dn=a.torrent", false),
        ] {
            let args = json!({"url": url, "cookies": "c=1", "autoSelect": auto});
            let result = invoke(&host, "download_add", args, false).await;
            assert_eq!(result["taskId"], "new-task-id");
        }
        assert_eq!(
            *host.calls.lock().unwrap(),
            [
                "torrent:https://example.com/a.torrent:c=1:false",
                "torrent:http://example.com/B.TORRENT?key=1#top:c=1:true",
                "create:https://www.torrents.example/a.iso:0",
                "create:https://example.com/a.iso?from=b.torrent:0",
                "create:https://example.com/a.torrent.zip:0",
                "create:ftp://example.com/a.torrent:0",
                "create:magnet:?xt=urn:btih:abc&dn=a.torrent:0",
            ]
        );
    }

    #[tokio::test]
    async fn initialize_echoes_version_and_declares_tools() {
        let host = FakeHost::default();
        let resp = call(
            &host,
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26"}}"#,
        )
        .await
        .unwrap();
        let result = &resp["result"];
        assert_eq!(result["protocolVersion"], "2025-03-26");
        assert_eq!(result["serverInfo"]["name"], "FluxDown");
        assert_eq!(result["serverInfo"]["version"], "9.9.9");
        assert!(result["capabilities"]["tools"].is_object());
    }

    #[tokio::test]
    async fn initialize_falls_back_to_default_version() {
        let host = FakeHost::default();
        let resp = call(
            &host,
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{}}"#,
        )
        .await
        .unwrap();
        assert_eq!(resp["result"]["protocolVersion"], PROTOCOL_VERSION);
    }

    #[tokio::test]
    async fn notification_yields_no_response() {
        let host = FakeHost::default();
        let resp = call(
            &host,
            r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        )
        .await;
        assert!(resp.is_none());
    }

    #[tokio::test]
    async fn tools_list_returns_every_tool() {
        let host = FakeHost::default();
        let resp = call(&host, r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#)
            .await
            .unwrap();
        let tools = resp["result"]["tools"].as_array().unwrap();
        assert_eq!(tools.len(), 15);
        let schema = |name: &str| &tools.iter().find(|t| t["name"] == name).unwrap()["inputSchema"];
        let list = schema("download_selection_list");
        assert_eq!(list["properties"]["taskId"]["type"], "string");
        assert!(list.get("required").is_none());
        let resolve = schema("download_selection_resolve");
        assert_eq!(resolve["required"], json!(["taskId", "requestId"]));
        assert_eq!(resolve["properties"]["optionIndex"]["type"], "integer");
        assert_eq!(
            resolve["properties"]["fileIndices"]["items"]["type"],
            "integer"
        );
        assert_eq!(resolve["additionalProperties"], false);
        // 每个工具都必须带 inputSchema。
        assert!(tools.iter().all(|t| t["inputSchema"].is_object()));
        let verify = tools
            .iter()
            .find(|t| t["name"] == "download_verify")
            .unwrap();
        assert_eq!(
            verify["inputSchema"]["required"],
            json!(["taskId", "algorithm", "expectedHex"])
        );
    }

    #[tokio::test]
    async fn tools_list_download_add_schema_is_the_documented_subset() {
        let host = FakeHost::default();
        let resp = call(&host, r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#)
            .await
            .unwrap();
        let tools = resp["result"]["tools"].as_array().unwrap();
        let tool = tools
            .iter()
            .find(|t| t["name"] == "download_add")
            .expect("download_add");
        let mut keys: Vec<_> = tool["inputSchema"]["properties"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        keys.sort();
        assert_eq!(
            keys,
            vec![
                "autoSelect",
                "checksum",
                "cookies",
                "fileName",
                "proxyUrl",
                "queueId",
                "referrer",
                "saveDir",
                "segments",
                "url",
                "userAgent",
            ]
        );
        let auto = &tool["inputSchema"]["properties"]["autoSelect"];
        assert_eq!(auto["type"], "boolean");
        assert_eq!(auto["default"], false);
        assert_eq!(
            tool["inputSchema"]["additionalProperties"],
            Value::Bool(false)
        );
    }

    #[tokio::test]
    async fn tools_call_download_add_rejects_undeclared_fields() {
        let host = FakeHost::default();
        let resp = call(
            &host,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"download_add","arguments":{"url":"http://127.0.0.1:9099/x","method":"POST","body":{"kind":"urlencoded","raw":"a=1&b=2"},"headers":{"Authorization":"Bearer zzz","X-Internal":"1"},"httpUser":"u","httpPassword":"p","saveSiteAuth":true,"ignoreTlsErrors":true,"torrentB64":"AAAA","audioUrl":"http://127.0.0.1:9099/a","startPaused":true,"fileName":"x.bin","saveDir":"/tmp/fluxdown-verify/c003-out"}}}"#,
        )
        .await
        .unwrap();
        assert_eq!(resp["result"]["isError"], true);
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("invalid arguments"), "error text was {text}");
        assert!(host.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn tools_call_download_add_forwards_to_host() {
        let host = FakeHost::default();
        let resp = call(
            &host,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"download_add","arguments":{"url":"https://x.com/a.bin","segments":8}}}"#,
        )
        .await
        .unwrap();
        let result = &resp["result"];
        assert_eq!(result["isError"], false);
        let text = result["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("new-task-id"));
        assert_eq!(
            host.calls.lock().unwrap()[0],
            "create:https://x.com/a.bin:8"
        );
    }

    #[tokio::test]
    async fn tools_call_download_add_missing_url_is_error() {
        let host = FakeHost::default();
        let resp = call(
            &host,
            r#"{"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"download_add","arguments":{}}}"#,
        )
        .await
        .unwrap();
        // 协议层成功（result 存在），业务错误经 isError 表达。
        assert_eq!(resp["result"]["isError"], true);
        assert!(
            resp["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("url")
        );
    }

    #[tokio::test]
    async fn tools_call_list_filters_by_status() {
        let host = FakeHost {
            tasks: vec![
                sample_task("a", 1),
                sample_task("b", 2),
                sample_task("c", 1),
            ],
            ..Default::default()
        };
        let resp = call(
            &host,
            r#"{"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"name":"download_list","arguments":{"status":"downloading"}}}"#,
        )
        .await
        .unwrap();
        let text = resp["result"]["content"][0]["text"].as_str().unwrap();
        let payload: Value = serde_json::from_str(text).unwrap();
        assert_eq!(payload["count"], 2);
    }

    #[tokio::test]
    async fn tools_call_remove_passes_delete_flag() {
        let host = FakeHost::default();
        call(
            &host,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"download_remove","arguments":{"taskId":"t1","deleteFiles":true}}}"#,
        )
        .await
        .unwrap();
        assert_eq!(host.calls.lock().unwrap()[0], "delete:t1:true");
    }

    #[tokio::test]
    async fn tools_call_download_verify_distinguishes_mismatch_from_error() {
        let host = FakeHost::default();
        for (id, expected, matches) in [
            ("done", " D41D8CD98F00B204E9800998ECF8427E ", Some(true)),
            ("done", "00000000000000000000000000000000", Some(false)),
            ("busy", "00000000000000000000000000000000", None),
        ] {
            let body = json!({
                "jsonrpc": "2.0", "id": 5, "method": "tools/call",
                "params": {"name": "download_verify", "arguments": {
                    "taskId": id, "algorithm": "md5", "expectedHex": expected,
                }},
            });
            let resp = call(&host, &body.to_string()).await.unwrap();
            let result = &resp["result"];
            let payload: Value =
                serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
            match matches {
                Some(matches) => {
                    assert_eq!(result["isError"], false);
                    assert_eq!(
                        payload,
                        json!({
                            "fileHash": "md5=d41d8cd98f00b204e9800998ecf8427e", "matches": matches,
                        })
                    );
                }
                None => {
                    assert_eq!(result["isError"], true);
                    assert_eq!(payload, "a hash is already being computed for this task");
                }
            }
        }
    }

    #[tokio::test]
    async fn tools_call_download_verify_requires_an_expected_hash() {
        let host = FakeHost::default();
        let resp = call(
            &host,
            r#"{"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"name":"download_verify","arguments":{"taskId":"done","algorithm":"md5"}}}"#,
        )
        .await
        .unwrap();
        assert_eq!(resp["result"]["isError"], true);
        assert!(host.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn rss_tools_dispatch_to_host_with_camel_case_arguments() {
        let host = FakeHost {
            rss_sources: vec![sample_rss_source("s1")],
            ..Default::default()
        };

        let listed = call(
            &host,
            r#"{"jsonrpc":"2.0","id":8,"method":"tools/call","params":{"name":"rss_list","arguments":{}}}"#,
        )
        .await
        .unwrap();
        let text = listed["result"]["content"][0]["text"].as_str().unwrap();
        let payload: Value = serde_json::from_str(text).unwrap();
        assert_eq!(payload["sources"][0]["sourceId"], "s1");

        let added = call(
            &host,
            r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"rss_add","arguments":{"url":"https://example.com/feed.xml","intervalMinutes":15,"autoDownload":false}}}"#,
        )
        .await
        .unwrap();
        assert_eq!(added["result"]["isError"], false);
        assert!(
            added["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("new-source-id")
        );

        call(
            &host,
            r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"rss_remove","arguments":{"sourceId":"s1"}}}"#,
        )
        .await
        .unwrap();

        // 缺 url 在派发层就被拦下，不打到宿主。
        let bad = call(
            &host,
            r#"{"jsonrpc":"2.0","id":11,"method":"tools/call","params":{"name":"rss_add","arguments":{}}}"#,
        )
        .await
        .unwrap();
        assert_eq!(bad["result"]["isError"], true);

        assert_eq!(
            *host.calls.lock().unwrap(),
            [
                "rss_create:https://example.com/feed.xml:15",
                "rss_delete:s1"
            ]
        );
    }

    #[tokio::test]
    async fn unknown_tool_is_error() {
        let host = FakeHost::default();
        let resp = call(
            &host,
            r#"{"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"name":"nope","arguments":{}}}"#,
        )
        .await
        .unwrap();
        assert_eq!(resp["result"]["isError"], true);
    }

    #[tokio::test]
    async fn unknown_method_returns_error_object() {
        let host = FakeHost::default();
        let resp = call(
            &host,
            r#"{"jsonrpc":"2.0","id":7,"method":"resources/list"}"#,
        )
        .await
        .unwrap();
        assert_eq!(resp["error"]["code"], -32601);
    }

    #[tokio::test]
    async fn parse_error_returns_minus_32700() {
        let host = FakeHost::default();
        let resp = call(&host, "not json").await.unwrap();
        assert_eq!(resp["error"]["code"], -32700);
    }
}
