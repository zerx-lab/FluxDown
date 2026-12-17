/**
 * 远程下载源 HTTP 客户端
 *
 * 通信链路：
 *   Browser Extension (background / popup)
 *     <-> fetch() HTTP/JSON（X-FluxDown-Token 鉴权）
 *   fluxdown_server（headless 下载服务，与桌面 App 并列的第二条投递通道）
 *
 * 设计决策：
 *   - payload 直接复用 native-messaging.ts 的 DownloadRequest / BatchDownloadItem
 *     类型（import type）——与 NMH wire 契约完全一致，服务端按同一套字段解析，
 *     本文件不重新定义、不做字段转换。
 *   - 返回值统一整形为与 NMH 同形的 ApiResponse，失败时 message 用稳定前缀
 *     区分"鉴权失败"（remote_auth_failed）与"网络不可达"（remote_unreachable /
 *     remote_not_configured），供 dispatch 层的路由判定与 popup 的错误文案复用。
 *   - 用 AbortSignal.timeout 做请求级超时，不依赖调用方自行 race。
 */

import type {
  ApiResponse,
  DownloadRequest,
  BatchDownloadItem,
  ResolvePreviewRequest,
} from "./native-messaging";
import { captureReceipt, hasUnknownCaptureOutcome } from "./nmh-shared";

/** remote-server 所需的最小配置（对应 FluxDownSettings 的 remoteUrl/remoteToken 子集） */
export interface RemoteServerConfig {
  /** fluxdown_server 地址，如 http://192.168.1.10:17800（不带尾部斜杠） */
  remoteUrl: string;
  /** 鉴权 token（server 端强制校验，恒非空） */
  remoteToken: string;
  /** Do not follow redirects on credentialed admissions or verification requests. */
  rejectRedirects?: boolean;
}

// 等待 agent 最多 24 秒的投递回执，并为网络传输留出余量。
const ADMISSION_TIMEOUT_MS = 35_000;
const MANAGEMENT_TIMEOUT_MS = 15_000;
// ping 探活超时：短超时，用于快速判定远程是否在线（fallback 路由决策 / popup 测试连接）。
const PING_TIMEOUT_MS = 4000;

export const REMOTE_MANAGEMENT_UNAVAILABLE = "remote_management_unavailable";

/** ping 成功时的附加信息（服务端 /ping 返回 {app, version, message: "pong"}） */
export interface RemotePingResult extends ApiResponse {
  app?: string;
  version?: string;
}

function buildHeaders(cfg: RemoteServerConfig): HeadersInit {
  return {
    "Content-Type": "application/json",
    "X-FluxDown-Client": "extension",
    "X-FluxDown-Token": cfg.remoteToken,
  };
}

function postFailure(message: string, deliveryUncertain: boolean): ApiResponse {
  return deliveryUncertain
    ? { success: false, message, deliveryUncertain: true }
    : { success: false, message };
}

/**
 * 统一 POST JSON 请求，把 fetch 异常/HTTP 状态码整形为 ApiResponse。
 *
 * message 前缀约定（供上层字符串匹配，不做本地化——本地化由 popup/dispatch 按
 * 前缀映射到 i18n key）：
 *   - "remote_not_configured"：remoteUrl 为空
 *   - "remote_auth_failed"：HTTP 401/403（token 错误）
 *   - "remote_unreachable"：fetch 抛异常（网络错误/超时/DNS 失败等）
 *   - "remote_bad_response"：2xx 但不是 FluxDown 的 JSON 应答（如 SSO 反代登录页）
 *   - 其余：服务端业务返回的失败信息（HTTP 状态非 2xx 或 body.success=false）
 */
async function postJson(
  url: string,
  cfg: RemoteServerConfig,
  body: unknown,
  captureItems?: number,
): Promise<ApiResponse> {
  if (!cfg.remoteUrl) {
    return { success: false, message: "remote_not_configured" };
  }

  const isAdmission = captureItems !== undefined;
  let resp: Response;
  try {
    resp = await fetch(url, {
      method: "POST",
      headers: buildHeaders(cfg),
      body: JSON.stringify(body),
      redirect: "error",
      signal: AbortSignal.timeout(isAdmission ? ADMISSION_TIMEOUT_MS : PING_TIMEOUT_MS),
    });
  } catch (err) {
    return postFailure(`remote_unreachable: ${String(err)}`, isAdmission);
  }

  // A response from a redirect target cannot prove the original refused the
  // download, even when the new response is a 401/403.
  if (resp.redirected) {
    return postFailure("remote_bad_response: redirected", isAdmission);
  }

  const reply = await resp.json().catch(() => null) as Record<string, unknown> | null;
  const receipt = isAdmission ? captureReceipt(reply?.data) : undefined;
  const uncertain = isAdmission && hasUnknownCaptureOutcome(reply?.data, receipt);

  if (!resp.ok || reply?.success !== true) {
    const authRefusal = resp.status === 401 || resp.status === 403;
    // A silent capture can fail with HTTP 503 after attempting part of a
    // submission. Only a receipt accounting for the entire request resolves it.
    const failedReceipt = resp.status === 503 && reply?.success === false && receipt &&
        receipt.rejected + receipt.unknown > 0 &&
        receipt.accepted + receipt.rejected + receipt.unknown + receipt.unattempted === captureItems
      ? receipt : undefined;
    // Without a complete receipt, retain the legacy pre-admission markers.
    const refused = reply?.success === false && (
      (resp.status === 503 && (reply.code === "queue_full" || reply.code === "capture_not_admitted")) ||
      (reply.code === "capture_rejected" && (authRefusal || resp.status === 400 || resp.status === 404))
    );
    const message = authRefusal
      ? "remote_auth_failed"
      : typeof reply?.message === "string"
        ? reply.message
        : resp.ok ? "remote_bad_response: not a FluxDown JSON reply" : `HTTP ${resp.status}`;
    return {
      ...postFailure(message, uncertain || (isAdmission && !refused && !failedReceipt)),
      ...(failedReceipt ? {
        captureReceipt: failedReceipt,
        unsafeToReplay: failedReceipt.accepted > 0 ? true : failedReceipt.unsafeToReplay,
      } : {}),
      ...(reply?.data !== undefined ? { data: reply.data } : {}),
    };
  }

  return {
    success: true,
    ...(receipt ? { captureReceipt: receipt } : {}),
    ...(uncertain ? { deliveryUncertain: true } : {}),
    message: typeof reply.message === "string" ? reply.message : undefined,
    data: reply.data,
  };
}

/** 投递单个下载请求到远程服务器：POST {remoteUrl}/download */
export async function remoteSendDownloadRequest(
  req: DownloadRequest,
  cfg: RemoteServerConfig,
): Promise<ApiResponse> {
  return postJson(`${cfg.remoteUrl}/download`, cfg, req, 1);
}

/** 批量投递下载请求：POST {remoteUrl}/download/batch，body 为 {items:[...]} */
export async function remoteSendBatchDownloadRequest(
  items: BatchDownloadItem[],
  cfg: RemoteServerConfig,
): Promise<ApiResponse> {
  return postJson(`${cfg.remoteUrl}/download/batch`, cfg, { items }, items.length);
}

/** Poll the HTTP server that admitted the capture, using its takeover credentials. */
export async function remoteCaptureStatus(
  transactionIds: string[],
  cfg: RemoteServerConfig,
): Promise<ApiResponse> {
  return postJson(`${cfg.remoteUrl}/download/status`, cfg, { transactionIds });
}

/** Management API preview returns a manifest, not a download receipt. */
export async function remoteResolvePreview(req: ResolvePreviewRequest, cfg: RemoteServerConfig, timeoutMs: number): Promise<unknown> {
  const response = await fetch(`${cfg.remoteUrl.trim()}/api/v1/resolve/preview`, {
    method: "POST",
    headers: buildHeaders(cfg),
    body: JSON.stringify(req),
    redirect: "error",
    credentials: "omit",
    signal: AbortSignal.timeout(timeoutMs),
  });
  return response.ok ? response.json() : null;
}

type RemoteTask = Omit<import("./native-messaging").TaskBrief, "speed">;

async function taskRequest(cfg: RemoteServerConfig, method: "GET" | "DELETE", suffix = "") {
  const response = await fetch(`${cfg.remoteUrl}/api/v1/tasks${suffix}`, {
    method,
    headers: buildHeaders(cfg),
    redirect: "error",
    credentials: "omit",
    signal: AbortSignal.timeout(MANAGEMENT_TIMEOUT_MS),
  });
  if (method === "GET" && response.status === 404) {
    throw new Error(REMOTE_MANAGEMENT_UNAVAILABLE);
  }
  if (!response.ok) throw new Error(`HTTP ${response.status}`);
  try {
    return await response.json();
  } catch {
    // 反代回退到 SPA 页面（200 HTML）：管理 API 实际不可达。
    if (method === "GET") throw new Error(REMOTE_MANAGEMENT_UNAVAILABLE);
    throw new Error("Invalid response");
  }
}

export async function remoteListTasks(cfg: RemoteServerConfig): Promise<RemoteTask[]> {
  const data: unknown = await taskRequest(cfg, "GET");
  if (!Array.isArray(data)) throw new Error("Invalid task list");
  return data.map(({ taskId, fileName, status, downloadedBytes, totalBytes, errorMessage, createdAt, fileMissing }: RemoteTask) => ({
    taskId, fileName, status, downloadedBytes, totalBytes, errorMessage, createdAt, fileMissing,
  }));
}

export async function remoteRemoveTask(cfg: RemoteServerConfig, taskId: string): Promise<boolean> {
  if (!taskId || taskId === "." || taskId === "..") return false;
  const data = await taskRequest(cfg, "DELETE", `/${encodeURIComponent(taskId)}?deleteFiles=false`);
  return data?.success === true;
}

/**
 * 探活：GET {remoteUrl}/ping（无鉴权，200 即在线）。
 * 用于 fallback 模式的可用性判定与 popup「测试连接」按钮。
 */
export async function remotePing(
  cfg: RemoteServerConfig,
  signal?: AbortSignal,
): Promise<RemotePingResult> {
  if (!cfg.remoteUrl) {
    return { success: false, message: "remote_not_configured" };
  }

  let resp: Response;
  try {
    resp = await fetch(`${cfg.remoteUrl}/ping`, {
      method: "GET",
      signal: signal ?? AbortSignal.timeout(PING_TIMEOUT_MS),
    });
  } catch (err) {
    return { success: false, message: `remote_unreachable: ${String(err)}` };
  }

  if (resp.status === 401 || resp.status === 403) {
    return { success: false, message: "remote_auth_failed" };
  }

  if (!resp.ok) {
    return { success: false, message: `HTTP ${resp.status}` };
  }

  const data = await resp.json().catch(() => ({}) as Record<string, unknown>);
  return {
    success: true,
    message: typeof data?.message === "string" ? data.message : undefined,
    app: typeof data?.app === "string" ? data.app : undefined,
    version: typeof data?.version === "string" ? data.version : undefined,
  };
}

/**
 * 连接验证：/ping 探活 + 带 token 请求 `GET {remoteUrl}/api/v1/info` 校验鉴权。
 *
 * /ping 无鉴权，token 填错也会 200——只用它做「测试连接」会误报成功。
 * /api/v1/info 的 401/403 表示鉴权失败。404 时只能确认宿主在线：
 * 保留独立的下载接管路径，同时告知调用方无法验证管理 API 和访问密钥。
 * 用于 popup/options 的「测试连接」与远程模式解锁（settings.remoteVerified）。
 */
export async function remoteVerify(
  cfg: RemoteServerConfig,
): Promise<RemotePingResult> {
  // 两步验证共用 4 秒截止时间，自动补验不会叠加两个完整的网络超时。
  const signal = AbortSignal.timeout(PING_TIMEOUT_MS);
  const ping = await remotePing(cfg, signal);
  if (!ping.success) return ping;

  let resp: Response;
  try {
    resp = await fetch(`${cfg.remoteUrl}/api/v1/info`, {
      method: "GET",
      headers: buildHeaders(cfg),
      redirect: cfg.rejectRedirects ? "error" : "follow",
      signal,
    });
  } catch (err) {
    return { success: false, message: `remote_unreachable: ${String(err)}` };
  }

  if (resp.status === 401 || resp.status === 403) {
    return { success: false, message: "remote_auth_failed" };
  }
  // 管理 API 的 404 / 5xx / 429 / 反代错误只说明无法验证，不得封掉独立的下载接管。
  if (!resp.ok) {
    return { ...ping, message: REMOTE_MANAGEMENT_UNAVAILABLE };
  }
  // 反代把 /api/v1/ 回退到 SPA 页面时是 200 HTML，同样视为管理 API 不可用。
  try {
    await resp.json();
  } catch {
    return { ...ping, message: REMOTE_MANAGEMENT_UNAVAILABLE };
  }
  return ping;
}
