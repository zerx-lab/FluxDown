// 切换当前主机。失败原因写在按下的地方；那里已经看不见时改用提示条。
import { signal, untracked } from "nsh";
import { showSwitchFailure, switchHost } from "../../shell";

export interface HostSwitch {
  /** 上一次没换成功的原因；再试一次时清除。 */
  failure(hostId: string): string | null;
  /** 返回是否已经换过去。 */
  run(hostId: string): Promise<boolean>;
}

/** `visible`：写原因的地方还看得见。 */
export function useHostSwitch(visible: () => boolean): HostSwitch {
  const failed = signal<ReadonlyMap<string, string>>(new Map());

  const note = (hostId: string, reason: string | null) => {
    const next = new Map(untracked(failed));
    if (reason === null) next.delete(hostId);
    else next.set(hostId, reason);
    failed.set(next);
  };

  return {
    failure: (hostId) => failed().get(hostId) ?? null,
    run: (hostId) => {
      note(hostId, null);
      return switchHost(hostId, (id, reason) => {
        note(id, reason);
        if (!untracked(visible)) showSwitchFailure(id, reason);
      });
    },
  };
}
