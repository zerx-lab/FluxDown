/**
 * 发送层：把下载交给 FluxDown（NMH / 远程 / Android Intent，经 download-dispatch 路由；或 fluxdown:// 协议），以及失败回退。
 */
import { browser } from "wxt/browser";
import type { Browser } from "wxt/browser";
import { profileFor } from "@/utils/site-profiles";
import { sendDownloadRequest, warmupNativeHost, isUnreachableFailure } from "@/utils/download-dispatch";
import type { DispatchTarget } from "@/utils/download-dispatch";
import { captureOutcomeCounts, hasQuietCaptureReceipt, type DeliveryCounts } from "@/utils/capture-receipts";
import type { ApiResponse, DownloadRequest } from "@/utils/native-messaging";
import { extractCleanFilename } from "@/utils/filename";
import { hasHlsExtension } from "@/utils/hls-playlist";
import { t } from "@/utils/i18n";
import { allowBypass, claimAppDownNotice, isAppKnownDown, markAppDown, markAppUp, probeAppReachable } from "./breaker";
import { notify } from "./notify";
import type { SendResult } from "./protocol";
import { extractCapturedAuth, SKIP_HEADERS, withBrowserUserAgent } from "./request-cache";
import { isBodylessGet } from "./request-record";
import type { CapturedGetRequest, RequestRecord, RequestScope } from "./request-record";
import { getCachedProfiles, getCachedSettings } from "./settings-cache";
import { incrementStat } from "./stats";
import { maybeArmTaskPollForChannel } from "./tasks";
import { getEngine } from "./rules-store";
import { logError, logWarn } from "@/utils/error-log";
import { hasDownloadsApi, isAndroidPlatform } from "@/utils/platform";
import { ANDROID_UNSUPPORTED_MESSAGES } from "./android-handoff";
import { openInHandoffTab } from "./handoff-tab";
import { createSendDeduper, interceptDedupeKey } from "./send-dedupe";

/**
 * 补上 request 阶段 headers 规则为该 URL 声明的请求头，只补缺失的名字（浏览器真实请求头优先）。
 * 单条与批量下载共用。
 */
function withRuleHeaders(url: string, pageUrl: string, headers: Record<string, string>): Record<string, string> {
  const present = new Set(Object.keys(headers).map((name) => name.toLowerCase()));
  const missing = Object.entries(getEngine().requestHeaders(url, pageUrl)).filter(([name]) => !present.has(name.toLowerCase()));
  return missing.length > 0 ? { ...headers, ...Object.fromEntries(missing) } : headers;
}

/** Mark only the referrer and UA the extension actually synthesized. */
export function manualReplayContext(
  url: string, referrer: string | undefined, headers: Record<string, string>, fromPage?: boolean, contextUnknown?: true,
): Pick<DownloadRequest, "referrer" | "headers" | "routingHints"> {
  const ruleHeaders = withRuleHeaders(url, referrer || "", headers);
  const replayHeaders = withBrowserUserAgent(ruleHeaders);
  const fallbackUserAgent = replayHeaders !== ruleHeaders;
  const pageReferrer = Boolean(referrer && fromPage);
  return {
    referrer: referrer || "",
    headers: Object.keys(replayHeaders).length > 0 ? replayHeaders : undefined,
    routingHints: pageReferrer || fallbackUserAgent || contextUnknown
      ? { ...(pageReferrer ? { pageReferrer } : {}), ...(fallbackUserAgent ? { fallbackUserAgent } : {}), ...(contextUnknown ? { contextUnknown } : {}) }
      : undefined,
  };
}

/** Fresh requests use the source tab's cookie store; observed captures never substitute credentials. */
export function browserCookieContext(tabId?: number) {
  let store: Promise<string> | undefined;
  return async (url: string, captured?: string, contextUnknown?: boolean): Promise<{ cookies: string; contextUnknown?: true }> => {
    if (contextUnknown) return { cookies: captured ?? "", contextUnknown: true };
    if (captured !== undefined) return { cookies: captured };
    if (!/^https?:/i.test(url)) return { cookies: "" };

    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      const cookies = await Promise.race([
        (async () => {
          if (tabId === undefined || tabId < 0) return browser.cookies.getAll({ url });
          store ??= browser.cookies.getAllCookieStores().then((stores) => {
            const match = stores.find(({ tabIds }) => tabIds.includes(tabId));
            if (!match) throw new Error("no cookie store for source tab");
            return match.id;
          });
          return browser.cookies.getAll({ url, storeId: await store });
        })(),
        new Promise<Browser.cookies.Cookie[]>((_, reject) => {
          timer = setTimeout(() => reject(new Error("cookies timeout")), 500);
        }),
      ]);
      return { cookies: cookies.map((c) => `${c.name}=${c.value}`).join("; ") };
    } catch (error) {
      logWarn("[FluxDown] Failed/timeout to extract cookies via API:", error);
      return { cookies: "", contextUnknown: true };
    } finally {
      clearTimeout(timer);
    }
  };
}

/** URL-only protocol handoff cannot carry any real replay context. */
export function canUseLegacyProtocol(request: DownloadRequest): boolean {
  const hints = request.routingHints;
  if (hints?.contextUnknown || request.cookies || request.saveDir || request.method || request.body ||
      request.nameHints || request.browserSource ||
      request.audioUrl || request.fileSize || request.mimeType || (request.referrer && !hints?.pageReferrer)) return false;
  const headers = Object.keys(request.headers ?? {});
  return headers.length === 0 || (hints?.fallbackUserAgent === true &&
    headers.length === 1 && headers[0].toLowerCase() === "user-agent");
}

export function captureDeliveryWarning({
  failedCount = 0, uncertainCount = 0, pendingCount,
}: DeliveryCounts): string | undefined {
  const issues = failedCount || uncertainCount
    ? t("notify.deliveryReport", { failed: String(failedCount), uncertain: String(uncertainCount) })
    : undefined;
  if (!pendingCount) return issues;
  const waiting = t("notify.deliveryPending", { count: String(pendingCount) });
  return issues ? `${issues} ${waiting}` : waiting;
}

/** Main/legacy hosts can report pending confirmations through IDs alone. */
export function captureOutcomeDetails(response: ApiResponse) {
  const counts = captureOutcomeCounts(response);
  const pendingCount = counts.pendingCount ?? 0;
  let warning = captureDeliveryWarning({ ...counts, pendingCount });
  if (response.deliveryUncertain && !counts.uncertainCount) {
    const uncertain = t("notify.deliveryUncertainDetail");
    warning = warning ? `${warning} ${uncertain}` : uncertain;
  }
  return { ...counts, pendingCount, warning };
}

/** 一次发送请求（单条下载）。 */
export interface SendInput {
  url: string;
  referrer?: string;
  filename?: string;
  nameHints?: DownloadRequest["nameHints"];
  browserSource?: DownloadRequest["browserSource"];
  fileSize?: number;
  mimeType?: string;
  hlsHint?: boolean;
  /** 重定向前的 URL：用于回退查找 headers。 */
  originalUrl?: string;
  /** Download URL's transaction, snapshotted before canceling the browser request. */
  capturedRequest?: CapturedGetRequest;
  /** 嗅探资源的网络请求范围，禁止退回其他标签页或帧的同址缓存。 */
  requestScope?: RequestScope;
  storedCookies?: string;
  storedHeaders?: Record<string, string>;
  contextUnknown?: boolean;
  /** 离散音视频轨对的音频轨 URL；非空 = 视频轨 + 音频轨配对，引擎分别下载后 mux。 */
  audioUrl?: string;
  /** 显式通道（绕过 remoteMode 路由）。 */
  channel?: DispatchTarget;
  /** 自动接管来源；只有浏览器下载拦截才跟踪确认回执并恢复已取消的下载项。 */
  origin?: "intercept" | "magnet";
  /** 来源页用于站点配置和通知，不是 HTTP Referer。 */
  pageHost?: string;
  /** 触发本次发送的浏览器 download id（仅用于去重命中时的诊断日志）。 */
  downloadId?: number;
}

export type SendOutcome = SendResult & Pick<ApiResponse, "data" | "captureTarget" | "deliveryNotSent">;

type SendObserver = (input: SendInput, outcome: SendOutcome, requiresReplay: boolean) => void;
const sendObservers: SendObserver[] = [];

/** 订阅发送回执（capture 跟踪等），避免 sender 反向依赖上层模块。 */
export function addSendObserver(observer: SendObserver): void {
  sendObservers.push(observer);
}

function hostOfUrl(url: string | undefined): string | undefined {
  if (!url) return undefined;
  try {
    return new URL(url).hostname || undefined;
  } catch {
    return undefined;
  }
}

/** 站点配置的保存目录：页面 host 优先，其次 referrer、下载 URL 的 host；全部为空则不下发。 */
export async function resolveSaveDir(input: SendInput): Promise<string | undefined> {
  const profiles = await getCachedProfiles();
  for (const host of [input.pageHost, hostOfUrl(input.referrer), hostOfUrl(input.url)]) {
    if (!host) continue;
    const { saveDir } = profileFor(profiles, host).profile;
    if (saveDir) return saveDir;
  }
  return undefined;
}

type DownloadSource = Pick<SendInput, "url" | "audioUrl" | "mimeType" | "fileSize" | "hlsHint">;

/** URL 后缀沿用引擎的 HLS 分派并跳过排队探测；无后缀时只有媒体入口能指定 HLS。 */
export function downloadHints({ url, audioUrl, mimeType, fileSize, hlsHint }: DownloadSource) {
  return !audioUrl && (hlsHint || hasHlsExtension(url))
    ? { mimeType, fileSize: -1, hlsHint: true }
    : { mimeType, fileSize };
}

/** fluxdown:// 只有地址和文件名。无后缀清单改走本机消息，避免丢失类型或切换到远端。 */
export function needsHlsHint(item: DownloadSource): boolean {
  return !item.audioUrl && item.hlsHint === true && !hasHlsExtension(item.url);
}

/**
 * 打开 fluxdown://download?url=...&filename=... 协议 URL，触发系统唤起
 * 已注册该协议的应用（交接标签页复用与回收见 handoff-tab.ts）。
 */
export async function openProtocolUrl(
  url: string,
  filename?: string,
): Promise<boolean> {
  const params = new URLSearchParams({ url });
  if (filename) params.set("filename", filename);
  const protocolUrl = `fluxdown://download?${params.toString()}`;
  console.log("[FluxDown] protocol mode — opening:", protocolUrl);
  return openInHandoffTab(protocolUrl);
}

type BrowserDownloadHeaders = NonNullable<Browser.downloads.DownloadOptions["headers"]>;

// The downloads APIs reject an entire request when a supplied header is unsafe.
// Firefox specifically permits Referer and User-Agent; Chromium does not.
const forbiddenDownloadHeaders = new Set([
  "accept-charset", "accept-encoding", "access-control-request-headers",
  "access-control-request-method", "connection", "content-length", "cookie",
  "cookie2", "date", "dnt", "expect", "host", "keep-alive", "origin", "te",
  "trailer", "transfer-encoding", "upgrade", "via",
]);

function isForbiddenDownloadHeader(name: string, value: string): boolean {
  const lower = name.toLowerCase();
  return forbiddenDownloadHeaders.has(lower) || lower.startsWith("proxy-") ||
    lower.startsWith("sec-") ||
    (!import.meta.env.FIREFOX && (
      lower === "referer" || lower === "user-agent" || lower === "set-cookie" ||
      (/^x-(?:http-method(?:-override)?|method-override)$/.test(lower) &&
        value.split(",").some((method) => /^(?:CONNECT|TRACE|TRACK)$/i.test(method.trim())))
    ));
}

const browserMetadataHeaders = new Set([
  "sec-ch-ua", "sec-ch-ua-mobile", "sec-ch-ua-platform",
]);

const firefoxDocumentAccept = "text/html,application/xhtml+xml,application/xml;q=0.9,*/*;q=0.8";

function isFirefoxDefaultAcceptLanguage(value: string): boolean {
  const { languages, userAgent } = navigator;
  const version = Number(/\bFirefox\/(\d+)/.exec(userAgent)?.[1]);
  if (!languages.length || !version) return false;
  const captured = value.toLowerCase().split(",");
  if (captured.length !== languages.length) return false;
  return languages.every((language, index) => {
    const tag = language.toLowerCase();
    if (index === 0) return captured[index] === tag;
    // Gecko 147 switched from evenly distributing weights to 0.1 steps.
    const percent = version >= 147
      ? Math.max(10, 100 - index * 10)
      : Math.round(100 * (1 - index / languages.length));
    const weight = languages.length < 10 ? Math.round(percent / 10) / 10 : percent / 100;
    return captured[index] === (percent >= 100 ? tag : `${tag};q=${weight}`);
  });
}

function isCapturedBrowserDefault(
  name: string,
  value: string,
  capturedHeaders: Record<string, string> | undefined,
  tabNavigation: boolean,
): boolean {
  if (capturedHeaders?.[name] !== value) return false;
  const lower = name.toLowerCase();
  if (tabNavigation) {
    // Firefox Android restores a top-level navigation. Gecko's extension
    // principal is same-origin for hosts the extension can access; the
    // blocking listener can only capture a response on such a host.
    if (lower === "accept") return value === firefoxDocumentAccept;
    if (lower === "accept-language") return isFirefoxDefaultAcceptLanguage(value);
    if (lower === "sec-fetch-dest") return value === "document";
    if (lower === "sec-fetch-site") return value === "same-origin";
    if (lower === "upgrade-insecure-requests") return value === "1";
    // tabs.create does not carry the original click's Sec-Fetch-User gesture.
  }
  return (!tabNavigation && browserMetadataHeaders.has(lower)) ||
    (lower === "sec-fetch-dest" && value === "empty") ||
    (lower === "sec-fetch-mode" && value === "navigate") ||
    (lower === "sec-fetch-site" && value === "none") ||
    (lower === "user-agent" && value === navigator.userAgent);
}

function browserReplayHeaders(
  extraHeaders: Record<string, string>,
  captured: ReturnType<typeof extractCapturedAuth>,
  tabNavigation = false,
): BrowserDownloadHeaders | null {
  const headers = captured.rangeHeaders ?? [];
  for (const [name, value] of Object.entries(extraHeaders)) {
    const lower = name.toLowerCase();
    if (isCapturedBrowserDefault(name, value, captured.headers, tabNavigation)) continue;
    if (isForbiddenDownloadHeader(name, value)) return null;
    if ((lower === "range" || lower === "if-range") &&
      headers.some((header) => header.name.toLowerCase() === lower)) continue;
    headers.push({ name, value });
  }
  return headers;
}

/** Verify GET identity and required headers before canceling the live browser download. */
export function canTakeOverDownload(request: RequestRecord | null | undefined): request is CapturedGetRequest {
  if (!isBodylessGet(request)) return false;
  const sent = request.sentHeaders;
  // An open-tab recovery can only start a URL-only GET. With downloads.download
  // we can also replay settable headers, including Range and If-Range.
  if (!sent || sent.navigationPreload || sent.cookiesHidden || sent.incomplete || sent.cookies) return false;
  const canDownload = hasDownloadsApi();
  return !Object.entries(sent.headers).some(([name, value]) => {
    const lower = name.toLowerCase();
    if (SKIP_HEADERS.has(lower)) return !canDownload && (lower === "range" || lower === "if-range");
    return !isCapturedBrowserDefault(name, value, sent.headers, !canDownload) &&
      (!canDownload || isForbiddenDownloadHeader(name, value));
  });
}

interface FailedSend {
  input: SendInput;
  rejected: boolean;
  protocolLaunchFailed: boolean;
  notified: boolean;
  // null: a browser request cannot safely reproduce the original context.
  replay: BrowserDownloadHeaders | null;
}

// Key recovery by the actual send, not URL: concurrent requests to the same
// URL can have different credentials or form bodies.
const failedSends = new WeakMap<SendOutcome, FailedSend>();
const REJECT_NOTIFY_INTERVAL_MS = 30_000;
let _lastRejectNotifyAt = 0;

// ===== 自动拦截的短窗去重（#1048） =====
// 同一网络事务（或无事务的同一 URL）在发送/恢复中或送达后的短窗口内再次自动发送时，
// 复用第一次的结果；同 URL 的独立网络请求不能共享发送回执。
const INTERCEPT_DEDUPE_WINDOW_MS = 3000;
const interceptDeduper = createSendDeduper<SendOutcome>(INTERCEPT_DEDUPE_WINDOW_MS);

// ===== 核心：发送下载请求到 FluxDown App =====
export function sendToFluxDown(input: SendInput): Promise<SendOutcome> {
  // 只对自动拦截去重：用户从菜单 / 弹窗 / 面板显式发起的发送，重复点击就是想要两份。
  if (input.origin !== "intercept" || input.channel) return deliverToFluxDown(input);
  const key = interceptDedupeKey(input.url, input.capturedRequest);
  const { promise, reused } = interceptDeduper.run(key, () => deliverToFluxDown(input));
  if (reused) {
    console.info(
      "[FluxDown] duplicate intercept send suppressed:",
      { url: input.url, downloadId: input.downloadId },
      new Error("intercept dedupe").stack,
    );
  }
  return promise;
}

/** 单条与批量投递使用同一份凭据优先级。自动接管只能重放原始事务。 */
export async function resolveDownloadAuth(input: SendInput) {
  const { url, originalUrl, capturedRequest, requestScope, storedCookies, storedHeaders } = input;
  const browserCapture = input.origin === "intercept";
  const authFromCache = capturedRequest
    ? extractCapturedAuth(capturedRequest.sentHeaders)
    : extractAuthFromCache(url, originalUrl, requestScope);
  let cookieString = authFromCache.cookies || "";
  if (!capturedRequest && (authFromCache.cookies || authFromCache.headers || authFromCache.rangeHeaders)) {
    requestHeaderCache.delete(url, requestScope);
    if (originalUrl && originalUrl !== url) requestHeaderCache.delete(originalUrl, requestScope);
  }

  // 策略 2：chrome.cookies API（兜底），500ms 超时保护。
  if (!capturedRequest && !browserCapture && !cookieString) {
    try {
      const cookiesResult = await Promise.race([
        browser.cookies.getAll({ url }),
        new Promise<Browser.cookies.Cookie[]>((_, reject) =>
          setTimeout(() => reject(new Error("cookies timeout")), 500),
        ),
      ]);
      cookieString = cookiesResult.map((c) => `${c.name}=${c.value}`).join("; ");
    } catch (e) {
      logWarn("[FluxDown] Failed/timeout to extract cookies via API:", e);
    }
  }

  return {
    authFromCache,
    cookieString: cookieString || storedCookies || "",
    extraHeaders: authFromCache.headers ?? storedHeaders ?? {},
  };
}

async function deliverToFluxDown(input: SendInput): Promise<SendOutcome> {
  const { url, referrer, filename, audioUrl, channel, capturedRequest } = input;
  let target = channel;
  const automatic = input.origin !== undefined && !channel;
  const browserCapture = input.origin === "intercept";
  let protocolLaunchFailed = false;
  // === fluxdown:// 自定义协议模式 ===
  // 开启后跳过 NMH/远端投递，经协议 URL 唤起 FluxDown 客户端。
  // 限制：不经过 NMH，Cookie/Headers/method/body 无法携带，适用于公开文件。仅桌面：Android 由 Intent 交接（可携带 Cookie / 请求头）取代。
  {
    const protocolSettings = await getCachedSettings();
    // fluxdown:// 只承载单 URL；音视频分轨对必须继续走 NMH/远程，
    // 否则音频轨会被静默丢弃，最终得到无声视频。
    const protocolMode = protocolSettings.enableFluxdownProtocol && !audioUrl && !channel && !(await isAndroidPlatform());
    if (protocolMode && needsHlsHint(input)) {
      target = "local";
    } else if (protocolMode && canUseProtocol(capturedRequest)) {
      const ok = await openProtocolUrl(url, filename);
      if (ok) {
        await incrementStat("sent");
        if (await shouldNotifyChannel("local")) {
          const shownName = filename || extractCleanFilename(undefined, url) || url;
          notify(t("notify.downloadSent"), t("notify.sentToFluxDown", { name: shownName }));
        }
        return { success: true, channel: "local" };
      }
      // The browser declined navigation; nothing was submitted to the app.
      protocolLaunchFailed = true;
    } else if (input.origin === "magnet" && isAppKnownDown()) {
      // Only NMH/HTTP routing is covered by the breaker. A refused magnet
      // handoff lets the content script delegate to the system handler.
      return { success: false };
    }
  }

  // === 预热 NMH 链路（fire-and-forget） ===
  // App 冷启动 ~0.7-1s，下方 cookie/认证收集最多 ~500ms。先发 warmup 让两者并行。
  if (!protocolLaunchFailed && (!channel || channel === "local")) warmupNativeHost(automatic);

  const { authFromCache, cookieString, extraHeaders } = await resolveDownloadAuth(input);

  // For a browser takeover, the page URL is only for site selection. Do not
  // manufacture a Referer, UA, cookies, or rule-derived headers for that request.
  const appHeaders = browserCapture ? extraHeaders : withBrowserUserAgent(withRuleHeaders(url, referrer || "", extraHeaders));

  // A matched browser transaction supplies its own headers; page metadata is
  // only used for site selection. Manual fresh requests can supply replay hints.
  const request: DownloadRequest = {
    url,
    filename: filename || "",
    ...(input.origin === "intercept" && input.nameHints ? { nameHints: input.nameHints } : {}),
    ...(input.origin === "intercept" && input.browserSource ? { browserSource: input.browserSource } : {}),
    referrer: browserCapture ? capturedRequest?.sentHeaders?.referrer ?? "" : referrer || "",
    cookies: cookieString,
    headers: Object.keys(appHeaders).length ? appHeaders : undefined,
    ...downloadHints(input),
    audioUrl: audioUrl || undefined,
    saveDir: await resolveSaveDir(input),
  };

  let protocolLaunchFailed = false;
  if (useProtocol && !auth.rangeHeaders && canUseLegacyProtocol(request)) {
    if (await openProtocolUrl(url, filename)) {
      await incrementStat("sent");
      if (await shouldNotifyChannel("local")) {
        const shownName = filename || extractCleanFilename(undefined, url) || url;
        notify(t("notify.downloadSent"), t("notify.sentToFluxDown", { name: shownName }));
      }
      return { success: true, channel: "local" };
    }
    protocolLaunchFailed = true;
  } else if (input.origin === "magnet" && isAppKnownDown()) {
    return { success: false };
  }

  if (useProtocol && !protocolLaunchFailed) warmupNativeHost();
  const response: ApiResponse = protocolLaunchFailed
    ? { success: false, channel: "local" }
    : await sendDownloadRequest(request, target, automatic);
  const outcome: SendOutcome = {
    success: response.success,
    channel: response.channel,
    data: response.data,
    captureTarget: response.captureTarget,
    ...(response.taskId ? { taskId: response.taskId } : {}),
    ...(failedCount !== undefined ? { failedCount } : {}),
    ...(uncertainCount !== undefined ? { uncertainCount } : {}),
    ...(pendingCount ? { pendingCount } : {}),
    ...(warning ? { warning } : {}),
    ...(response.deliveryUncertain ? { message: t("notify.deliveryUncertainDetail") }
      : response.message && !response.success ? { message: response.message } : {}),
    ...(response.captureReceipt ? { acceptedBatchItems: response.captureReceipt.accepted } : {}),
    ...(response.deliveryUncertain || uncertainCount ? { deliveryUncertain: true } : {}),
    ...(response.deliveryNotSent ? { deliveryNotSent: response.deliveryNotSent } : {}),
  };
  // The source page URL is useful to FluxDown/rules, but is not a captured
  // Referer header. Only use headers actually captured or explicitly supplied.
  const tabNavigation = browserCapture && capturedRequest !== undefined && !hasDownloadsApi();
  const headers = contextUnknown ? null : browserReplayHeaders(extraHeaders, auth, tabNavigation);
  if (response.data !== undefined) {
    const requiresReplay = Boolean(
      request.cookies || request.audioUrl || headers === null || headers.length,
    );
    for (const observer of sendObservers) observer(input, outcome, requiresReplay);
  }
  if (response.deliveryUncertain || (!response.success && outcome.deliveryUncertain)) {
    notify(t("notify.deliveryUncertain"), warning ?? t("notify.deliveryUncertainDetail"));
    await incrementStat("failed");
    // 探测自动路由只影响后续拦截，不能作为重发这次请求的依据。
    if (automatic) await refreshAutomaticRoute();
    return outcome;
  }
  const quietReceipt = hasQuietCaptureReceipt(response.data);
  const notifyOk = !quietReceipt && await shouldNotifyChannel(response.channel);

  if (response.success) {
    // 发送成功 → 本机 App 在线，立即解除可用性熔断；远程成功不代表本机在线。
    if (response.channel !== "remote") markAppUp();
    if (failedCount || uncertainCount) await incrementStat("failed");
    else await incrementStat("sent");
    if (!failedCount && !uncertainCount && !pendingCount) maybeArmTaskPollForChannel(response.channel);
    // Acknowledgment, confirmation and actual device dispatch are distinct.
    if (!quietReceipt && warning && (notifyOk || failedCount || uncertainCount)) {
      notify(t("notify.deliveryIssue"), warning);
    } else if (!warning && notifyOk) {
      const shownName = filename || extractCleanFilename(undefined, url) || url;
      notify(t("notify.downloadSent"), t("notify.sentToFluxDown", { name: shownName }));
    }
    return outcome;
  }

  await incrementStat("failed");
  logWarn("[FluxDown] sendToFluxDown failed:", response.message, "url:", url);
  if (notifyOk) {
    notify(t("notify.sendFailed"), describeSendError(response.message));
  }
  if (response.unsafeToReplay) return outcome;
  const rejected = !protocolLaunchFailed && !response.deliveryNotSent && !isUnreachableFailure(response);
  if (input.origin === "magnet") {
    if (!rejected && !protocolLaunchFailed) await refreshAutomaticRoute();
  } else {
    // Required headers are all settable; never retry by dropping any.
    const replay = !channel && !request.cookies && !request.audioUrl ? headers : null;
    const failure = { input, rejected, protocolLaunchFailed, notified: quietReceipt || notifyOk, replay };
    // Automatic browser recovery is part of the shared send, not a side effect
    // repeated by each download item waiting on that send.
    if (input.origin === "intercept" && !channel) await restoreFailedSend(outcome, failure);
    else failedSends.set(outcome, failure);
  }
  return outcome;
}

/**
 * 把发送失败的原始 message 转成用户可读文案：
 * 远程通道的稳定前缀（remote_*）映射到与 popup「测试连接」一致的 i18n 文案，
 * 其余（NMH 超时/端口断开/服务端业务错误）原样带入通用连接失败模板。
 */
export function describeSendError(message?: string): string {
  if (message === "remote_auth_failed") return t("remote.testAuthFailed");
  if (message === "remote_not_configured")
    return t("remote.testNotConfigured");
  if (message?.startsWith("remote_unreachable"))
    return t("remote.testUnreachable");
  if (message && ANDROID_UNSUPPORTED_MESSAGES.has(message)) return t("notify.androidUnsupported");
  if (message === "android_handoff_failed") return t("notify.androidHandoffFailed");
  return t("notify.connectionFailed", { message: message || "unknown" });
}

/**
 * 任务发送通知的按通道开关（配置页「通用」分类）：
 * "remote" → notifyRemoteTask，"local"/未标记（直连 NMH 旧路径）→ notifyLocalTask。
 */
export async function shouldNotifyChannel(
  channel?: "local" | "remote",
): Promise<boolean> {
  const settings = await getCachedSettings();
  return channel === "remote"
    ? settings.notifyRemoteTask !== false
    : settings.notifyLocalTask === true;
}

/** Restore a canceled download, without dropping required context on failure. */
export async function fallbackToBrowserDownload(
  url: string,
  filename: string | undefined,
  headers?: BrowserDownloadHeaders | null,
) {
  const canDownload = hasDownloadsApi();
  if (headers === null || (!canDownload && headers?.length)) {
    notify(t("notify.sendFailed"), url);
    return;
  }
  allowBypass(url);
  try {
    if (!canDownload) {
      // Firefox for Android has no downloads API; only a URL-only GET can be restored.
      await browser.tabs.create({ url, active: true });
    } else {
      await browser.downloads.download({
        url,
        ...(filename ? { filename } : {}),
        ...(headers?.length ? { headers } : {}),
      });
    }
  } catch (e) {
    logError(
      "[FluxDown] Fallback: failed to re-initiate browser download:",
      e,
    );
    // Both browsers reject headers the downloads API cannot set. Never retry by
    // dropping them: the original server may require them.
    notify(t("notify.sendFailed"), url);
  }
}

/** Probe only to choose the route for later captures, not to infer delivery. */
async function refreshAutomaticRoute(): Promise<boolean> {
  const available = await probeAppReachable();
  if (available) markAppUp();
  else markAppDown();
  return available;
}

/** Claim and recover a confirmed failed handoff once. */
export async function fallbackAfterSendFailure(outcome: SendOutcome): Promise<void> {
  const failed = failedSends.get(outcome);
  if (!failed) return;
  failedSends.delete(outcome);
  await restoreFailedSend(outcome, failed);
}

async function restoreFailedSend(outcome: SendOutcome, failed: FailedSend): Promise<void> {
  const { input: { url, filename, channel }, rejected, protocolLaunchFailed, notified, replay } = failed;
  const { message } = outcome;
  // 显式通道（用户手动选「本机 / 远程」）：失败只通知，不探活、不熔断、不回退浏览器下载。
  if (channel) {
    if (!notified) {
      notify(t("notify.sendFailed"), describeSendError(message));
    }
    return;
  }
  if (rejected) {
    const { fallbackOnReject } = await getCachedSettings();
    const now = Date.now();
    // 回退关闭时只通知：用户明确不希望被拒绝的下载落回浏览器。
    const mustNotify = !fallbackOnReject && !notified;
    if (
      mustNotify ||
      (!notified && now - _lastRejectNotifyAt > REJECT_NOTIFY_INTERVAL_MS)
    ) {
      _lastRejectNotifyAt = now;
      notify(t("notify.sendFailed"), describeSendError(message));
    }
    if (!fallbackOnReject) return;
    logWarn(
      "[FluxDown] Send rejected by FluxDown — falling back to browser download:",
      message,
      url,
    );
    await fallbackToBrowserDownload(url, filename, replay);
    return;
  }

  // Delivery uncertainty is handled before recovery. An unreachable result
  // or a structured native non-delivery receipt is not a business rejection.
  if (!protocolLaunchFailed && !(await refreshAutomaticRoute()) && claimAppDownNotice()) {
    notify(t("notify.appUnavailable"), t("notify.appUnavailableDetail"));
  }
  await fallbackToBrowserDownload(url, filename, replay);
}
