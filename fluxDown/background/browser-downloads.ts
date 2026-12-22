/**
 * 浏览器自己下载的文件的可见反馈（Chromium）。
 *
 * 拦截开启时默认关闭浏览器下载 UI（整个 profile 生效，Chromium
 * `ShouldShowDownloadBubble` 只要有扩展关闭 UI 就不显示气泡与工具栏图标）。插件放行给
 * 浏览器的下载（blob:/data:、SW 合成、类型 / 大小不符、站点不接管、绕过令牌、熔断回退）
 * 因此会静默落盘，用户以为没下载而反复点击。
 *
 * 反馈优先在发起页内显示（sensor 顶层帧的提示卡，不依赖系统通知权限）；页面收不到
 * （无内容脚本的页面、标签页已关）时退回系统通知。开始提示的通道与标签页保留在
 * storage.session，休眠后仍能向原位置收尾，不保存文件名或地址。
 * 被接管的下载都已取消，到不了 in_progress 确认点与 complete。
 */
import { browser } from "wxt/browser";
import { t } from "@/utils/i18n";
import type { BrowserDownloadNotice } from "./protocol";
import { getCachedSettings, onSettingsChanged } from "./settings-cache";
import { logWarn } from "@/utils/error-log";
import { downloadUiApi } from "@/utils/platform";
import { isDownloadHistoryItem } from "@/utils/download-source";
import { isHandoffOwnedDownload } from "./browser-handoff";

const NOTIFICATION_PREFIX = "fluxdown-browser-download-";
const STARTED_PREFIX = "fluxdown-browser-download-started:";
const UI_RESTORE_WARNING = "fluxdown-download-ui-restore-failed";

/** 文件名确定后再等这么久仍在下载才算浏览器接下了：留给拦截层的取消落定。 */
const START_CONFIRM_MS = 500;

interface Tracked {
  /** 发起下载时的活动标签页（DownloadItem 不带 tabId）。 */
  tabId: number | undefined;
  /** 已用的反馈通道；undefined = 尚未提示过。 */
  channel?: "page" | "system";
  startTimer?: ReturnType<typeof setTimeout>;
  starting?: Promise<void>;
}

const tracked = new Map<number, Tracked>();

// 只有成功隐藏原生界面后才补发提示。冷启动时下载事件也要等首次设置生效。
let uiHidden: Promise<boolean>;
let restoreWarningIssued = false;

/** 等最近一次界面设置生效，不能依据在等待期间已被替换的旧 Promise 补发提示。 */
async function canDeliver(downloadId: number): Promise<boolean> {
  while (true) {
    const current = uiHidden;
    const hidden = await current;
    if (current === uiHidden) return hidden && !isHandoffOwnedDownload(downloadId);
  }
}

/** 其他扩展也可能隐藏界面；同一浏览器会话只提醒一次，不随 SW 唤醒重复提示。 */
async function warnRestoreFailed(): Promise<void> {
  if (restoreWarningIssued || !browser.notifications?.create) return;
  restoreWarningIssued = true;
  try {
    if ((await browser.storage.session?.get(UI_RESTORE_WARNING))?.[UI_RESTORE_WARNING]) return;
  } catch (e) {
    logWarn("[FluxDown] download UI warning state lookup failed:", e);
  }
  try {
    await browser.notifications.create(UI_RESTORE_WARNING, {
      type: "basic",
      iconUrl: "/icon/128.png",
      title: t("notify.browserDownloadUiRestoreFailed"),
      message: t("notify.browserDownloadUiRestoreFailedDetail"),
    });
    await browser.storage.session?.set({ [UI_RESTORE_WARNING]: true });
  } catch (e) {
    logWarn("[FluxDown] download UI warning failed:", e);
  }
}

/** 路径末段（Windows / POSIX 分隔符都认）。 */
function baseName(path: string): string {
  const parts = path.split(/[\\/]/);
  return parts[parts.length - 1] || path;
}

async function activeTabId(): Promise<number | undefined> {
  const [tab] = await browser.tabs.query({ active: true, lastFocusedWindow: true });
  return tab?.id;
}

async function deliverToPage(tabId: number | undefined, notice: BrowserDownloadNotice): Promise<boolean> {
  if (tabId === undefined) return false;
  try {
    const reply: unknown = await browser.tabs.sendMessage(tabId, notice, { frameId: 0 });
    return (reply as { ok?: unknown } | undefined)?.ok === true;
  } catch {
    return false; // 页面没有存活的 sensor（chrome:// 页、PDF、已关闭）
  }
}

async function deliverToSystem(notice: BrowserDownloadNotice): Promise<void> {
  const started = notice.phase === "started";
  await browser.notifications.create(`${NOTIFICATION_PREFIX}${notice.downloadId}`, {
    type: "basic",
    iconUrl: "/icon/128.png",
    title: t(started ? "notify.browserDownloadStartedTitle" : "notify.browserDownloadDoneTitle"),
    message: t(started ? "notify.browserDownloadStartedDetail" : "notify.browserDownloadDoneDetail", {
      name: notice.name,
    }),
  });
}

async function deliver(entry: Tracked, notice: BrowserDownloadNotice): Promise<void> {
  if (entry.channel !== "system" && (await deliverToPage(entry.tabId, notice))) {
    entry.channel = "page";
    if (entry.tabId !== undefined) rememberShown(notice.downloadId, entry.tabId);
    return;
  }
  // 页内响应可能晚于设置变更或代管接管；此时不能再退回系统通知。
  if (!(await canDeliver(notice.downloadId))) return dismissStarted(entry, notice.downloadId);
  if (notice.phase === "started" && tracked.get(notice.downloadId) !== entry) return;
  if (!browser.notifications?.create) return;
  await deliverToSystem(notice);
  entry.channel = "system";
}

/** 浏览器确实在下载（文件名已定、取消未发生）且 UI 被隐藏时提示「正在下载」。 */
async function confirmStarted(downloadId: number): Promise<void> {
  const entry = tracked.get(downloadId);
  if (!entry || entry.channel || !(await canDeliver(downloadId))) return;
  const [item] = await browser.downloads.search({ id: downloadId });
  if (!item || item.state !== "in_progress" || !item.filename) return;
  if (!(await canDeliver(downloadId)) || tracked.get(downloadId) !== entry) return;
  await deliver(entry, { action: "browserDownload", phase: "started", downloadId, name: baseName(item.filename) });
  if (entry.channel) {
    try {
      await browser.storage.session?.set({
        [`${STARTED_PREFIX}${downloadId}`]: { channel: entry.channel, tabId: entry.tabId },
      });
    } catch (e) {
      logWarn("[FluxDown] browser download start route storage failed:", e);
    }
  }
}

function scheduleStart(downloadId: number): void {
  const entry = tracked.get(downloadId);
  if (!entry || entry.channel || entry.startTimer || entry.starting) return;
  entry.startTimer = setTimeout(() => {
    entry.startTimer = undefined;
    entry.starting = confirmStarted(downloadId)
      .catch((e) => logWarn("[FluxDown] browser download start notice failed:", e))
      .finally(() => { entry.starting = undefined; });
  }, START_CONFIRM_MS);
}

async function dismissStarted(entry: Tracked | undefined, downloadId: number): Promise<void> {
  if (entry?.channel === "page") {
    // failed 仅收起已有卡片，不显示错误，也不创建新卡片。
    await deliverToPage(entry.tabId, { action: "browserDownload", phase: "failed", downloadId, name: "" });
  } else if (entry?.channel === "system") {
    await browser.notifications.clear(`${NOTIFICATION_PREFIX}${downloadId}`);
  }
}

/** 终态仅恢复本下载已投递的开始提示路由；其余记录留给各自的终态事件。 */
async function takeStartedRoute(downloadId: number, entry: Tracked | undefined): Promise<Tracked | undefined> {
  const key = `${STARTED_PREFIX}${downloadId}`;
  try {
    entry ??= (await browser.storage.session?.get(key))?.[key] as Tracked | undefined;
    if (entry?.channel) await browser.storage.session?.remove(key);
  } catch (e) {
    logWarn("[FluxDown] browser download start route recovery failed:", e);
  }
  return entry;
}

async function onFinished(downloadId: number, state: "complete" | "interrupted"): Promise<void> {
  const live = tracked.get(downloadId);
  tracked.delete(downloadId);
  clearTimeout(live?.startTimer);
  if (live?.starting) await live.starting;
  const entry = await takeStartedRoute(downloadId, live);
  if (!entry) {
    // 没有会话存储的旧版浏览器仍能按 id 清理系统通知，无需探测所有标签页。
    await browser.notifications?.clear(`${NOTIFICATION_PREFIX}${downloadId}`)
      .catch((e) => logWarn("[FluxDown] orphaned download notification cleanup failed:", e));
  }
  if (state === "interrupted" || !(await canDeliver(downloadId))) {
    return dismissStarted(entry, downloadId);
  }
  const [item] = await browser.downloads.search({ id: downloadId }).catch(async (e: unknown) => {
    await dismissStarted(entry, downloadId);
    throw e;
  });
  if (!item || item.state !== "complete" || !item.exists) return dismissStarted(entry, downloadId);
  const target = entry ?? { tabId: await activeTabId() };
  if (!(await canDeliver(downloadId))) return dismissStarted(entry, downloadId);
  await deliver(target, {
    action: "browserDownload",
    phase: "done",
    downloadId,
    name: baseName(item.filename),
  });
}

/** 页面提示卡「在文件夹中显示」：只放行本标签页收到过提示的下载。 */
export function showBrowserDownload(downloadId: number, tabId: number | undefined): boolean {
  if (tabId === undefined || !shownInTab.get(downloadId)?.has(tabId)) return false;
  browser.downloads.show(downloadId);
  return true;
}

/** 下载 id → 收到过页面提示的标签页（完成后仍需响应点击，独立于 tracked 的生命周期）。 */
const shownInTab = new Map<number, Set<number>>();
const SHOWN_LIMIT = 64;

function rememberShown(downloadId: number, tabId: number): void {
  const set = shownInTab.get(downloadId) ?? new Set<number>();
  set.add(tabId);
  shownInTab.set(downloadId, set);
  if (shownInTab.size > SHOWN_LIMIT) {
    const oldest = shownInTab.keys().next().value;
    if (oldest !== undefined) shownInTab.delete(oldest);
  }
}

/** 同步注册监听；启动、快捷键和选项页修改都按同一份设置控制原生界面。 */
export function installBrowserDownloadUi(): void {
  const api = downloadUiApi();
  if (!api) return;
  const refresh = () => {
    let restoring = false;
    const updating: Promise<boolean> = getCachedSettings().then(async (settings) => {
      if (uiHidden !== updating) return false;
      const enabled = !settings.enabled || settings.keepBrowserDownloadUi;
      restoring = enabled;
      if (api.setUiOptions) await api.setUiOptions({ enabled });
      else api.setShelfEnabled?.(enabled);
      return !enabled;
    }).catch((e) => {
      logWarn("[FluxDown] download UI update failed:", e);
      if (restoring && uiHidden === updating) void warnRestoreFailed();
      return false;
    });
    uiHidden = updating;
  };
  onSettingsChanged(refresh);
  refresh();
  browser.downloads.onCreated.addListener((item) => {
    // 载入下载历史时补发的旧记录不会再有状态变化：不登记，也不为它查活动标签页。
    if (isDownloadHistoryItem(item, Date.now())) return;
    const entry: Tracked = { tabId: undefined };
    tracked.set(item.id, entry);
    activeTabId()
      .then((tabId) => {
        entry.tabId = tabId;
        if (item.filename && item.state === "in_progress") scheduleStart(item.id);
      })
      .catch((e) => logWarn("[FluxDown] active tab lookup failed:", e));
  });
  browser.downloads.onChanged.addListener((delta) => {
    const state = delta.state?.current;
    if (state === "complete" || state === "interrupted") {
      onFinished(delta.id, state).catch((e) => logWarn("[FluxDown] browser download notice failed:", e));
      return;
    }
    if (delta.filename?.current) scheduleStart(delta.id);
  });
  browser.notifications?.onClicked.addListener((notificationId) => {
    if (!notificationId.startsWith(NOTIFICATION_PREFIX)) return;
    const downloadId = Number(notificationId.slice(NOTIFICATION_PREFIX.length));
    if (Number.isInteger(downloadId)) {
      try {
        browser.downloads.show(downloadId);
      } catch (e) {
        logWarn("[FluxDown] downloads.show failed:", e);
      }
    }
    Promise.resolve(browser.notifications.clear(notificationId)).catch((e) => {
      logWarn("[FluxDown] notifications.clear failed:", e);
    });
  });
}
