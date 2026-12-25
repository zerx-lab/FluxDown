// 菜单：按钮弹出的操作菜单，以及长按弹出的上下文菜单。
import type { JSX } from "nsh";
import { platform, View } from "nsh";
import { ContextMenu as BaseContextMenu, Menu, MenuItem, MenuSeparator } from "nsh/base";
import { isWide } from "./env";
import { Icon } from "./Icon";
import { SystemActionMenu, SystemContextMenu } from "./ios/menus";
import { hairline } from "./marks";
import { uiStrings } from "./strings";
import { Text } from "./Text";
import type { ActionEntry, ActionItem } from "./types";

const POPOVER = "min-w-56 max-w-80 rounded-container bg-raised p-1.5 shadow-float transition duration-120 ease-out";
const POPOVER_HIDDEN = "opacity-0 scale-[0.96] motion-reduce:scale-100";
const SHEET = "rounded-t-container bg-raised px-1.5 pt-2 pb-[env(safe-area-inset-bottom)] shadow-float";

export interface ActionMenuProps {
  items: readonly ActionEntry[];
  /** 触发件：`IconButton`、`Button` 或 `RoundButton`，不要给它传 `onPress`。 */
  trigger: JSX.Element;
  /** 菜单首行：说明在操作什么。 */
  title?: string;
  /** 与触发件的哪一侧对齐，默认 `end`。 */
  align?: "start" | "center" | "end";
  /** 从触发件的哪一侧弹出，默认 `bottom`；放不下时自动换边。 */
  placement?: "top" | "bottom";
}

/** 贴着触发件弹出的菜单。iOS 是系统菜单。 */
export const ActionMenu = platform.os === "ios" ? SystemActionMenu : DrawnActionMenu;

function DrawnActionMenu(props: ActionMenuProps): JSX.Element {
  return (
    <Menu
      presentation="popover"
      placement={props.placement ?? "bottom"}
      align={props.align ?? "end"}
      offset={6}
      margin={8}
      trigger={props.trigger}
      popupClass={POPOVER}
      popupStartingClass={POPOVER_HIDDEN}
      popupEndingClass={POPOVER_HIDDEN}
    >
      <MenuBody title={props.title} items={props.items} />
    </Menu>
  );
}

export interface ContextMenuProps {
  items: readonly ActionEntry[];
  /** 首行：被操作的对象，如文件名。 */
  title?: string;
  disabled?: boolean;
  /** 手机上也在手指处弹出小菜单（底部栏的新建按钮）；默认手机从底部弹出。 */
  popover?: boolean;
  /** 行所在的底色，iOS 长按浮起时铺在内容后面；默认 `background`。 */
  surface?: "background" | "card";
  onOpenChange?: (open: boolean) => void;
  /** 被长按的内容。 */
  children: JSX.Element;
}

/** 长按菜单：手机从底部弹出，平板在手指处弹出；iOS 是系统菜单，内容随之浮起。每一项都要有可见的替代入口。 */
export const ContextMenu = platform.os === "ios" ? SystemContextMenu : DrawnContextMenu;

function DrawnContextMenu(props: ContextMenuProps): JSX.Element {
  const popover = () => isWide() || props.popover === true;
  return (
    <BaseContextMenu
      presentation={popover() ? "popover" : "sheet"}
      disabled={props.disabled}
      trigger={<View>{props.children}</View>}
      grabber={!popover()}
      grabberClass="mb-1 h-1 w-9 self-center rounded-full bg-border"
      grabberAccessibilityLabel={uiStrings().close}
      popupClass={popover() ? POPOVER : SHEET}
      popupStartingClass={popover() ? POPOVER_HIDDEN : ""}
      popupEndingClass={popover() ? POPOVER_HIDDEN : ""}
      backdropClass="bg-scrim"
      onOpenChange={({ open }) => props.onOpenChange?.(open)}
    >
      <MenuBody title={props.title} items={props.items} />
    </BaseContextMenu>
  );
}

function MenuBody(props: { title?: string; items: readonly ActionEntry[] }): JSX.Element {
  return (
    <>
      <If when={props.title}>
        {(title) => (
          <View class="px-3 pb-2 pt-1.5">
            <Text variant="meta" tone="muted" lines={2}>
              {title()}
            </Text>
          </View>
        )}
      </If>
      <Each of={props.items} key={(entry, index) => (entry === "divider" ? `divider-${index}` : entry.id)}>
        {(entry) => (
          <If when={entry() !== "divider"} else={<MenuSeparator class="mx-3 my-1 bg-border" style={{ height: hairline() }} />}>
            <MenuAction item={entry() as ActionItem} />
          </If>
        )}
      </Each>
    </>
  );
}

function MenuAction(props: { item: ActionItem }): JSX.Element {
  return (
    <MenuItem
      onSelect={() => props.item.onSelect()}
      disabled={props.item.disabled}
      destructive={props.item.destructive}
      checked={props.item.checked ?? null}
      accessibilityLabel={props.item.label}
      accessibilityDescription={props.item.detail}
      class={`min-h-12 flex-row items-center gap-3 rounded-control px-3 py-2 transition-colors duration-120 active:bg-muted focus:bg-muted ${props.item.destructive ? "text-destructive" : "text-foreground"}`}
    >
      <If when={props.item.icon}>{(name) => <Icon name={name()} size={20} class={props.item.disabled ? "opacity-40" : ""} />}</If>
      <View class="shrink grow gap-0.5">
        <Text tone="inherit" class={props.item.disabled ? "opacity-40" : ""}>
          {props.item.label}
        </Text>
        <If when={props.item.detail}>
          {(detail) => (
            <Text variant="meta" tone="muted">
              {detail()}
            </Text>
          )}
        </If>
      </View>
      <If when={props.item.checked}>
        <Icon name="check" size={20} tone="primary" />
      </If>
    </MenuItem>
  );
}
