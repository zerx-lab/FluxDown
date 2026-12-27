// 菜单触发件与系统菜单按钮的约定：系统按钮盖在触发件上面，点按与读屏都落在它身上，触发件把名称和状态交给它。
import { context } from "nsh";

export interface TriggerState {
  /** 读屏名称。 */
  label: string;
  hint?: string;
  /** 停用或正在处理。 */
  disabled: boolean;
}

/** 由系统菜单按钮提供；不在菜单里时为 `null`。 */
export const MenuTrigger = context<((state: () => TriggerState) => void) | null>(null);

/** 可以当触发件的按钮在组件体内调用；不在系统菜单里时什么也不做。 */
export function describeTrigger(state: () => TriggerState): void {
  MenuTrigger()?.(state);
}
