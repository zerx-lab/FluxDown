/**
 * UI / 右键菜单触发的下载：候选（含清晰度）、资源行、任意 URL 列表、整页转交桌面端解析。
 */
import { browser } from "wxt/browser";
import { sendBatchDownloadRequest, warmupNativeHost } from "@/utils/download-dispatch";
import type { DispatchTarget } from "@/utils/download-dispatch";
import { extractCleanFilename } from "@/utils/filename";
import { t } from "@/utils/i18n";
import { candidateFilename, defaultCandidateVariant } from "@/utils/media-candidates";
import { hasQuietCaptureReceipt } from "@/utils/capture-receipts";
import type { BatchDownloadItem } from "@/utils/native-messaging";
import { isAndroidPlatform } from "@/utils/platform";
import { trackCaptureResponse } from "./capture-tracker";
import { getCachedSettings } from "./settings-cache";
import { notify, sleep } from "./notify";
import { CANCELLED_SELECTION, createManualBatches } from "./manual-batches";
import { chooseManualTarget } from "./manual-target";
import type { SendResult } from "./protocol";
import {
  browserCookieContext,
  canUseLegacyProtocol,
  captureDeliveryWarning,
  captureOutcomeDetails,
  describeSendError,
  manualReplayContext,
  openProtocolUrl,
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
import { buildTabView } from "./tab-view";
import { allRows } from "./view-model";

function manualSendResult({
  success, message, channel, warning, deliveryUncertain, failedCount, uncertainCount, pendingCount,
}: SendOutcome): SendResult {
  return { success, message, channel, warning, deliveryUncertain, failedCount, uncertainCount, pendingCount };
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
  // 播放器没请求过的档（其它清晰度 / 主清单）没有自己的记录：退回同一候选里同域名的资源，
  // 同一 CDN 上的鉴权头（Referer / Origin / 自定义签名头）通常一致。Cookie 不跨域名借用。
  const ids = new Set(candidate.rawResourceIds);
  const sibling = (url: string) => stored.find((r) => ids.has(r.id) && sameOrigin(r.url, url) && r.headers);
  const observedVideo = findStoredResource(stored, variant.videoUrl);
  const video = observedVideo ?? sibling(variant.videoUrl);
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
    referrer: view.pageUrl,
    pageReferrer: true,
    tabId,
    storedCookies: video?.url === variant.videoUrl ? video.cookies : undefined,
    storedHeaders: mergeStoredHeaders(video?.headers, audio?.headers),
    contextUnknown: video?.contextUnknown || audio?.contextUnknown ||
      (observedVideo !== undefined && observedVideo.url !== variant.videoUrl),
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

interface BatchInput {
  url: string;
  audioUrl?: string;
  referrer?: string;
  filename?: string;
  fileSize?: number;
  mimeType?: string;
  storedCookies?: string;
  storedHeaders?: Record<string, string>;
  contextUnknown?: boolean;
}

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
  const useProtocol = settings.enableFluxdownProtocol && !channel && !items.some((item) => item.audioUrl) && !(await isAndroidPlatform());
  if (!useProtocol && (!channel || channel === "local")) warmupNativeHost();
  const cookiesOf = browserCookieContext(tabId);
  const batchItems: BatchDownloadItem[] = await Promise.all(items.map(async (item) => {
    const { cookies, contextUnknown } = await cookiesOf(item.url, item.storedCookies, item.contextUnknown);
    return {
      url: item.url,
      audioUrl: item.audioUrl,
      filename: item.filename,
      cookies,
      ...manualReplayContext(item.url, item.referrer, item.storedHeaders ?? {}, true, contextUnknown),
      fileSize: item.fileSize,
      mimeType: item.mimeType,
      saveDir: await resolveSaveDir({ url: item.url, referrer: item.referrer, pageHost }),
    };
  }));
  if (useProtocol && batchItems.every(canUseLegacyProtocol)) {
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
    return { success: sent > 0, channel: "local", failedCount, ...(warning ? { warning } : {}) };
  }

  if (useProtocol) warmupNativeHost();
  const response = await sendBatchDownloadRequest(batchItems, useProtocol ? "local" : channel);
  trackCaptureResponse(response, items, "manual");
  const { success, channel: deliveredChannel, deliveryUncertain } = response;
  const { dispatchedCount, warning, ...counts } = captureOutcomeDetails(response);
  const { failedCount = 0, uncertainCount = 0 } = counts;
  const notifyOk = await shouldNotifyChannel(deliveredChannel);
  if (success && failedCount + uncertainCount < items.length) {
    await incrementStat("sent");
    if (dispatchedCount || !warning) maybeArmTaskPollForChannel(deliveredChannel);
  } else {
    await incrementStat("failed");
  }
  if (warning) {
    if (notifyOk || deliveryUncertain || failedCount || uncertainCount) notify(t("notify.deliveryIssue"), warning);
  } else if (notifyOk) {
    if (success) notify(t("notify.downloadSent"), t("notify.batchSentDetail", { count: String(items.length) }));
    else notify(t("notify.sendFailed"), describeSendError(response.message));
  }
  return {
    success, channel: deliveredChannel, deliveryUncertain: deliveryUncertain || (uncertainCount ? true : undefined),
    ...counts,
    ...(!success ? { message: response.message } : {}),
    ...(warning ? { warning } : {}),
  };
}

/** 资源行下载：只有一条走 sendToFluxDown（可携带完整认证与请求事务），多条走批量。 */
export async function downloadResources(
  tabId: number,
  resourceIds: string[],
  channel: DispatchTarget | undefined,
): Promise<SendResult> {
  const wanted = new Set(resourceIds);
  const resources = getResources(tabId).filter((r) => wanted.has(r.id));
  if (resources.length === 0) return { success: false, message: "No items" };
  const pageUrl = getTabPageUrl(tabId);
  const pageHost = hostOf(pageUrl);

  if (resources.length === 1) {
    const r = resources[0];
    const result = await sendToFluxDown({
      url: r.url,
      referrer: r.pageUrl || pageUrl,
      pageReferrer: true,
      tabId,
      filename: extractCleanFilename(r.filename, r.url, r.mimeType),
      // IDM/NDM 策略：嗅探来源跳过 probe（一次性 token URL 会被 probe 消耗）。
      fileSize: r.size > 0 ? r.size : -1,
      mimeType: r.mimeType,
      storedCookies: r.cookies,
      storedHeaders: r.headers,
      contextUnknown: r.contextUnknown,
      channel,
      pageHost,
    });
    return manualSendResult(result);
  }
  return sendBatch(
    resources.map((r) => ({
      url: r.url,
      referrer: r.pageUrl || pageUrl,
      filename: r.filename,
      fileSize: r.size > 0 ? r.size : -1,
      mimeType: r.mimeType,
      storedCookies: r.cookies,
      storedHeaders: r.headers,
      contextUnknown: r.contextUnknown,
    })),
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
    const result = await sendToFluxDown({ ...itemOf(urls[0]), pageReferrer: true, tabId, channel, pageHost, origin });
    return manualSendResult(result);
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
