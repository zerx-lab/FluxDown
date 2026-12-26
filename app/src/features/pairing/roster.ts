// 靠配对名册找回换了地址的设备：引擎探测已配对设备，离线的在局域网里找，验证过新地址才写回名册。
import { computed, effect, untracked } from "nsh";
import { bridge } from "../../bridge";
import type { LinkDeviceInfo } from "../../shared/protocol";
import { appVisible } from "../../shell";
import { logFailure } from "../../store/log";
import { parseEndpoint } from "./endpoint";
import { openLocal } from "./local";
import { isWrongAddress, saveAttempt } from "./save";

const REFRESH_MS = 3_000;

/** 设备在线，名册里的地址又不是上次失败的那个时返回它，否则为 null。 */
export function rosterAddress({ fingerprint, online, address = "" }: LinkDeviceInfo): string | null {
  const endpoint = parseEndpoint(address)?.endpoint;
  const usable = online && endpoint !== undefined && endpoint !== saveAttempt(fingerprint)?.endpoint;
  return usable && !isWrongAddress(fingerprint, address) ? address : null;
}

/** 组件体内调用。`active` 为真且应用可见时立即探测一次，之后定时再探测；上一次没答复就不发下一次。 */
export function useRosterRefresh(active: () => boolean): void {
  // 每次探测都会推送名册：只在真假变化时重新开始，否则会不停地探测。
  const running = computed(() => appVisible() && active());
  effect(() => {
    if (!running()) return;
    let left = false;
    let busy = false;
    const refresh = async () => {
      if (busy) return;
      busy = true;
      try {
        const local = await openLocal();
        try {
          if (!left) await local.link.refresh();
        } finally {
          local.close();
        }
      } catch (error) {
        logFailure(bridge, "agent.link.refresh", error);
      } finally {
        busy = false;
      }
    };
    untracked(() => void refresh());
    const timer = setInterval(() => void refresh(), REFRESH_MS);
    return () => {
      left = true;
      clearInterval(timer);
    };
  });
}
