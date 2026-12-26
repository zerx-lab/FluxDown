/**
 * 第一层：webRequest 缓存。
 * - 嗅探响应匹配请求 ID 和原始 URL；没有响应 ID 的清单正文按标签页、帧和文档匹配。
 * - 自动接管使用同一请求 ID 的 method、正文标记和实际请求头；不保存请求正文。
 */
import { browser } from "wxt/browser";
import type { Browser } from "wxt/browser";
import { logWarn } from "@/utils/error-log";
import { readDispositionHeader } from "@/utils/filename";
import type { DispositionHeader } from "@/utils/filename";
import { getTabPageUrl } from "./tab-state";
import { RequestRecordCache } from "./request-record";
import { RequestHeaderCache } from "./request-headers";
import type { CapturedRequestHeaders, RequestRecord, RequestScope } from "./request-record";
import { browserDownloadSource } from "./browser-download-source";
import { downloadNameHints } from "./download-name-hints";
import { peekCachedSettings } from "./settings-cache";

// 请求头缓存（Cookie / Authorization）；兼作「该 URL 确有网络请求」的证据（见 sawNetworkRequest）。
export const requestHeaderCache = new RequestHeaderCache();

export const requestRecordCache = new RequestRecordCache(import.meta.env.FIREFOX);
const downloadRequestTypes = new Set<Browser.webRequest.OnSendHeadersDetails["type"]>(["main_frame", "sub_frame", "other"]);
let observesRedirects = false;

function observeRequest(details: Browser.webRequest.OnBeforeRequestDetails): void {
  const pageUrl = getTabPageUrl(details.tabId);
  browserDownloadSource.beginRequest(details, pageUrl);
  const other = details.type === "other";
  if (observesRedirects && details.method === "GET" && details.tabId >= 0 &&
      (details.type === "main_frame" || (other && details.frameId === 0))) {
    const { originUrl, documentUrl, initiator } = details as typeof details & {
      originUrl?: string;
      documentUrl?: string;
      initiator?: string;
    };
    downloadNameHints.beginNavigation(
      details.requestId, details.tabId, details.url, pageUrl, originUrl || documentUrl, initiator, other,
    );
  }
}

function onBeforeRequestHandler(
  details: Browser.webRequest.OnBeforeRequestDetails,
  captureActive: boolean,
): Browser.webRequest.BlockingResponse | undefined {
  if (details.method !== "OPTIONS") {
    if (captureActive) observeRequest(details);
    const body = details.requestBody;
    // The browser can deliver this event before cached tab state is restored.
    const sourcePageUrl = getTabPageUrl(details.tabId) ||
      ("originUrl" in details && typeof details.originUrl === "string" ? details.originUrl : undefined) ||
      ("initiator" in details && typeof details.initiator === "string" && details.initiator !== "null" ? details.initiator : undefined);
    requestRecordCache.record(
      details.requestId,
      details.url,
      details.method,
      body?.formData || body?.raw || body?.error ? true : undefined,
      Date.now(),
      details.timeStamp,
      sourcePageUrl || undefined,
    );
  }
  return undefined;
}

function onBeforeRedirectHandler(
  details: Browser.webRequest.OnBeforeRedirectDetails,
  captureActive: boolean,
): void {
  if (captureActive) {
    browserDownloadSource.observeRedirect(details, details.redirectUrl);
    if (details.tabId >= 0 && (details.type === "main_frame" ||
        (details.type === "other" && details.frameId === 0 && details.method === "GET"))) {
      downloadNameHints.observeRedirect(details.requestId);
    }
  }
  requestRecordCache.redirect(
    details.requestId,
    details.url,
    details.redirectUrl,
    details.method,
    details.statusCode,
    Date.now(),
  );
}

function onDownloadResponse(details: Browser.webRequest.OnHeadersReceivedDetails): undefined {
  if (details.statusCode < 200 || details.statusCode >= 300) return;
  let mime: string | undefined;
  let contentLength: number | undefined;
  let contentRange: string | undefined;
  let disposition: DispositionHeader | undefined;
  for (const header of details.responseHeaders ?? []) {
    switch (header.name.toLowerCase()) {
      case "content-type":
        mime = header.value?.split(";", 1)[0].trim().toLowerCase();
        break;
      case "content-length":
        contentLength = Number.parseInt(header.value ?? "", 10) || undefined;
        break;
      case "content-range":
        contentRange = header.value;
        break;
      case "content-disposition":
        disposition = readDispositionHeader({
          value: header.value,
          binaryValue: header.binaryValue ? new Uint8Array(header.binaryValue) : undefined,
        }, import.meta.env.FIREFOX) ?? undefined;
        break;
    }
  }
  if (contentRange) {
    const total = /\/\s*(\d+)\s*$/.exec(contentRange);
    contentLength = total ? Number.parseInt(total[1], 10) : undefined;
  }
  requestRecordCache.recordResponse(details.requestId, details.url, details.method, details.timeStamp, mime, Date.now(), {
    tabId: details.tabId, contentLength, disposition,
  });
  return undefined;
}

function onNavigationCompleted(details: Browser.webRequest.OnCompletedDetails): void {
  // Only discard finished documents we recognize, not arbitrary completed requests:
  // some attachment requests finish before the downloads API emits its event.
  // A 304 can omit the cached representation's attachment header.
  if (details.statusCode >= 300 && details.statusCode < 400) return;
  let html = false;
  for (const header of details.responseHeaders ?? []) {
    const name = header.name.toLowerCase();
    if (name === "content-disposition" && header.value?.split(";", 1)[0].trim().toLowerCase() !== "inline") return;
    if (name === "content-type") {
      const mime = header.value?.split(";", 1)[0].trim().toLowerCase();
      if (mime !== "text/html" && mime !== "application/xhtml+xml") return;
      html = true;
    }
  }
  if (!html) return;

  const record = requestRecordCache.getForRequest(details.url, details.requestId);
  if (!record) return;
  if (record.method === "GET") {
    // An <a download> may serve HTML without Content-Disposition. Require
    // positive document/iframe request evidence before retiring a GET.
    let document = false;
    const headers = record.sentHeaders?.headers;
    if (!headers) return;
    for (const name in headers) {
      if (name.toLowerCase() !== "sec-fetch-dest") continue;
      const dest = headers[name]?.toLowerCase();
      document = dest === "document" || dest === "iframe" || dest === "frame";
      break;
    }
    if (!document) return;
  }
  // Only retire the exact takeover candidate, not sniffing's URL header cache.
  requestRecordCache.claim(record);
}

/** 只有部分浏览器提供跨文档稳定的标识。 */
export function requestDocumentId(details: object): string | undefined {
  return "documentId" in details && typeof details.documentId === "string" ? details.documentId : undefined;
}

function onSendHeadersHandler(
  details: Browser.webRequest.OnSendHeadersDetails,
  cookiesHidden = false,
) {
  if (details.method === "OPTIONS") return;
  const downloadRequest = downloadRequestTypes.has(details.type);
  if (!details.requestHeaders) {
    requestHeaderCache.deleteForRequest(details.requestId, details.url);
    if (downloadRequest) {
      const previous = requestRecordCache.getForRequest(details.url, details.requestId);
      if (previous) forgetRequestHeaders(previous);
      requestRecordCache.recordHeaders(details.requestId, details.url, details.method, undefined, details.timeStamp);
    }
    return;
  }
  const headers: Record<string, string> = {};
  let cookies = "";
  let referrer: string | undefined;
  let navigationPreload = false;
  let incomplete = false;
  for (const h of details.requestHeaders) {
    const name = h.name.toLowerCase();
    if (name === "service-worker-navigation-preload") navigationPreload = true;
    if (h.binaryValue !== undefined || h.value === undefined) {
      // The app's header map cannot reproduce opaque bytes or hidden values.
      incomplete = true;
      if (name === "cookie") cookiesHidden = true;
    }
    if (h.name && h.value !== undefined) {
      headers[h.name] = h.value;
      if (name === "cookie") {
        cookies ||= h.value;
      } else if (name === "referer") {
        referrer = h.value;
      }
    }
  }
  const { tabId, frameId, requestId, type, method } = details;
  const entry: CapturedRequestHeaders = {
    cookies, headers, ts: Date.now(), navigationPreload, cookiesHidden, incomplete, referrer,
    // Chromium 只为导航接上请求头通道：`<a download>` / 另存为（类型 other）的 Cookie、Referer、UA
    // 由网络层补上，extraHeaders 也看不到，缺失不等于没有发送。
    ...(!import.meta.env.FIREFOX && type === "other" ? { partial: true } : {}),
    source: { tabId, frameId, requestId, type, method, documentId: requestDocumentId(details) },
    sourcePageUrl: getTabPageUrl(tabId),
  };
  requestHeaderCache.set(details.url, entry);
  if (downloadRequest) {
    requestRecordCache.recordHeaders(details.requestId, details.url, details.method, entry, details.timeStamp);
  }
}

/**
 * 该 URL 近 60 s 内是否真的发往过网络（含页面 SW 直通 `fetch(event.request)`）。
 * SW 导航预载不算：SW 可以弃用预载结果、在浏览器内自行合成响应。
 */
export function sawNetworkRequest(url: string): boolean {
  const entry = requestHeaderCache.get(url);
  return entry !== undefined && !entry.navigationPreload;
}

/** Consume the request and its network evidence before cancellation can yield. */
export function claimRequest(record: RequestRecord): boolean {
  if (!requestRecordCache.claim(record)) return false;
  forgetRequestHeaders(record);
  return true;
}

/** 每个文件只交给 FluxDown 一次；返回 false 表示这是多出来的副本，取消即可。结束时必须调用 `endTakeover`。 */
export function beginTakeover(record: RequestRecord): boolean {
  if (record.takenOverAt !== undefined || requestRecordCache.repeatedTakeover(record)) return false;
  record.takenOverAt = Infinity;
  forgetRequestHeaders(record);
  return true;
}

/** 交接有了结果。从这时起才计「紧接着」的时间，等待 App 启动的时长不算在内。 */
export function endTakeover(record: RequestRecord): void {
  record.takenOverAt = Date.now();
}

/** A takeover keeps the per-request response match, but its URL auth cache is no longer reusable. */
function forgetRequestHeaders(record: RequestRecord): void {
  const sent = record.sentHeaders;
  if (sent) requestHeaderCache.delete(record.url, sent.source, sent);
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
const SKIP_HEADERS = new Set([
  "cookie", // 已单独提取为 cookieString 字段
  "host", // 由 URL 决定，reqwest 自动设置
  "connection", // HTTP 连接管理，reqwest 自动处理
  "content-length", // 请求体相关，GET 请求无需
  "accept-encoding", // reqwest 自动处理压缩（gzip/deflate/brotli），传了会重复解压
  "range", // 播放器 seek 产生的分段 Range，透传会与下载引擎自管的分段/续传冲突（B站 .m4s 音频轨 416）
  "if-range", // 与 Range 配套的条件头，同样不应透传
]);

/** 缺少 User-Agent 时为手动发送补上浏览器 UA。 */
export function withBrowserUserAgent(headers: Record<string, string>): Record<string, string> {
  return Object.keys(headers).some((name) => name.toLowerCase() === "user-agent")
    ? headers
    : { ...headers, "User-Agent": navigator.userAgent };
}

/** 嗅探响应只能读取同一事务的最终请求头。 */
export function extractAuthFromCache(requestId: string, url: string) {
  return extractCapturedAuth(requestHeaderCache.getForRequest(requestId, url));
}

export function extractCapturedAuth(
  cached: CapturedRequestHeaders | undefined,
): {
  cookies: string | undefined;
  headers: Record<string, string> | undefined;
  contextUnknown: boolean;
  rangeHeaders?: { name: string; value: string }[];
} {
  if (!cached || cached.navigationPreload) return { cookies: undefined, headers: undefined, contextUnknown: true };

  const cookies = cached.cookiesHidden ? undefined : cached.cookies;
  const filtered: Record<string, string> = {};
  let rangeHeaders: { name: string; value: string }[] | undefined;
  for (const [name, value] of Object.entries(cached.headers)) {
    const lowerName = name.toLowerCase();
    if (!SKIP_HEADERS.has(lowerName)) {
      filtered[name] = value;
    } else if (lowerName === "range" || lowerName === "if-range") {
      // FluxDown handles its own ranges; browser recovery needs the original ones.
      (rangeHeaders ??= []).push({ name, value });
    }
  }
  const headers = Object.keys(filtered).length > 0 ? filtered : undefined;
  return { cookies, headers, contextUnknown: Boolean(cached.cookiesHidden || cached.incomplete),
    ...(rangeHeaders ? { rangeHeaders } : {}) };
}

/** 同步注册 webRequest 监听与周期清理；由 startBackground 调用一次。 */
export function installRequestCache(isInterceptActive: () => boolean): void {
  // Keep capture disabled even when a settings change temporarily invalidates the cache.
  const captureActive = () => isInterceptActive() && peekCachedSettings()?.enabled !== false;
  const navigationFilter: Browser.webRequest.RequestFilter = {
    urls: ["<all_urls>"],
    types: ["main_frame", "sub_frame"],
  };
  const downloadFilter: Browser.webRequest.RequestFilter = {
    urls: ["<all_urls>"],
    types: [...downloadRequestTypes],
  };
  try {
    // Detect possible GET bodies without retaining any bytes or form fields.
    browser.webRequest.onBeforeRequest.addListener(
      (details) => onBeforeRequestHandler(details, captureActive()),
      downloadFilter,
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
    browser.webRequest.onBeforeRedirect.addListener(
      (details) => onBeforeRedirectHandler(details, captureActive()), downloadFilter,
    );
    observesRedirects = true;
  } catch (e) {
    logWarn("[FluxDown] Failed to register onBeforeRedirect listener:", e);
  }

  try {
    browser.webRequest.onHeadersReceived.addListener(onDownloadResponse, downloadFilter, ["responseHeaders"]);
  } catch (e) {
    logWarn("[FluxDown] Failed to register download response listener:", e);
  }

  try {
    browser.webRequest.onCompleted.addListener(onNavigationCompleted, navigationFilter, ["responseHeaders"]);
  } catch (e) {
    logWarn("[FluxDown] Failed to register navigation completion listener:", e);
  }

  const finishSourceRequest = ({ requestId }: { requestId: string }) => browserDownloadSource.finishRequest(requestId);
  try {
    browser.webRequest.onCompleted.addListener((details) => {
      finishSourceRequest(details);
      // 错误响应不会变成下载；留着它，紧接着重试成功的下载就分不清来自哪次请求。
      if (details.statusCode >= 400) requestRecordCache.fail(details.requestId);
    }, downloadFilter);
    browser.webRequest.onErrorOccurred.addListener((details) => {
      finishSourceRequest(details);
      requestRecordCache.fail(details.requestId);
    }, downloadFilter);
  } catch (e) {
    logWarn("[FluxDown] Failed to register request completion listeners:", e);
  }

  setInterval(() => {
    requestRecordCache.prune(Date.now());
    downloadNameHints.pruneExpired();
    browserDownloadSource.pruneExpired();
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
      onSendHeadersHandler,
      sendHeadersFilter,
      [...sendHeadersOpts, "extraHeaders"] as ("requestHeaders" | "extraHeaders")[],
    );
    console.log(
      "[FluxDown] webRequest.onSendHeaders listener registered (with extraHeaders)",
    );
  } catch {
    try {
      browser.webRequest.onSendHeaders.addListener(
        // Chromium omits Cookie without extraHeaders. Its reduced view is
        // still useful for sniffing, but cannot authorize automatic takeover.
        (details) => onSendHeadersHandler(details, !import.meta.env.FIREFOX),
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

  setInterval(() => requestHeaderCache.prune(Date.now()), 30_000);
}
