// TabBar / Tab（gpui-component，带外观）与 Tabs / Tab（gpui-base）。
import { context, Scroll, View, type ViewStyle } from "nsh";
import { Menu, MenuItem, Tab as BaseTab, Tabs as BaseTabs } from "nsh/base";
import { theme as uiTheme } from "../../../ui";
import type { Node } from "../../element";
import { Box, Kids } from "../../render/draw";
import { call, emit } from "../../render/events";
import { PressLayer } from "../../render/press";
import { colors, kitColors } from "../../theme";
import type { ComponentSize } from "../button";
import { component, type DrawProps, elementId, provide } from "../registry";
import { clickEvent, type Entry, Face, flag, focusRing, Glyph, index, indexed, Label, on, oneOf, popup, popupInk, refuse, sizeMethod, string, typed } from "./common";

const VARIANTS = ["tab", "outline", "pill", "segmented", "underline"] as const;
type Variant = (typeof VARIANTS)[number];

// `gap` 只用于下划线样式：它的标签没有左右内边距。
const HEIGHT: Record<ComponentSize, { tab: number; underline: number; font: number; padding: number; gap: number }> = {
  xsmall: { tab: 20, underline: 26, font: 12, padding: 8, gap: 10 },
  small: { tab: 24, underline: 30, font: 12, padding: 10, gap: 12 },
  medium: { tab: 32, underline: 36, font: 14, padding: 12, gap: 16 },
  large: { tab: 36, underline: 44, font: 16, padding: 16, gap: 20 },
};

const CLEAR = "#00000000";

function tabLook(variant: Variant, selected: boolean): { box: ViewStyle; color: string } {
  const c = colors();
  // `tab_foreground` 与 `tab_active_foreground` 缺省都是前景色。
  const color = c.foreground;
  const radius = uiTheme().radius.md;
  switch (variant) {
    case "outline":
      return { box: { borderWidth: 1, borderColor: selected ? c.primary : c.border, borderRadius: radius }, color: selected ? c.primary : color };
    case "pill":
      return { box: { borderRadius: 9999, backgroundColor: selected ? c.primary : CLEAR }, color: selected ? c.primary_foreground : color };
    case "segmented":
      return { box: { borderRadius: uiTheme().radius.sm, backgroundColor: selected ? c.background : CLEAR, ...(selected ? { boxShadow: "0 1px 2px #00000033" } : null) }, color };
    case "underline":
      return { box: { borderBottomWidth: 2, borderColor: selected ? c.primary : CLEAR }, color };
    default:
      return {
        box: {
          borderWidth: 1,
          borderBottomWidth: 0,
          borderColor: selected ? c.border : CLEAR,
          borderTopLeftRadius: radius,
          borderTopRightRadius: radius,
          backgroundColor: selected ? c.background : CLEAR,
        },
        color,
      };
  }
}

function barLook(variant: Variant, gap: number): ViewStyle {
  const c = colors();
  if (variant === "segmented") return { paddingLeft: 4, paddingRight: 4, paddingTop: 2, paddingBottom: 2, borderRadius: uiTheme().radius.md, backgroundColor: kitColors().segmented, columnGap: 2 };
  if (variant === "pill") return { columnGap: 4 };
  if (variant === "outline") return { columnGap: 12 };
  return { borderBottomWidth: 1, borderColor: c.border, columnGap: variant === "underline" ? gap : 0 };
}

function TabBarView(props: DrawProps) {
  const node = () => props.node();
  const variant = () => (node().props.variant as Variant | undefined) ?? "tab";
  const size = () => HEIGHT[(node().props.size as ComponentSize | undefined) ?? "medium"];
  const selected = (tab: Node, i: number) => {
    const controlled = node().props.selected_index as number | undefined;
    return controlled === undefined ? tab.props.selected === true : controlled === i;
  };
  const choose = (i: number) => {
    const handler = node().on.on_change;
    if (handler) call(node(), "TabBar.on_change", handler, i);
  };
  const labelOf = (tab: Node) => (tab.props.label as string | undefined) ?? (tab.props.aria_label as string | undefined);
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      style={{ flexDirection: "row", alignItems: "center", alignSelf: "stretch", minWidth: 0, columnGap: 4, ...props.frame.style }}
    >
      <Scroll horizontal style={{ flexGrow: 1, flexShrink: 1, minWidth: 0 }} contentStyle={{ flexDirection: "row" }}>
        <BaseTabs orientation="horizontal" style={{ flexDirection: "row", alignItems: "center", flexGrow: 1, ...barLook(variant(), size().gap) }}>
          <Each of={indexed(node().kids)} key={(e: Entry) => e.i}>
            {(entry) => {
              const tab = () => entry().node;
              const on = () => selected(tab(), entry().i);
              const off = () => tab().props.disabled === true;
              return (
                <BaseTab
                  testID={tab().key ?? undefined}
                  selected={on()}
                  disabled={off()}
                  accessibilityLabel={(tab().props.aria_label as string | undefined) ?? undefined}
                  onPress={() => choose(entry().i)}
                  style={{
                    flexDirection: "row",
                    alignItems: "center",
                    justifyContent: "center",
                    flexShrink: 0,
                    columnGap: 6,
                    height: variant() === "underline" ? size().underline : variant() === "segmented" ? size().tab - 4 : size().tab,
                    paddingLeft: variant() === "underline" ? 0 : size().padding,
                    paddingRight: variant() === "underline" ? 0 : size().padding,
                    opacity: off() ? 0.5 : 1,
                    ...tabLook(variant(), on()).box,
                  }}
                  hoverStyle={off() || on() ? undefined : { backgroundColor: colors().muted }}
                  focusVisibleStyle={focusRing()}
                >
                  <If when={tab().props.label !== undefined}>
                    <Label
                      ink={props.ink}
                      text={tab().props.label as string}
                      style={{ color: tabLook(variant(), on()).color, fontSize: size().font, lineHeight: size().font + 4, lineHeightRatio: undefined, fontWeight: 400, numberOfLines: 1, maxWidth: 240 }}
                    />
                  </If>
                  <Kids of={() => tab().kids} ink={() => ({ ...props.ink(), color: tabLook(variant(), on()).color, fontSize: size().font })} />
                  {/* 原生标签按下即 `stop_propagation`。 */}
                  <PressLayer node={tab} swallow />
                </BaseTab>
              );
            }}
          </Each>
        </BaseTabs>
      </Scroll>
      <If when={node().props.menu === true}>
        <Menu
          placement="bottom"
          align="end"
          margin={8}
          popupStyle={{ ...popup(), padding: 4, minWidth: 160 }}
          trigger={<Face ink={props.ink} variant="ghost" size="small" iconAfter="chevron-down" accessibilityLabel="More tabs" testID="gpui-tab-menu" />}
        >
          <Each of={indexed(node().kids)} key={(e: Entry) => e.i}>
            {(entry) => (
              <MenuItem
                checked={selected(entry().node, entry().i)}
                disabled={entry().node.props.disabled === true}
                onSelect={() => choose(entry().i)}
                class="flex-row items-center gap-2 rounded-sm px-2 py-1 focus:bg-muted disabled:opacity-50"
              >
                <View style={{ width: 14 }}>
                  <If when={selected(entry().node, entry().i)}>
                    <Glyph name="check" color={colors().surface_foreground} size={14} />
                  </If>
                </View>
                <Label ink={popupInk} text={labelOf(entry().node)} style={{ numberOfLines: 1, maxWidth: 240 }} />
              </MenuItem>
            )}
          </Each>
        </Menu>
      </If>
    </View>
  );
}

const tab = component("component.Tab", {
  // 只能作为 TabBar 的子节点，由 TabBar 绘制。
  draw: () => <></>,
  methods: {
    ...refuse("Tab", "disabled", "selected"),
    label: string("Tab", "label"),
    aria_label: string("Tab", "aria_label"),
    disabled: flag("Tab", "disabled"),
    selected: flag("Tab", "selected"),
  },
});
const tabBar = component("component.TabBar", {
  draw: TabBarView,
  methods: {
    ...refuse("TabBar"),
    selected_index: index("TabBar", "selected_index"),
    variant: oneOf("TabBar", "variant", VARIANTS),
    menu: flag("TabBar", "menu"),
    size: sizeMethod,
    on_change: on("TabBar", "on_change"),
    child: typed("TabBar", "Tab"),
  },
});

const barConstructor = { new: (id: unknown) => tabBar(elementId(id)) };
provide("gpui-component", { Tab: { new: () => tab() }, TabBar: barConstructor, Tabs: barConstructor });

// ---- gpui-base：列表与标签都不画外观，选中态由脚本给。

const InTabs = context(false);

function BaseTabsView(props: DrawProps) {
  return (
    <InTabs.Provider value={true}>
      <BaseTabs
        testID={props.frame.testID}
        orientation="horizontal"
        accessibilityLabel={props.node().props.accessibility_label as string | undefined}
        style={{ flexShrink: 1, ...props.frame.style }}
      >
        <Kids of={() => props.node().kids} ink={props.ink} />
      </BaseTabs>
    </InTabs.Provider>
  );
}

function BaseTabView(props: DrawProps) {
  const node = () => props.node();
  // 原生标签按下即 `stop_propagation`：祖先收不到点击，只调自己的。
  const press = () => {
    emit(node(), "on_click", clickEvent());
  };
  const inside = InTabs();
  if (!inside) return <Box {...props} />;
  return (
    <BaseTab
      {...props.frame.events}
      testID={props.frame.testID}
      selected={node().props.selected === true}
      disabled={node().props.disabled === true}
      accessibilityLabel={node().props.accessibility_label as string | undefined}
      onPress={press}
      style={props.frame.style}
      hoverStyle={props.frame.hoverStyle}
      activeStyle={props.frame.activeStyle}
      focusStyle={props.frame.focusStyle}
    >
      <Kids of={() => node().kids} ink={props.ink} />
      <PressLayer node={node} swallow />
    </BaseTab>
  );
}

const baseTabs = component("base.Tabs", { draw: BaseTabsView });
const baseTab = component("base.Tab", { draw: BaseTabView });

provide("gpui-base", {
  Tabs: { new: (id: unknown) => baseTabs(elementId(id)) },
  Tab: { new: (id: unknown) => baseTab(elementId(id)) },
});
