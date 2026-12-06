/**
 * 登记 NMH 和 HTTP 的确认回执、轮询状态并执行动作。纯决策见 capture-logic.ts。
 */
import { browser } from "wxt/browser";
import type { Browser } from "wxt/browser";
import { t } from "@/utils/i18n";
import { DEFAULT_SITE_PROFILE, profileFor, saveSiteProfile } from "@/utils/site-profiles";
import { captureReceiptsOf } from "@/utils/capture-receipts";
import { loadManualServers } from "@/utils/manual-servers";
import type { ApiResponse, RemoteCaptureTarget } from "@/utils/native-messaging";
import { remoteCaptureStatus } from "@/utils/remote-server";
import type { RemoteServerConfig } from "@/utils/remote-server";
import {
  CAPTURE_STATUS_MAX_IDS, captureStatusKey, nextCaptureActions, pruneCancelStats,
  reconcilePending, remoteCaptureConfig,
} from "./capture-logic";
import type { CancelStats, CaptureAction, CaptureState, PendingCapture } from "./capture-logic";
import { captureStatus } from "./host";
import { notify } from "./notify";
import { addSendObserver, fallbackToBrowserDownload } from "./sender";
import { getCachedProfiles, getCachedSettings } from "./settings-cache";
import { logWarn } from "@/utils/error-log";

const PENDING_KEY = "fluxdown_capture_pending";
const CANCEL_STATS_KEY = "fluxdown_cancel_stats";
const ASK_PREFIX = "fluxdown-ask-exclude-";
const POLL_INTERVAL_MS = 2_000;

let pending: PendingCapture[] = [];
let loaded: Promise<void> | null = null;
let timer: ReturnType<typeof setTimeout> | null = null;
let polling = false;
/** 串行化 pending 的读-改-写。 */
let chain: Promise<void> = Promise.resolve();

function hostOfUrl(url: string | undefined): string {
  if (!url) return "";
  try {
    return new URL(url).hostname;
  } catch {
    return "";
  }
}

async function ensureLoaded(): Promise<void> {
  loaded ??= (async () => {
    try {
      const stored = (await browser.storage.session?.get(PENDING_KEY))?.[PENDING_KEY];
      if (Array.isArray(stored)) pending = [...(stored as PendingCapture[]), ...pending];
    } catch {
      /* session 不可用：只用内存态 */
    }
  })();
  await loaded;
}

function persistPending(): void {
  browser.storage.session?.set({ [PENDING_KEY]: pending }).catch(() => {});
}

function schedulePoll(): void {
  if (timer || pending.length === 0) return;
  timer = setTimeout(() => {
    timer = null;
    void poll();
  }, POLL_INTERVAL_MS);
}

async function loadStats(): Promise<CancelStats> {
  const raw = (await browser.storage.local.get(CANCEL_STATS_KEY))[CANCEL_STATS_KEY];
  return raw && typeof raw === "object" ? (raw as CancelStats) : {};
}

async function applyAction(action: CaptureAction): Promise<void> {
  if (action.kind === "fallback") {
    await fallbackToBrowserDownload(action.capture.url, action.capture.filename, "capture");
  } else if (action.kind === "notifyCannotReplay") {
    notify(t("notify.sendFailed"), action.url);
  } else if (action.kind === "notifyUncertain") {
    notify(t("notify.deliveryUncertain"), t("notify.deliveryUncertainDetail"));
  } else if (action.kind === "recordReject") {
    const now = Date.now();
    const stats = pruneCancelStats(await loadStats(), now);
    stats[action.host] = [...(stats[action.host] ?? []), now];
    await browser.storage.local.set({ [CANCEL_STATS_KEY]: stats });
  } else {
    askExclude(action.host);
  }
}

function askExclude(host: string): void {
  if (!browser.notifications?.create) return;
  const opts: Browser.notifications.NotificationCreateOptions = {
    type: "basic",
    iconUrl: "/icon/128.png",
    title: t("site.askExclude.title"),
    message: t("site.askExclude.message", { host }),
  };
  if (!import.meta.env.FIREFOX) {
    opts.buttons = [{ title: t("site.askExclude.never") }, { title: t("site.askExclude.dismiss") }];
  }
  Promise.resolve(
    browser.notifications.create(`${ASK_PREFIX}${host}`, opts),
  ).catch(() => {});
}

async function remoteStatuses(
  ids: string[],
  target: RemoteCaptureTarget,
  config: RemoteServerConfig,
): Promise<Record<string, CaptureState>> {
  const result: Record<string, CaptureState> = Object.create(null);
  for (let i = 0; i < ids.length; i += CAPTURE_STATUS_MAX_IDS) {
    const chunk = ids.slice(i, i + CAPTURE_STATUS_MAX_IDS);
    const reply = await remoteCaptureStatus(chunk, config);
    if (!reply.success) continue;
    const data = reply.data;
    if (!data || typeof data !== "object" || !("statuses" in data)) continue;
    if (!data.statuses || typeof data.statuses !== "object") continue;
    const statuses = data.statuses as Record<string, unknown>;
    for (const id of chunk) {
      const status = statuses[id];
      if (status === "pending" || status === "accepted" || status === "rejected" ||
          status === "failed" || status === "uncertain" || status === "unknown") {
        result[captureStatusKey(id, target)] = status;
      }
    }
  }
  return result;
}

async function receiptStatuses(
  captures: PendingCapture[],
  current: RemoteServerConfig,
): Promise<Record<string, CaptureState>> {
  const local: string[] = [];
  const remote = new Map<string, { target: RemoteCaptureTarget; ids: string[] }>();
  let hasManual = false;
  for (const capture of captures) {
    if (!capture.remote) {
      local.push(capture.id);
      continue;
    }
    const target = capture.remote;
    hasManual ||= !!target.manualServerId;
    const key = JSON.stringify([target.manualServerId, target.remoteUrl]);
    const group = remote.get(key);
    if (group) group.ids.push(capture.id);
    else remote.set(key, { target, ids: [capture.id] });
  }

  const localStatus = captureStatus(local);
  // A removed target is not replaced with the primary server; keep its receipts until expiry.
  const manual = hasManual ? (await loadManualServers()).servers : [];
  const responses = await Promise.all([
    localStatus,
    ...Array.from(remote.values(), ({ target, ids }) => {
      const config = remoteCaptureConfig(target, current, manual);
      return config ? remoteStatuses(ids, target, config) : {};
    }),
  ]);
  return Object.assign(Object.create(null), ...responses);
}

async function poll(): Promise<void> {
  if (polling) return;
  polling = true;
  try {
    await ensureLoaded();
    if (pending.length === 0) return;
    const [settings, stats, profiles] = await Promise.all([
      getCachedSettings(),
      loadStats(),
      getCachedProfiles(),
    ]);
    const snapshot = pending.slice();
    const snapshotKeys = new Set(snapshot.map((p) => captureStatusKey(p.id, p.remote)));
    const statuses = await receiptStatuses(snapshot, {
      remoteUrl: settings.remoteUrl.trim(),
      remoteToken: settings.remoteToken,
    });
    // 站点配置按后缀语义（profileFor）命中：子域名继承父域配置，不再重复询问。
    const profiledHosts = new Set(
      snapshot.map((p) => p.host).filter((host) => profileFor(profiles, host).key !== null),
    );
    const { actions, keep } = nextCaptureActions(
      snapshot,
      statuses,
      settings,
      stats,
      Date.now(),
      profiledHosts,
    );
    pending = reconcilePending(pending, snapshotKeys, keep);
    persistPending();
    for (const action of actions) {
      await applyAction(action).catch((e) => logWarn("[FluxDown] capture action failed:", e));
    }
  } catch (e) {
    logWarn("[FluxDown] capture poll failed:", e);
  } finally {
    polling = false;
    schedulePoll();
  }
}

/** 登记已入队的回执，即使同一批还有失败条目。 */
export function trackCaptureResponse(
  response: Pick<ApiResponse, "channel" | "data" | "captureTarget">,
  metas: { url: string; filename?: string; referrer?: string; pageHost?: string }[],
  mode: "intercept" | "manual",
  requiresReplay = false,
): void {
  const { channel, captureTarget } = response;
  if (channel !== "local" && !(channel === "remote" && captureTarget)) return;
  const receipts = captureReceiptsOf(response.data);
  if (receipts.length === 0) return;
  chain = chain.then(async () => {
    await ensureLoaded();
    const now = Date.now();
    for (const { id, itemIndex } of receipts) {
      const meta = metas[itemIndex];
      if (!meta) continue;
      pending.push({
        id,
        url: meta.url,
        filename: meta.filename,
        host: meta.pageHost || hostOfUrl(meta.referrer) || hostOfUrl(meta.url),
        createdAt: now,
        notifyOnly: mode === "manual",
        requiresReplay,
        remote: captureTarget,
      });
    }
    persistPending();
    schedulePoll();
  });
}

/** 同步注册通知监听、接入 sender 的回执事件，并恢复未完成的跟踪。 */
export function installCaptureTracker(): void {
  addSendObserver((input, outcome, requiresReplay) => {
    trackCaptureResponse(outcome, [input], input.origin === "intercept" ? "intercept" : "manual", requiresReplay);
  });

  browser.notifications?.onButtonClicked?.addListener((notificationId, buttonIndex) => {
    if (!notificationId.startsWith(ASK_PREFIX)) return;
    const host = notificationId.slice(ASK_PREFIX.length);
    if (buttonIndex === 0) {
      saveSiteProfile(host, { ...DEFAULT_SITE_PROFILE, intercept: "never", updatedAt: Date.now() }).catch(() => {});
    } else {
      void loadStats()
        .then(async (stats) => {
          delete stats[host];
          await browser.storage.local.set({ [CANCEL_STATS_KEY]: stats });
        })
        .catch(() => {});
    }
    Promise.resolve(browser.notifications.clear(notificationId)).catch(() => {});
  });
  browser.notifications?.onClicked?.addListener((notificationId) => {
    // Firefox 通知不支持 buttons：点击正文打开站点配置。
    if (!import.meta.env.FIREFOX || !notificationId.startsWith(ASK_PREFIX)) return;
    const host = notificationId.slice(ASK_PREFIX.length);
    browser.tabs
      .create({ url: browser.runtime.getURL(`/options.html#sites?host=${encodeURIComponent(host)}` as "/options.html") })
      .catch(() => {});
    Promise.resolve(browser.notifications.clear(notificationId)).catch(() => {});
  });

  void ensureLoaded().then(schedulePoll);
}
