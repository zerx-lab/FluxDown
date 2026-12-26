/**
 * 浏览器代管下载（Browser-Hosted Handoff）闭环（零拷贝两阶段状态机）。
 *
 * 解决三类引擎无法安全重放的下载：
 * 1. 非 GET/HEAD（主要是表单 POST）：浏览器已拿到响应流，若 cancel 后由引擎重放会造成
 *    二次提交，消耗一次性令牌 / 限次配额（#1381）或因 multipart 失真返回 HTML。
 * 2. `blob:`：仅存在于发起页内存中的对象 URL，外部进程无从读取。
 * 3. `data:`：内联数据 URI，外部进程无网络请求可发。
 *
 * 两阶段状态机（兼顾 Chrome 与 Firefox 最佳交互，零额外内存与字节拷贝）：
 * - Stage A（PendingConfirmation）：放行浏览器（绝不 cancel），等待浏览器真正确定落盘路径
 *   （`filename` 非空 / `bytesReceived > 0` / `state === "complete"`）。
 *   - 若 Chrome 开启了「下载前询问每个文件的保存位置」，在用户点「保存」前绝不建 FD 任务、
 *     不弹进度窗；若用户点「取消」，静默清理，FD 全程零打扰。
 *   - 若 Chrome 未开启询问或 Firefox（用户确认后才触发 `onCreated`），立即晋升 Stage B。
 * - Stage B（ActiveHandoff）：
 *   1. `browser_download_start` → 桌面端建「下载中」任务（自动触发进度窗与列表展示）；
 *   2. 400ms 节流轮询 + `downloads.onChanged` → `browser_download_progress` 实时镜像进度；
 *   3. 落盘后 `browser_download_complete` → 引擎原子搬移到目标目录（含分类路由与重名编号）、
 *      触发桌面完成通知 / 提示音 / 完成小窗，成功后 `downloads.erase` 清理浏览器记录；
 *      若中断则通知 `browser_download_fail`。
 */

import { browser, type Browser } from "wxt/browser";
import { t } from "@/utils/i18n";
import { logError, logWarn } from "@/utils/error-log";
import { hasDownloadsApi, peekAndroidPlatform } from "@/utils/platform";
import {
  BROWSER_HANDOFF_SOURCE_MISSING_MESSAGE,
  basenameFromBrowserPath,
  isBrowserDownloadReadyToStart,
  isBrowserOnlyScheme,
  isSkippedBrowserHandoffItem,
  shouldNotifyFallbackOnArchiveFailure,
} from "@/utils/download-source";
import {
  BROWSER_HANDOFF_PROTOCOL_VERSION,
  nmhBrowserDownloadComplete,
  nmhBrowserDownloadFail,
  nmhBrowserDownloadProgress,
  nmhBrowserDownloadStart,
} from "@/utils/native-messaging";
import type { FluxDownSettings } from "@/utils/settings";
import { isAppKnownDown } from "./breaker";
import { notify } from "./notify";
import { getCachedSettings, peekCachedSettings } from "./settings-cache";

const PROGRESS_POLL_INTERVAL_MS = 400;
const PENDING_CONFIRM_TIMEOUT_MS = 10 * 60_000;

export interface BrowserHandoffStartInput {
  downloadId: number;
  url: string;
  filename: string;
  totalBytes?: number;
  mimeType?: string;
  referrer?: string;
  requestMethod?: string;
}

interface HandoffOwnership {
  requiresBlobDataArchive: boolean;
  released: boolean;
}

interface PendingHandoff {
  input: BrowserHandoffStartInput;
  ownership: HandoffOwnership;
  timeoutTimer: number;
}

interface TrackedHandoff {
  downloadId: number;
  taskId: string;
  ownership: HandoffOwnership;
  lastDownloadedBytes: number;
  lastTotalBytes: number;
  pollTimer: number | null;
  settling: boolean;
  completionRequested: boolean;
}

const pendingHandoffs = new Map<number, PendingHandoff>();
const activeHandoffs = new Map<number, TrackedHandoff>();
const startingHandoffs = new Map<number, HandoffOwnership>();
let changeListenerInstalled = false;
const ARCHIVED_MEMORY_MS = 15_000;
const archivedHandoffs = new Set<number>();

/** 是否为只能由浏览器内部产出字节的本地 scheme（`blob:` / `data:`）。 */
export { isBrowserOnlyScheme };

/**
 * 当前运行环境是否支持浏览器代管归档：
 * 仅本地桌面 NMH 模式可行（桌面端引擎与浏览器共享本机文件系统，可原子搬移落盘文件）。
 * 远程服务器模式 / `fluxdown://` 协议模式 / Android / 熔断期返回 false。
 */
export function canUseBrowserHandoff(settings: FluxDownSettings): boolean {
  if (!hasDownloadsApi()) return false;
  if (peekAndroidPlatform() === true) return false;
  if (settings.enableFluxdownProtocol) return false;
  if (settings.remoteMode === "always") return false;
  if (isAppKnownDown()) return false;
  return true;
}

/** 该浏览器下载项是否已被代管（含等待 Save As 确认、正在启动或已活跃）。 */
export function isTrackedBrowserDownload(downloadId: number): boolean {
  return (
    pendingHandoffs.has(downloadId) ||
    activeHandoffs.has(downloadId) ||
    startingHandoffs.has(downloadId)
  );
}

/**
 * 该下载项是否归属浏览器代管流程（含等待确认、活跃追踪或刚刚归档完成）。
 * `browser-downloads.ts` 据此抑制「浏览器正在下载 / 浏览器已完成下载」提示卡，
 * 避免与 FluxDown 自身的进度窗、完成小窗与系统通知重复。
 */
export function isHandoffOwnedDownload(downloadId: number): boolean {
  const active = activeHandoffs.get(downloadId);
  if (archivedHandoffs.has(downloadId) || active?.completionRequested) return true;
  const ownership = active?.ownership ?? startingHandoffs.get(downloadId) ??
    pendingHandoffs.get(downloadId)?.ownership;
  if (!ownership) return false;
  // 浏览器 onChanged 可能先于 start RPC 回包或桌面取消回包。此时必须交回提示权，
  // 且不能因用户再次开启归档而抢回同一下载。
  if (ownership.requiresBlobDataArchive && peekCachedSettings()?.archiveBlobDataDownloads === false) {
    ownership.released = true;
  }
  return !ownership.released;
}

function clearPending(downloadId: number): PendingHandoff | undefined {
  const pending = pendingHandoffs.get(downloadId);
  if (!pending) return undefined;
  globalThis.clearTimeout(pending.timeoutTimer);
  pendingHandoffs.delete(downloadId);
  return pending;
}

function cleanupTracked(downloadId: number): void {
  const entry = activeHandoffs.get(downloadId);
  if (!entry) return;
  if (entry.pollTimer !== null) {
    globalThis.clearInterval(entry.pollTimer);
    entry.pollTimer = null;
  }
  activeHandoffs.delete(downloadId);
}

async function settleComplete(
  entry: TrackedHandoff,
  item: Browser.downloads.DownloadItem,
): Promise<void> {
  if (entry.settling) return;
  entry.settling = true;
  if (entry.pollTimer !== null) {
    globalThis.clearInterval(entry.pollTimer);
    entry.pollTimer = null;
  }

  if (item.exists === false) {
    logWarn(
      "[FluxDown] browser-handoff: downloaded file missing before archive:",
      entry.downloadId,
    );
    await nmhBrowserDownloadFail({
      taskId: entry.taskId,
      error: BROWSER_HANDOFF_SOURCE_MISSING_MESSAGE,
      canceled: false,
    }).catch(() => {});
    cleanupTracked(entry.downloadId);
    return;
  }

  const sourcePath = item.filename?.trim() ?? "";
  if (!sourcePath) {
    logWarn(
      "[FluxDown] browser-handoff: complete item has empty filename, keeping browser file:",
      entry.downloadId,
    );
    await nmhBrowserDownloadFail({
      taskId: entry.taskId,
      error: "browser did not report downloaded file path",
      canceled: false,
    }).catch(() => {});
    cleanupTracked(entry.downloadId);
    return;
  }
  const fileSize =
    item.fileSize > 0
      ? item.fileSize
      : item.bytesReceived > 0
        ? item.bytesReceived
        : undefined;
  const finalFilename = basenameFromBrowserPath(sourcePath) || undefined;

  try {
    // 已发出的归档 RPC 不可撤回，完成提示仍由桌面端负责。
    entry.completionRequested = true;
    const res = await nmhBrowserDownloadComplete({
      taskId: entry.taskId,
      sourcePath,
      finalFilename,
      fileSize,
      mimeType: item.mime || undefined,
    });
    if (res.success) {
      archivedHandoffs.add(entry.downloadId);
      globalThis.setTimeout(() => {
        archivedHandoffs.delete(entry.downloadId);
      }, ARCHIVED_MEMORY_MS);
      // 文件已由桌面端原子移入目标目录，清理浏览器下载列表中的旧记录。
      try {
        await browser.downloads.erase({ id: entry.downloadId });
      } catch (e) {
        logWarn("[FluxDown] browser-handoff: erase browser history failed:", e);
      }
    } else {
      logWarn(
        "[FluxDown] browser-handoff: desktop archive failed:",
        res.message,
      );
      const latestExists = await checkBrowserFileExists(entry.downloadId);
      if (shouldNotifyFallbackOnArchiveFailure(res.message, latestExists)) {
        notify(t("notify.fallbackBrowser"), finalFilename || sourcePath);
      }
    }
  } catch (e) {
    logError("[FluxDown] browser-handoff: complete RPC threw:", e);
    const errorMessage = e instanceof Error ? e.message : String(e);
    await nmhBrowserDownloadFail({
      taskId: entry.taskId,
      error: errorMessage,
      canceled: false,
    }).catch(() => {});
    const latestExists = await checkBrowserFileExists(entry.downloadId);
    if (shouldNotifyFallbackOnArchiveFailure(errorMessage, latestExists)) {
      notify(t("notify.fallbackBrowser"), finalFilename || sourcePath);
    }
  } finally {
    cleanupTracked(entry.downloadId);
  }
}

async function checkBrowserFileExists(downloadId: number): Promise<boolean | undefined> {
  try {
    const items = await browser.downloads.search({ id: downloadId });
    return items[0]?.exists;
  } catch {
    return undefined;
  }
}

async function settleInterrupted(
  entry: TrackedHandoff,
  reason: string | undefined,
): Promise<void> {
  if (entry.settling) return;
  entry.settling = true;
  if (entry.pollTimer !== null) {
    globalThis.clearInterval(entry.pollTimer);
    entry.pollTimer = null;
  }
  const error = reason?.trim() || "INTERRUPTED";
  const canceled = error === "USER_CANCELED";
  try {
    await nmhBrowserDownloadFail({
      taskId: entry.taskId,
      error,
      canceled,
    });
  } catch (e) {
    logWarn("[FluxDown] browser-handoff: fail RPC threw:", e);
  } finally {
    cleanupTracked(entry.downloadId);
  }
}

async function inspectAndSync(downloadId: number): Promise<void> {
  const entry = activeHandoffs.get(downloadId);
  if (!entry || entry.settling) return;
  try {
    const items = await browser.downloads.search({ id: downloadId });
    const item = items[0];
    // 归档开关也约束已建任务；关闭时只取消桌面镜像，不动浏览器文件/历史。
    if (entry.ownership.requiresBlobDataArchive &&
        (!(await getCachedSettings()).archiveBlobDataDownloads || entry.ownership.released)) {
      entry.ownership.released = true;
      await settleInterrupted(entry, "USER_CANCELED");
      return;
    }
    if (entry.settling) return;
    if (!item) {
      await settleInterrupted(entry, "USER_CANCELED");
      return;
    }
    if (item.state === "complete") {
      await settleComplete(entry, item);
      return;
    }
    if (item.state === "interrupted") {
      const err =
        "error" in item && typeof item.error === "string"
          ? item.error
          : undefined;
      await settleInterrupted(entry, err);
      return;
    }
    const downloaded = Math.max(0, Math.floor(item.bytesReceived || 0));
    const total = item.totalBytes > 0 ? Math.floor(item.totalBytes) : 0;
    if (
      downloaded !== entry.lastDownloadedBytes ||
      total !== entry.lastTotalBytes
    ) {
      entry.lastDownloadedBytes = downloaded;
      entry.lastTotalBytes = total;
      void nmhBrowserDownloadProgress({
        taskId: entry.taskId,
        downloadedBytes: downloaded,
        totalBytes: total > 0 ? total : undefined,
      }).catch(() => {});
    }
  } catch (e) {
    logWarn("[FluxDown] browser-handoff: poll failed:", e);
  }
}

async function promoteToActive(
  input: BrowserHandoffStartInput,
  ownership: HandoffOwnership,
  confirmedPath?: string,
): Promise<boolean> {
  if (activeHandoffs.has(input.downloadId) || startingHandoffs.has(input.downloadId)) {
    return true;
  }
  startingHandoffs.set(input.downloadId, ownership);

  const confirmedName =
    (confirmedPath ? basenameFromBrowserPath(confirmedPath) : "") ||
    input.filename;

  try {
    // 等待另存为期间可能已关闭归档。POST 等非本地 scheme 不受此开关影响。
    if (ownership.requiresBlobDataArchive &&
        (!(await getCachedSettings()).archiveBlobDataDownloads || ownership.released)) {
      ownership.released = true;
      return false;
    }
    const startRes = await nmhBrowserDownloadStart({
      url: input.url,
      fileName: confirmedName,
      totalBytes:
        input.totalBytes && input.totalBytes > 0
          ? Math.floor(input.totalBytes)
          : undefined,
      mimeType: input.mimeType,
      referrer: input.referrer,
      requestMethod: input.requestMethod,
      handoffVersion: BROWSER_HANDOFF_PROTOCOL_VERSION,
    });
    const taskId = startRes.data?.taskId;
    if (!startRes.success || !taskId) {
      logWarn(
        "[FluxDown] browser-handoff: desktop start rejected/unsupported, leaving to browser:",
        startRes.message,
      );
      return false;
    }

    const entry: TrackedHandoff = {
      downloadId: input.downloadId,
      taskId,
      ownership,
      lastDownloadedBytes: 0,
      lastTotalBytes:
        input.totalBytes && input.totalBytes > 0
          ? Math.floor(input.totalBytes)
          : 0,
      pollTimer: null,
      settling: false,
      completionRequested: false,
    };
    activeHandoffs.set(input.downloadId, entry);

    // 极小文件（如 blob:/data: 或几 KB 的 POST PDF）可能在 start RPC 往返期间就已落盘，
    // 立即检查一次状态，避免多等一个轮询周期或漏掉 onChanged。
    await inspectAndSync(input.downloadId);

    if (activeHandoffs.has(input.downloadId) && !entry.settling) {
      entry.pollTimer = Number(
        globalThis.setInterval(() => {
          void inspectAndSync(input.downloadId);
        }, PROGRESS_POLL_INTERVAL_MS),
      );
    }
    return true;
  } catch (e) {
    logError("[FluxDown] browser-handoff: start threw:", e);
    return false;
  } finally {
    startingHandoffs.delete(input.downloadId);
  }
}

function ensureChangeListener(): void {
  if (changeListenerInstalled || !hasDownloadsApi()) return;
  changeListenerInstalled = true;
  browser.downloads.onChanged.addListener((delta) => {
    // Stage A：等待浏览器 Save As 确认的下载项
    const pending = pendingHandoffs.get(delta.id);
    if (pending) {
      const nextState = delta.state?.current;
      const nextFilename = delta.filename?.current;
      if (nextState === "interrupted") {
        // 用户在浏览器 Save As 对话框点了取消（或下载尚未写盘就中断）：静默清理，
        // 绝不向桌面端建任务或弹任何提示。
        clearPending(delta.id);
        return;
      }
      if (
        (typeof nextFilename === "string" && nextFilename.trim().length > 0) ||
        nextState === "complete"
      ) {
        clearPending(delta.id);
        void promoteToActive(pending.input, pending.ownership, nextFilename);
        return;
      }
      return;
    }

    // Stage B：已由桌面端接管的活跃下载项
    const entry = activeHandoffs.get(delta.id);
    if (!entry || entry.settling) return;
    const nextState = delta.state?.current;
    if (nextState === "complete") {
      void inspectAndSync(delta.id);
    } else if (nextState === "interrupted") {
      void settleInterrupted(entry, delta.error?.current);
    }
  });
}

/**
 * 登记一次浏览器代管下载追踪。
 *
 * 调用前浏览器下载项必须已放行（不得 cancel）。
 * - 若浏览器已确定落盘路径或已开始写盘（Chrome 默认设置 / Firefox `onCreated`），
 *   立刻通知桌面端建任务并接管进度与归档；
 * - 若浏览器正在弹出 Save As 等待用户选择路径（Chrome 开启「下载前询问保存位置」），
 *   先在本地挂起等待，直到用户点「保存」后才通知桌面端，点「取消」则全程静默。
 */
export async function trackBrowserDownload(
  input: BrowserHandoffStartInput,
): Promise<boolean> {
  if (isTrackedBrowserDownload(input.downloadId)) return true;
  ensureChangeListener();

  const timeoutTimer = Number(
    globalThis.setTimeout(() => {
      clearPending(input.downloadId);
    }, PENDING_CONFIRM_TIMEOUT_MS),
  );
  const ownership: HandoffOwnership = {
    requiresBlobDataArchive: isBrowserOnlyScheme(input.url),
    released: false,
  };
  pendingHandoffs.set(input.downloadId, { input, ownership, timeoutTimer });

  try {
    const items = await browser.downloads.search({ id: input.downloadId });
    const item = items[0];
    if (!item || isSkippedBrowserHandoffItem(item, Date.now())) {
      clearPending(input.downloadId);
      return false;
    }
    if (isBrowserDownloadReadyToStart(item)) {
      const popped = clearPending(input.downloadId);
      if (!popped) return true;
      return await promoteToActive(popped.input, popped.ownership, item.filename);
    }
    // 浏览器正等待用户确认 Save As；留在 pendingHandoffs 等待 onChanged 唤醒。
    return true;
  } catch (e) {
    logWarn("[FluxDown] browser-handoff: initial search failed:", e);
    clearPending(input.downloadId);
    return false;
  }
}
