/**
 * UI / 右键菜单触发的下载：候选（含清晰度）、资源行、任意 URL 列表、整页转交桌面端解析。
 */
import { browser } from "wxt/browser";
import { sendBatchDownloadRequest, warmupNativeHost } from "@/utils/download-dispatch";
import type { DispatchTarget } from "@/utils/download-dispatch";
import { extractCleanFilename } from "@/utils/filename";
import { isHlsMime } from "@/utils/hls-playlist";
import { t } from "@/utils/i18n";
import { candidateFilename, defaultCandidateVariant } from "@/utils/media-candidates";
import { captureAcceptedCount, hasQuietCaptureReceipt } from "@/utils/capture-receipts";
import type { BatchDownloadItem } from "@/utils/native-messaging";
import { isAndroidPlatform } from "@/utils/platform";
import type { DetectedResource } from "@/utils/resource-types";
import { trackCaptureResponse } from "./capture-tracker";
import { getCachedSettings } from "./settings-cache";
import { notify, sleep } from "./notify";
import { CANCELLED_SELECTION, createManualBatches } from "./manual-batches";
import { chooseManualTarget } from "./manual-target";
import type { SendResult } from "./protocol";
import { withBrowserUserAgent } from "./request-cache";
import {
  browserCookieContext,
  canUseLegacyProtocol,
  captureDeliveryWarning,
  captureOutcomeDetails,
  describeSendError,
  downloadHints,
  needsHlsHint,
  openProtocolUrl,
  resolveDownloadAuth,
  resolveSaveDir,
  sendToFluxDown,
  shouldNotifyChannel,
} from "./sender";
import type { SendOutcome } from "./sender";
import { incrementStat } from "./stats";
import { maybeArmTaskPollForChannel } from "./tasks";
import {
  findStoredResource,
  getResources,
  getTabPageUrl,
  mergeStoredHeaders,
  sameOrigin,
} from "./tab-state";
import { buildTabView, downloadResourcesForTab } from "./tab-view";
import { allRows } from "./view-model";

function resourceAuth(tabId: number, video?: DetectedResource, audio?: DetectedResource) {
  const source = video ?? audio;
  const fromHook = source?.detectedBy === "fetch-intercept" || source?.detectedBy === "xhr-intercept";
  return {
    requestScope: {
      tabId, frameId: source?.frameId, documentId: source?.documentId,
      type: fromHook && isHlsMime(source.mimeType) ? "xmlhttprequest" : undefined,
    },
    storedCookies: video?.cookies || audio?.cookies,
    storedHeaders: mergeStoredHeaders(video?.headers, audio?.headers),
  };
}

/** 候选下载（可指定清晰度）。 */
export async function downloadCandidate(
  tabId: number,
  candidateId: string,
  variantId: string | undefined,
  channel: DispatchTarget | undefined,
): Promise<SendResult> {
  const view = await buildTabView(tabId, { withHandoff: false });
  const row = allRows(view).find((r) => r.candidate.id === candidateId);
  if (!row) return { success: false, message: "candidate_not_found" };
  const candidate = row.candidate;
  // DRM 内容下载得到的是无法播放的密文，不发给下载器。
  if (candidate.protected) return { success: false, message: t("float.protectedHint") };
  // SW 合成的地址引擎重放只会拿到网页。
  if (candidate.browserOnly) return { success: false, message: t("float.browserOnlyHint") };
  const variant = variantId
    ? candidate.variants.find((v) => v.id === variantId)
    : defaultCandidateVariant(candidate);
  if (!variant) return { success: false, message: "variant_not_found" };

  // 从嗅探到的资源取回当时的 cookies / headers（requestHeaderCache 可能已过期）。
  const stored = getResources(tabId);
  // 播放器未请求的画质可以借用同一候选的同源资源，避免凭据跨协议或端口。
  const sibling = (url: string) => {
    const ids = new Set(candidate.rawResourceIds);
    return stored.find((r) => ids.has(r.id) && sameOrigin(r.url, url) && (r.headers || r.cookies));
  };
  const video = findStoredResource(stored, variant.videoUrl) ?? sibling(variant.videoUrl);
  const audio =
    variant.audioUrl && sameOrigin(variant.videoUrl, variant.audioUrl)
      ? findStoredResource(stored, variant.audioUrl)
      : undefined;
  const result = await sendToFluxDown({
    url: variant.videoUrl,
    audioUrl: variant.audioUrl,
    filename: candidateFilename(candidate, variant),
    fileSize: variant.fileSize && variant.fileSize > 0 ? variant.fileSize : -1,
    mimeType: variant.mimeType,
    hlsHint: candidate.source === "hls",
    referrer: view.pageUrl,
    ...resourceAuth(tabId, video, audio),
    channel,
    pageHost: view.site.host,
  });
  const outcome = manualSendResult(result);
  if (!outcome.success) outcome.message ??= t("notify.sendFailed");
  return outcome;
}

/**
 * 快捷键「下载正在播放的媒体」：取活动标签页当前播放元素关联的候选（正在播放的档优先），
 * 结果用系统通知反馈（快捷键没有页面内 UI）。
 */
export async function downloadPlayingMedia(): Promise<void> {
  const [tab] = await browser.tabs.query({ active: true, currentWindow: true });
  if (tab?.id === undefined) return;
  const view = await buildTabView(tab.id, { withHandoff: false });
  const row = view.playing.find((r) => r.candidate.downloadable && !r.candidate.protected && !r.candidate.browserOnly);
  if (!row) {
    const blocked = view.playing.find((r) => r.candidate.protected || r.candidate.browserOnly)?.candidate;
    const hint = blocked?.protected ? t("float.protectedHint") : blocked ? t("float.browserOnlyHint") : t("shortcut.noPlayingMedia");
    notify(t("shortcut.downloadTitle"), hint);
    return;
  }
  const channel = await chooseManualTarget();
  if (channel === null) {
    notify(t("shortcut.downloadTitle"), t("remote.manualCancelled"));
    return;
  }
  const result = await downloadCandidate(tab.id, row.candidate.id, row.playingVariantId ?? undefined, channel);
  if (!result.success && !result.deliveryUncertain && !result.warning) {
    notify(t("shortcut.downloadTitle"), result.message ?? t("notify.sendFailed"));
  }
}

type BatchInput = Pick<
  BatchDownloadItem,
  "url" | "audioUrl" | "referrer" | "filename" | "fileSize" | "mimeType" | "hlsHint"
>;

/**
 * 批量发送。本地通道单条 batch_download 携带全部条目（超大批量由 native-messaging 分块），
 * 旧桌面端自动回退逐条；远程通道单次 POST /download/batch。
 */
async function sendBatch(
  rawItems: BatchInput[],
  tabId: number | undefined,
  channel: DispatchTarget | undefined,
  pageHost: string | undefined,
  remaining = 0,
  acceptedBefore = 0,
): Promise<SendResult> {
  // 相同视频轨 + 音频轨只允许创建一个任务；不同清晰度/编码的 URL 保留。
  const seen = new Set<string>();
  const items = rawItems
    .filter((item) => {
      if (!item?.url) return false;
      const key = `${item.url}\u0000${item.audioUrl || ""}`;
      if (seen.has(key)) return false;
      seen.add(key);
      return true;
    })
    .map((item) => ({
      ...item,
      filename: extractCleanFilename(item.filename, item.url, item.mimeType) || undefined,
    }));
  if (items.length === 0) return { success: false, message: "No valid items" };

  const settings = await getCachedSettings();
  const protocolMode = settings.enableFluxdownProtocol && !channel &&
    !items.some((item) => item.audioUrl) && !(await isAndroidPlatform());
  const target = protocolMode && items.some(needsHlsHint) ? "local" : channel;
  if (protocolMode && !target) {
    let sent = 0;
    for (const item of items) {
      if (await openProtocolUrl(item.url, item.filename)) sent++;
      await sleep(800);
    }
    await incrementStat(sent > 0 ? "sent" : "failed");
    const failedCount = items.length - sent;
    const warning = sent > 0 ? captureDeliveryWarning({ failedCount }) : undefined;
    if (warning) notify(t("notify.deliveryIssue"), warning);
    else if (sent > 0 && (await shouldNotifyChannel("local"))) {
      notify(t("notify.downloadSent"), t("notify.batchSentDetail", { count: String(sent) }));
    }
    if (sent === 0) {
      const message = batchProgress(acceptedBefore, remaining) || undefined;
      if (message) notify(t("notify.sendFailed"), message);
      return { success: false, message, channel: "local", failedCount };
    }
    return { success: true, channel: "local", acceptedBatchItems: sent, failedCount, ...(warning ? { warning } : {}) };
  }

  // 预热 NMH：App 冷启动与下方逐项 cookie 收集（各 500ms 上限）并行
  if (!channel || channel === "local") warmupNativeHost();
  const tabResources = tabId !== undefined && tabId >= 0 ? getResources(tabId) : [];
  const byUrl = new Map(tabResources.map((r) => [r.url, r]));
  const stored = (url: string) => byUrl.get(url) ?? findStoredResource(tabResources, url);

  const batchItems: BatchDownloadItem[] = await Promise.all(
    items.map(async (item) => {
      const video = stored(item.url);
      const audio = item.audioUrl && sameOrigin(item.url, item.audioUrl) ? stored(item.audioUrl) : undefined;
      const { cookieString, extraHeaders } = await resolveDownloadAuth({
        url: item.url,
        ...(tabId !== undefined && (video || audio) ? resourceAuth(tabId, video, audio) : {}),
      });
      return {
        url: item.url,
        audioUrl: item.audioUrl,
        referrer: item.referrer || "",
        filename: item.filename,
        cookies: cookieString,
        headers: withBrowserUserAgent(withRuleHeaders(item.url, item.referrer || "", extraHeaders)),
        ...downloadHints(item),
        saveDir: await resolveSaveDir({ url: item.url, referrer: item.referrer, pageHost }),
      };
    }),
  );

  const response = await sendBatchDownloadRequest(batchItems, target);
  trackCaptureResponse(response, items, "manual");
  const { success, channel: deliveredChannel, deliveryUncertain } = response;
  const { dispatchedCount, warning, ...counts } = captureOutcomeDetails(response);
  const { failedCount = 0, uncertainCount = 0 } = counts;
  const accepted = captureAcceptedCount(response, items.length, { dispatchedCount, ...counts });
  const receiptSkipped = response.captureReceipt?.unattempted ?? 0;
  const skippedBatchItems = response.skippedBatchItems ?? receiptSkipped;
  const skipped = skippedBatchItems + (success ? 0 : remaining);
  const quietReceipt = hasQuietCaptureReceipt(response.data);
  const notifyOk = !quietReceipt && await shouldNotifyChannel(deliveredChannel);
  const details = batchProgress(acceptedBefore + accepted, skipped);
  const uncertain = deliveryUncertain || (uncertainCount ? true : undefined);
  let message = success ? undefined : response.message;
  let feedback = success || accepted > 0 || counts.pendingCount || uncertain ? warning : undefined;

  if (success && accepted > 0) {
    await incrementStat("sent");
    if (dispatchedCount || !warning) maybeArmTaskPollForChannel(deliveredChannel);
  } else {
    await incrementStat("failed");
  }

  if (deliveryUncertain) {
    message = [details, t("notify.deliveryUncertainDetail")].filter(Boolean).join(" ");
    feedback = warning && uncertainCount ? `${message} ${warning}` : message;
    notify(t("notify.deliveryUncertain"), message);
  } else if (!success && details) {
    const reason = message ? t("notify.batchSubmitFailed", { message }) : t("notify.sendFailed");
    message = `${details} ${reason}`;
    if (feedback && skipped && !remaining) feedback = `${feedback} ${message}`;
    if (quietReceipt) {
      const unreportedSkipped = skipped - receiptSkipped;
      if (unreportedSkipped > 0) notify(t("notify.sendFailed"), batchProgress(0, unreportedSkipped));
    } else if (skipped || notifyOk) {
      notify(t("notify.sendFailed"), message);
    }
  } else if (feedback) {
    if (!quietReceipt && (notifyOk || failedCount || uncertainCount)) notify(t("notify.deliveryIssue"), feedback);
  } else if (notifyOk) {
    if (success) notify(t("notify.downloadSent"), batchProgress(accepted, 0));
    else notify(t("notify.sendFailed"), describeSendError(response.message));
  }
  return {
    success, channel: deliveredChannel, deliveryUncertain: uncertain,
    ...counts,
    ...(message ? { message } : {}),
    ...(feedback ? { warning: feedback } : {}),
    acceptedBatchItems: accepted,
    ...(skippedBatchItems ? { skippedBatchItems } : {}),
  };
}

/** 附件在面板投影时已按播放证据区分为普通文件或媒体。 */
function resourceDownload(resource: DetectedResource, pageUrl: string): BatchInput {
  return {
    url: resource.url,
    referrer: resource.pageUrl || pageUrl,
    filename: resource.filename,
    fileSize: resource.size > 0 ? resource.size : -1,
    mimeType: resource.mimeType,
    hlsHint: resource.type === "stream" && isHlsMime(resource.mimeType),
  };
}

/** 资源行下载：只有一条走 sendToFluxDown（可携带完整认证与请求事务），多条走批量。 */
export async function downloadResources(
  tabId: number,
  resourceIds: string[],
  channel: DispatchTarget | undefined,
): Promise<SendResult> {
  const wanted = new Set(resourceIds);
  const resources = downloadResourcesForTab(tabId).filter((r) => wanted.has(r.id));
  if (resources.length === 0) return { success: false, message: "No items" };
  const pageUrl = getTabPageUrl(tabId);
  const pageHost = hostOf(pageUrl);

  if (resources.length === 1) {
    const r = resources[0];
    const result = await sendToFluxDown({
      ...resourceDownload(r, pageUrl),
      filename: extractCleanFilename(r.filename, r.url, r.mimeType),
      ...resourceAuth(tabId, r),
      channel,
      pageHost,
    });
    return manualSendResult(result);
  }
  return sendBatch(
    resources.map((r) => resourceDownload(r, pageUrl)),
    tabId,
    channel,
    pageHost,
  );
}

function hostOf(url: string): string | undefined {
  try {
    return new URL(url).hostname || undefined;
  } catch {
    return undefined;
  }
}

/** magnet 链接的 dn 参数作文件名。 */
function magnetName(url: string): string | undefined {
  if (!url.toLowerCase().startsWith("magnet:")) return undefined;
  try {
    return new URL(url).searchParams.get("dn") || undefined;
  } catch {
    return undefined;
  }
}

/** 分块后的 URL 投递：单条仍走完整的单条发送，多条走批量。 */
async function sendUrlChunk(
  urls: string[],
  pageUrl: string | undefined,
  tabId: number | undefined,
  channel: DispatchTarget | undefined,
  remaining = 0,
  acceptedBefore = 0,
  origin?: "magnet",
): Promise<SendResult> {
  const scoped = tabId !== undefined && tabId >= 0;
  const referrer = pageUrl || (scoped ? getTabPageUrl(tabId) : undefined);
  const pageHost = hostOf(referrer ?? "");
  const stored = scoped ? getResources(tabId) : undefined;
  const itemOf = (url: string): BatchInput => {
    const resource = stored?.find((entry) => entry.url === url);
    return { url, referrer, filename: magnetName(url), fileSize: 0,
      storedCookies: resource?.cookies, storedHeaders: resource?.headers, contextUnknown: resource?.contextUnknown };
  };
  if (urls.length === 1) {
    const result = manualSendResult(await sendToFluxDown({
      ...itemOf(urls[0]), pageReferrer: true, tabId, channel, pageHost, origin,
    }));
    if (!result.success && acceptedBefore) {
      result.message = [batchProgress(acceptedBefore, 0), result.message].filter(Boolean).join(" ");
    }
    return result;
  }

  return sendBatch(
    urls.map(itemOf),
    tabId,
    channel,
    pageHost,
    remaining,
    acceptedBefore,
  );
}

export const { downloadSelection, downloadManualUrls } = createManualBatches({
  chooseTarget: chooseManualTarget,
  sendCandidate: downloadCandidate,
  sendResources: downloadResources,
  sendUrlChunk,
  formatWarning: captureDeliveryWarning,
});

/** 磁力点击自动接管：直接走默认路由，不询问目标。 */
export function downloadInterceptedMagnet(
  url: string,
  referrer: string,
  tabId: number | undefined,
): Promise<SendResult> {
  return sendUrlChunk([url.trim()], referrer, tabId, undefined, 0, 0, "magnet");
}

/** 把页面 URL 交给桌面端；命中解析插件时由桌面端选择清晰度。 */
export async function handoffPage(tabId: number): Promise<SendResult> {
  let pageUrl = getTabPageUrl(tabId);
  if (!pageUrl) {
    try {
      pageUrl = (await browser.tabs.get(tabId)).url ?? "";
    } catch {
      /* tab 已关闭 */
    }
  }
  if (!pageUrl) return { success: false, message: "No page url" };
  const channel = await chooseManualTarget();
  if (channel === null) return CANCELLED_SELECTION;
  const result = await sendToFluxDown({ url: pageUrl, referrer: pageUrl, pageReferrer: true, tabId, fileSize: 0, channel });
  return {
    success: result.success,
    message: result.message,
    warning: result.warning,
    channel: result.channel,
    deliveryUncertain: result.deliveryUncertain,
    taskId: result.channel === "local" ? createdTaskId(result.data) ?? result.taskId : undefined,
  };
}

/** Current agents return positional taskIds; old agents return taskId. */
function createdTaskId(data: unknown): string | undefined {
  if (typeof data !== "object" || data === null) return undefined;
  const taskId = "taskIds" in data && Array.isArray(data.taskIds) ? data.taskIds[0]
    : "taskId" in data ? data.taskId : undefined;
  return typeof taskId === "string" && taskId ? taskId : undefined;
}
