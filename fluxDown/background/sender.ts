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
import { extractCapturedAuth, withBrowserUserAgent } from "./request-cache";
import { isBodylessGet } from "./request-record";
import type { CapturedGetRequest, RequestRecord } from "./request-record";
import { getCachedProfiles, getCachedSettings } from "./settings-cache";
import { incrementStat } from "./stats";
import { maybeArmTaskPollForChannel } from "./tasks";
import { getEngine } from "./rules-store";
import { logError, logWarn } from "@/utils/error-log";
import { hasDownloadsApi, isAndroidPlatform } from "@/utils/platform";
import { ANDROID_UNSUPPORTED_MESSAGES } from "./android-handoff";
import { openInHandoffTab } from "./handoff-tab";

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
  if (hints?.contextUnknown || request.hlsHint || request.cookies || request.saveDir || request.method || request.body ||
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
  /** The referrer is synthesized source-page metadata, not an actual request header. */
  pageReferrer?: boolean;
  tabId?: number;
  /** Download URL's transaction, snapshotted before canceling the browser request. */
  capturedRequest?: CapturedGetRequest;
  storedCookies?: string;
  storedHeaders?: Record<string, string>;
  contextUnknown?: boolean;
  /** 离散音视频轨对的音频轨 URL；非空 = 视频轨 + 音频轨配对，引擎分别下载后 mux。 */
  audioUrl?: string;
  /** 显式通道（绕过 remoteMode 路由）。 */
  channel?: DispatchTarget;
  /** 自动接管来源；只有浏览器下载拦截才跟踪确认回执并恢复已取消的下载项。 */
  origin?: "intercept" | "magnet";
  /** 浏览器的原下载还在等结果：未受理时由调用方按 `keepInBrowser` 放行，这里不重新下载。 */
  held?: true;
  /** 来源页用于站点配置和通知，不是 HTTP Referer。 */
  pageHost?: string;
}

export type SendOutcome = SendResult & Pick<ApiResponse, "data" | "captureTarget" | "deliveryNotSent"> & {
  /** 仅 `held`：FluxDown 没有确认受理，原下载应在浏览器里继续。 */
  keepInBrowser?: boolean;
};

type SendObserver = (input: SendInput, outcome: SendOutcome) => void;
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
// The browser adds its own Cookie, User-Agent and Sec-* to the new request.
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

/** 让浏览器重新下载时能带回的原请求头；浏览器不许设置的丢弃，不因此放弃重新下载。 */
function browserReplayHeaders(
  extraHeaders: Record<string, string>,
  rangeHeaders: BrowserDownloadHeaders = [],
): BrowserDownloadHeaders {
  const headers = [...rangeHeaders];
  for (const [name, value] of Object.entries(extraHeaders)) {
    if (isForbiddenDownloadHeader(name, value)) continue;
    const lower = name.toLowerCase();
    if ((lower === "range" || lower === "if-range") &&
      headers.some((header) => header.name.toLowerCase() === lower)) continue;
    headers.push({ name, value });
  }
  return headers;
}

/**
 * FluxDown 能否照原样重新发出这次请求：无正文 GET，且发出的请求头都看得到。
 *
 * 只看 FluxDown 能不能重现，不看浏览器能不能：浏览器的原下载在受理前一直留着，不需要重放。
 * 带 Cookie、Referer、Sec-Fetch-* 正是网页点击的常态，不得据此放弃接管。
 */
export function canTakeOverDownload(request: RequestRecord | null | undefined): request is CapturedGetRequest {
  if (!isBodylessGet(request)) return false;
  const sent = request.sentHeaders;
  return sent !== undefined && !sent.navigationPreload && !sent.cookiesHidden && !sent.incomplete;
}

interface FailedSend {
  input: SendInput;
  rejected: boolean;
  protocolLaunchFailed: boolean;
  notified: boolean;
  // null: one browser request cannot stand in for this download.
  replay: BrowserDownloadHeaders | null;
}

// Key recovery by the actual send, not URL: concurrent requests to the same
// URL can have different credentials or form bodies.
const failedSends = new WeakMap<SendOutcome, FailedSend>();
const REJECT_NOTIFY_INTERVAL_MS = 30_000;
let _lastRejectNotifyAt = 0;

// ===== 核心：发送下载请求到 FluxDown App =====
export async function sendToFluxDown(input: SendInput): Promise<SendOutcome> {
  const { url, referrer, filename, storedCookies, storedHeaders, audioUrl, channel, capturedRequest } = input;
  const automatic = input.origin !== undefined && !channel;
  const browserCapture = input.origin === "intercept";
  const settings = await getCachedSettings();
  // The legacy protocol cannot carry a separate audio track or any replay metadata.
  const useProtocol = settings.enableFluxdownProtocol && !audioUrl && !channel && !(await isAndroidPlatform());
  if (!useProtocol && (!channel || channel === "local")) warmupNativeHost(automatic);

  const captured = capturedRequest?.sentHeaders;
  const auth = extractCapturedAuth(captured);
  const extraHeaders = (captured ? auth.headers : storedHeaders) ?? {};
  // 看不全请求头的捕获（`partial`）与手动发送一样，从来源标签页的 Cookie 存储和下载项的 Referer 补齐。
  const complete = captured !== undefined && !captured.partial;
  const { cookies, contextUnknown: unknownCookies } = complete
    ? { cookies: auth.cookies ?? "", contextUnknown: auth.contextUnknown }
    : await browserCookieContext(input.tabId ?? captured?.source?.tabId)(url, storedCookies, input.contextUnknown);
  const contextUnknown = input.contextUnknown || unknownCookies ? true : undefined;

  // A fully visible browser transaction supplies its own headers; page metadata is
  // only used for site selection. Other requests can supply replay hints.
  const request: DownloadRequest = {
    url,
    filename: filename || "",
    ...(browserCapture && input.nameHints ? { nameHints: input.nameHints } : {}),
    ...(browserCapture && input.browserSource ? { browserSource: input.browserSource } : {}),
    cookies,
    ...(browserCapture && complete ? {
      referrer: captured.referrer ?? "",
      headers: auth.headers,
      routingHints: contextUnknown ? { contextUnknown } : undefined,
    } : manualReplayContext(url, captured?.referrer ?? referrer, extraHeaders,
      !captured?.referrer && input.pageReferrer, contextUnknown)),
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
    : await sendDownloadRequest(request, useProtocol ? "local" : channel, automatic);
  const { failedCount, uncertainCount, pendingCount, warning } = captureOutcomeDetails(response);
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
  const uncertain = Boolean(response.deliveryUncertain || (!response.success && outcome.deliveryUncertain));
  const rejected = !response.success && !uncertain && !protocolLaunchFailed && !response.deliveryNotSent &&
    !isUnreachableFailure(response);
  if (input.held && !channel) {
    // 没有确认受理，还留着的原下载就继续。结果不明时最坏是多出一份，取消则可能两边都没有。
    outcome.keepInBrowser = uncertain ||
      (!response.success && !response.unsafeToReplay && (!rejected || settings.fallbackOnReject));
  }
  // 原下载继续时不再跟踪回执：之后若报失败，回退会让浏览器又下一遍。
  if (response.data !== undefined && !outcome.keepInBrowser) {
    for (const observer of sendObservers) observer(input, outcome);
  }
  if (uncertain) {
    notify(t("notify.deliveryUncertain"), outcome.keepInBrowser
      ? t("notify.deliveryUncertainKept")
      : warning ?? t("notify.deliveryUncertainDetail"));
    await incrementStat("failed");
    // 探测自动路由只影响后续拦截，不能作为重发这次请求的依据；原下载等着结果，不为探测多等。
    const probe = automatic ? refreshAutomaticRoute() : undefined;
    if (!input.held) await probe;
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
  if (input.origin === "magnet") {
    if (!rejected && !protocolLaunchFailed) await refreshAutomaticRoute();
  } else {
    // 浏览器一次请求下不全音视频分轨；上下文不明时也不替用户猜。
    const replay = contextUnknown || request.audioUrl ? null : browserReplayHeaders(extraHeaders, auth.rangeHeaders);
    const failure = { input, rejected, protocolLaunchFailed, notified: quietReceipt || notifyOk, replay };
    if (input.held) {
      // 提示与可用性探测放在后面做：原下载等着结果。
      restoreFailedSend(outcome, failure).catch((e: unknown) =>
        logWarn("[FluxDown] failed to report an unaccepted download:", e));
    }
    // Automatic browser recovery is part of the shared send, not a side effect
    // repeated by each download item waiting on that send.
    else if (input.origin === "intercept" && !channel) await restoreFailedSend(outcome, failure);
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

/**
 * 让浏览器重新下载一个已经取消（或从未开始）的链接。Cookie 由浏览器自带，尽力带回其余原请求头；
 * Chromium 设不了 Referer，校验来源页的站点可能拒绝，失败会显示在浏览器的下载里。
 */
export async function fallbackToBrowserDownload(
  url: string,
  filename: string | undefined,
  headers?: BrowserDownloadHeaders | null,
) {
  if (headers === null) {
    notify(t("notify.sendFailed"), url);
    return;
  }
  allowBypass(url);
  try {
    if (!hasDownloadsApi()) {
      // Firefox for Android has no downloads API; a new tab can only request the URL itself.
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
  const { input: { url, filename, channel, held }, rejected, protocolLaunchFailed, notified, replay } = failed;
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
    if (!held) await fallbackToBrowserDownload(url, filename, replay);
    return;
  }

  // Delivery uncertainty is handled before recovery. An unreachable result
  // or a structured native non-delivery receipt is not a business rejection.
  if (!protocolLaunchFailed && !(await refreshAutomaticRoute()) && claimAppDownNotice()) {
    notify(t("notify.appUnavailable"), t("notify.appUnavailableDetail"));
  }
  if (!held) await fallbackToBrowserDownload(url, filename, replay);
}
