// 系统一侧的状态：页面每次显示时重读，从系统设置回来看到的就是新状态。
import type { Accessor } from "nsh";
import { effect, signal, untracked } from "nsh";
import { launch, native, type SystemSettingsPage } from "../../../bridge";
import { reasonOf, usePageActive } from "../../../shell";
import { reportFailure } from "../../downloads/actions/outcome";

export const onAndroid = launch.platform === "android";

export interface DeviceState<T> {
  /** 还没读到时为 null。 */
  value: Accessor<T | null>;
  failure: Accessor<string | null>;
  busy: Accessor<boolean>;
  /** 动作返回了新状态时直接采用。 */
  adopt: (value: T) => void;
  reload: () => Promise<void>;
}

export function useDeviceState<T>(read: () => Promise<T>): DeviceState<T> {
  const active = usePageActive();
  const value = signal<T | null>(null);
  const failure = signal<string | null>(null);
  const busy = signal(false);
  /** 只采用最近一次读取的结果。 */
  let turn = 0;
  const adopt = (next: T) => {
    turn += 1;
    value.set(next);
    failure.set(null);
    busy.set(false);
  };
  const reload = async () => {
    turn += 1;
    const mine = turn;
    busy.set(true);
    try {
      const next = await read();
      if (mine === turn) adopt(next);
    } catch (error) {
      if (mine !== turn) return;
      failure.set(reasonOf(error));
      busy.set(false);
    }
  };
  effect(() => {
    if (active()) untracked(() => void reload());
  });
  return { value, failure, busy, adopt, reload };
}

export async function openSystemSettings(page: SystemSettingsPage): Promise<void> {
  try {
    await native.system.openSettings({ page });
  } catch (error) {
    reportFailure(error);
  }
}
