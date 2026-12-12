/**
 * 第一层：webRequest 缓存。
 * 请求认证信息与导航事务按 webRequest 的 requestId 隔离，即使多个标签页请求同一个 URL。
 */
import { browser } from "wxt/browser";
import type { Browser } from "wxt/browser";
import { logWarn } from "@/utils/error-log";
import { carryAcrossRedirect, lookupRequestRecord, recordCapturedRequest } from "./request-record";
import type { CapturedBody, RequestRecordCache } from "./request-record";

interface RequestHeaders {
  cookies?: string;
  headers: Record<string, string>;
  referrer?: string;
  tabId: number;
  method: string;
  downloadCandidate: boolean;
  ts: number;
  navigationPreload: boolean;
}

export interface BrowserRequestContext {
  contextUnknown?: true;
  cookies?: string;
  headers?: Record<string, string>;
  tabId?: number;
  method?: string;
  body?: CapturedBody;
}

const requestHeaderCache = new Map<string, Map<string, RequestHeaders>>();
const requestRecordCache: RequestRecordCache = new Map();
const lastNonGetRequest = new Map<string, number>();
const CACHE_TTL_MS = 60_000;

const requestKey = (requestId: string, url: string) => `${requestId}\u0000${url}`;

function recentHeaders(url: string, requestId: string): RequestHeaders | undefined {
  const entry = requestHeaderCache.get(url)?.get(requestId);
  return entry && Date.now() - entry.ts <= CACHE_TTL_MS ? entry : undefined;
}
// ArrayBuffer → base64 字符串（chrome.webRequest 抓到的 raw body 是 ArrayBuffer）。
function arrayBufferToBase64(buffer: ArrayBuffer): string {
  const bytes = new Uint8Array(buffer);
  let binary = "";
  // 分块处理，避免对超大 body 触发 String.fromCharCode 栈溢出
  const chunk = 0x8000;
  for (let i = 0; i < bytes.length; i += chunk) {
    const slice = bytes.subarray(i, Math.min(i + chunk, bytes.length));
    binary += String.fromCharCode(...slice);
  }
  return btoa(binary);
}

// 仅当 method 非 GET 或带有 body 时才有捕获价值——单纯的 GET 请求与现有
// URL 重发逻辑等价，缓存它会无谓占用内存。
//
// OPTIONS 必须排除：跨域下载 API（飞书云盘等）的浏览器 CORS 预检会先对
// 同一 URL 发一个 OPTIONS，紧随其后的真实 GET 因"无捕获价值"不会写缓存，
// 于是 OPTIONS 记录留存下来被 lookupRequestRecord 命中，App 端一比一回放
// OPTIONS → 服务器返回 404/HTML，且非 GET 请求被引擎强制单线程下载。
// 预检请求本身永远不可能触发下载，捕获它只有害处。
function shouldCaptureRequest(
  details: Browser.webRequest.OnBeforeRequestDetails,
): boolean {
  if (details.method === "OPTIONS") return false;
  if (details.method !== "GET" && details.method !== "HEAD") return true;
  if (details.requestBody && (details.requestBody.formData || details.requestBody.raw)) {
    return true;
  }
  return false;
}

// 表单 POST 体通常只有几 KB；超过此上限的 raw 体不缓存。
const MAX_CAPTURED_RAW_BODY_BYTES = 1024 * 1024;

function captureBody(
  details: Browser.webRequest.OnBeforeRequestDetails,
): CapturedBody | undefined {
  const body = details.requestBody;
  if (!body) return undefined;
  if (body.formData && Object.keys(body.formData).length > 0) {
    const fields: Record<string, string[]> = {};
    for (const [name, values] of Object.entries(body.formData)) {
      fields[name] = values.filter((v): v is string => typeof v === "string");
    }
    return { kind: "formData", fields };
  }
  if (body.raw && body.raw.length > 0) {
    // 只取首块 raw bytes——多块拼接对常见 form-urlencoded / JSON POST 不必要
    const part = body.raw[0];
    if (part?.bytes && part.bytes.byteLength <= MAX_CAPTURED_RAW_BODY_BYTES) {
      return {
        kind: "raw",
        bytesB64: arrayBufferToBase64(part.bytes),
        // chrome.webRequest 不直接暴露 Content-Type，留给后续 header 配对
      };
    }
  }
  return undefined;
}

function onBeforeRequestHandler(
  details: Browser.webRequest.OnBeforeRequestDetails,
): Browser.webRequest.BlockingResponse | undefined {
  const key = requestKey(details.requestId, details.url);
  if (shouldCaptureRequest(details)) {
    const now = Date.now();
    recordCapturedRequest(requestRecordCache, key, details.method, captureBody(details), now);
    if (details.method !== "GET" && details.method !== "HEAD") lastNonGetRequest.set(details.url, now);
  } else if (details.method === "GET" || details.method === "HEAD") {
    requestRecordCache.delete(key);
  }
  return undefined;
}

function onBeforeRedirectHandler(details: Browser.webRequest.OnBeforeRedirectDetails): void {
  if (details.statusCode !== 307 && details.statusCode !== 308) return;
  const target = requestKey(details.requestId, details.redirectUrl);
  const now = Date.now();
  carryAcrossRedirect(requestRecordCache, requestKey(details.requestId, details.url), target, details.statusCode, now);
  const retained = requestRecordCache.get(target);
  if (retained && retained.method !== "GET" && retained.method !== "HEAD") {
    lastNonGetRequest.set(details.redirectUrl, now);
  }
}

function onSendHeadersHandler(
  details: Browser.webRequest.OnSendHeadersDetails,
  withExtraHeaders: boolean,
) {
  if (!details.requestHeaders || details.method === "OPTIONS") return;
  const headers: Record<string, string> = {};
  let cookies = withExtraHeaders ? "" : undefined;
  let referrer: string | undefined;
  let navigationPreload = false;
  for (const h of details.requestHeaders) {
    if (h.name && h.value) {
      headers[h.name] = h.value;
      const name = h.name.toLowerCase();
      if (name === "cookie") {
        cookies = h.value;
      } else if (name === "referer") {
        referrer = h.value;
      } else if (name === "service-worker-navigation-preload") {
        navigationPreload = true;
      }
    }
  }
  let entries = requestHeaderCache.get(details.url);
  if (!entries) requestHeaderCache.set(details.url, (entries = new Map()));
  // A redirect can revisit a URL under the same request ID.
  entries.delete(details.requestId);
  entries.set(details.requestId, {
    cookies, headers, referrer, tabId: details.tabId, method: details.method,
    downloadCandidate: details.type === "main_frame" || details.type === "sub_frame" || details.type === "other",
    ts: Date.now(), navigationPreload,
  });
}

/**
 * 该 URL 近 60 s 内是否真的发往过网络（含页面 SW 直通 `fetch(event.request)`）。
 * SW 导航预载不算：SW 可以弃用预载结果、在浏览器内自行合成响应。
 */
export function sawNetworkRequest(url: string): boolean {
  const entries = requestHeaderCache.get(url);
  if (!entries) return false;
  let latest: RequestHeaders | undefined;
  for (const entry of entries.values()) latest = entry;
  return latest !== undefined && Date.now() - latest.ts <= CACHE_TTL_MS && !latest.navigationPreload;
}

/** Only a reason not to cancel an uncorrelated browser download, never replay metadata. */
export function mayBeNonGetDownload(url: string): boolean {
  return Date.now() - (lastNonGetRequest.get(url) ?? -Infinity) <= CACHE_TTL_MS;
}

/** DownloadItem has no standard webRequest ID. Use only a unique observed source match. */
export function matchInterceptRequest(
  url: string,
  originalUrl: string | undefined,
  referrer: string | undefined,
  tabId?: number,
): BrowserRequestContext | undefined {
  const scoped = tabId !== undefined && tabId >= 0;
  if (!scoped && !referrer) return undefined;

  let matched: string | undefined;
  const now = Date.now();
  for (const candidateUrl of originalUrl && originalUrl !== url ? [url, originalUrl] : [url]) {
    const entries = requestHeaderCache.get(candidateUrl);
    if (!entries) continue;
    for (const [requestId, entry] of entries) {
      if (!entry.downloadCandidate || entry.navigationPreload || now - entry.ts > CACHE_TTL_MS) continue;
      if (scoped && entry.tabId !== tabId) continue;
      if (referrer && entry.referrer !== referrer) continue;
      if (matched !== undefined && matched !== requestId) return undefined;
      matched = requestId;
    }
  }
  return matched === undefined ? undefined : captureRequest(matched, url, originalUrl);
}

export function captureRequest(requestId: string, url: string, fallbackUrl?: string): BrowserRequestContext {
  const exact = recentHeaders(url, requestId);
  const source = exact ?? (fallbackUrl ? recentHeaders(fallbackUrl, requestId) : undefined);
  const key = requestKey(requestId, url);
  const entry = requestRecordCache.get(key);
  const record = entry && Date.now() - entry.ts <= CACHE_TTL_MS ? lookupRequestRecord(requestRecordCache, key) : undefined;
  const method = record?.method ?? (exact?.method !== "GET" && exact?.method !== "HEAD" ? exact?.method : undefined);
  return {
    ...extractAuthFromCache(requestId, url, fallbackUrl),
    method,
    body: record?.body,
    tabId: source && source.tabId >= 0 ? source.tabId : undefined,
    contextUnknown: exact ? undefined : true,
  };
}

// === 认证信息提取辅助 ===

/**
 * 浏览器内部头黑名单 — IDM/NDM 策略：只跳过连接管理和已单独处理的头，
 * 其余（Accept、Sec-Fetch-*、Accept-Language 等）全部原样传递给 FluxDown。
 *
 * 许多站点（如 ctbpsp.com）的服务器会检查 Sec-Fetch-Dest / Sec-Fetch-Mode /
 * Accept / Accept-Language 等头来判断请求是否来自真实的浏览器导航。
 * 缺少这些头会导致服务器返回 HTML 错误页面而非实际文件。
 */
export const SKIP_HEADERS = new Set([
  "cookie", // 已单独提取为 cookieString 字段
  "host", // 由 URL 决定，reqwest 自动设置
  "connection", // HTTP 连接管理，reqwest 自动处理
  "content-length", // 请求体相关，GET 请求无需
  "accept-encoding", // reqwest 自动处理压缩（gzip/deflate/brotli），传了会重复解压
  "range", // 播放器 seek 产生的分段 Range，透传会与下载引擎自管的分段/续传冲突（B站 .m4s 音频轨 416）
  "if-range", // 与 Range 配套的条件头，同样不应透传
]);

// 仅允许以下协商与 Fetch 元数据请求头跨源回退。
const CROSS_ORIGIN_FALLBACK_HEADERS = [
  "accept",
  "accept-language",
  "user-agent",
  "sec-fetch-dest",
  "sec-fetch-mode",
  "sec-fetch-site",
  "sec-fetch-user",
];

/** 缺少 User-Agent 时补上浏览器真实 UA；所有下载路径共用。 */
export function withBrowserUserAgent(
  headers: Record<string, string>,
): Record<string, string> | undefined {
  const merged = Object.keys(headers).some(
    (k) => k.toLowerCase() === "user-agent",
  )
    ? headers
    : { ...headers, "User-Agent": navigator.userAgent };
  return Object.keys(merged).length > 0 ? merged : undefined;
}

/**
 * 从同一 webRequest 的请求头提取认证信息（Cookie + 自定义头）。
 */
export function extractAuthFromCache(
  requestId: string,
  url: string,
  fallbackUrl?: string,
): {
  cookies: string | undefined;
  headers: Record<string, string> | undefined;
} {
  let cached = recentHeaders(url, requestId);
  let crossOriginFallback = false;
  if (!cached && fallbackUrl && fallbackUrl !== url) {
    try {
      const target = new URL(url);
      const source = new URL(fallbackUrl);
      if (
        (target.protocol === "http:" || target.protocol === "https:") &&
        (source.protocol === "http:" || source.protocol === "https:")
      ) {
        cached = recentHeaders(fallbackUrl, requestId);
        crossOriginFallback = target.origin !== source.origin;
      }
    } catch {
      // 无效 URL 不参与回退。
    }
  }
  if (!cached) return { cookies: undefined, headers: undefined };

  const cookies = crossOriginFallback ? undefined : cached.cookies;
  const filtered: Record<string, string> = {};
  for (const [name, value] of Object.entries(cached.headers)) {
    const lowerName = name.toLowerCase();
    if (
      crossOriginFallback
        ? CROSS_ORIGIN_FALLBACK_HEADERS.includes(lowerName)
        : !SKIP_HEADERS.has(lowerName)
    ) {
      filtered[name] = value;
    }
  }
  const headers = Object.keys(filtered).length > 0 ? filtered : undefined;
  return { cookies, headers };
}

/** 同步注册 webRequest 监听与周期清理；由 startBackground 调用一次。 */
export function installRequestCache(): void {
  try {
    // 只有导航（表单 POST 触发下载）才可能产生下载项；XHR/fetch 的请求体
    // （上传分块、埋点）捕获后永远用不上，却要做 O(body) 的复制与 base64。
    browser.webRequest.onBeforeRequest.addListener(
      onBeforeRequestHandler as any,
      { urls: ["<all_urls>"], types: ["main_frame", "sub_frame"] },
      ["requestBody"] as any,
    );
    console.log(
      "[FluxDown] webRequest.onBeforeRequest listener registered (with requestBody)",
    );
  } catch (e) {
    logWarn(
      "[FluxDown] Failed to register onBeforeRequest listener:",
      e,
    );
  }

  try {
    browser.webRequest.onBeforeRedirect.addListener(onBeforeRedirectHandler, {
      urls: ["<all_urls>"],
      types: ["main_frame", "sub_frame"],
    });
  } catch (e) {
    logWarn("[FluxDown] Failed to register onBeforeRedirect listener:", e);
  }

  // requestRecordCache 周期清理（与 requestHeaderCache 同步策略）
  setInterval(() => {
    const now = Date.now();
    for (const [k, rec] of requestRecordCache) {
      if (now - rec.ts > CACHE_TTL_MS) {
        requestRecordCache.delete(k);
      }
    }
    for (const [url, ts] of lastNonGetRequest) {
      if (now - ts > CACHE_TTL_MS) lastNonGetRequest.delete(url);
    }
    if (requestRecordCache.size > 500) {
      const excess = requestRecordCache.size - 400;
      let deleted = 0;
      for (const k of requestRecordCache.keys()) {
        if (deleted >= excess) break;
        requestRecordCache.delete(k);
        deleted++;
      }
    }
  }, 30_000);

  // 只缓存可能产生下载 / 嗅探资源的请求类型：图片、脚本、样式、字体等占页面请求的绝大多数，
  // 带 extraHeaders 的监听会让浏览器为每个命中的请求多走一次请求头回调，且下载从不经由这些类型。
  const sendHeadersFilter: Browser.webRequest.RequestFilter = {
    urls: ["<all_urls>"],
    types: ["main_frame", "sub_frame", "xmlhttprequest", "media", "object", "other"],
  };
  const sendHeadersOpts: Browser.webRequest.OnSendHeadersOptions[] | ("requestHeaders" | "extraHeaders")[] = ["requestHeaders"];
  try {
    // 先尝试带 extraHeaders（Chrome MV3），失败则降级（Firefox）
    browser.webRequest.onSendHeaders.addListener(
      (details) => onSendHeadersHandler(details, true),
      sendHeadersFilter,
      [...sendHeadersOpts, "extraHeaders"] as ("requestHeaders" | "extraHeaders")[],
    );
    console.log(
      "[FluxDown] webRequest.onSendHeaders listener registered (with extraHeaders)",
    );
  } catch {
    try {
      browser.webRequest.onSendHeaders.addListener(
        (details) => onSendHeadersHandler(details, false),
        sendHeadersFilter,
        sendHeadersOpts,
      );
      console.log(
        "[FluxDown] webRequest.onSendHeaders listener registered (without extraHeaders)",
      );
    } catch (e) {
      logWarn(
        "[FluxDown] Failed to register webRequest.onSendHeaders listener:",
        e,
      );
    }
  }

  // Bug R2-8 修复：将 requestHeaderCache 清理从"每次请求时全量遍历"改为周期性清理。
  // 高流量页面（如视频网站）每秒可能触发数百次 onSendHeaders，之前每次都 O(n) 遍历会造成性能问题。
  setInterval(() => {
    const now = Date.now();
    let count = 0;
    for (const [url, entries] of requestHeaderCache) {
      for (const [id, entry] of entries) {
        if (now - entry.ts > CACHE_TTL_MS) entries.delete(id);
      }
      if (entries.size === 0) requestHeaderCache.delete(url);
      count += entries.size;
    }
    if (count > 1000) {
      for (const [url, entries] of requestHeaderCache) {
        requestHeaderCache.delete(url);
        count -= entries.size;
        if (count <= 800) break;
      }
    }
  }, 30_000); // 每 30 秒清理一次，远低于 60 秒有效期
}
