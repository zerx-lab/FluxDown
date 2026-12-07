/**
 * 发送层：把下载交给 FluxDown（NMH / 远程 / Android Intent，经 download-dispatch 路由；或 fluxdown:// 协议），以及失败回退。
 */
import { browser } from "wxt/browser";
import type { Browser } from "wxt/browser";
import { profileFor } from "@/utils/site-profiles";
import { sendDownloadRequest, warmupNativeHost, isUnreachableFailure } from "@/utils/download-dispatch";
import type { DispatchTarget } from "@/utils/download-dispatch";
import type { ApiResponse, DownloadRequest } from "@/utils/native-messaging";
import { extractCleanFilename } from "@/utils/filename";
import { t } from "@/utils/i18n";
import { allowBypass, claimAppDownNotice, markAppDown, markAppUp, probeAppReachable } from "./breaker";
import { notify } from "./notify";
import type { SendResult } from "./protocol";
import { extractAuthFromCache, extractCapturedAuth, requestHeaderCache, SKIP_HEADERS, withBrowserUserAgent } from "./request-cache";
import type { CapturedBody, RequestRecord } from "./request-record";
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
export function withRuleHeaders(url: string, pageUrl: string, headers: Record<string, string>): Record<string, string> {
  const present = new Set(Object.keys(headers).map((name) => name.toLowerCase()));
  const missing = Object.entries(getEngine().requestHeaders(url, pageUrl)).filter(([name]) => !present.has(name));
  return missing.length > 0 ? { ...headers, ...Object.fromEntries(missing) } : headers;
}

/** 一次发送请求（单条下载）。 */
export interface SendInput {
  url: string;
  referrer?: string;
  filename?: string;
  fileSize?: number;
  mimeType?: string;
  /** 重定向前的 URL：用于回退查找 headers。 */
  originalUrl?: string;
  /** Download URL's transaction, snapshotted before canceling the browser request. */
  capturedRequest?: RequestRecord;
  storedCookies?: string;
  storedHeaders?: Record<string, string>;
  /** 离散音视频轨对的音频轨 URL；非空 = 视频轨 + 音频轨配对，引擎分别下载后 mux。 */
  audioUrl?: string;
  /** 显式通道（绕过 remoteMode 路由）。 */
  channel?: DispatchTarget;
  /** 自动接管来源；只有浏览器下载拦截才跟踪确认回执并恢复已取消的下载项。 */
  origin?: "intercept" | "magnet";
  /** 页面 host：用于查站点配置（保存目录）；缺省取 referrer / URL 的 host。 */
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

interface BrowserReplayContext {
  readonly headers?: Browser.downloads.DownloadOptions["headers"];
  readonly method?: string;
  readonly body?: CapturedBody;
}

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

function isCapturedBrowserDefault(name: string, value: string, capturedHeaders?: Record<string, string>): boolean {
  const lower = name.toLowerCase();
  return capturedHeaders?.[name] === value &&
    (browserMetadataHeaders.has(lower) ||
      (lower === "sec-fetch-dest" && value === "empty") ||
      (lower === "sec-fetch-mode" && value === "navigate") ||
      // A download started by the extension cannot inherit the original page's site relation.
      (lower === "sec-fetch-site" && value === "none") ||
      (lower === "user-agent" && value === navigator.userAgent));
}

function browserReplayHeaders(
  extraHeaders: Record<string, string>,
  captured: ReturnType<typeof extractAuthFromCache>,
): NonNullable<BrowserReplayContext["headers"]> | null {
  const headers = captured.rangeHeaders ?? [];
  for (const [name, value] of Object.entries(extraHeaders)) {
    const lower = name.toLowerCase();
    if (isCapturedBrowserDefault(name, value, captured.headers)) continue;
    if (isForbiddenDownloadHeader(name, value)) return null;
    if ((lower === "range" || lower === "if-range") &&
      headers.some((header) => header.name.toLowerCase() === lower)) continue;
    headers.push({ name, value });
  }
  return headers;
}

/** Verify request identity, body capture, and restricted headers before canceling. */
export function canTakeOverDownload(request: RequestRecord | null | undefined): request is RequestRecord {
  const sent = request?.sentHeaders;
  if (!request || !sent || sent.navigationPreload || request.body === null ||
      (request.method !== "GET" && (request.method !== "POST" || !request.body))) return false;
  return !Object.entries(sent.headers).some(([name, value]) =>
    !SKIP_HEADERS.has(name.toLowerCase()) &&
    !isCapturedBrowserDefault(name, value, sent.headers) && isForbiddenDownloadHeader(name, value),
  );
}

interface FailedSend {
  input: SendInput;
  rejected: boolean;
  protocolLaunchFailed: boolean;
  notified: boolean;
  // null: a browser request cannot safely reproduce the original context.
  replay: BrowserReplayContext | null;
}

// Key recovery by the actual send, not URL: concurrent requests to the same
// URL can have different credentials or form bodies.
const failedSends = new WeakMap<SendOutcome, FailedSend>();
const REJECT_NOTIFY_INTERVAL_MS = 30_000;
let _lastRejectNotifyAt = 0;

// ===== 自动拦截的短窗去重（#1048） =====
// 一次点击在部分 Chromium 分支会产生两个 download item，按 id 互斥拦不住；
// 同 method + URL + 请求体在发送/恢复中或送达后的短窗口内再次自动发送，复用第一次的结果。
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

async function deliverToFluxDown(input: SendInput): Promise<SendOutcome> {
  const { url, referrer, filename, fileSize, mimeType, originalUrl, storedCookies, storedHeaders, audioUrl, channel } = input;
  const automatic = input.origin !== undefined && !channel;
  let protocolLaunchFailed = false;
  // === fluxdown:// 自定义协议模式 ===
  // 开启后跳过 NMH/远端投递，经协议 URL 唤起 FluxDown 客户端。
  // 限制：不经过 NMH，Cookie/Headers/method/body 无法携带，适用于公开文件。仅桌面：Android 由 Intent 交接（可携带 Cookie / 请求头）取代。
  {
    const protocolSettings = await getCachedSettings();
    // fluxdown:// 只承载单 URL；音视频分轨对必须继续走 NMH/远程，
    // 否则音频轨会被静默丢弃，最终得到无声视频。
    if (protocolSettings.enableFluxdownProtocol && !audioUrl && !channel && !(await isAndroidPlatform())) {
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
    }
  }

  // === 预热 NMH 链路（fire-and-forget） ===
  // App 冷启动 ~0.7-1s，下方 cookie/认证收集最多 ~500ms。先发 warmup 让两者并行。
  if (!protocolLaunchFailed && (!channel || channel === "local")) warmupNativeHost(automatic);

  const { capturedRequest } = input;

  const authFromCache = capturedRequest
    ? extractCapturedAuth(capturedRequest.sentHeaders)
    : extractAuthFromCache(url, originalUrl);
  let cookieString = authFromCache.cookies || "";
  let extraHeaders: Record<string, string> = authFromCache.headers || {};
  if (!capturedRequest && (authFromCache.cookies || authFromCache.headers || authFromCache.rangeHeaders)) {
    requestHeaderCache.delete(url);
    if (originalUrl && originalUrl !== url) requestHeaderCache.delete(originalUrl);
  }

  // 策略 2：chrome.cookies API（兜底），500ms 超时保护。
  if (!capturedRequest && !cookieString) {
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

  // 策略 3：嗅探时保存在 tab 资源里的认证信息（最终兜底）。
  if (!cookieString && storedCookies) cookieString = storedCookies;
  if (Object.keys(extraHeaders).length === 0 && storedHeaders && Object.keys(storedHeaders).length > 0) {
    extraHeaders = storedHeaders;
  }

  // Headers synthesized for the app are not part of the browser request.
  const appHeaders = withRuleHeaders(url, referrer || "", extraHeaders);

  const request: DownloadRequest = {
    url,
    filename: filename || "",
    referrer: referrer || "",
    cookies: cookieString,
    ...withBrowserUserAgent(appHeaders),
    fileSize,
    mimeType,
    method: capturedRequest?.method === "GET" ? undefined : capturedRequest?.method,
    body: capturedRequest?.body ?? undefined,
    audioUrl: audioUrl || undefined,
    saveDir: await resolveSaveDir(input),
  };

  const response: ApiResponse = protocolLaunchFailed
    ? { success: false, channel: "local" }
    : await sendDownloadRequest(request, channel, automatic);
  const outcome: SendOutcome = {
    success: response.success,
    channel: response.channel,
    data: response.data,
    captureTarget: response.captureTarget,
    ...(response.message && !response.success ? { message: response.message } : {}),
    ...(response.deliveryUncertain ? { deliveryUncertain: response.deliveryUncertain } : {}),
    ...(response.deliveryNotSent ? { deliveryNotSent: response.deliveryNotSent } : {}),
  };
  // The source page URL is useful to FluxDown/rules, but is not a captured
  // Referer header. Only use headers actually captured or explicitly supplied.
  const headers = browserReplayHeaders(extraHeaders, authFromCache);
  if (response.data !== undefined) {
    const requiresReplay = Boolean(
      request.method || request.body || request.cookies || request.audioUrl ||
      headers === null || headers.length,
    );
    for (const observer of sendObservers) observer(input, outcome, requiresReplay);
  }
  if (response.deliveryUncertain) {
    notify(t("notify.deliveryUncertain"), t("notify.deliveryUncertainDetail"));
    await incrementStat("failed");
    // 探测自动路由只影响后续拦截，不能作为重发这次请求的依据。
    if (automatic) await refreshAutomaticRoute();
    return outcome;
  }
  const notifyOk = await shouldNotifyChannel(response.channel);

  if (response.success) {
    // 发送成功 → 本机 App 在线，立即解除可用性熔断；远程成功不代表本机在线。
    if (response.channel !== "remote") markAppUp();
    await incrementStat("sent");
    maybeArmTaskPollForChannel(response.channel);
    // notify 内置 5s 同文去重，密集拦截同一文件不会弹窗风暴。
    if (notifyOk) {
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
  const rejected = !protocolLaunchFailed && !response.deliveryNotSent && !isUnreachableFailure(response);
  if (input.origin === "magnet") {
    if (!rejected && !protocolLaunchFailed) await refreshAutomaticRoute();
  } else {
    let replay: BrowserReplayContext | null = null;
    if (
      !channel && !request.cookies && !request.audioUrl && headers !== null &&
      (!request.method ? !request.body : request.method === "POST" && request.body)
    ) {
      // Required headers are all settable; never retry by dropping any.
      replay = { headers, method: request.method, body: request.body };
    }
    const failure = { input, rejected, protocolLaunchFailed, notified: notifyOk, replay };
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

/** downloads.download accepts text; reconstruct form encoding or exact raw bytes. */
function buildPostReplay(body: CapturedBody, contentType?: string): string | null {
  if (body.kind === "formData") {
    if (contentType?.split(";", 1)[0].trim().toLowerCase() !== "application/x-www-form-urlencoded") return null;
    const params = new URLSearchParams();
    for (const [field, values] of Object.entries(body.fields)) {
      for (const value of values) params.append(field, value);
    }
    return params.toString();
  }
  try {
    const binary = atob(body.bytesB64);
    // Firefox's download body is a ByteString; Chromium encodes its string as UTF-8.
    if (import.meta.env.FIREFOX) return binary;
    return new TextDecoder("utf-8", { fatal: true, ignoreBOM: true })
      .decode(Uint8Array.from(binary, (c) => c.charCodeAt(0)));
  } catch {
    return null;
  }
}

/** Restore a canceled download, without dropping required context on failure. */
export async function fallbackToBrowserDownload(
  url: string,
  filename: string | undefined,
  context: BrowserReplayContext | null = {},
) {
  const filenameOptions = filename ? { filename } : {};
  const { method, body, headers } = context ?? {};
  const text = body && buildPostReplay(body, headers?.find((h) => h.name.toLowerCase() === "content-type")?.value);
  const canDownload = hasDownloadsApi();
  if (!context || text === null || (!canDownload && (method || headers?.length))) {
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
        ...filenameOptions,
        ...(method === "POST" && text !== undefined ? { method, body: text } : {}),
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
