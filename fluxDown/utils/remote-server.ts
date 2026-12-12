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
} from "./native-messaging";

/** remote-server 所需的最小配置（对应 FluxDownSettings 的 remoteUrl/remoteToken 子集） */
export interface RemoteServerConfig {
  /** fluxdown_server 地址，如 http://192.168.1.10:17800（不带尾部斜杠） */
  remoteUrl: string;
  /** 鉴权 token（server 端强制校验，恒非空） */
  remoteToken: string;
  /** Explicit destinations must not forward credentials or request bodies on redirects. */
  rejectRedirects?: boolean;
}

// 下载投递超时：服务端只需入队建任务、无需等待下载完成，但预留网络抖动余量。
const DOWNLOAD_TIMEOUT_MS = 15000;
// ping 探活超时：短超时，用于快速判定远程是否在线（fallback 路由决策 / popup 测试连接）。
const PING_TIMEOUT_MS = 4000;

export const REMOTE_MANAGEMENT_UNAVAILABLE = "remote_management_unavailable";

/** ping 成功时的附加信息（服务端 /ping 返回 {app, version, message: "pong"}） */
export interface RemotePingResult extends ApiResponse {
  app?: string;
  version?: string;
}

interface RemoteDownloadReceipt {
  dispatchedCount: number;
  failedCount: number;
  uncertainCount: number;
  pendingCount?: number;
}

interface RemoteDownloadResult extends ApiResponse {
  data?: RemoteDownloadReceipt;
}

function isCount(value: unknown): value is number {
  return typeof value === "number" && Number.isSafeInteger(value) && value >= 0;
}

function isDownloadReceipt(data: unknown): data is RemoteDownloadReceipt {
  return !!data && typeof data === "object"
    && "dispatchedCount" in data && isCount(data.dispatchedCount)
    && "failedCount" in data && isCount(data.failedCount)
    && "uncertainCount" in data && isCount(data.uncertainCount)
    && (!("pendingCount" in data) || isCount(data.pendingCount));
}

function buildHeaders(cfg: RemoteServerConfig): HeadersInit {
  return {
    "Content-Type": "application/json",
    "X-FluxDown-Client": "extension",
    "X-FluxDown-Token": cfg.remoteToken,
  };
}

/**
 * 统一 POST JSON 请求，把 fetch 异常/HTTP 状态码整形为 ApiResponse。
 *
 * message 前缀约定（供上层字符串匹配，不做本地化——本地化由 popup/dispatch 按
 * 前缀映射到 i18n key）：
 *   - "remote_not_configured"：remoteUrl 为空
 *   - "remote_auth_failed"：HTTP 401/403（token 错误）
 *   - "remote_unreachable"：fetch 抛异常（网络错误/超时/DNS 失败等）
 *   - "remote_bad_response"：回执无法确认（如网关超时或 SSO 反代登录页）
 *   - 其余：服务端业务返回的失败信息（HTTP 状态非 2xx 或 body.success=false）
 */
async function postJson(
  url: string,
  cfg: RemoteServerConfig,
  body: unknown,
  timeoutMs: number,
): Promise<RemoteDownloadResult> {
  if (!cfg.remoteUrl) {
    return { success: false, message: "remote_not_configured" };
  }

  let resp: Response;
  try {
    resp = await fetch(url, {
      method: "POST",
      headers: buildHeaders(cfg),
      body: JSON.stringify(body),
      redirect: cfg.rejectRedirects ? "error" : "follow",
      signal: AbortSignal.timeout(timeoutMs),
    });
  } catch (err) {
    return { success: false, message: `remote_unreachable: ${String(err)}`, delivery: "uncertain" };
  }

  if (resp.status >= 500) {
    // A proxy error can arrive after the download host already accepted the request.
    return { success: false, message: `remote_bad_response: HTTP ${resp.status}`, delivery: "uncertain" };
  }

  if (resp.status === 401 || resp.status === 403) {
    return { success: false, message: "remote_auth_failed" };
  }

  // SSO 反代在会话过期时会 302 到登录页，fetch 跟随后得到 200 text/html；
  // 服务端真实响应恒为 {success,message} JSON，因此只认显式 success===true。
  if (resp.redirected) {
    return { success: false, message: "remote_bad_response: redirected", delivery: "uncertain" };
  }

  const data = await resp.json().catch(() => null) as Record<
    string,
    unknown
  > | null;

  if (!resp.ok) {
    return {
      success: false,
      message:
        typeof data?.message === "string"
          ? data.message
          : `HTTP ${resp.status}`,
    };
  }

  if (data?.success === false && typeof data.message === "string") {
    return { success: false, message: data.message };
  }
  if (data?.success !== true) {
    return { success: false, message: "remote_bad_response: not a FluxDown JSON reply", delivery: "uncertain" };
  }

  const result: RemoteDownloadResult = {
    success: true,
    message: typeof data.message === "string" ? data.message : undefined,
  };
  if (isDownloadReceipt(data.data)) result.data = data.data;
  return result;
}

/** 投递单个下载请求到远程服务器：POST {remoteUrl}/download */
export async function remoteSendDownloadRequest(
  req: DownloadRequest,
  cfg: RemoteServerConfig,
): Promise<RemoteDownloadResult> {
  return postJson(`${cfg.remoteUrl}/download`, cfg, req, DOWNLOAD_TIMEOUT_MS);
}

/** 批量投递下载请求：POST {remoteUrl}/download/batch，body 为 {items:[...]} */
export async function remoteSendBatchDownloadRequest(
  items: BatchDownloadItem[],
  cfg: RemoteServerConfig,
): Promise<RemoteDownloadResult> {
  return postJson(
    `${cfg.remoteUrl}/download/batch`,
    cfg,
    { items },
    DOWNLOAD_TIMEOUT_MS,
  );
}

/** Run independent HTTP units without flooding the remote server. */
async function mapWithConcurrency<T, R>(
  items: T[],
  concurrency: number,
  fn: (item: T) => Promise<R>,
): Promise<R[]> {
  const results = new Array<R>(items.length);
  let next = 0;
  async function worker(): Promise<void> {
    while (next < items.length) {
      const index = next++;
      results[index] = await fn(items[index]);
    }
  }
  await Promise.all(
    Array.from({ length: Math.min(concurrency, items.length) }, () => worker()),
  );
  return results;
}

const TRACK_PAIR_FANOUT_CONCURRENCY = 6;

/**
 * 旧版服务端 /download/batch 把整批 URL 共用「首个非空」的 cookies/referrer/headers，
 * 且丢弃 filename/fileSize/mimeType/method/body/audioUrl。因此只有上下文完全相同、
 * 且不带这些逐条字段的条目才能安全合并为一次批量 POST；其余逐条 POST /download，
 * 避免 A 站的 Cookie/Authorization 被发往批内其他主机。
 */
function batchContextKey(item: BatchDownloadItem): string | null {
  if (
    item.audioUrl ||
    item.filename ||
    item.mimeType ||
    item.method ||
    item.body ||
    item.routingHints ||
    (item.fileSize !== undefined && item.fileSize !== 0)
  ) {
    return null;
  }
  return JSON.stringify([
    item.cookies ?? "",
    item.referrer ?? "",
    item.saveDir ?? "",
    Object.entries(item.headers ?? {}).sort(([a], [b]) => (a < b ? -1 : 1)),
  ]);
}

export async function remoteSendBatchPreservingAudio(
  items: BatchDownloadItem[],
  cfg: RemoteServerConfig,
): Promise<RemoteDownloadResult> {
  const groups = new Map<string, BatchDownloadItem[]>();
  const singles: BatchDownloadItem[] = [];
  for (const item of items) {
    const key = batchContextKey(item);
    if (key === null) {
      singles.push(item);
      continue;
    }
    const group = groups.get(key);
    if (group) group.push(item);
    else groups.set(key, [item]);
  }
  const units: Array<{ size: number; run: () => Promise<RemoteDownloadResult> }> = [];
  for (const group of groups.values()) {
    if (group.length === 1) singles.push(group[0]);
    else
      units.push({
        size: group.length,
        run: () => remoteSendBatchDownloadRequest(group, cfg),
      });
  }
  for (const item of singles) {
    units.push({ size: 1, run: () => remoteSendDownloadRequest(item, cfg) });
  }

  const results = await mapWithConcurrency(
    units,
    TRACK_PAIR_FANOUT_CONCURRENCY,
    (unit) => unit.run(),
  );
  // Preserve stable error prefixes and the receipt for a single HTTP unit.
  if (results.length === 1) return results[0];

  // Acknowledged units must not be retried, even if every item has a terminal
  // issue. Missing HTTP acknowledgments still count toward the delivery warning
  // in a partially acknowledged batch.
  let acknowledged = 0;
  let hasReceipt = false;
  const receipt: RemoteDownloadReceipt = {
    dispatchedCount: 0,
    failedCount: 0,
    uncertainCount: 0,
  };
  for (const [i, result] of results.entries()) {
    const size = units[i].size;
    if (!result.success) {
      hasReceipt = true;
      if (result.delivery === "uncertain") {
        receipt.uncertainCount += size;
      } else {
        receipt.failedCount += size;
      }
      continue;
    }
    acknowledged += size;
    if (result.data) {
      hasReceipt = true;
      receipt.dispatchedCount += result.data.dispatchedCount;
      receipt.failedCount += result.data.failedCount;
      receipt.uncertainCount += result.data.uncertainCount;
      if (result.data.pendingCount) receipt.pendingCount = (receipt.pendingCount ?? 0) + result.data.pendingCount;
    }
  }

  if (acknowledged === 0 && receipt.uncertainCount === 0) {
    return { success: false, message: `Batch failed: ${results[0]?.message ?? "All items failed"}` };
  }
  const total = items.length;
  const failed = total - acknowledged;
  return {
    success: true,
    message: acknowledged === 0
      ? "delivery could not be confirmed"
      : failed > 0
        ? `${acknowledged}/${total} items sent (${failed} failed)`
        : `${acknowledged} items sent`,
    ...(hasReceipt && { data: receipt }),
  };
}

type RemoteTask = Omit<import("./native-messaging").TaskBrief, "speed">;

async function taskRequest(cfg: RemoteServerConfig, method: "GET" | "DELETE", suffix = "") {
  const response = await fetch(`${cfg.remoteUrl}/api/v1/tasks${suffix}`, {
    method,
    headers: buildHeaders(cfg),
    redirect: "error",
    credentials: "omit",
    signal: AbortSignal.timeout(DOWNLOAD_TIMEOUT_MS),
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
