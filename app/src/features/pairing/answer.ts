// 向对方问配对的结论。没收到答复不等于没有配成：对方可能已经允许，用同一令牌再问会得到同一结论。
import { effect, network, signal, untracked } from "nsh";
import { bridge, BridgeError } from "../../bridge";
import type { LinkDeviceInfo, LinkPairFinishResponse } from "../../shared/protocol";
import { RpcError } from "../../shared/reducer";
import { appVisible } from "../../shell";
import { logFailure } from "../../store/log";
import { localDevice, openLocal } from "./local";
import { ownsRecord, type PairingRecord } from "./records";

/** 本机等对方答复最久 70 秒；过了这个时间，那一次请求一定已经结束。 */
export const RESULT_MS = 75_000;
const ROSTER_POLL_MS = 1_000;
/** 有人看着时隔这么久再问一次。 */
const ASK_MS = 5_000;
/** 对方的结论只留 10 分钟。 */
const ASK_FOR_MS = 600_000;

/** 配对面板正在显示；不在时结果用短提示告知。 */
export const panelOpen = signal(false);
/** 「设备」里的未完成配对正在显示。 */
export const rowsOpen = signal(false);
/** 用户点了「再问一次」，还没有结果。 */
export const asking = signal(false);

/** `unknown`：问不到结论了，对方可能已显示配对成功。 */
export type Answer = { device: LinkDeviceInfo | undefined } | "rejected" | "unknown";

/** 等着再问的那一次；同时只有一次配对。 */
const turn = signal<{ until: number; ask: () => void } | null>(null);
/** 回到前台与网络恢复的次数：请求途中发生过，失败后就立即再问。 */
let wakes = 0;

/** 不再等，立即继续：再问一次，已取消的就此结束。 */
export const endWait = (): void => untracked(turn)?.ask();

export function askNow(): void {
  asking.set(true);
  endWait();
}

function wake(): void {
  wakes += 1;
  endWait();
}

/** 启动时调用一次。 */
export function watchAnswers(): void {
  effect(() => {
    if (appVisible()) untracked(wake);
  });
  effect(() => {
    if (network().online) untracked(wake);
  });
  effect(() => {
    const next = turn();
    if (next === null) return;
    const watched = appVisible() && (panelOpen() || rowsOpen());
    const left = Math.max(0, next.until - Date.now());
    const timer = setTimeout(next.ask, watched ? Math.min(ASK_MS, left) : left);
    return () => clearTimeout(timer);
  });
}

const nextTurn = (until: number): Promise<void> =>
  new Promise((resolve) => {
    turn.set({
      until,
      ask: () => {
        turn.set(null);
        resolve();
      },
    });
  });

const sleep = (ms: number) => new Promise<void>((resolve) => setTimeout(resolve, ms));

/** 与引擎的连接断了，不知道对方答复了什么；协议给出的失败都带原因。 */
const engineLost = (error: unknown): boolean =>
  error instanceof BridgeError ||
  (error instanceof RpcError && error.reason === undefined && (error.appCode === "unavailable" || error.appCode === "timeout"));

/** 名册里的时间可能是秒，也可能是毫秒。 */
const pairedSince = (device: LinkDeviceInfo, startedAt: number): boolean =>
  (device.pairedAt < 1e12 ? (device.pairedAt + 1) * 1000 : device.pairedAt) >= startedAt;

/** 看名册有没有出现这次配对的结果，至少看一次；到 `deadline` 还没有，或已被后一次配对取代，则为 null。 */
export async function resultFromRoster(record: PairingRecord, deadline: number): Promise<LinkDeviceInfo | null> {
  for (;;) {
    try {
      const local = await openLocal();
      try {
        for (;;) {
          if (!ownsRecord(record)) return null;
          const device = untracked(() => localDevice(record.fingerprint));
          if (device !== undefined && pairedSince(device, record.startedAt)) return device;
          if (Date.now() >= deadline) return null;
          await sleep(ROSTER_POLL_MS);
        }
      } finally {
        local.close();
      }
    } catch (error) {
      logFailure(bridge, "pairing.roster", error);
      if (Date.now() >= deadline || !ownsRecord(record)) return null;
      await sleep(ROSTER_POLL_MS);
    }
  }
}

/** 会话可能在等待期间断开，每次都重新取。 */
export async function finishPairing(token: string, accept: boolean): Promise<LinkPairFinishResponse> {
  const local = await openLocal();
  try {
    return await local.link.pairFinish({ token, accept });
  } finally {
    local.close();
  }
}

/**
 * 问到结论为止；对方明确给出的失败以 `RpcError` 拒绝。一次只有一个请求在途，重叠的会被引擎当作过期。
 * `onUnanswered`：第一次没收到答复时调用。`run.cancelled` 之后不再问，返回值没有意义。
 */
export async function askPeer(
  run: { readonly cancelled: boolean },
  record: PairingRecord,
  token: string,
  onUnanswered: () => void,
): Promise<Answer> {
  let until: number | null = null;
  for (;;) {
    const seen = wakes;
    const askedAt = Date.now();
    try {
      const { paired, device } = await finishPairing(token, true);
      return paired ? { device: device ?? untracked(() => localDevice(record.fingerprint)) } : "rejected";
    } catch (error) {
      const reason = error instanceof RpcError ? error.reason : undefined;
      if (engineLost(error)) {
        // 那次请求可能还在引擎里等着：先看名册，确定它已经结束再问。
        const device = await resultFromRoster(record, askedAt + RESULT_MS);
        if (device !== null) return { device };
      } else if (until !== null && reason === "pairingSessionExpired") {
        // 旧版的对方不记结论。
        return lastLook(record);
      } else if (reason !== "pairingPeerUnreachable") {
        throw error;
      }
    } finally {
      asking.set(false);
    }
    if (run.cancelled) return "unknown";
    if (until === null) {
      until = Date.now() + ASK_FOR_MS;
      onUnanswered();
    }
    if (wakes === seen) await nextTurn(until);
    if (run.cancelled) return "unknown";
    if (Date.now() >= until) return lastLook(record);
  }
}

async function lastLook(record: PairingRecord): Promise<Answer> {
  const device = await resultFromRoster(record, 0);
  return device === null ? "unknown" : { device };
}
