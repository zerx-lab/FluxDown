/**
 * UI / 右键菜单触发的下载：候选（含清晰度）、资源行、任意 URL 列表、整页转交桌面端解析。
 */
import { browser } from "wxt/browser";
import { sendBatchDownloadRequest, warmupNativeHost } from "@/utils/download-dispatch";
import type { DispatchTarget } from "@/utils/download-dispatch";
import { extractCleanFilename } from "@/utils/filename";
import { t } from "@/utils/i18n";
import { captureDeliveryIssues } from "@/utils/capture-receipt";
import { candidateFilename, defaultCandidateVariant } from "@/utils/media-candidates";
import type { BatchDownloadItem } from "@/utils/native-messaging";
import { isAndroidPlatform } from "@/utils/platform";
import { getCachedSettings } from "./settings-cache";
import { notify, sleep } from "./notify";
import { CANCELLED_SELECTION, createManualBatches } from "./manual-batches";
import { chooseManualTarget } from "./manual-target";
import type { SendResult } from "./protocol";
import {
  browserCookieContext,
  browserReplayContext,
  canUseLegacyProtocol,
  captureDeliveryWarning,
  describeSendError,
  openProtocolUrl,
  resolveSaveDir,
  sendToFluxDown,
  shouldNotifyChannel,
} from "./sender";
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
    referrer: view.pageUrl,
    pageReferrer: true,
    tabId,
    storedCookies: video?.cookies ?? audio?.cookies,
    storedHeaders: mergeStoredHeaders(video?.headers, audio?.headers),
    channel,
    pageHost: view.site.host,
  });
  return {
    success: result.success,
    message: result.success ? undefined : result.message ?? t("notify.sendFailed"),
    warning: result.warning,
    channel: result.channel,
  };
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
  if (!result.success) notify(t("shortcut.downloadTitle"), result.message ?? t("notify.sendFailed"));
}

interface BatchInput {
  url: string;
  audioUrl?: string;
  referrer?: string;
  pageReferrer?: boolean;
  filename?: string;
  fileSize?: number;
  mimeType?: string;
  storedCookies?: string;
  storedHeaders?: Record<string, string>;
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
  const contextualItems = await Promise.all(items.map(async (item) => ({
    item,
    ...(await cookiesOf(item.url, item.storedCookies)),
  })));

  const batchItems: BatchDownloadItem[] = await Promise.all(
    contextualItems.map(async ({ item, cookies, contextUnknown }) => ({
      url: item.url,
      audioUrl: item.audioUrl,
      filename: item.filename,
      cookies,
      ...browserReplayContext(item.url, item.referrer, item.storedHeaders ?? {}, item.pageReferrer, contextUnknown),
      fileSize: item.fileSize,
      mimeType: item.mimeType,
      saveDir: await resolveSaveDir({ url: item.url, referrer: item.referrer, pageHost }),
    })),
  );

  if (useProtocol && batchItems.every(canUseLegacyProtocol)) {
    let sent = 0;
    for (const item of batchItems) {
      if (await openProtocolUrl(item.url, item.filename)) sent++;
      await sleep(800);
    }
    await incrementStat(sent > 0 ? "sent" : "failed");
    if (sent > 0 && (await shouldNotifyChannel("local"))) {
      notify(t("notify.downloadSent"), t("notify.batchSentDetail", { count: String(sent) }));
    }
    return { success: sent > 0, channel: "local" };
  }

  if (useProtocol) warmupNativeHost();
  const response = await sendBatchDownloadRequest(batchItems, useProtocol ? "local" : channel);
  const notifyOk = await shouldNotifyChannel(response.channel);
  const issues = captureDeliveryIssues(response.data);
  const warning = captureDeliveryWarning(issues);
  if (response.success) {
    if (issues.failedCount + issues.uncertainCount < items.length) {
      await incrementStat("sent");
      maybeArmTaskPollForChannel(response.channel);
    } else if (issues.failedCount > 0) {
      await incrementStat("failed");
    }
    if (warning) notify(t("notify.deliveryIssue"), warning);
    else if (notifyOk) notify(t("notify.downloadSent"), t("notify.batchSentDetail", { count: String(items.length) }));
    return { success: true, channel: response.channel, ...(warning ? { warning } : {}) };
  }
  await incrementStat("failed");
  const detail = warning ? `${describeSendError(response.message)} ${warning}` : undefined;
  if (detail || notifyOk) notify(t("notify.sendFailed"), detail ?? describeSendError(response.message));
  return { success: false, message: detail ?? response.message, channel: response.channel };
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
      filename: extractCleanFilename(r.filename, r.url, r.mimeType),
      // IDM/NDM 策略：嗅探来源跳过 probe（一次性 token URL 会被 probe 消耗）。
      fileSize: r.size > 0 ? r.size : -1,
      mimeType: r.mimeType,
      tabId,
      storedCookies: r.cookies,
      storedHeaders: r.headers,
      channel,
      pageHost,
    });
    return { success: result.success, message: result.message, warning: result.warning, channel: result.channel };
  }
  return sendBatch(
    resources.map((r) => ({
      url: r.url,
      referrer: r.pageUrl || pageUrl,
      pageReferrer: true,
      filename: r.filename,
      fileSize: r.size > 0 ? r.size : -1,
      mimeType: r.mimeType,
      storedCookies: r.cookies,
      storedHeaders: r.headers,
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
): Promise<SendResult> {
  const scoped = tabId !== undefined && tabId >= 0;
  const effectiveReferrer = pageUrl || (scoped ? getTabPageUrl(tabId) : undefined);
  const pageHost = hostOf(effectiveReferrer ?? "");
  const stored = scoped ? getResources(tabId) : undefined;
  const itemOf = (url: string): BatchInput => {
    const matched = stored?.find((resource) => resource.url === url);
    return {
      url,
      referrer: effectiveReferrer,
      pageReferrer: true,
      filename: magnetName(url),
      fileSize: 0,
      storedCookies: matched?.cookies,
      storedHeaders: matched?.headers,
    };
  };

  if (urls.length === 1) {
    const result = await sendToFluxDown({ ...itemOf(urls[0]), tabId, channel, pageHost });
    return { success: result.success, message: result.message, warning: result.warning, channel: result.channel };
  }

  return sendBatch(
    urls.map(itemOf),
    tabId,
    channel,
    pageHost,
  );
}

export const { downloadSelection, downloadManualUrls } = createManualBatches({
  chooseTarget: chooseManualTarget,
  sendCandidate: downloadCandidate,
  sendResources: downloadResources,
  sendUrlChunk,
});

/** 磁力点击自动接管：直接走默认路由，不询问目标。 */
export function downloadInterceptedMagnet(
  url: string,
  referrer: string,
  tabId: number | undefined,
): Promise<SendResult> {
  return sendUrlChunk([url.trim()], referrer, tabId, undefined);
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
  const result = await sendToFluxDown({ url: pageUrl, referrer: pageUrl, pageReferrer: true, fileSize: 0, tabId, channel });
  return {
    success: result.success,
    message: result.message,
    warning: result.warning,
    channel: result.channel,
    taskId: result.channel === "local" ? createdTaskId(result.data) : undefined,
  };
}

/** A receipt can report new task IDs in taskIds; older agents report taskId. */
function createdTaskId(data: unknown): string | undefined {
  if (typeof data !== "object" || data === null) return undefined;
  const taskId = "taskId" in data ? data.taskId
    : "taskIds" in data && Array.isArray(data.taskIds) && data.taskIds.length === 1 ? data.taskIds[0]
    : undefined;
  return typeof taskId === "string" && taskId ? taskId : undefined;
}
