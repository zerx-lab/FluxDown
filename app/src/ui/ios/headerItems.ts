// iOS 系统标题栏上的按钮：把 `BarAction` 转成系统收的数据。页面与面板共用。
import type { HeaderItem } from "nsh";
import { computed, untracked } from "nsh";
import { SYMBOLS } from "../symbols";
import type { ActionEntry, BarAction } from "../types";
import { headerMenu, runEntry } from "./menus";

type Actions = () => readonly BarAction[] | undefined;

/**
 * 组件体内调用，结果放进 `ios={{ headerLeftItems, headerRightItems }}`。`actions` 按从左到右给出。
 * 换掉数组会重设系统按钮，开着的菜单也跟着重设，所以内容没变就沿用原来的数组；
 * 点按时按 `id` 取当前的动作，不会调到过期的函数。
 */
export function useHeaderItems(actions: Actions, side: "left" | "right"): () => HeaderItem[] {
  const current = (id: string) => untracked(actions)?.find((action) => action.id === id);
  return computed<HeaderItem[]>(
    () => {
      const items = (actions() ?? []).map((action) => headerItem(action, current));
      // 系统把右侧的第一项放在最右。
      return side === "right" ? items.reverse() : items;
    },
    // 函数不参与比较。
    { equals: (previous, next) => JSON.stringify(previous) === JSON.stringify(next) },
  );
}

function headerItem(action: BarAction, current: (id: string) => BarAction | undefined): HeaderItem {
  const { id, label, icon, menu } = action;
  const live = (entry: ActionEntry): ActionEntry =>
    entry === "divider" ? entry : { ...entry, onSelect: () => runEntry(current(id)?.menu ?? [], entry.id) };
  const shared = {
    key: id,
    disabled: action.disabled === true || action.busy === true,
    badge: action.dot ? "" : undefined,
    menu: menu && headerMenu(menu.map(live)),
    onPress: menu ? undefined : () => current(id)?.onPress?.(),
  };
  return icon === undefined ? { ...shared, label } : { ...shared, label, symbol: SYMBOLS[icon] };
}
