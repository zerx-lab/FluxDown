// 主导航：手机的悬浮底部栏，平板与手机横屏的侧栏。两者数据相同，由外层按 `hasRail()` 选一个。
import type { JSX } from "nsh";
import { platform, safeArea, Scroll, View } from "nsh";
import { Tab, Tabs } from "nsh/base";
import { Haptics } from "nsh/mobile";
import { bottomSafeArea, isShort } from "./env";
import { GlassDock } from "./GlassDock";
import { TabDock } from "./ios/TabDock";
import { hairline } from "./marks";
import { type NavItem, navItemName, type SideRailProps } from "./navItem";
import { NavFace, NewButton } from "./navParts";
import { ProgressLine } from "./progress";

/** 底部栏：绝对定位贴在父容器底部，父容器用 `flex-1`。iOS 是系统标签栏。 */
export const Dock = platform.os === "ios" ? TabDock : GlassDock;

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
          <NewButton nav={props} />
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
      <NavFace item={props.item} />
    </Tab>
  );
}
