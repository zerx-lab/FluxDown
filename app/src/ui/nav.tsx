// 主导航：手机的悬浮底部栏，平板与手机横屏的侧栏。两者数据相同，由外层按 `hasRail()` 选一个。
import type { JSX } from "nsh";
import { platform, safeArea, Scroll, View } from "nsh";
import { Tab, Tabs } from "nsh/base";
import { Haptics } from "nsh/mobile";
import { RoundButton } from "./Button";
import { bottomSafeArea, DOCK_HEIGHT, dockOffset, hasGlass, isShort, keyboardHeight } from "./env";
import { Icon } from "./Icon";
import { TabDock } from "./ios/TabDock";
import { hairline } from "./marks";
import { ContextMenu } from "./menus";
import { badgeText, type DockProps, type NavItem, navItemName, type SideRailProps } from "./navItem";
import { ProgressLine } from "./progress";
import { Text } from "./Text";

/** 底部栏：绝对定位贴在父容器底部，父容器用 `flex-1`。iOS 是系统标签栏。 */
export const Dock = platform.os === "ios" ? TabDock : DrawnDock;

/** 玻璃由系统绘制边缘与阴影，补一层底色保证文字清楚。它总是往白色混，深色时底色要厚得多，不然整条发灰。 */
const SURFACE = hasGlass ? "glass bg-raised/60 dark:bg-raised/90" : "bg-raised shadow-float";

/** 手机竖屏是系统标签栏，角标是红色；横过来换成侧栏时不变色。 */
const BADGE = platform.os === "ios" ? "bg-destructive text-destructive-foreground" : "bg-primary text-primary-foreground";

function DrawnDock(props: DockProps): JSX.Element {
  const hidden = () => props.visible === false || props.pushed === true || keyboardHeight() > 0;
  return (
    <View
      class={`absolute bottom-0 left-0 right-0 items-center transition duration-200 ease-out ${hidden() ? "translate-y-full opacity-0 motion-reduce:translate-y-0" : ""}`}
      style={{
        paddingBottom: dockOffset(),
        paddingLeft: Math.max(16, safeArea().left),
        paddingRight: Math.max(16, safeArea().right),
        pointerEvents: hidden() ? "none" : "box-none",
      }}
      accessibilityElementsHidden={hidden()}
      testID="dock"
    >
      <View class="w-full max-w-120 flex-row items-center gap-3" style={{ pointerEvents: "box-none" }}>
        <View class={`min-w-0 flex-1 rounded-full ${SURFACE}`} style={{ height: DOCK_HEIGHT }}>
          <Tabs
            orientation="horizontal"
            accessibilityLabel={props.accessibilityLabel}
            class="flex-1 flex-row p-1"
            indicatorClass="inset-y-1 rounded-full bg-primary-soft"
          >
            <Each of={props.items} key={(item) => item.key}>
              {/* 按文字长短分配宽度，德文等长标签不挤在四等分里。 */}
              {(item) => <NavTab nav={props} item={item()} class="min-w-12 flex-auto rounded-full px-1" />}
            </Each>
          </Tabs>
          {/* 两端是半圆，细线只画在平直的一段上沿。 */}
          <If when={props.progress}>
            {(progress) => (
              <View class="absolute top-0" style={{ left: DOCK_HEIGHT / 2, right: DOCK_HEIGHT / 2, pointerEvents: "none" }}>
                <ProgressLine value={progress().value} accessibilityLabel={progress().label} height={2} />
              </View>
            )}
          </If>
        </View>
        <NewButton nav={props} size={DOCK_HEIGHT} />
      </View>
    </View>
  );
}

/**
 * 侧栏：在文档流里，放在 `flex-row` 容器的第一个；自带左、上、下安全区。贴边的整列，和 iPadOS 系统应用一致。
 * 矮窗口里收紧，360 高也放得下全部入口。
 */
export function SideRail(props: SideRailProps): JSX.Element {
  const margin = () => (isShort() ? 8 : 12);
  return (
    <View class="shrink-0 bg-background" style={{ paddingLeft: safeArea().left }} testID="side-rail">
      <Scroll class="flex-1" bounces={false} scrollbar={false}>
        <View
          class={`w-22 items-center ${isShort() ? "gap-2" : "gap-4"}`}
          style={{ paddingTop: safeArea().top + margin(), paddingBottom: bottomSafeArea() + margin() }}
        >
          <NewButton nav={props} size={56} />
          <If when={props.progress}>
            {(progress) => (
              <View class="w-14">
                <ProgressLine value={progress().value} accessibilityLabel={progress().label} />
              </View>
            )}
          </If>
          <Tabs
            orientation="vertical"
            accessibilityLabel={props.accessibilityLabel}
            class="gap-1 self-stretch px-2"
            indicatorClass="inset-x-2 rounded-control bg-primary-soft"
          >
            <Each of={props.items} key={(item) => item.key}>
              {(item) => (
                <NavTab
                  nav={props}
                  item={item()}
                  class={`self-stretch rounded-control px-1 ${isShort() ? "min-h-13 py-1" : "min-h-16 py-2"}`}
                />
              )}
            </Each>
          </Tabs>
        </View>
      </Scroll>
      <View class="absolute bottom-0 right-0 top-0 bg-border" style={{ width: hairline() }} />
    </View>
  );
}

function NavTab(props: { nav: SideRailProps; item: NavItem; class: string }): JSX.Element {
  return (
    <Tab
      selected={props.item.key === props.nav.selected}
      onPress={() => {
        if (props.item.key !== props.nav.selected) Haptics.selection();
        props.nav.onSelect(props.item.key);
      }}
      accessibilityLabel={navItemName(props.item)}
      class={`items-center justify-center gap-0.5 text-muted-foreground transition-colors duration-120 ease-out active:bg-foreground/5 selected:text-primary ${props.class}`}
    >
      <View>
        <Icon name={props.item.icon} size={24} />
        <If when={badgeText(props.item) !== null}>
          <If
            when={badgeText(props.item)}
            else={<View class={`absolute -right-0.5 -top-0.5 size-2.5 rounded-full border-2 border-raised ${BADGE}`} />}
          >
            {(text) => (
              <View class={`absolute -top-1.5 left-3.5 min-w-4 items-center rounded-full px-1 ${BADGE}`}>
                <Text variant="caption" tone="inherit" numeric lines={1} maxScale={1}>
                  {text()}
                </Text>
              </View>
            )}
          </If>
        </If>
      </View>
      <Text variant="caption" tone="inherit" lines={1} fit={0.8} maxScale={1.2} align="center" class="self-stretch">
        {props.item.label}
      </Text>
    </Tab>
  );
}

function NewButton(props: { nav: SideRailProps; size: 56 | 64 }): JSX.Element {
  return (
    <ContextMenu popover items={props.nav.newMenu ?? []} disabled={!props.nav.newMenu || props.nav.newMenu.length === 0}>
      <View class="rounded-full shadow-float">
        <RoundButton tone="primary" icon="plus" size={props.size} label={props.nav.newLabel} onPress={() => props.nav.onNew()} />
      </View>
    </ContextMenu>
  );
}
