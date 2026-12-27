/**
 * 下载拦截（第二层 + 第三层，Firefox 另有 blocking 第一层）。
 *
 * 先受理、后取消：浏览器的原下载一直留到 FluxDown 确认受理才丢弃。未受理、没有回执或扩展中途
 * 被回收时，原下载照常继续，不重新请求，因此也不要求浏览器能重放它的请求头。
 *
 * === 下载拦截三层防线 ===
 * 第一层（HTTP 响应感知）: webRequest.onHeadersReceived 按请求 ID 记录响应元数据。
 * 第二层（主拦截）: downloads.onDeterminingFilename —— 先不回答文件名，下载停在「另存为」之前等
 *   受理结果：受理则取消，否则 suggest() 放行。浏览器最多等 15 s，到时自行继续。
 * 第三层（兜底拦截）: downloads.onCreated + 元数据轮询 —— 处理第二层没有接手的下载。文件已在
 *   写入，没有可以停留的阶段，只能先取消再投递，未受理时重新下载。
 * Firefox 没有第二层：导航下载由 blocking webRequest 挂起响应等结果，其余走第三层。
 *
 * 只能由浏览器完成的下载三层都放行：本地 scheme 见 utils/download-source.ts；页面 Service Worker
 * 合成的 http(s) 响应不会留下匹配的网络请求记录。
 *
 * 拦截关闭后必须真正 removeListener 把这些事件让给其他扩展
 * （脚本猫 / PDM / IDM 等），由 setInterceptListenersActive 统一增删。
 */
import { browser } from "wxt/browser";
import type { Browser } from "wxt/browser";
import { cancelBeforeFilenameResolution } from "@/utils/download-cancellation";
import { isBrowserOnlyScheme, isDownloadHistoryItem, isReplayableUrl } from "@/utils/download-source";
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
import { allowBypass, hasActiveBypass, isAppKnownDown } from "./breaker";
import { browserDownloadSource } from "./browser-download-source";
import { downloadNameHints } from "./download-name-hints";
import { linkCapture } from "./link-capture";
import { notify, sleep } from "./notify";
import type { DispatchTarget } from "@/utils/download-dispatch";
import type { LinkCaptureRequest } from "@/utils/link-capture";
import { canUseBrowserHandoff, isHandoffOwnedDownload, trackBrowserDownload } from "./browser-handoff";
import { beginTakeover, claimRequest, endTakeover, requestRecordCache } from "./request-cache";
import type { CapturedGetRequest, RequestRecord } from "./request-record";
import { canTakeOverDownload, fallbackAfterSendFailure, sendToFluxDown } from "./sender";
import type { SendInput } from "./sender";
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

const observedDownloads = new Map<number, Browser.downloads.DownloadItem>();
// pending：主拦截在等设置；primary / fallback：该层已接管；released：已按完整信息放行，兜底层不再重判。
// 投递失败也保留已取消下载的认领：浏览器回退会创建新 ID，另一层不能重新接管旧 ID。
const handledDownloads = new Map<number, "pending" | "primary" | "fallback" | "released">();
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

/** 扩展自己让浏览器重新下载的那一项紧跟在原响应之后，也会对上已交出的响应，靠绕过令牌排除。 */
function copiesTakenOverDownload(item: Browser.downloads.DownloadItem, request: RequestRecord | undefined): boolean {
  return request?.takenOverAt !== undefined && !hasActiveBypass(item.url);
}

function logDuplicate({ id, url, byExtensionId }: Browser.downloads.DownloadItem): void {
  console.log("[FluxDown] Canceling a duplicate of a download FluxDown already has:", { id, url, byExtensionId });
}

/** 规则要求接管，但看不全请求、FluxDown 无法重新发出：写明原因，否则看起来像没有拦截。 */
function logLeftToBrowser(url: string, request: RequestRecord | undefined): void {
  console.log("[FluxDown] Left to the browser:", {
    url,
    reason: request ? "request body or headers not visible" : "no matching network request",
  });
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
        requestRecordCache.matchDownload(item, url)?.response?.metadata) return item;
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

  const [settings, profiles] = await Promise.all([getCachedSettings(), getCachedProfiles()]);
  if (!settings.enabled || handledDownloads.has(downloadId)) return;
  const item = await waitForMeta(originalItem);
  if (!item || item.state === "interrupted" || handledDownloads.has(downloadId)) return;

  const target = finalDownloadUrl(item) || finalDownloadUrl(originalItem) || url;
  const pendingPolicy = browserDownloadSource.pendingDownloadPolicy(target);
  if (pendingPolicy) await pendingPolicy;
  if (handledDownloads.has(downloadId)) return;
  const request = requestRecordCache.matchDownload(item, target);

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
  if (decision !== "intercept") return;
  if (!request || requestRecordCache.matchDownload(item, target) !== request) {
    logLeftToBrowser(target, undefined);
    return;
  }
  await executeFallbackIntercept(item, target, itemInfo, request, settings);
}

/**
 * 执行兜底拦截：cancel → 发送到 FluxDown，抹除记录在后台进行。
 *
 * 这里的下载已在写盘，留不住：先发送的话小文件会在取消前下完，导致「双下载」，只能先取消。
 * 发送只需取消已生效，不必等抹除完成（抹除只清下载列表残留，Firefox 上需轮询等终态再重试确认）。
 * 只有明确未接管时，sender 才重新发起浏览器下载。
 */
async function executeFallbackIntercept(
  item: Browser.downloads.DownloadItem,
  url: string,
  itemInfo: DownloadItemInfo,
  request: RequestRecord,
  settings: FluxDownSettings,
) {
  const { id: downloadId, state } = item;
  const method = claimBrowserManagedMethod(request);
  if (method) {
    handledDownloads.set(downloadId, "released");
    trackBrowserManagedDownload(settings, downloadId, url, itemInfo, method);
    return;
  }

  if (!canTakeOverDownload(request) || state === "complete") {
    if (state !== "complete") logLeftToBrowser(url, request);
    handledDownloads.set(downloadId, "released");
    return;
  }
  handledDownloads.set(downloadId, "fallback");
  if (!beginTakeover(request)) {
    logDuplicate(item);
    if (!(await cancelFallbackDownload(item))) handledDownloads.set(downloadId, "released");
    return;
  }

  try {
    if (!(await cancelFallbackDownload(item))) {
      handledDownloads.set(downloadId, "released");
      return;
    }
    // The shared send handles browser recovery for automatically intercepted downloads.
    await sendToFluxDown({
      url,
      referrer: itemInfo.referrerUrl,
      filename: extractCleanFilename(itemInfo.filename, url, itemInfo.mime),
      ...takeDownloadEvidence(item, url, itemInfo.referrerUrl, request),
      fileSize: itemInfo.fileSize,
      mimeType: itemInfo.mime,
      pageHost: urlHost(itemInfo.pageUrl || itemInfo.referrerUrl || ""),
      capturedRequest: request,
      origin: "intercept",
    });
  } catch (e) {
    logError(
      "[FluxDown] executeFallbackIntercept: sendToFluxDown threw:",
      e,
    );
    notify(t("notify.sendFailed"), url);
  } finally {
    endTakeover(request);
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
// 在浏览器弹出「另存为」对话框之前触发。返回 true 后浏览器等 suggest()，期间下载不会落成文件，
// 也不弹出任何下载 UI，可以等 FluxDown 受理后再取消。Firefox 不支持此 API。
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
  /** 取消浏览器的下载；没能确认中断（已下完等）时放行并返回 false。 */
  const cancelBrowserCopy = async (): Promise<boolean> => {
    if (downloadItem.state === "in_progress") {
      cancellationAttempted = true;
      if (await cancelDownloadItem(downloadItem.id, resolveFilename)) return true;
    }
    releaseToBrowser();
    return false;
  };
  const collectItemInfo = (request?: RequestRecord): {
    itemInfo: DownloadItemInfo;
    referrer: string | undefined;
  } => {
    const cached = observedDownloads.get(downloadItem.id);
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

  /** 交给 FluxDown 并等结果：受理后才取消浏览器的下载，否则原样放行。 */
  const handOver = async (
    itemInfo: DownloadItemInfo,
    referrer: string | undefined,
    capturedRequest: CapturedGetRequest | undefined,
    source: Partial<SendInput>,
  ) => {
    try {
      const dispositionFilename = await resolveResponseDispositionFilename(capturedRequest);
      const { keepInBrowser } = await sendToFluxDown({
        ...source,
        url: downloadUrl,
        referrer,
        filename: resolveDownloadFilename(dispositionFilename, itemInfo.filename, downloadUrl, itemInfo.mime),
        fileSize: itemInfo.fileSize,
        mimeType: itemInfo.mime,
        capturedRequest,
        pageHost: urlHost(itemInfo.pageUrl || referrer || ""),
        held: true,
      });
      if (keepInBrowser) releaseToBrowser();
      else if (!(await cancelBrowserCopy())) {
        logWarn("[FluxDown] The browser kept its copy of a download FluxDown accepted:", downloadUrl);
      }
    } catch (error) {
      logError("[FluxDown] onDeterminingFilename interception failed:", error);
      releaseToBrowser();
    }
  };

  /** 右键链接没带上来源页，浏览器拿到的是登录页或错误页：取消它，改发原链接和来源页。 */
  const sendOriginalLink = async (link: LinkCaptureRequest<DispatchTarget>) => {
    if (!(await cancelBrowserCopy())) return;
    try {
      const result = await sendToFluxDown({ ...link, pageReferrer: true });
      if (!result.success && !result.deliveryUncertain) await fallbackAfterSendFailure(result);
    } catch (error) {
      logError("[FluxDown] failed to send the original link:", error);
      notify(t("notify.sendFailed"), link.url);
    }
  };

  const interceptAutomatically = async (
    itemInfo: DownloadItemInfo,
    referrer: string | undefined,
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
      logLeftToBrowser(downloadUrl, request);
      releaseToBrowser();
      return;
    }
    handledDownloads.set(downloadItem.id, "primary");
    if (!beginTakeover(request)) {
      logDuplicate(downloadItem);
      await cancelBrowserCopy();
      return;
    }
    console.log("[FluxDown] Handing download to FluxDown:", {
      url,
      downloadUrl,
      mime: itemInfo.mime,
      filename: itemInfo.filename,
      fileSize: itemInfo.fileSize,
      mode: settings.interceptMode,
    });
    try {
      await handOver(itemInfo, referrer, request, {
        origin: "intercept",
        ...takeDownloadEvidence(downloadItem, downloadUrl, referrer, request),
      });
    } finally {
      endTakeover(request);
    }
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

      const profiles = await getCachedProfiles();
      const pendingPolicy = browserDownloadSource.pendingDownloadPolicy(downloadUrl);
      if (pendingPolicy) await pendingPolicy;
      if (!isFilenamePending()) return;
      const request = requestRecordCache.matchDownload(downloadItem, downloadUrl);
      const { itemInfo, referrer } = collectItemInfo(request);
      const decision = downloadInterceptionDecision(itemInfo, settings, profiles);
      if (decision !== "intercept") {
        // A site exclusion is final; other decisions may need fuller download metadata.
        if (decision === "excluded" || itemInfo.mime || itemInfo.filename) releaseToBrowser();
        else handBackToFallback();
        return;
      }

      await interceptAutomatically(itemInfo, referrer, settings, request);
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

  // A right-click bypasses automatic site/file filters.
  const linkClaim = linkCapture.claim(downloadItem);
  if (linkClaim) {
    const probe = requestRecordCache.matchDownload(downloadItem, downloadUrl);
    // 没有记录是常态：Chromium 不向 webRequest 公开扩展后台自己发起的下载。它必然是无正文 GET，
    // 按手动发送从 Cookie 存储补齐上下文即可；有记录却看不全时才留给浏览器。
    if (linkClaim.kind !== "claimed" || downloadItem.state !== "in_progress" ||
        (probe && (!canTakeOverDownload(probe) || !claimRequest(probe)))) {
      releaseToBrowser();
      return;
    }
    handledDownloads.set(downloadItem.id, "primary");
    const { request: link } = linkClaim;
    const { itemInfo } = collectItemInfo(probe);
    const mime = itemInfo.mime?.toLowerCase() ?? "";
    if (mime.startsWith("text/html") || mime.startsWith("application/xhtml+xml")) void sendOriginalLink(link);
    else {
      void handOver(itemInfo, link.referrer || undefined, probe, {
        pageReferrer: true, channel: link.channel, tabId: link.tabId,
      });
    }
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

  const matchingRequest = requestRecordCache.matchDownload(downloadItem, downloadUrl);
  if (copiesTakenOverDownload(downloadItem, matchingRequest)) {
    // An existing takeover owns this response even if the duplicate item's
    // incomplete metadata would no longer pass the ordinary capture filters.
    logDuplicate(downloadItem);
    handledDownloads.set(downloadItem.id, "primary");
    void cancelBrowserCopy();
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
  if (cachedSettings !== null && cachedProfiles !== null &&
      !browserDownloadSource.pendingDownloadPolicy(downloadUrl)) {
    if (
      !cachedSettings.enabled ||
      hasActiveBypass(url) ||
      isAppKnownDown()
    ) {
      releaseToBrowser();
      return;
    }

    const { itemInfo, referrer } = collectItemInfo(matchingRequest);
    const decision = downloadInterceptionDecision(itemInfo, cachedSettings, cachedProfiles);
    if (decision === "intercept") {
      void interceptAutomatically(itemInfo, referrer, cachedSettings, matchingRequest);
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
  const isFilenamePending = () => handledDownloads.get(downloadItem.id) === "pending";
  handledDownloads.set(downloadItem.id, "pending");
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

/** Firefox 的响应头事件比 Chromium 多出服务器地址与发起文档。 */
type FirefoxHeadersDetails = Browser.webRequest.OnHeadersReceivedDetails & {
  ip?: string;
  originUrl?: string;
  documentUrl?: string;
};

/** 挂起中（或刚有结果）的响应，供重复点击共用。 */
const heldResponses = new WeakMap<RequestRecord, Promise<{ cancel?: boolean }>>();

// Firefox 专用：blocking webRequest 在源头处理导航下载。同步判断是否拦截，命中后返回 Promise，
// 响应挂起到 FluxDown 给出结果：受理才取消，否则原响应继续，由浏览器照常下载。
const onDownloadHeadersBlocking = (
  details: FirefoxHeadersDetails,
): Promise<{ cancel?: boolean }> | undefined => {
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
      const d = readDispositionHeader(
        { value: h.value, binaryValue: h.binaryValue ? new Uint8Array(h.binaryValue) : undefined },
        import.meta.env.FIREFOX,
      );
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
  // 导航只由目标地址所在作用域的 Service Worker 应答，来源页的作用域不相干。没有服务器 IP 的响应
  // 可能是它合成的，也可能来自缓存，分不清就留给浏览器。
  if ((scopes.covers(details.url) || scopes.covers(capturedRequest.originalUrl)) && !details.ip) return undefined;
  if (!beginTakeover(capturedRequest)) {
    // 同一标签页再点一次会中止先前挂起的响应。跟着等同一个结果，直接取消的话未受理时两边都没有。
    const previous = requestRecordCache.repeatedTakeover(capturedRequest);
    return (previous && heldResponses.get(previous)) ?? Promise.resolve({ cancel: true });
  }

  console.log("[FluxDown] Firefox blocking intercept (response held):", {
    url: details.url,
    contentType,
    contentLength,
    dispositionFilename,
  });

  const nameHints = downloadNameHints.takeNavigation(details.requestId, details.tabId);
  const browserSource = browserDownloadSource.takeNavigation(details);
  const held = (async () => {
    try {
      // 原始字节文件名需要发起页字符集先验时，取回后再重解码。
      const decodedFilename = await decodeDispositionWithPageCharset(
        contentDisposition,
        dispositionByteCarrier,
        details.tabId,
        details.url,
        dispositionFilename,
      );
      const { keepInBrowser } = await sendToFluxDown({
        url: details.url,
        referrer,
        filename: resolveDownloadFilename(decodedFilename, undefined, details.url, contentType),
        nameHints,
        browserSource,
        fileSize: itemInfo.fileSize,
        mimeType: itemInfo.mime,
        capturedRequest,
        pageHost: urlHost(itemInfo.pageUrl || referrer || ""),
        origin: "intercept",
        held: true,
      });
      if (!keepInBrowser) return { cancel: true };
    } catch (e) {
      logError("[FluxDown] Firefox blocking: sendToFluxDown threw:", e);
    } finally {
      endTakeover(capturedRequest);
    }
    // 放行后浏览器会建立下载项，兜底层不能再接一次。
    allowBypass(details.url);
    return {};
  })();
  heldResponses.set(capturedRequest, held);
  return held;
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
    observedDownloads.delete(downloadId);
    handledDownloads.delete(downloadId);
  }, 30_000);

  // Do not wait for the fallback timer when another item already owns this
  // response. A small duplicate could finish before the timer fires.
  const linkOwned = linkCapture.owns(downloadItem);
  if (!linkOwned && downloadItem.state !== "interrupted" && !handledDownloads.has(downloadId) &&
      copiesTakenOverDownload(downloadItem, requestRecordCache.matchDownload(downloadItem, finalUrl))) {
    logDuplicate(downloadItem);
    handledDownloads.set(downloadId, "fallback");
    void cancelFallbackDownload(downloadItem).then((canceled) => {
      if (!canceled) handledDownloads.set(downloadId, "released");
    });
    return;
  }

  observedDownloads.set(downloadId, downloadItem);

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
