// 侧栏与 Android 底部栏共用的两件：一项的图标加文字，以及新建按钮。
import type { JSX } from "nsh";
import { platform, View } from "nsh";
import { RoundButton } from "./Button";
import { Icon } from "./Icon";
import { ContextMenu } from "./menus";
import { badgeText, type NavItem, type SideRailProps } from "./navItem";
import { Text } from "./Text";

/** 手机竖屏是系统标签栏，角标是红色；横过来换成侧栏时不变色。 */
const BADGE = platform.os === "ios" ? "bg-destructive text-destructive-foreground" : "bg-primary text-primary-foreground";

/** 图标、角标与文字，颜色取自外层。 */
export function NavFace(props: { item: NavItem }): JSX.Element {
  return (
    <>
      <View>
        <Icon name={props.item.icon} size={24} />
        <NavBadge item={props.item} variant="caption" />
      </View>
      <Text variant="caption" tone="inherit" lines={1} fit={0.8} maxScale={1.2} align="center" class="self-stretch">
        {props.item.label}
      </Text>
    </>
  );
}

/** 图标右上角的圆点或数字，放在图标的容器里。它探出容器，外层不能有半透明：系统会把半透明的一层裁到自身边界。 */
export function NavBadge(props: { item: NavItem; variant: "caption" | "tab" }): JSX.Element {
  return (
    <If when={badgeText(props.item) !== null}>
      <If
        when={badgeText(props.item)}
        else={<View class={`absolute -right-0.5 -top-0.5 size-2.5 rounded-full border-2 border-raised ${BADGE}`} />}
      >
        {(text) => (
          <View class={`absolute -top-1.5 left-3.5 min-w-4 items-center rounded-full px-1 ${BADGE}`}>
            <Text variant={props.variant} tone="inherit" numeric lines={1} maxScale={1} class={props.variant === "tab" ? "py-0.5" : ""}>
              {text()}
            </Text>
          </View>
        )}
      </If>
    </If>
  );
}

export function NewButton(props: { nav: SideRailProps }): JSX.Element {
  return (
    <ContextMenu popover items={props.nav.newMenu ?? []} disabled={!props.nav.newMenu || props.nav.newMenu.length === 0}>
      <View class="rounded-full shadow-glass">
        <RoundButton tone="primary" icon="plus" size={56} label={props.nav.newLabel} onPress={() => props.nav.onNew()} />
        {/* 与底部栏的玻璃同一圈亮边。 */}
        <View class="absolute inset-0 rounded-full border border-primary-foreground/25" style={{ pointerEvents: "none" }} />
      </View>
    </ContextMenu>
  );
}
