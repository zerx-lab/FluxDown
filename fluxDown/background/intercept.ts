/**
 * 下载拦截（第二层 + 第三层，Firefox 另有 blocking 第一层）。
 *
 * === 下载拦截三层防线 ===
 * 第一层（HTTP 响应感知）: webRequest.onHeadersReceived 按请求 ID 记录响应元数据。
 * 第二层（主拦截）: downloads.onDeterminingFilename —— 浏览器弹出「另存为」之前
 *   先请求取消，再 suggest() 释放文件名管线；最优先、最干净。
 * 第三层（兜底拦截）: downloads.onCreated + 元数据轮询 —— onDeterminingFilename
 *   在限定时间内未处理时接管；Firefox 无第二层，这里是唯一路径（另有 blocking
 *   webRequest 从源头取消导航下载，见 issue #21）。
 *
 * 只能由浏览器完成的下载（本地 scheme、页面 Service Worker 合成的 http(s) 响应）三层都
 * 放行，判定见 utils/download-source.ts。
 *
 * #527：拦截关闭后必须真正 removeListener 把这些事件让给其他扩展
 * （脚本猫 / PDM / IDM 等），由 setInterceptListenersActive 统一增删。
 */
import { browser } from "wxt/browser";
import type { Browser } from "wxt/browser";
import { cancelBeforeFilenameResolution } from "@/utils/download-cancellation";
import { isBrowserOnlyScheme, isDownloadHistoryItem, isReplayableUrl } from "@/utils/download-source";
import type { ServiceWorkerScopes } from "@/utils/download-source";
import {
  dispositionNeedsPageCharset,
  extractCleanFilename,
  parseContentDispositionFilename,
  readDispositionHeader,
  resolveDownloadFilename,
} from "@/utils/filename";
import { downloadInterceptionDecision } from "@/utils/settings";
import { t } from "@/utils/i18n";
import type { DownloadItemInfo, FluxDownSettings } from "@/utils/settings";
import { hasActiveBypass, isAppKnownDown } from "./breaker";
import { browserDownloadSource } from "./browser-download-source";
import { downloadNameHints } from "./download-name-hints";
import { linkCapture } from "./link-capture";
import { notify, sleep } from "./notify";
import type { DispatchTarget } from "@/utils/download-dispatch";
import { canUseBrowserHandoff, isHandoffOwnedDownload, trackBrowserDownload } from "./browser-handoff";
import { claimRequest, forgetRequestHeaders, requestRecordCache } from "./request-cache";
import { isBodylessGet } from "./request-record";
import type { CapturedGetRequest, RequestRecord } from "./request-record";
import { canTakeOverDownload, fallbackAfterSendFailure, sendToFluxDown } from "./sender";
import { getCachedProfiles, getCachedSettings, peekCachedProfiles, peekCachedSettings } from "./settings-cache";
import { loadServiceWorkerScopes, peekServiceWorkerScopes } from "./sw-scopes";
import { whenRestored } from "./tab-state";
import { logError, logWarn } from "@/utils/error-log";
import { hasDownloadsApi } from "@/utils/platform";

/** 下载 URL 的主机名（TLD 先验）；非法 URL 返回 undefined。 */
export function urlHost(url: string): string | undefined {
  try {
    return new URL(url).hostname || undefined;
  } catch {
    return undefined;
  }
}

/** 询问发起页字符集的超时：失败/超时视为无先验。 */
const PAGE_CHARSET_TIMEOUT_MS = 300;

/**
 * 向 tab 顶层框架的内容脚本询问 `document.characterSet`
 * （消息 `{ action: "getPageCharset" }` → `{ charset: string }`）。
 * 无内容脚本、tab 已关闭、超时均返回 undefined。
 */
async function getPageCharset(tabId: number): Promise<string | undefined> {
  if (tabId < 0) return undefined;
  try {
    const reply: unknown = await Promise.race([
      browser.tabs.sendMessage(tabId, { action: "getPageCharset" }, {
        frameId: 0,
      }),
      new Promise<undefined>((resolve) =>
        setTimeout(resolve, PAGE_CHARSET_TIMEOUT_MS),
      ),
    ]);
    if (reply && typeof reply === "object" && "charset" in reply) {
      return typeof reply.charset === "string" && reply.charset
        ? reply.charset
        : undefined;
    }
  } catch {
    // 内容脚本不存在（受限页面/尚未注入）：无先验
  }
  return undefined;
}

/**
 * 重新解码 Content-Disposition：仅当原始字节需要页面字符集先验
 * （字节载体、非 ASCII、非合法 UTF-8）时才询问发起页；否则或无先验时
 * 返回 `fallback`（已带 host 先验的解码结果）。
 */
async function decodeDispositionWithPageCharset(
  text: string,
  byteCarrier: boolean,
  tabId: number,
  url: string,
  fallback: string,
): Promise<string> {
  if (!dispositionNeedsPageCharset(text, byteCarrier)) return fallback;
  const pageCharset = await getPageCharset(tabId);
  if (!pageCharset) return fallback;
  return (
    parseContentDispositionFilename(text, byteCarrier, {
      host: urlHost(url),
      pageCharset,
    }) || fallback
  );
}

function resolveResponseDispositionFilename(request: RequestRecord | undefined): Promise<string> {
  const metadata = request?.response?.metadata;
  const disposition = metadata?.disposition;
  if (!request || !metadata || !disposition) return Promise.resolve("");
  const { text, byteCarrier } = disposition;
  const filename = parseContentDispositionFilename(text, byteCarrier, { host: urlHost(request.url) });
  return decodeDispositionWithPageCharset(text, byteCarrier, metadata.tabId, request.url, filename);
}

const observedDownloads = new Map<string, Map<number, Browser.downloads.DownloadItem>>();
interface PendingFilename {
  item: Browser.downloads.DownloadItem;
  cancel: () => Promise<boolean>;
  release: () => void;
}
// primary / fallback：该层已接管；released：主拦截已按完整信息放行，兜底层不再重判。
// 投递失败也保留已取消下载的认领：浏览器回退会创建新 ID，另一层不能重新接管旧 ID。
const handledDownloads = new Map<number, PendingFilename | "primary" | "fallback" | "released">();
// 预抢占 URL 表：URL → {expiry: 过期时间戳, ruleId: DNR 规则 ID}
// 当 AJAX 拦截器在浏览器发起 CDN GET 之前检测到一次性下载 URL 时填入。
// onDeterminingFilename 检查此表，避免重复发送给 FluxDown。
const preemptedUrls = new Map<string, { expiry: number }>();

/** 记录「预抢占」URL（一次性 CDN 中转页）：30 s 内 onDeterminingFilename 不重复发送。 */
export function markPreempted(url: string): void {
  preemptedUrls.set(url, { expiry: Date.now() + 30_000 });
  setTimeout(() => {
    preemptedUrls.delete(url);
  }, 30_000);
}

function finalDownloadUrl(item: Browser.downloads.DownloadItem): string | undefined {
  // Older extension typings omit finalUrl even where the browser provides it.
  return "finalUrl" in item && typeof item.finalUrl === "string" ? item.finalUrl : undefined;
}

// Firefox reports the final channel URL in DownloadItem.url.
function firstDownloadUrl(url: string, finalUrl: string): string | undefined {
  return import.meta.env.FIREFOX && url === finalUrl ? undefined : url;
}

function takeDownloadEvidence(item: Browser.downloads.DownloadItem, url: string, referrer: string | undefined, request: RequestRecord) {
  const first = firstDownloadUrl(item.url, url);
  const browserSource = browserDownloadSource.takeDownload(first, url, referrer, item.startTime, request.requestId);
  const hintUrl = first ?? request.originalUrl;
  const nameHints = downloadNameHints.takeDownload(hintUrl, url, referrer, item.startTime, request.requestId);
  return { nameHints, browserSource };
}

function matchDownloadRequest(
  item: Browser.downloads.DownloadItem,
  url: string,
  scopes: ServiceWorkerScopes,
): RequestRecord | undefined {
  // DownloadItem does not expose a webRequest ID or its response source. In
  // a known SW scope even a matching network response could be a separate
  // fetch the worker discarded, so keep the original browser download.
  if (scopes.covers(item.url) || scopes.covers(url) ||
      (item.referrer && scopes.covers(item.referrer))) return undefined;
  const request = requestRecordCache.matchDownload(item, url);
  return request && (scopes.covers(request.originalUrl) || (request.sourcePageUrl && scopes.covers(request.sourcePageUrl)))
    ? undefined : request;
}

interface Takeover {
  cancellations: Promise<boolean>[];
  failed: boolean;
}
const takeovers = new WeakMap<RequestRecord, Takeover>();

function trackCancellation(takeover: Takeover, cancel: () => Promise<boolean>): Promise<boolean> {
  const cancellation = cancel().then((canceled) => {
    if (!canceled) takeover.failed = true;
    return canceled;
  });
  takeover.cancellations.push(cancellation);
  return cancellation;
}

function enrollObservedSiblings(takeover: Takeover, request: CapturedGetRequest, ownerId: number, scopes: ServiceWorkerScopes): void {
  // onCreated may have already started fallback timers for several items.
  // Enroll siblings now: admission must not depend on which timer resumes first.
  const siblings = observedDownloads.get(import.meta.env.FIREFOX ? request.url : request.originalUrl);
  if (!siblings) return;
  for (const observed of siblings.values()) {
    if (observed.id === ownerId || observed.state === "interrupted") continue;
    const handled = handledDownloads.get(observed.id);
    const pending = typeof handled === "object" ? handled : undefined;
    const item = pending?.item ?? observed;
    const url = finalDownloadUrl(item) || item.url;
    if (matchDownloadRequest(item, url, scopes) !== request || linkCapture.owns(item)) continue;
    if (observed.state === "complete" || item.state === "complete" || typeof handled === "string") {
      // The browser has completed or independently kept this copy. Let it
      // finish rather than either replacing it or also creating an app task.
      takeover.failed = true;
      return;
    }
    // A provisional filename claim has not kept a browser copy. Enroll it
    // using its own cancel-before-suggest callback, and prevent its suspended
    // settings path from deciding the same item when it resumes.
    handledDownloads.set(item.id, pending ? "primary" : "fallback");
    // Queue both cancellation paths without waiting for either filename
    // pipeline to settle; admission waits for the whole group afterwards.
    void trackCancellation(takeover, async () => {
      await Promise.resolve();
      const canceled = !takeover.failed && await (pending ? pending.cancel() : cancelFallbackDownload(item));
      if (!canceled) {
        if (pending) pending.release();
        else handledDownloads.set(item.id, "released");
      }
      return canceled;
    });
  }
}

/**
 * Retain the response match after claiming it so any other item from this
 * request is also canceled. Only the first item may send or recover the
 * app task, and not while a known sibling can still finish in the browser.
 */
async function cancelForTakeover(
  request: CapturedGetRequest,
  downloadId: number,
  scopes: ServiceWorkerScopes,
  cancel: () => Promise<boolean>,
): Promise<Takeover | "canceled" | "released"> {
  const previous = takeovers.get(request);
  if (previous?.failed) return "released";
  const takeover = previous ?? { cancellations: [], failed: false };
  if (!previous) {
    takeovers.set(request, takeover);
    enrollObservedSiblings(takeover, request, downloadId, scopes);
    if (takeover.failed) return "released";
    forgetRequestHeaders(request);
  }
  if (!(await trackCancellation(takeover, cancel))) return "released";
  return previous ? "canceled" : takeover;
}

async function readyToSend(takeover: Takeover): Promise<boolean> {
  for (const pending of takeover.cancellations) await pending;
  return !takeover.failed;
}

/** The browser already has the response stream; never cancel and resubmit it. */
function claimBrowserManagedMethod(request: RequestRecord | null | undefined): string | undefined {
  if (request && request.method !== "GET" && request.method !== "HEAD" && claimRequest(request)) {
    return request.method;
  }
}

function trackBrowserManagedDownload(
  settings: FluxDownSettings,
  downloadId: number,
  url: string,
  item: DownloadItemInfo,
  requestMethod?: string,
): void {
  if (!canUseBrowserHandoff(settings)) return;
  void trackBrowserDownload({
    downloadId,
    url,
    filename: extractCleanFilename(item.filename, url, item.mime),
    totalBytes: item.fileSize && item.fileSize > 0 ? item.fileSize : undefined,
    mimeType: item.mime,
    referrer: item.referrerUrl,
    requestMethod,
  });
}

function localHandoffUrl(url: string, finalUrl: string): string | undefined {
  return isBrowserOnlyScheme(finalUrl) ? finalUrl : isBrowserOnlyScheme(url) ? url : undefined;
}

// 两层共享同一个决策，避免主拦截放行后兜底因设置变化又认领同一下载。
interface LocalDownloadDecision {
  claimed: boolean;
}
const localDownloadDecisions = new Map<number, LocalDownloadDecision>();
let localDecisionListenersInstalled = false;

function localDownloadDecision(downloadId: number): LocalDownloadDecision {
  if (!localDecisionListenersInstalled) {
    browser.downloads.onChanged.addListener(({ id, state }) => {
      if (state?.current === "complete" || state?.current === "interrupted") {
        localDownloadDecisions.delete(id);
      }
    });
    browser.downloads.onErased.addListener((id) => {
      localDownloadDecisions.delete(id);
    });
    localDecisionListenersInstalled = true;
  }
  let decision = localDownloadDecisions.get(downloadId);
  if (!decision) {
    decision = { claimed: false };
    localDownloadDecisions.set(downloadId, decision);
  }
  return decision;
}

function considerLocalDownload(
  download: Browser.downloads.DownloadItem,
  url: string,
  item: DownloadItemInfo,
  fallback: boolean,
): void {
  const decision = localDownloadDecision(download.id);
  const cached = peekCachedSettings();
  if (cached && (!cached.enabled || !cached.archiveBlobDataDownloads)) {
    decision.claimed = true;
  }

  void (async () => {
    try {
      if (decision.claimed) return;
      if (fallback && hasDeterminingFilename) await sleep(120);
      if (decision.claimed) return;
      decision.claimed = true;
      await whenRestored();
      const settings = await getCachedSettings();
      if (!settings.enabled || !settings.archiveBlobDataDownloads) return;
      if (hasActiveBypass(url) || isHandoffOwnedDownload(download.id)) return;
      trackBrowserManagedDownload(settings, download.id, url, item);
    } catch (e) {
      logWarn("[FluxDown] local download handoff decision failed:", e);
    } finally {
      // 兜底持有 decision 本身；即使计时期间已到终态，仍不会重新判定。
      if (download.state !== "in_progress" &&
          localDownloadDecisions.get(download.id) === decision) {
        localDownloadDecisions.delete(download.id);
      }
    }
  })();
}

// Firefox 不支持 onDeterminingFilename，兜底层是唯一拦截路径，
// 需要更长等待让浏览器填充 downloadItem 元数据。
// Firefox for Android 连 downloads 命名空间都没有：只剩 webRequest blocking 一条拦截路径。
const downloadsApi = hasDownloadsApi() ? browser.downloads : undefined;
const hasDeterminingFilename = !!downloadsApi?.onDeterminingFilename;

// Let browser metadata and the matching response share a single wait window.
const POLL_INTERVAL = 60;
const META_MAX_WAIT = 5000;

async function waitForMeta(
  originalItem: Browser.downloads.DownloadItem,
  scopes: ServiceWorkerScopes,
): Promise<Browser.downloads.DownloadItem | undefined> {
  const { id } = originalItem;
  const deadline = Date.now() + META_MAX_WAIT;
  let item = originalItem;
  while (Date.now() < deadline) {
    if (handledDownloads.has(id)) return;
    // Response headers can be complete before downloads.search exposes the
    // item's referrer. Read the current item before deciding site policy.
    try {
      const [fresh] = await browser.downloads.search({ id });
      if (!fresh) return;
      item = fresh;
    } catch {
      // Firefox can temporarily fail to read a newly created item.
    }
    const url = finalDownloadUrl(item) || finalDownloadUrl(originalItem) || originalItem.url;
    if (item.state !== "in_progress" || item.mime || item.filename ||
        matchDownloadRequest(item, url, scopes)?.response?.metadata) return item;
    await sleep(POLL_INTERVAL);
  }
  return item;
}

async function startFallbackInterception(
  downloadId: number,
  originalItem: Browser.downloads.DownloadItem,
): Promise<void> {
  const { url } = originalItem;
  const cachedSettings = peekCachedSettings();
  if ((cachedSettings && !cachedSettings.enabled) || hasActiveBypass(url) || isAppKnownDown()) return;

  // Give Chrome's filename hook the first opportunity to intercept.
  await sleep(hasDeterminingFilename ? 150 : 10);
  if (handledDownloads.has(downloadId)) return;

  const [settings, profiles, scopes] = await Promise.all([
    getCachedSettings(), getCachedProfiles(), loadServiceWorkerScopes(),
  ]);
  if (!settings.enabled || handledDownloads.has(downloadId)) return;
  const item = await waitForMeta(originalItem, scopes);
  if (!item || item.state === "interrupted" || handledDownloads.has(downloadId)) return;

  const target = finalDownloadUrl(item) || finalDownloadUrl(originalItem) || url;
  const pendingPolicy = browserDownloadSource.pendingDownloadPolicy(target);
  if (pendingPolicy) await pendingPolicy;
  if (handledDownloads.has(downloadId)) return;
  const request = matchDownloadRequest(item, target, scopes);

  const dispositionFilename = await resolveResponseDispositionFilename(request);
  const mime = item.mime || originalItem.mime || request?.response?.mime;
  const responseSize = request?.response?.metadata?.contentLength;
  const firstUrl = firstDownloadUrl(url, target);
  const referrer = item.referrer || originalItem.referrer || undefined;
  const itemInfo: DownloadItemInfo = {
    url,
    finalUrl: target,
    originalUrl: request?.originalUrl,
    fileSize: item.fileSize > 0 ? item.fileSize
      : originalItem.fileSize > 0 ? originalItem.fileSize
      : responseSize && responseSize > 0 ? responseSize : -1,
    mime,
    filename: resolveDownloadFilename(dispositionFilename, item.filename || originalItem.filename, target, mime) || undefined,
    referrerUrl: referrer,
    pageUrl: request?.sourcePageUrl,
    requestPolicy: browserDownloadSource.peekDownloadPolicy(firstUrl, target, originalItem.startTime),
    sourcePageUrl: browserDownloadSource.peekDownloadPage(firstUrl, target, referrer, originalItem.startTime),
  };

  if (handledDownloads.has(downloadId) || hasActiveBypass(url) || isAppKnownDown()) return;
  const decision = downloadInterceptionDecision(itemInfo, settings, profiles);
  if (decision === "excluded") {
    browserDownloadSource.retireDownload(firstUrl, target, originalItem.startTime);
    handledDownloads.set(downloadId, "released");
  }
  if (decision !== "intercept" || !request || matchDownloadRequest(item, target, scopes) !== request) return;
  await executeFallbackIntercept(item, target, itemInfo, request, scopes, settings);
}

/**
 * 执行兜底拦截：cancel → 发送到 FluxDown，抹除记录在后台进行。
 *
 * 先取消再发送：先发送会让浏览器下载在异步等待期间继续，小文件可能在 cancel 前完成，
 * 导致「双下载」；Firefox 没有 onDeterminingFilename，兜底层是唯一拦截路径，尤为明显。
 * 发送只需取消已生效，不必等抹除完成（抹除只清下载列表残留，Firefox 上需轮询等终态再重试确认）。
 * 只有明确未接管时，sender 才可能重新发起浏览器下载。
 */
async function executeFallbackIntercept(
  item: Browser.downloads.DownloadItem,
  url: string,
  itemInfo: DownloadItemInfo,
  request: RequestRecord,
  scopes: ServiceWorkerScopes,
  settings: FluxDownSettings,
) {
  const { id: downloadId, state } = item;
  const method = claimBrowserManagedMethod(request);
  if (method) {
    handledDownloads.set(downloadId, "released");
    trackBrowserManagedDownload(settings, downloadId, url, itemInfo, method);
    return;
  }

  if (!canTakeOverDownload(request) || (state === "complete" && !takeovers.has(request))) {
    handledDownloads.set(downloadId, "released");
    return;
  }
  handledDownloads.set(downloadId, "fallback");
  const cancellation = await cancelForTakeover(request, downloadId, scopes, () => cancelFallbackDownload(item));
  if (cancellation === "released") handledDownloads.set(downloadId, "released");
  if (typeof cancellation === "string" || !(await readyToSend(cancellation))) return;

  const cleanFilename = extractCleanFilename(
    itemInfo.filename,
    url,
    itemInfo.mime,
  );

  // The shared send handles browser recovery for automatically intercepted downloads.
  try {
    await sendToFluxDown({
      url,
      referrer: itemInfo.referrerUrl,
      filename: cleanFilename,
      ...takeDownloadEvidence(item, url, itemInfo.referrerUrl, request),
      fileSize: itemInfo.fileSize,
      mimeType: itemInfo.mime,
      pageHost: urlHost(itemInfo.pageUrl || itemInfo.referrerUrl || ""),
      capturedRequest: request,
      origin: "intercept",
      downloadId,
    });
  } catch (e) {
    logError(
      "[FluxDown] executeFallbackIntercept: sendToFluxDown threw:",
      e,
    );
    notify(t("notify.sendFailed"), url);
  }
}

interface FallbackCancellation {
  suggest?: () => void;
  maySuggest?: true;
}
const fallbackCancellations = new Map<number, FallbackCancellation>();

async function cancelFallbackDownload(item: Browser.downloads.DownloadItem): Promise<boolean> {
  if (item.state !== "in_progress") return false;
  const pending: FallbackCancellation = {};
  fallbackCancellations.set(item.id, pending);
  try {
    return await cancelDownloadItem(item.id, () => {
      pending.maySuggest = true;
      pending.suggest?.();
    });
  } finally {
    fallbackCancellations.delete(item.id);
  }
}

function cancelDownloadItem(id: number, resolveFilename?: () => void): Promise<boolean> {
  return cancelBeforeFilenameResolution(
    id,
    (downloadId) => browser.downloads.cancel(downloadId),
    (query) => browser.downloads.erase(query),
    resolveFilename,
    async (downloadId) => (await browser.downloads.search({ id: downloadId }))[0]?.state,
  );
}

// === 第二层：onDeterminingFilename（主拦截） ===
// 在浏览器弹出「另存为」对话框之前触发，
// suggest() 释放文件名管线 + downloads.cancel() 取消下载，不弹出任何浏览器下载 UI。
// Firefox 不支持此 API，完全依赖第三层兜底拦截
// #527/#609/#199/#293 修复：
// 1) 拦截关闭（或未启用）时必须真正 removeListener 把该事件让给其他扩展
//    （脚本猫/PDM/IDM 等）——仅在回调里 suggest() 放行不够，Chrome 只要
//    本扩展仍注册着 listener 就视为参与"确定文件名"的竞争，见上方
//    setInterceptListenersActive()（由 settings-cache 变化驱动）。
// 2) 所有"放行"分支一律改为不带参数的 suggest()，不再重复回填
//    { filename: downloadItem.filename }——哪怕值与浏览器当前默认值一致，
//    显式传参也会被 Chrome 视为本扩展"确定了文件名"，与其他扩展的建议冲突
//    （典型现象：脚本猫报"另一扩展已确定其他文件名"，PDM/IDM 自定义文件名丢失）。
type DeterminingFilenameListener = Parameters<
  NonNullable<typeof browser.downloads.onDeterminingFilename>["addListener"]
>[0];
const handleDeterminingFilename: DeterminingFilenameListener = (
  downloadItem,
  suggest,
) => {
  const url = downloadItem.url;
  // finalUrl covers every ordinary href redirected through an API/CDN, not just
  // a site-specific preempted URL.
  const downloadUrl = finalDownloadUrl(downloadItem) || url;
  let filenameResolved = false;
  let cancellationAttempted = false;

  const resolveFilename = () => {
    if (filenameResolved) return;
    filenameResolved = true;
    suggest();
  };
  if (isDownloadHistoryItem(downloadItem, Date.now())) {
    resolveFilename();
    return;
  }
  const releaseToBrowser = () => {
    browserDownloadSource.retireDownload(url, downloadUrl, downloadItem.startTime);
    handledDownloads.set(downloadItem.id, "released");
    if (!cancellationAttempted) resolveFilename();
  };
  // 放行但不下最终结论（元数据不全 / 出错）：撤掉占位，兜底层仍可接手
  const handBackToFallback = () => {
    handledDownloads.delete(downloadItem.id);
    resolveFilename();
  };
  const cancelBeforeResolvingFilename = () => {
    cancellationAttempted = true;
    return cancelDownloadItem(downloadItem.id, resolveFilename);
  };
  const collectItemInfo = (request?: RequestRecord): {
    itemInfo: DownloadItemInfo;
    referrer: string | undefined;
  } => {
    const cached = observedDownloads.get(url)?.get(downloadItem.id);
    const mime = downloadItem.mime || cached?.mime || request?.response?.mime;
    const responseSize = request?.response?.metadata?.contentLength;
    const fileSize =
      (downloadItem.fileSize > 0 ? downloadItem.fileSize : undefined) ??
      (cached && cached.fileSize > 0 ? cached.fileSize : undefined) ??
      (responseSize && responseSize > 0 ? responseSize : -1);
    const filename = downloadItem.filename || cached?.filename || undefined;
    const referrer = downloadItem.referrer || cached?.referrer || undefined;
    return {
      itemInfo: {
        url,
        finalUrl: downloadUrl,
        originalUrl: request?.originalUrl,
        fileSize,
        mime,
        filename,
        referrerUrl: referrer,
        pageUrl: request?.sourcePageUrl,
        requestPolicy: browserDownloadSource.peekDownloadPolicy(url, downloadUrl, downloadItem.startTime),
        sourcePageUrl: browserDownloadSource.peekDownloadPage(url, downloadUrl, referrer, downloadItem.startTime),
      },
      referrer,
    };
  };

  /**
   * `manual` = 右键链接经浏览器捕获（用户主动发送）：不按拦截来源跟踪桌面端取消，
   * 沿用菜单选定的通道与失败回退语义（与菜单直接发送一致）。
   */
  const interceptAfterCancellation = async (
    itemInfo: DownloadItemInfo,
    referrer: string | undefined,
    capturedRequest: CapturedGetRequest,
    options: { scopes?: ServiceWorkerScopes; channel?: DispatchTarget; directLink?: string; tabId?: number },
  ) => {
    const { scopes, channel, directLink, tabId } = options;
    const manual = scopes === undefined;
    let cancellationSucceeded = false;
    let takeover: Takeover | undefined;
    try {
      // Start cancellation before releasing Chrome's filename pipeline.
      if (scopes) {
        const cancellation = await cancelForTakeover(capturedRequest, downloadItem.id, scopes, () =>
          downloadItem.state === "in_progress" ? cancelBeforeResolvingFilename() : Promise.resolve(false));
        if (cancellation === "released") releaseToBrowser();
        if (typeof cancellation === "string") return;
        takeover = cancellation;
      } else if (!(await cancelBeforeResolvingFilename())) {
        releaseToBrowser();
        return;
      }
      cancellationSucceeded = true;
      if (directLink) {
        const result = await sendToFluxDown({ url: directLink, referrer, pageReferrer: true, channel, tabId });
        if (!result.success && !result.deliveryUncertain) await fallbackAfterSendFailure(result);
        return;
      }

      const dispositionFilename = await resolveResponseDispositionFilename(capturedRequest);
      const cleanFilename = resolveDownloadFilename(
        dispositionFilename,
        itemInfo.filename,
        downloadUrl,
        itemInfo.mime,
      );
      if (takeover && !(await readyToSend(takeover))) return;
      const result = await sendToFluxDown({
        url: downloadUrl,
        referrer,
        pageReferrer: manual,
        filename: cleanFilename,
        ...(!manual ? takeDownloadEvidence(downloadItem, downloadUrl, referrer, capturedRequest) : {}),
        fileSize: itemInfo.fileSize,
        mimeType: itemInfo.mime,
        capturedRequest,
        pageHost: urlHost(itemInfo.pageUrl || referrer || ""),
        origin: manual ? undefined : "intercept",
        downloadId: downloadItem.id,
        channel,
      });
      if (manual && !result.success && !result.deliveryUncertain) {
        await fallbackAfterSendFailure(result).catch(
          (error) =>
            logError(
              "[FluxDown] failed to restore browser download after send failure:",
              error,
            ),
        );
      }
    } catch (error) {
      logError(
        "[FluxDown] onDeterminingFilename interception failed:",
        error,
      );
      if (cancellationSucceeded) {
        notify(t("notify.sendFailed"), downloadUrl);
      } else if (!filenameResolved) {
        handBackToFallback();
      }
    }
  };

  const interceptAutomatically = async (
    itemInfo: DownloadItemInfo,
    referrer: string | undefined,
    scopes: ServiceWorkerScopes,
    settings: FluxDownSettings,
    request: RequestRecord | undefined,
  ) => {
    const method = claimBrowserManagedMethod(request);
    if (method) {
      releaseToBrowser();
      trackBrowserManagedDownload(settings, downloadItem.id, downloadUrl, itemInfo, method);
      return;
    }
    if (!canTakeOverDownload(request)) {
      // Taking over would lose required request context; keep the actual download.
      releaseToBrowser();
      return;
    }
    handledDownloads.set(downloadItem.id, "primary");
    await interceptAfterCancellation(itemInfo, referrer, request, { scopes });
  };

  const resolveWithLoadedSettings = async () => {
    try {
      // 冷启动：tab-state 快照恢复前页面 URL 为空
      await whenRestored();
      const settings = await getCachedSettings();
      if (!isFilenamePending()) return;
      if (
        !settings.enabled ||
        hasActiveBypass(url) ||
        isAppKnownDown()
      ) {
        releaseToBrowser();
        return;
      }

      const [profiles, scopes] = await Promise.all([getCachedProfiles(), loadServiceWorkerScopes()]);
      const pendingPolicy = browserDownloadSource.pendingDownloadPolicy(downloadUrl);
      if (pendingPolicy) await pendingPolicy;
      if (!isFilenamePending()) return;
      const request = matchDownloadRequest(downloadItem, downloadUrl, scopes);
      const { itemInfo, referrer } = collectItemInfo(request);
      const decision = downloadInterceptionDecision(itemInfo, settings, profiles);
      if (decision !== "intercept") {
        // A site exclusion is final; other decisions may need fuller download metadata.
        if (decision === "excluded" || itemInfo.mime || itemInfo.filename) releaseToBrowser();
        else handBackToFallback();
        return;
      }

      console.log("[FluxDown] Intercepting download (onDeterminingFilename):", {
        url,
        downloadUrl,
        mime: itemInfo.mime,
        filename: itemInfo.filename,
        fileSize: itemInfo.fileSize,
        mode: settings.interceptMode,
      });
      await interceptAutomatically(itemInfo, referrer, scopes, settings, request);
    } catch (error) {
      logError(
        "[FluxDown] failed while resolving interception settings:",
        error,
      );
      if (isFilenamePending()) handBackToFallback();
    }
  };

  // 本地 scheme（blob:/data:/filesystem: 等）引擎无法重放：不 cancel、不占用文件名决定权；
  // 其中 blob:/data: 在本地桌面 NMH 模式下可选归档，让 FluxDown 显示进度与完成通知。
  if (!isReplayableUrl(url) || !isReplayableUrl(downloadUrl)) {
    resolveFilename();
    const targetUrl = localHandoffUrl(url, downloadUrl);
    if (targetUrl) considerLocalDownload(downloadItem, targetUrl, collectItemInfo().itemInfo, false);
    return;
  }

  // A right-click bypasses automatic site/file filters. It still needs the
  // same request evidence before replacing the live browser download.
  const linkClaim = linkCapture.claim(downloadItem);
  if (linkClaim) {
    const scopes = peekServiceWorkerScopes();
    const probe = scopes ? matchDownloadRequest(downloadItem, downloadUrl, scopes) : undefined;
    if (linkClaim.kind !== "claimed" || downloadItem.state !== "in_progress" ||
        !canTakeOverDownload(probe) || !claimRequest(probe)) {
      releaseToBrowser();
      return;
    }
    handledDownloads.set(downloadItem.id, "primary");
    const { itemInfo } = collectItemInfo(probe);
    const mime = itemInfo.mime?.toLowerCase() ?? "";
    // A login/error page may be what the browser gets without the menu Referer.
    // Send the original link only after the safe probe has actually stopped.
    const isPage = mime.startsWith("text/html") || mime.startsWith("application/xhtml+xml");
    void interceptAfterCancellation(itemInfo, linkClaim.request.referrer || undefined, probe, {
      channel: linkClaim.request.channel,
      tabId: linkClaim.request.tabId,
      directLink: isPage ? linkClaim.request.url : undefined,
    });
    return true;
  }

  // Join the fallback's existing cancellation. Its state check owns suggest.
  const handled = handledDownloads.get(downloadItem.id);
  if (handled === "fallback") {
    const pending = fallbackCancellations.get(downloadItem.id);
    if (!pending) return;
    if (pending.maySuggest) {
      resolveFilename();
      return;
    }
    pending.suggest = resolveFilename;
    return true;
  }
  if (handled) {
    resolveFilename();
    return;
  }

  const cachedScopes = peekServiceWorkerScopes();
  const matchingRequest = cachedScopes && matchDownloadRequest(downloadItem, downloadUrl, cachedScopes);
  if (cachedScopes && matchingRequest && isBodylessGet(matchingRequest) && takeovers.has(matchingRequest)) {
    // An existing takeover owns this response even if the duplicate item's
    // incomplete metadata would no longer pass the ordinary capture filters.
    handledDownloads.set(downloadItem.id, "primary");
    void cancelForTakeover(matchingRequest, downloadItem.id, cachedScopes, () => downloadItem.state === "in_progress"
      ? cancelBeforeResolvingFilename() : Promise.resolve(false)).then((cancellation) => {
      if (cancellation === "released") releaseToBrowser();
    });
    return true;
  }

  // One-time transit URLs must first execute their page script. Direct URLs and
  // all ordinary redirects take the generic cancellation path below.
  const preemptEntry = preemptedUrls.get(url);
  if (preemptEntry && preemptEntry.expiry > Date.now()) {
    if (downloadUrl === url) {
      console.log(
        "[FluxDown] onDeterminingFilename: preempted URL has not redirected; letting browser handle:",
        url,
      );
      resolveFilename();
      return;
    }
    console.log(
      "[FluxDown] onDeterminingFilename: preempted URL redirected, intercepting finalUrl:",
      downloadUrl,
    );
  }

  const cachedSettings = peekCachedSettings();
  const cachedProfiles = peekCachedProfiles();
  if (cachedSettings !== null && cachedProfiles !== null && cachedScopes !== null &&
      !browserDownloadSource.pendingDownloadPolicy(downloadUrl)) {
    if (
      !cachedSettings.enabled ||
      hasActiveBypass(url) ||
      isAppKnownDown()
    ) {
      releaseToBrowser();
      return;
    }

    const { itemInfo, referrer } = collectItemInfo(matchingRequest ?? undefined);
    const decision = downloadInterceptionDecision(itemInfo, cachedSettings, cachedProfiles);
    if (decision === "intercept") {
      console.log("[FluxDown] Intercepting download (sync settings):", {
        url,
        downloadUrl,
        mime: itemInfo.mime,
        filename: itemInfo.filename,
        fileSize: itemInfo.fileSize,
        mode: cachedSettings.interceptMode,
      });
      void interceptAutomatically(itemInfo, referrer, cachedScopes, cachedSettings, matchingRequest ?? undefined);
      return true;
    }

    // Complete metadata lets us immediately hand non-matching downloads back.
    // Otherwise wait for the same metadata/settings path used during cold start.
    if (decision === "excluded" || itemInfo.mime || itemInfo.filename) {
      releaseToBrowser();
      return;
    }
  }

  // Chrome may surface Save As before onCreated. Keep the filename pipeline
  // pending for cold-start/metadata-empty decisions; it is the only path that
  // can cancel before the chooser is scheduled.
  const pendingFilename: PendingFilename = {
    item: downloadItem,
    cancel: downloadItem.state === "in_progress" ? cancelBeforeResolvingFilename : async () => false,
    release: releaseToBrowser,
  };
  const isFilenamePending = () => handledDownloads.get(downloadItem.id) === pendingFilename;
  handledDownloads.set(downloadItem.id, pendingFilename);
  void resolveWithLoadedSettings();
  return true;
};

/**
 * Firefox 会在标签页/iframe 内联展示（pdf.js、原生播放器）的类型。
 * 这类响应只有带 Content-Disposition: attachment 才是真正的下载，
 * 否则取消导航会把「查看」误当成下载。
 */
function isFirefoxInlineViewableType(contentType: string): boolean {
  const ct = contentType.toLowerCase();
  return (
    ct === "application/pdf" ||
    ["video/mp4", "video/webm", "video/ogg"].includes(ct) ||
    [
      "audio/mpeg",
      "audio/mp3",
      "audio/ogg",
      "audio/wav",
      "audio/x-wav",
      "audio/flac",
      "audio/mp4",
      "audio/webm",
      "audio/aac",
      "audio/opus",
    ].includes(ct)
  );
}

/**
 * 判断 Content-Type 是否为"下载类型"（即浏览器会将导航转为下载的类型）
 */
export function isDownloadContentType(contentType: string): boolean {
  const ct = contentType.toLowerCase();
  const downloadTypes = [
    "application/octet-stream",
    "application/x-download",
    "application/force-download",
    "application/zip",
    "application/x-rar-compressed",
    "application/x-7z-compressed",
    "application/gzip",
    "application/x-tar",
    "application/x-bzip2",
    "application/x-xz",
    "application/x-msdownload",
    "application/x-msi",
    "application/x-apple-diskimage",
    "application/vnd.debian.binary-package",
    "application/x-iso9660-image",
    "application/x-raw-disk-image",
    "application/pdf",
    "application/vnd.android.package-archive",
    "application/x-bittorrent",
  ];
  // 精确匹配 + 前缀匹配
  if (downloadTypes.includes(ct)) return true;
  if (ct.startsWith("video/") || ct.startsWith("audio/")) return true;
  if (ct.startsWith("application/vnd.openxmlformats-officedocument"))
    return true;
  if (ct.startsWith("application/vnd.ms-")) return true;
  return false;
}

// Firefox 专用：blocking webRequest 从源头取消导航下载（issue #21）。
// 同步做拦截决策，异步 fire-and-forget 发送，不阻塞响应管线。
const onDownloadHeadersBlocking = (
  details: any,
): { cancel: boolean } | undefined => {
  // 只拦截导航类请求（点击下载链接 / 导航转下载）；xhr/fetch 取 blob 不碰
  if (details.type !== "main_frame" && details.type !== "sub_frame") {
    return undefined;
  }
  // Non-GET responses stay with the browser; onCreated can track the original stream.
  if (details.method !== "GET") return undefined;
  if (!details.responseHeaders) return undefined;
  // 仅成功响应（重定向/错误交给浏览器）
  if (details.statusCode < 200 || details.statusCode >= 300) {
    return undefined;
  }

  let contentType = "";
  let contentLength = -1;
  let contentDisposition = "";
  let dispositionByteCarrier = false;
  for (const h of details.responseHeaders) {
    const name = h.name.toLowerCase();
    if (name === "content-type" && h.value) {
      contentType = h.value.split(";")[0].trim().toLowerCase();
    } else if (name === "content-length" && h.value) {
      const parsed = parseInt(h.value, 10);
      if (!isNaN(parsed)) contentLength = parsed;
    } else if (name === "content-disposition") {
      const d = readDispositionHeader(h, import.meta.env.FIREFOX);
      if (d) {
        contentDisposition = d.text;
        dispositionByteCarrier = d.byteCarrier;
      }
    }
  }

  const isAttachment = contentDisposition
    .toLowerCase()
    .startsWith("attachment");
  const isDownloadMime = isDownloadContentType(contentType);
  // Firefox 可内联展示的类型（PDF/常见音视频）仅在 attachment 时才是下载，
  // main_frame 与 sub_frame 同规则；其余下载类 MIME 照旧。
  if (!isAttachment && (!isDownloadMime || isFirefoxInlineViewableType(contentType))) {
    return undefined;
  }

  // 冷启动首个下载时 settings / 站点配置 / SW 作用域可能尚未就绪：保守放行（交给兜底层），
  // 异步预热
  const settings = peekCachedSettings();
  const profiles = peekCachedProfiles();
  const scopes = peekServiceWorkerScopes();
  if (!settings || !profiles || !scopes) {
    Promise.all([getCachedSettings(), getCachedProfiles(), loadServiceWorkerScopes()]).catch(() => {});
    return undefined;
  }
  if (!settings.enabled) return undefined;

  if (hasActiveBypass(details.url)) return undefined;
  // App 熔断期内放行浏览器原生下载，避免用户完全无法下载
  if (isAppKnownDown()) return undefined;

  const dispositionFilename = parseContentDispositionFilename(
    contentDisposition,
    dispositionByteCarrier,
    { host: urlHost(details.url) },
  );
  const capturedRequest = requestRecordCache.getForRequest(details.url, details.requestId);
  if (!canTakeOverDownload(capturedRequest)) return undefined;
  const referrer: string | undefined =
    details.originUrl || details.documentUrl || undefined;
  const itemInfo: DownloadItemInfo = {
    url: details.url,
    originalUrl: capturedRequest.originalUrl,
    fileSize: contentLength > 0 ? contentLength : -1,
    mime: contentType || undefined,
    filename: dispositionFilename || undefined,
    referrerUrl: referrer,
    pageUrl: capturedRequest.sourcePageUrl,
  };
  if (browserDownloadSource.pendingDownloadPolicy(details.url) ||
      downloadInterceptionDecision(itemInfo, settings, profiles) !== "intercept") return undefined;
  // Only a source-level listener can identify the exact response in a SW
  // scope. With no server IP it may still be synthetic, even if cached.
  if ((scopes.covers(details.url) || scopes.covers(capturedRequest.originalUrl) ||
      (referrer && scopes.covers(referrer)) ||
      (capturedRequest.sourcePageUrl && scopes.covers(capturedRequest.sourcePageUrl))) && !details.ip) return undefined;
  if (!claimRequest(capturedRequest)) return undefined;

  // 命中：同步取消该请求（浏览器不创建下载项），异步发送到 FluxDown
  console.log("[FluxDown] Firefox blocking intercept (cancel at source):", {
    url: details.url,
    contentType,
    contentLength,
    dispositionFilename,
  });

  // fire-and-forget：blocking 回调必须尽快返回（cancel 同步返回）；原始字节
  // 文件名需要发起页字符集先验时，异步取回后再重解码并发送。
  const nameHints = downloadNameHints.takeNavigation(details.requestId, details.tabId);
  const browserSource = browserDownloadSource.takeNavigation(details);
  void (async () => {
    const decodedFilename = await decodeDispositionWithPageCharset(
      contentDisposition,
      dispositionByteCarrier,
      details.tabId,
      details.url,
      dispositionFilename,
    );
    const cleanFilename = resolveDownloadFilename(
      decodedFilename,
      undefined,
      details.url,
      contentType,
    );
    try {
      await sendToFluxDown({
        url: details.url,
        referrer,
        filename: cleanFilename,
        nameHints,
        browserSource,
        fileSize: itemInfo.fileSize,
        mimeType: itemInfo.mime,
        capturedRequest,
        pageHost: urlHost(itemInfo.pageUrl || referrer || ""),
        origin: "intercept",
      });
    } catch (e) {
      logError(
        "[FluxDown] Firefox blocking: sendToFluxDown threw:",
        e,
      );
      notify(t("notify.sendFailed"), details.url);
    }
  })();

  return { cancel: true };
};

const handleDownloadCreated = (downloadItem: Browser.downloads.DownloadItem): void => {
  // 浏览器载入下载历史时补发的旧记录：不是新下载，不参与拦截与代管。
  if (isDownloadHistoryItem(downloadItem, Date.now())) return;

  const downloadId = downloadItem.id;
  const url = downloadItem.url;

  console.log("[FluxDown] onCreated:", {
    id: downloadId,
    url,
    mime: downloadItem.mime,
    filename: downloadItem.filename,
  });

  // 本地 scheme（blob:/data:/filesystem: 等）引擎无法重放：其中 blob:/data: 在本地桌面
  // NMH 模式下可选归档（Chrome 优先由 onDeterminingFilename 认领，Firefox 等在此接手）。
  const finalUrl = finalDownloadUrl(downloadItem) || url;
  if (!isReplayableUrl(url) || !isReplayableUrl(finalUrl)) {
    const targetUrl = localHandoffUrl(url, finalUrl);
    if (targetUrl) {
      considerLocalDownload(downloadItem, targetUrl, {
        url,
        filename: downloadItem.filename,
        fileSize: downloadItem.fileSize,
        mime: downloadItem.mime || undefined,
        referrerUrl: downloadItem.referrer || undefined,
      }, true);
    }
    return;
  }

  setTimeout(() => {
    const items = observedDownloads.get(url);
    if (items?.delete(downloadId) && items.size === 0) observedDownloads.delete(url);
    handledDownloads.delete(downloadId);
  }, 30_000);

  // Do not wait for the fallback timer when another item already owns this
  // response. A small duplicate could finish before the timer fires.
  const scopes = peekServiceWorkerScopes();
  const linkOwned = linkCapture.owns(downloadItem);
  const request = scopes && !linkOwned && downloadItem.state !== "interrupted" &&
    matchDownloadRequest(downloadItem, finalUrl, scopes);
  if (scopes && !handledDownloads.has(downloadId) && request && isBodylessGet(request) && takeovers.has(request)) {
    handledDownloads.set(downloadId, "fallback");
    void cancelForTakeover(request, downloadId, scopes, () => cancelFallbackDownload(downloadItem)).then((cancellation) => {
      if (cancellation === "released") handledDownloads.set(downloadId, "released");
    });
    return;
  }

  let observed = observedDownloads.get(url);
  if (!observed) observedDownloads.set(url, observed = new Map());
  observed.set(downloadId, downloadItem);

  // 启动兜底计时器
  // 给 onDeterminingFilename 一个处理窗口，超时后由 onCreated 兜底
  //
  // 关键点：不使用固定的"猜测"超时，而是利用 onChanged 获取完整元数据后再判断。
  // 这里只是一个启动延迟，等 onDeterminingFilename 有机会先处理。
  // 如果 onDeterminingFilename 已处理，兜底逻辑会跳过。
  //
  // 注意：我们注册一个 onChanged 监听器，一旦 downloadItem 的 filename 或 mime
  // 字段被填充（说明浏览器已解析完响应头），就可以做出更准确的判断。
  //
  // R6-8 修复：加 .catch() 防止内部未捕获异常成为 unhandled rejection 噪音
  if (linkOwned) {
    // 右键链接事务只由 onDeterminingFilename 认领；响应前已中断的交还直接发送。
    if (downloadItem.state === "interrupted") linkCapture.interrupted(downloadItem);
  } else {
    startFallbackInterception(downloadId, downloadItem).catch((e) => {
      logError(
        "[FluxDown] Unexpected error in startFallbackInterception:",
        e,
      );
    });
  }
};

// #527/#609/#199/#293：拦截关闭后必须真正 removeListener，把事件让给其他扩展
// （脚本猫/PDM/IDM 等）——仅在回调里 suggest() 放行不够，Chrome 只要本扩展仍
// 注册着 listener 就视为参与"确定文件名"的竞争。onDeterminingFilename、
// downloads.onCreated 与 Firefox blocking 的 onHeadersReceived 统一在此增删。
// 启动时先按「开启」注册（保留 MV3 冷启动唤醒可靠性），设置加载后再校正。
let interceptListenersActive = false;
const FIREFOX_BLOCKING_FILTER: Browser.webRequest.RequestFilter = { urls: ["<all_urls>"], types: ["main_frame", "sub_frame"] };

/** Firefox 的 blocking 形态：类型声明只有非 blocking 重载，这里按运行时实际形状声明（原因同上）。 */
interface BlockingHeadersEvent {
  addListener(cb: typeof onDownloadHeadersBlocking, filter: Browser.webRequest.RequestFilter, extra: string[]): void;
  removeListener(cb: typeof onDownloadHeadersBlocking): void;
}
const blockingHeadersEvent = browser.webRequest.onHeadersReceived as unknown as BlockingHeadersEvent;

export function setInterceptListenersActive(active: boolean): void {
  if (active === interceptListenersActive) return;
  interceptListenersActive = active;
  if (!active) {
    downloadNameHints.clear();
    browserDownloadSource.clear();
  }
  if (downloadsApi?.onDeterminingFilename) {
    if (active) downloadsApi.onDeterminingFilename.addListener(handleDeterminingFilename);
    else downloadsApi.onDeterminingFilename.removeListener(handleDeterminingFilename);
  }
  if (active) downloadsApi?.onCreated.addListener(handleDownloadCreated);
  else downloadsApi?.onCreated.removeListener(handleDownloadCreated);
  if (!hasDeterminingFilename) {
    try {
      if (active) {
        blockingHeadersEvent.addListener(onDownloadHeadersBlocking, FIREFOX_BLOCKING_FILTER, [
          "blocking",
          "responseHeaders",
        ]);
      } else {
        blockingHeadersEvent.removeListener(onDownloadHeadersBlocking);
      }
    } catch (e) {
      logWarn("[FluxDown] Firefox blocking interceptor toggle failed:", e);
    }
  }
}

/** 同步注册拦截监听；由 startBackground 调用一次。 */
export function installIntercept(): void {
  setInterceptListenersActive(true);
}

/** 拦截监听当前是否挂着（总开关关闭时已整体摘除）。 */
export function isInterceptActive(): boolean {
  return interceptListenersActive;
}

/**
 * 右键链接能否走浏览器捕获（与点击下载同一路径）：需要 onDeterminingFilename（Firefox 没有，
 * 其 blocking 拦截只覆盖页面导航）、拦截已开启（关闭时监听已移除且浏览器下载栏可见），且 App
 * 未处于熔断期。不满足时调用方照旧直接发送链接。
 */
export async function canCaptureLinkViaBrowser(): Promise<boolean> {
  if (!hasDeterminingFilename || isAppKnownDown()) return false;
  const settings = await getCachedSettings();
  return settings.enabled && interceptListenersActive;
}
