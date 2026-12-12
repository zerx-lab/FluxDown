/**
 * capture 跟踪的纯决策逻辑（零 browser 依赖，可在 bun 下测试）。
 *
 * 桌面端对每次外部下载开一个「事务」（transactionId），用户在确认框里接受 / 取消。
 * 扩展轮询事务状态：被拒（取消）且开启 `fallbackOnCancel` 时回退浏览器下载；
 * 同一站点 7 天内被取消 ≥ 3 次时询问是否不再接管该站点（#484）。
 */

import type { ManualServer } from "@/utils/manual-servers";
import type { RemoteCaptureTarget } from "@/utils/native-messaging";
import type { RemoteServerConfig } from "@/utils/remote-server";

export const CAPTURE_STATUS_MAX_IDS = 256;

export interface PendingCapture {
  id: string;
  url: string;
  filename?: string;
  host: string;
  createdAt: number;
  /** 手动发送只跟踪投递不确定，不重放或记录取消。 */
  notifyOnly?: boolean;
  /** 原请求是否需要 URL 以外的上下文；旧回执未记录，不能假定可安全回退。 */
  requiresReplay?: boolean;
  /** Saved destination identity only; access keys stay in their settings store. */
  remote?: RemoteCaptureTarget;
}

export type CaptureState = "pending" | "accepted" | "rejected" | "failed" | "uncertain" | "unknown";

/** Receipt IDs are only meaningful on the server that issued them. */
export function captureStatusKey(id: string, remote?: RemoteCaptureTarget): string {
  return remote ? JSON.stringify([remote.remoteUrl, remote.manualServerId, id]) : id;
}

export function remoteCaptureConfig(
  target: RemoteCaptureTarget,
  current: RemoteServerConfig,
  manual: readonly ManualServer[],
): RemoteServerConfig | undefined {
  const config = target.manualServerId
    ? manual.find((server) => server.id === target.manualServerId)
    : current;
  if (config?.remoteUrl !== target.remoteUrl) return undefined;
  return { remoteUrl: target.remoteUrl, remoteToken: config.remoteToken, rejectRedirects: true };
}

/** host → 被拒时间戳（只保留 7 天内）。 */
export type CancelStats = Record<string, number[]>;

export interface CaptureSettings {
  fallbackOnReject: boolean;
  fallbackOnCancel: boolean;
  askExcludeAfterCancels: boolean;
}

export type CaptureAction =
  /** 回退浏览器下载。 */
  | { kind: "fallback"; capture: PendingCapture }
  | { kind: "notifyCannotReplay"; url: string }
  /** 记录一次被拒。 */
  | { kind: "recordReject"; host: string }
  /** 提醒用户检查任务，不重放可能已投递的下载。 */
  | { kind: "notifyUncertain" }
  /** 询问是否对该站点不再接管。 */
  | { kind: "askExclude"; host: string };

export const PENDING_MAX_AGE_MS = 30 * 60 * 1000;
export const CANCEL_STATS_WINDOW_MS = 7 * 24 * 60 * 60 * 1000;
export const ASK_EXCLUDE_THRESHOLD = 3;

/** 只保留窗口内的时间戳；空 host 项被移除。 */
export function pruneCancelStats(stats: CancelStats, now: number): CancelStats {
  const out: CancelStats = {};
  for (const [host, times] of Object.entries(stats)) {
    const recent = times.filter((t) => now - t < CANCEL_STATS_WINDOW_MS);
    if (recent.length > 0) out[host] = recent;
  }
  return out;
}

function captureFallback(capture: PendingCapture): CaptureAction {
  return capture.requiresReplay === false
    ? { kind: "fallback", capture }
    : { kind: "notifyCannotReplay", url: capture.url };
}

/**
 * 根据最新状态决定动作，并给出仍需继续轮询的条目。
 * - rejected：记入被拒统计；`fallbackOnCancel` 为真则回退；达到阈值且无站点配置时询问；
 * - failed：`fallbackOnReject` 为真则回退；
 * - uncertain / unknown：提示检查任务，不回退；
 * - accepted：移除；pending 或没有状态：保留；超过 30 min：丢弃。
 * - 手动发送只提示未确认的投递。
 */
export function nextCaptureActions(
  pending: PendingCapture[],
  statuses: Record<string, CaptureState | undefined>,
  settings: CaptureSettings,
  stats: CancelStats,
  now: number,
  profiledHosts: ReadonlySet<string> = new Set(),
): { actions: CaptureAction[]; keep: PendingCapture[] } {
  const actions: CaptureAction[] = [];
  const keep: PendingCapture[] = [];
  const counts = new Map<string, number>(
    Object.entries(pruneCancelStats(stats, now)).map(([host, times]) => [host, times.length]),
  );
  const asked = new Set<string>();

  for (const capture of pending) {
    if (now - capture.createdAt > PENDING_MAX_AGE_MS) continue;
    const state = statuses[captureStatusKey(capture.id, capture.remote)];
    if (state === undefined || state === "pending") {
      keep.push(capture);
      continue;
    }
    if (state === "uncertain" || state === "unknown") {
      actions.push({ kind: "notifyUncertain" });
      continue;
    }
    if (capture.notifyOnly) continue;
    if (state === "rejected") {
      actions.push({ kind: "recordReject", host: capture.host });
      const count = (counts.get(capture.host) ?? 0) + 1;
      counts.set(capture.host, count);
      if (settings.fallbackOnCancel) actions.push(captureFallback(capture));
      if (
        settings.askExcludeAfterCancels &&
        count >= ASK_EXCLUDE_THRESHOLD &&
        !profiledHosts.has(capture.host) &&
        !asked.has(capture.host)
      ) {
        asked.add(capture.host);
        actions.push({ kind: "askExclude", host: capture.host });
      }
    } else if (state === "failed") {
      if (settings.fallbackOnReject) actions.push(captureFallback(capture));
    }
    // accepted：不再跟踪。
  }
  return { actions, keep };
}

/**
 * 合并本轮继续跟踪的事务与轮询期间新登记的事务。
 */
export function reconcilePending(
  current: readonly PendingCapture[],
  snapshotKeys: ReadonlySet<string>,
  keep: readonly PendingCapture[],
): PendingCapture[] {
  return [...keep, ...current.filter((p) => !snapshotKeys.has(captureStatusKey(p.id, p.remote)))];
}
