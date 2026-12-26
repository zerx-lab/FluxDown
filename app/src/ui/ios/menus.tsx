// iOS 的系统菜单：点按弹出的、长按弹出的，以及把 `ActionEntry` 转成系统收的数据。
// 标题栏按钮与 `MenuButton`、`ContextMenu` 收的形状不同，各有一个转换。
import type { JSX } from "nsh";
import { signal, View } from "nsh";
import { ContextMenu, MenuButton, type MenuButtonItem } from "nsh/base";
import type { MenuItem } from "nsh/desktop";
import type { ActionMenuProps, ContextMenuProps } from "../menus";
import { SYMBOLS } from "../symbols";
import type { ActionEntry, ActionItem } from "../types";
import { MenuTrigger, type TriggerState } from "./menusTrigger";

/** `ActionMenu` 的 iOS 版。位置由系统决定，不看 `align` 与 `placement`；开着时数据变了不影响已经显示的菜单。 */
export function SystemActionMenu(props: ActionMenuProps): JSX.Element {
  const described = signal<() => TriggerState>(() => ({ label: "", disabled: false }));
  const trigger = () => described()();
  return (
    <MenuButton
      items={buttonMenu(props.items)}
      title={props.title}
      disabled={trigger().disabled}
      accessibilityLabel={trigger().label}
      accessibilityHint={trigger().hint}
      onSelect={({ id }) => runEntry(props.items, id)}
    >
      <MenuTrigger.Provider value={(state) => described.set(state)}>{props.trigger}</MenuTrigger.Provider>
    </MenuButton>
  );
}

/** `ContextMenu` 的 iOS 版：长按时内容浮起。浮起的行已经写着名称，菜单不再重复 `title`。 */
export function SystemContextMenu(props: ContextMenuProps): JSX.Element {
  // 没有条目时系统菜单不出现，会退回自绘的空菜单。
  const disabled = () => props.disabled === true || props.items.length === 0;
  /**
   * 浮起的就是这一层：按它的圆角裁切，底色不透。停用时不会浮起，不铺底，透出外层的选中底色。
   * `popover` 的内容是按钮，用它自己的形状。
   */
  const lifted = () => {
    if (props.popover) return "";
    return `rounded-container ${disabled() ? "" : props.surface === "card" ? "bg-card" : "bg-background"}`;
  };
  return (
    <ContextMenu
      items={buttonMenu(props.items)}
      disabled={disabled()}
      onSelect={({ id }) => runEntry(props.items, id)}
      onOpenChange={({ open }) => props.onOpenChange?.(open)}
      trigger={<View class={lifted()}>{props.children}</View>}
    />
  );
}

/**
 * 标题栏按钮的菜单（`HeaderItem.menu`）。它的条目没有第二行，`detail` 写成小标题，
 * 相邻几项的说明相同时只写一次：「主机已断开」下面是几个暂时不能用的动作。
 */
export function headerMenu(entries: readonly ActionEntry[]): MenuItem[] {
  return sections(entries).flatMap((items, index) => [...(index === 0 ? [] : [{ type: "separator" } as const]), ...headerSection(items)]);
}

/** `MenuButton` 与 `ContextMenu` 的 `items`；选中后用 `runEntry` 找回动作。 */
export function buttonMenu(entries: readonly ActionEntry[]): MenuButtonItem[] {
  const parts = sections(entries).map((items) => items.map(buttonItem));
  return parts.length === 1 ? parts[0]! : parts.map((items) => ({ id: "", label: "", inline: true, items }));
}

export function runEntry(entries: readonly ActionEntry[], id: string): void {
  entries.find((entry): entry is ActionItem => entry !== "divider" && entry.id === id)?.onSelect();
}

/** 按 `"divider"` 分段，去掉空的。 */
function sections(entries: readonly ActionEntry[]): ActionItem[][] {
  const parts: ActionItem[][] = [[]];
  for (const entry of entries) {
    if (entry === "divider") parts.push([]);
    else parts.at(-1)!.push(entry);
  }
  return parts.filter((items) => items.length > 0);
}

function headerSection(items: readonly ActionItem[]): MenuItem[] {
  const shown: MenuItem[] = [];
  let note: { label: string; submenu: MenuItem[] } | undefined;
  for (const item of items) {
    if (item.detail === undefined) {
      note = undefined;
      shown.push(headerItem(item));
      continue;
    }
    if (note?.label !== item.detail) {
      note = { label: item.detail, submenu: [] };
      shown.push({ ...note, inline: true });
    }
    note.submenu.push(headerItem(item));
  }
  return shown;
}

const headerItem = (item: ActionItem): MenuItem => ({
  label: item.label,
  symbol: symbolOf(item),
  checked: item.checked,
  disabled: item.disabled,
  destructive: item.destructive,
  onSelect: () => item.onSelect(),
});

const buttonItem = (item: ActionItem): MenuButtonItem => ({
  id: item.id,
  label: item.label,
  subtitle: item.detail,
  icon: symbolOf(item),
  checked: item.checked,
  disabled: item.disabled,
  destructive: item.destructive,
});

const symbolOf = (item: ActionItem): string | undefined => item.icon && SYMBOLS[item.icon];
