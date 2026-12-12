/**
 * 发送层：把下载交给 FluxDown（NMH / 远程 / Android Intent，经 download-dispatch 路由；或 fluxdown:// 协议），以及失败回退。
 */
import { browser } from "wxt/browser";
import type { Browser } from "wxt/browser";
import { profileFor } from "@/utils/site-profiles";
import { sendDownloadRequest, warmupNativeHost } from "@/utils/download-dispatch";
import type { DispatchTarget } from "@/utils/download-dispatch";
import type { ApiResponse, DownloadRequest } from "@/utils/native-messaging";
import { extractCleanFilename } from "@/utils/filename";
import { t } from "@/utils/i18n";
import { captureDeliveryIssues } from "@/utils/capture-receipt";
import type { CaptureDeliveryIssues } from "@/utils/capture-receipt";
import { allowBypass, claimAppDownNotice, markAppDown, markAppUp, probeAppReachable } from "./breaker";
import { notify } from "./notify";
import type { SendResult } from "./protocol";
import { withBrowserUserAgent } from "./request-cache";
import type { BrowserRequestContext } from "./request-cache";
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

/** Construct identical local replay context for single and batch sends. */
export function browserReplayContext(
  url: string, referrer: string | undefined, headers: Record<string, string>, fromPage?: boolean, contextUnknown?: true,
): Pick<DownloadRequest, "referrer" | "headers" | "routingHints"> {
  const ruleHeaders = withRuleHeaders(url, referrer || "", headers);
  const replayHeaders = withBrowserUserAgent(ruleHeaders) ?? ruleHeaders;
  const fallbackUserAgent = replayHeaders !== ruleHeaders;
  const pageReferrer = Boolean(referrer && fromPage === true);
  return {
    referrer: referrer || "",
    headers: Object.keys(replayHeaders).length > 0 ? replayHeaders : undefined,
    routingHints: pageReferrer || fallbackUserAgent || contextUnknown
      ? { pageReferrer, fallbackUserAgent, ...(contextUnknown ? { contextUnknown } : {}) }
      : undefined,
  };
}

/** Resolve the originating tab's cookie store once for a single send or batch. */
export function browserCookieContext(tabId?: number, allowDefaultStore = true) {
  let store: Promise<string> | undefined;
  return async (url: string, captured?: string): Promise<{ cookies: string; contextUnknown?: true }> => {
    if (captured !== undefined) return { cookies: captured };
    if (!/^https?:/i.test(url)) return { cookies: "" };
    const scopedTabId = tabId !== undefined && tabId >= 0 ? tabId : undefined;
    if (scopedTabId === undefined && !allowDefaultStore) return { cookies: "", contextUnknown: true };

    let timer: ReturnType<typeof setTimeout> | undefined;
    try {
      const cookies = await Promise.race([
        (async () => {
          if (scopedTabId === undefined) return browser.cookies.getAll({ url });
          store ??= browser.cookies.getAllCookieStores().then((stores) => {
            const match = stores.find(({ tabIds }) => tabIds.includes(scopedTabId));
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
      if (timer !== undefined) clearTimeout(timer);
    }
  };
}

/** A URL-only handoff may discard synthetic hints, never real replay options. */
export function canUseLegacyProtocol(request: DownloadRequest): boolean {
  const hints = request.routingHints;
  if (hints?.contextUnknown || request.cookies?.trim() || request.saveDir?.trim() ||
      request.method || request.body || request.audioUrl || request.fileSize ||
      (request.referrer?.trim() && !hints?.pageReferrer)) return false;
  const headers = Object.keys(request.headers ?? {});
  return headers.length === 0 || (hints?.fallbackUserAgent === true &&
    headers.length === 1 && headers[0] === "User-Agent");
}

export function captureDeliveryWarning({ failedCount, uncertainCount, pendingCount }: CaptureDeliveryIssues): string | undefined {
  const issues = failedCount || uncertainCount
    ? t("notify.deliveryReport", { failed: String(failedCount), uncertain: String(uncertainCount) })
    : undefined;
  if (!pendingCount) return issues;
  const waiting = t("notify.deliveryPending", { count: String(pendingCount) });
  return issues ? `${issues} ${waiting}` : waiting;
}

/** 一次发送请求（单条下载）。 */
export interface SendInput {
  url: string;
  referrer?: string;
  /** True only when referrer came from page metadata rather than the download/request. */
  pageReferrer?: boolean;
  filename?: string;
  fileSize?: number;
  mimeType?: string;
  tabId?: number;
  /** Only supplied when a browser interception has matched the actual request. */
  capture?: BrowserRequestContext;
  storedCookies?: string;
  storedHeaders?: Record<string, string>;
  /** 离散音视频轨对的音频轨 URL；非空 = 视频轨 + 音频轨配对，引擎分别下载后 mux。 */
  audioUrl?: string;
  /** 显式通道（绕过 remoteMode 路由）。 */
  channel?: DispatchTarget;
  /** 发送来源：`intercept` = 浏览器下载拦截（仅此来源才跟踪桌面端取消并可能回退浏览器下载）；缺省为用户手动发送。 */
  origin?: "intercept";
  /** 页面 host：用于查站点配置（保存目录）；缺省取 referrer / URL 的 host。 */
  pageHost?: string;
  /** 触发本次发送的浏览器 download id（仅用于去重命中时的诊断日志）。 */
  downloadId?: number;
}

export type SendOutcome = SendResult & Pick<ApiResponse, "delivery"> & { data?: unknown; notified?: boolean };

type SendObserver = (input: SendInput, outcome: SendOutcome) => void;
const sendObservers: SendObserver[] = [];

/** 订阅「发送成功」事件（capture 跟踪等）。避免 sender 反向依赖上层模块。 */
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

// An intercepted non-GET must never be reissued as a browser GET after failure.
const failedPostRecords = new Set<string>();

const REJECT_NOTIFY_INTERVAL_MS = 30_000;
let _lastRejectNotifyAt = 0;

// ===== 自动拦截的短窗去重（#1048） =====
// 一次点击在部分 Chromium 分支会产生两个 download item，按 id 互斥拦不住；
// 同 method + URL + 请求体在发送中 / 成功后 3s 内再次自动发送，复用第一次的结果（调用方照常取消多余的下载项）。
const INTERCEPT_DEDUPE_WINDOW_MS = 3000;
const interceptDeduper = createSendDeduper<SendOutcome>(INTERCEPT_DEDUPE_WINDOW_MS);

// ===== 核心：发送下载请求到 FluxDown App =====
export function sendToFluxDown(input: SendInput): Promise<SendOutcome> {
  // 只对自动拦截去重：用户从菜单 / 弹窗 / 面板显式发起的发送，重复点击就是想要两份。
  if (input.origin !== "intercept" || input.channel) return deliverToFluxDown(input);
  const source = input.capture?.tabId ?? input.tabId ?? input.referrer ?? "";
  const key = `${source}\u0000${interceptDedupeKey(input.url, input.capture ?? {})}`;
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
  const { url, referrer, filename, fileSize, mimeType, capture, storedCookies, storedHeaders, audioUrl, channel } = input;
  const protocolSettings = await getCachedSettings();
  const useProtocol = protocolSettings.enableFluxdownProtocol && !audioUrl && !channel && !(await isAndroidPlatform());
  if (!useProtocol && (!channel || channel === "local")) warmupNativeHost();

  // An unscoped manual URL starts a fresh request. An intercepted download
  // without a known source must not borrow credentials from the default jar.
  const cookiesOf = browserCookieContext(input.tabId ?? capture?.tabId, input.origin !== "intercept");
  const { cookies, contextUnknown: unknownCookies } = await cookiesOf(url, capture?.cookies ?? storedCookies);
  const contextUnknown = unknownCookies || capture?.contextUnknown ||
    (input.origin === "intercept" && !capture) ? true : undefined;

  const request: DownloadRequest = {
    url,
    filename: filename || "",
    cookies,
    ...browserReplayContext(url, referrer, capture?.headers ?? storedHeaders ?? {}, input.pageReferrer, contextUnknown),
    fileSize,
    mimeType,
    method: capture?.method,
    body: capture?.body,
    audioUrl: audioUrl || undefined,
    saveDir: await resolveSaveDir(input),
  };

  if (useProtocol && canUseLegacyProtocol(request)) {
    const ok = await openProtocolUrl(url, filename);
    await incrementStat(ok ? "sent" : "failed");
    if (ok && (await shouldNotifyChannel("local"))) {
      const shownName = filename || extractCleanFilename(undefined, url) || url;
      notify(t("notify.downloadSent"), t("notify.sentToFluxDown", { name: shownName }));
    }
    return { success: ok, channel: "local" };
  }
  if (useProtocol) warmupNativeHost();
  failedPostRecords.delete(url);
  const response = await sendDownloadRequest(request, useProtocol ? "local" : channel);
  const notifyOk = await shouldNotifyChannel(response.channel);

  if (response.success) {
    // The receipt acknowledges handling even if remote dispatch was rejected or unconfirmed.
    if (response.channel !== "remote") markAppUp();
    const issues = captureDeliveryIssues(response.data);
    const warning = captureDeliveryWarning(issues);
    if (warning) {
      notify(t("notify.deliveryIssue"), warning);
      // Only the capture tracker can replay a definitively rejected intercepted transaction.
      if (issues.failedCount > 0) await incrementStat("failed");
    } else {
      await incrementStat("sent");
      maybeArmTaskPollForChannel(response.channel);
      if (notifyOk) {
        const shownName = filename || extractCleanFilename(undefined, url) || url;
        notify(t("notify.downloadSent"), t("notify.sentToFluxDown", { name: shownName }));
      }
    }
    const outcome: SendOutcome = { success: true, channel: response.channel, data: response.data, ...(warning ? { warning } : {}) };
    for (const observer of sendObservers) observer(input, outcome);
    return outcome;
  }

  await incrementStat("failed");
  logWarn("[FluxDown] sendToFluxDown failed:", response.message, "url:", url);
  const delivery = response.delivery;
  const mayHaveDelivered = delivery === "uncertain" || delivery === "partial";
  const notified = notifyOk || mayHaveDelivered;
  if (mayHaveDelivered) {
    notify(t("notify.deliveryIssue"), t("notify.deliveryReport", { failed: "0", uncertain: "1" }));
  } else if (notifyOk) {
    notify(t("notify.sendFailed"), describeSendError(response.message));
  }
  if (!mayHaveDelivered && capture?.method) {
    if (failedPostRecords.size >= 32) failedPostRecords.clear();
    failedPostRecords.add(url);
  }
  return { success: false, message: response.message, channel: response.channel, delivery, notified };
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
 * 回退到浏览器下载：当发送到 FluxDown 失败时，重新发起浏览器下载。
 * 用于 onDeterminingFilename 同步路径中，下载已被 cancel+erase 后需要恢复的场景。
 * 设置 bypassToken 防止新下载被再次拦截。
 *
 * @param silent - 静默模式，不弹出通知。默认 true：所有现有调用方都显式静默，
 *                 失败通知统一由 fallbackAfterSendFailure 的一次性提示接管。
 *                 默认静默可避免未来新增调用方误触发逐次回退弹窗（#308 #346）。
 */
export async function fallbackToBrowserDownload(
  url: string,
  filename?: string,
  silent = true,
) {
  // 设置 bypass token，15 秒内对该 URL 的下载不拦截
  allowBypass(url);
  // Non-idempotent requests cannot be recreated by browser fallback.
  const post = failedPostRecords.delete(url);
  try {
    if (!hasDownloadsApi()) {
      // Firefox for Android 没有 downloads API：在新标签页导航到该链接，交给浏览器自己下载
      // （上面的 bypass 令牌让 blocking 拦截放行）。POST 事务无法以导航重放。
      if (post) {
        notify(t("notify.sendFailed"), url);
        return;
      }
      await browser.tabs.create({ url, active: true });
      console.log("[FluxDown] Fallback: opened link for browser download:", url);
    } else {
      if (post) {
        // 非幂等 POST 绝不再次通过 browser.downloads.download 重放，避免二次提交消耗
        // 一次性/限次配额（#1381）；提示用户在原页面重新发起。
        notify(t("notify.sendFailed"), url);
        return;
      }
      const opts: Browser.downloads.DownloadOptions = { url };
      if (filename) opts.filename = filename;
      await browser.downloads.download(opts);
      console.log("[FluxDown] Fallback: re-initiated browser download:", url);
    }
  } catch (e) {
    logError(
      "[FluxDown] Fallback: failed to re-initiate browser download:",
      e,
    );
  }
  if (!silent) {
    notify(
      t("notify.fallbackBrowser"),
      t("notify.fallbackBrowserDetail", { url }),
    );
  }
}

/** A ping only informs the breaker; it never determines a request's delivery. */
export async function fallbackAfterSendFailure(
  url: string,
  outcome: SendOutcome,
  filename?: string,
  silent = false,
  channel?: DispatchTarget,
): Promise<void> {
  if (outcome.success || outcome.delivery === "uncertain" || outcome.delivery === "partial") return;
  // An explicitly selected channel must not fall back to the browser.
  if (channel) {
    if (!outcome.notified) notify(t("notify.sendFailed"), describeSendError(outcome.message));
    return;
  }
  if (outcome.delivery !== "not_delivered") {
    const { fallbackOnReject } = await getCachedSettings();
    const now = Date.now();
    // 回退关闭时只通知：用户明确不希望被拒绝的下载落回浏览器。
    const mustNotify = !fallbackOnReject && !outcome.notified;
    if (
      mustNotify ||
      (!silent && !outcome.notified && now - _lastRejectNotifyAt > REJECT_NOTIFY_INTERVAL_MS)
    ) {
      _lastRejectNotifyAt = now;
      notify(t("notify.sendFailed"), describeSendError(outcome.message));
    }
    if (!fallbackOnReject) return;
    logWarn(
      "[FluxDown] Send rejected by FluxDown — falling back to browser download:",
      outcome.message,
      url,
    );
    await fallbackToBrowserDownload(url, filename, true);
    return;
  }

  // No write occurred. Restore this download regardless of liveness, and
  // probe separately to decide whether to bypass future interceptions.
  const probe = probeAppReachable().then(
    (alive) => {
      if (alive) markAppUp();
      else {
        markAppDown();
        if (!silent && claimAppDownNotice()) notify(t("notify.appUnavailable"), t("notify.appUnavailableDetail"));
      }
    },
    () => markAppDown(),
  );
  await fallbackToBrowserDownload(url, filename, true);
  await probe;
}
