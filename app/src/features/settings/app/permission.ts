// 权限：系统还会询问时直接询问；被拒两次（iOS 是一次）后系统不再询问，改为去系统设置里打开。
import type { Accessor } from "nsh";
import { signal, untracked } from "nsh";
import { native, type PermissionName, type PermissionState, type SystemSettingsPage } from "../../../bridge";
import { prefs } from "../../../store";
import { reportFailure } from "../../downloads/actions/outcome";
import { onAndroid, openSystemSettings, useDeviceState } from "./device";

/** 没有人能这么快答完询问：更早回来的「被拒」说明系统没有弹出询问。 */
const UNASKED_MS = 400;

export interface Permission {
  /** 还没读到时为 null。 */
  state: Accessor<PermissionState | null>;
  /** 系统不再询问，只能在系统设置里打开。 */
  blocked: Accessor<boolean>;
  busy: Accessor<boolean>;
  /** 询问一次；系统不再询问时打开系统设置。 */
  allow: () => Promise<void>;
}

export function usePermission(name: PermissionName, page: SystemSettingsPage): Permission {
  const refusedKey = `ui.permission_refused.${name}`;
  const refusedTwice = () => prefs.get(refusedKey, false);
  const busy = signal(false);
  const current = useDeviceState(async () => {
    const { state } = await native.permission.status({ name });
    // 在系统设置里打开过就重新计；以后再被关掉时先试着询问。
    if (state === "granted" && untracked(refusedTwice)) void prefs.set(refusedKey, null);
    return state;
  });
  const blocked = () => current.value() === "denied" && (!onAndroid || refusedTwice());

  const ask = async () => {
    const refusedBefore = untracked(current.value) === "denied";
    const asked = Date.now();
    const { state } = await native.permission.request({ name });
    current.adopt(state);
    if (state !== "denied" || !refusedBefore) return;
    void prefs.set(refusedKey, true);
    // 点了「允许」却什么都没弹出：直接带用户去能打开它的地方。
    if (Date.now() - asked < UNASKED_MS) await openSystemSettings(page);
  };
  const allow = async () => {
    if (untracked(busy)) return;
    busy.set(true);
    try {
      await (untracked(blocked) ? openSystemSettings(page) : ask());
    } catch (error) {
      reportFailure(error);
    } finally {
      busy.set(false);
    }
  };
  return { state: current.value, blocked, busy, allow };
}
