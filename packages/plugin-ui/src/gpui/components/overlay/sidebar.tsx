// List 与 Sidebar 家族（Sidebar / SidebarMenu / SidebarMenuItem / SidebarHeader / SidebarFooter / SidebarToggleButton）。
import { computed, List, signal, Scroll, Text, View, type ListRef, type ViewStyle } from "nsh";
import { Button as BaseButton } from "nsh/base";
import { theme as uiTheme, withAlpha } from "../../../ui";
import { callContext } from "../../context";
import { inLayout, inPass, type Node, rootNode, text as textNode } from "../../element";
import { Kids, Slot } from "../../render/draw";
import { call, ownerOf } from "../../render/events";
import { textStyle } from "../../render/text";
import { report } from "../../scope";
import type { Style } from "../../style";
import { colors, kitColors } from "../../theme";
import { component, type DrawProps, elementId, provide } from "../registry";
import { clickEvent, Face, flag, focusRing, Glyph, indexed, type Entry, noChildren, nonEmpty, on, oneOf, passive, refuse, text, typed, words } from "./common";

const rowInk = (): Style => ({ color: colors().foreground, fontSize: 14, lineHeight: 20 });

// ---- List：虚拟化的行，指针或方向键移动高亮。

function ListView(props: DrawProps) {
  const node = () => props.node();
  const active = signal(-1);
  let ref: ListRef | undefined;
  const snapshot = computed((): { rows: unknown[]; error?: string } => {
    try {
      const list = inLayout(node(), () => (node().props.rows as (cx: unknown) => unknown)(callContext(ownerOf(node()))));
      if (!Array.isArray(list)) throw new TypeError("component delegate snapshot callback must return an array of rows");
      // 与原生一样每次渲染取快照：脚本原地增删后引用不变，交出原数组 NSH 会当作没变。
      return { rows: list.slice() };
    } catch (error) {
      report("List rows", error);
      return { rows: [], error: `Failed to snapshot List rows: ${error instanceof Error ? error.message : String(error)}` };
    }
  });
  const rows = () => snapshot().rows;
  const idOf = (row: unknown, i: number) =>
    row && typeof row === "object" && "id" in row && typeof row.id === "string" ? row.id : `row-${i}`;
  const render = (row: unknown, i: number): Node[] => {
    try {
      return inLayout(node(), () =>
        inPass(() => {
          const produced = (node().props.render_row as (row: unknown, cx: unknown) => unknown)(row, callContext(ownerOf(node())));
          if (produced === undefined || produced === null) return [];
          const built = rootNode(produced);
          built.parent = node();
          return [built];
        }),
      );
    } catch (error) {
      report(`List row ${idOf(row, i)}`, error);
      return [textNode(`Failed to render List row: ${error instanceof Error ? error.message : String(error)}`)];
    }
  };
  const move = (step: number, count: number) => {
    if (!count) return;
    const next = Math.min(count - 1, Math.max(0, active() + step));
    active.set(next);
    ref?.scrollToIndex({ index: next, viewPosition: 0.5 });
  };
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      focusable
      role="list"
      captureKeys={["up", "down"]}
      onKeyDown={(e: { key: string }) => {
        (props.frame.events.onKeyDown as ((e: unknown) => void) | undefined)?.(e);
        if (e.key === "ArrowDown") move(1, rows().length);
        else if (e.key === "ArrowUp") move(-1, rows().length);
      }}
      style={{ flexDirection: "column", width: "100%", height: "100%", flexShrink: 1, minHeight: 0, minWidth: 0, ...props.frame.style }}
    >
      {/* 与原生一样，取行失败时列表原位换成错误文字。 */}
      <If
        when={snapshot().error}
        else={
          <List
            each={rows()}
            keyExtractor={(row: unknown, i: number) => idOf(row, i)}
            estimatedItemSize={32}
            style={{ flexGrow: 1, minHeight: 0 }}
            ref={(value: ListRef) => {
              ref = value;
            }}
          >
            {(row: () => unknown, index: () => number) => (
              <View
                testID={idOf(row(), index())}
                accessibilityState={{ selected: active() === index() }}
                onPress={() => active.set(index())}
                style={{ flexDirection: "column", paddingLeft: 12, paddingRight: 12, paddingTop: 4, paddingBottom: 4, borderRadius: uiTheme().radius.sm, backgroundColor: active() === index() ? colors().accent : "#00000000" }}
                hoverStyle={{ backgroundColor: colors().muted }}
              >
                <Kids of={() => render(row(), index())} ink={() => ({ ...props.ink(), color: colors().foreground })} />
              </View>
            )}
          </List>
        }
      >
        <Text style={textStyle(props.ink()) as ViewStyle}>{snapshot().error}</Text>
      </If>
    </View>
  );
}

const list = component("component.List", {
  draw: ListView,
  methods: { ...refuse("List"), child: noChildren("List does not accept children") },
});

// ---- Sidebar。

const ICONS: Record<string, string> = {
  home: "square-terminal",
  components: "layout-dashboard",
  settings: "settings-2",
  archive: "book-open",
  account: "user",
};

interface SidebarContext {
  collapsed: () => boolean;
  source: () => Node;
}

function MenuItemView(props: { node: () => Node; depth: number; sidebar: SidebarContext }) {
  const node = () => props.node();
  const p = () => node().props;
  const open = signal(props.node().props.default_open === true);
  const off = () => p().disabled === true;
  const nested = () => node().kids.length > 0;
  const icons = () => props.sidebar.collapsed();
  const label = () => p().label as string;
  const press = () => {
    if (nested() && p().click_to_toggle === true) open.set(!open());
    else if (nested() && p().click_to_open === true) open.set(true);
    const handler = node().on.on_click;
    if (handler) call(node(), "SidebarMenuItem.on_click", handler, clickEvent());
  };
  return (
    <View style={{ flexDirection: "column", rowGap: 8 }}>
      <View style={{ flexDirection: "row", alignItems: "center", columnGap: 2 }}>
        <BaseButton
          testID={node().key ?? label()}
          disabled={off()}
          accessibilityLabel={(p().accessibility_label as string | undefined) ?? label()}
          accessibilityState={{ selected: p().selected === true, disabled: off(), expanded: nested() ? open() : undefined }}
          onPress={press}
          style={{
            flexDirection: "row",
            alignItems: "center",
            justifyContent: icons() ? "center" : "flex-start",
            columnGap: 8,
            flexGrow: 1,
            flexShrink: 1,
            minWidth: 0,
            height: 28,
            paddingLeft: icons() ? 0 : 8 + props.depth * 16,
            paddingRight: icons() ? 0 : 8,
            borderRadius: uiTheme().radius.md,
            backgroundColor: p().selected === true ? kitColors().sidebarAccent : "#00000000",
            opacity: off() ? 0.5 : 1,
          }}
          hoverStyle={off() || p().selected === true ? undefined : { backgroundColor: withAlpha(kitColors().sidebarAccent, 0.8) }}
          focusVisibleStyle={focusRing()}
        >
          <If when={p().icon || icons()}>
            <If when={p().icon} else={<Text style={{ fontSize: 14, color: colors().foreground }}>{Array.from(label())[0] ?? ""}</Text>}>
              <Glyph name={ICONS[p().icon as string]!} color={p().selected === true ? colors().accent_foreground : colors().foreground} />
            </If>
          </If>
          <If when={!icons()}>
            <Text style={{ flexShrink: 1, numberOfLines: 1, fontSize: 14, lineHeight: 20, fontWeight: p().selected === true ? 500 : 400, color: p().selected === true ? colors().accent_foreground : colors().foreground }}>
              {label()}
            </Text>
          </If>
        </BaseButton>
        <If when={nested() && !icons()}>
          <Face
            ink={rowInk}
            variant="ghost"
            size="small"
            icon={open() ? "chevron-down" : "chevron-right"}
            testID={`${node().key ?? label()}:toggle`}
            accessibilityLabel={`${words(open() ? "Collapse" : "Expand", open() ? "收起" : "展开")} ${label()}`}
            disabled={off()}
            onPress={() => open.set(!open())}
          />
        </If>
      </View>
      <If when={nested() && open() && !icons()}>
        <Each of={indexed(node().kids)} key={(e: Entry) => e.i}>
          {(entry) => <MenuItemView node={() => entry().node} depth={props.depth + 1} sidebar={props.sidebar} />}
        </Each>
      </If>
    </View>
  );
}

function Edge(props: DrawProps) {
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      style={{
        flexDirection: "row",
        alignItems: "center",
        justifyContent: "space-between",
        columnGap: 8,
        flexShrink: 0,
        width: "100%",
        padding: 8,
        minWidth: 0,
        overflow: "hidden",
        borderRadius: uiTheme().radius.md,
        backgroundColor: props.node().props.selected === true ? kitColors().sidebarAccent : "#00000000",
        ...props.frame.style,
      }}
      hoverStyle={{ backgroundColor: kitColors().sidebarAccent, ...props.frame.hoverStyle }}
    >
      <Kids of={() => props.node().kids} ink={props.ink} />
    </View>
  );
}

/** 页眉、内容与页脚的水平内边距：`px_3`，收成图标栏时 `px_2`。 */
const edgeInset = (collapsed: boolean): ViewStyle => ({ paddingLeft: collapsed ? 8 : 12, paddingRight: collapsed ? 8 : 12 });

function SidebarView(props: DrawProps) {
  const node = () => props.node();
  const p = () => node().props;
  const mode = () => (p().collapsible as string | undefined) ?? "icon";
  const collapsed = () => p().collapsed === true && mode() !== "none";
  const hidden = () => collapsed() && mode() === "offcanvas";
  const right = () => p().side === "right";
  const sidebar: SidebarContext = { collapsed: () => collapsed() && mode() === "icon", source: node };
  return (
    <If when={!hidden()}>
      <View
        {...props.frame.events}
        testID={props.frame.testID}
        role="navigation"
        style={{
          flexDirection: "column",
          flexShrink: 0,
          width: collapsed() ? 48 : 255,
          maxWidth: "100%",
          height: "100%",
          backgroundColor: kitColors().sidebar,
          rowGap: sidebar.collapsed() ? 8 : 0,
          borderColor: colors().border,
          borderRightWidth: right() ? 0 : 1,
          borderLeftWidth: right() ? 1 : 0,
          overflow: "hidden",
          ...props.frame.style,
        }}
      >
        <If when={node().slots.header}>
          <View style={{ flexDirection: "row", ...edgeInset(sidebar.collapsed()), paddingTop: sidebar.collapsed() ? 8 : 12 }}>
            <Slot node={node} name="header" ink={props.ink} />
          </View>
        </If>
        <Scroll
          style={{ flexGrow: 1, flexShrink: 1, minHeight: 0 }}
          contentStyle={{
            flexDirection: "column",
            ...edgeInset(sidebar.collapsed()),
            paddingTop: sidebar.collapsed() ? 8 : 12,
            paddingBottom: sidebar.collapsed() ? 8 : 12,
            rowGap: 12,
          }}
        >
          <Each of={indexed(node().kids)} key={(e: Entry) => e.i}>
            {(menu) => (
              <View style={{ flexDirection: "column", rowGap: 8 }}>
                <Each of={indexed(menu().node.kids)} key={(e: Entry) => e.i}>
                  {(entry) => <MenuItemView node={() => entry().node} depth={0} sidebar={sidebar} />}
                </Each>
              </View>
            )}
          </Each>
        </Scroll>
        <If when={node().slots.footer}>
          <View style={{ flexDirection: "row", ...edgeInset(sidebar.collapsed()), paddingTop: sidebar.collapsed() ? 8 : 0, paddingBottom: sidebar.collapsed() ? 0 : 12 }}>
            <Slot node={node} name="footer" ink={props.ink} />
          </View>
        </If>
      </View>
    </If>
  );
}

function ToggleView(props: DrawProps) {
  const p = () => props.node().props;
  const side = () => (p().side === "right" ? "right" : "left");
  return (
    <View {...passive(props.frame.events)} style={{ flexDirection: "row", ...props.frame.style }}>
      <Face
        ink={props.ink}
        variant="ghost"
        size="small"
        icon={`panel-${side()}-${p().collapsed === true ? "open" : "close"}`}
        testID={props.node().key ?? "sidebar-toggle"}
        accessibilityLabel={p().accessibility_label as string | undefined}
        onPress={() => {
          const handler = props.node().on.on_click;
          if (handler) call(props.node(), "SidebarToggleButton.on_click", handler, clickEvent());
        }}
      />
    </View>
  );
}

const Nothing = () => <></>;
const SIDES = ["left", "right"];

const menuItem = component("component.SidebarMenuItem", {
  draw: Nothing,
  methods: {
    ...refuse("SidebarMenuItem", "disabled", "selected", "on_click"),
    child: typed("SidebarMenuItem", "SidebarMenuItem"),
    on_click: on("SidebarMenuItem", "on_click"),
    accessibility_label: text("SidebarMenuItem", "accessibility_label"),
    selected: flag("SidebarMenuItem", "selected"),
    default_open: flag("SidebarMenuItem", "default_open"),
    click_to_open: flag("SidebarMenuItem", "click_to_open"),
    click_to_toggle: flag("SidebarMenuItem", "click_to_toggle"),
    disabled: flag("SidebarMenuItem", "disabled"),
    icon: oneOf("SidebarMenuItem", "icon", Object.keys(ICONS)),
  },
});
const menu = component("component.SidebarMenu", {
  draw: Nothing,
  methods: { ...refuse("SidebarMenu"), child: typed("SidebarMenu", "SidebarMenuItem") },
});
const edge = (kind: "SidebarHeader" | "SidebarFooter") =>
  component(`component.${kind}`, { draw: Edge, methods: { ...refuse(kind, "selected"), selected: flag(kind, "selected") } });
const header = edge("SidebarHeader");
const footer = edge("SidebarFooter");
const sidebarRoot = component("component.Sidebar", {
  draw: SidebarView,
  methods: {
    ...refuse("Sidebar"),
    side: oneOf("Sidebar", "side", SIDES),
    collapsible: oneOf("Sidebar", "collapsible", ["icon", "offcanvas", "none"]),
    collapsed: flag("Sidebar", "collapsed"),
    child: typed("Sidebar", "SidebarMenu"),
  },
});
const toggle = component("component.SidebarToggleButton", {
  draw: ToggleView,
  methods: {
    ...refuse("SidebarToggleButton", "on_click"),
    on_click: on("SidebarToggleButton", "on_click"),
    accessibility_label: text("SidebarToggleButton", "accessibility_label"),
    side: oneOf("SidebarToggleButton", "side", SIDES),
    collapsed: flag("SidebarToggleButton", "collapsed"),
    child: noChildren("SidebarToggleButton does not accept children"),
  },
});

provide("gpui-component", {
  List: {
    new: (id: unknown, rows: unknown, render_row: unknown) => {
      const message = "List(id, rows, render_row) expects a non-empty id and two functions";
      if (typeof rows !== "function" || typeof render_row !== "function") throw new TypeError(message);
      const element = list(nonEmpty(elementId(id), message));
      element.node.props.rows = rows;
      element.node.props.render_row = render_row;
      return element;
    },
  },
  Sidebar: { new: (id: unknown) => sidebarRoot(elementId(id)) },
  SidebarMenu: { new: () => menu() },
  SidebarMenuItem: {
    new: (label: unknown) => {
      const element = menuItem();
      element.node.props.label = nonEmpty(label, "SidebarMenuItem(label) expects a non-empty label");
      return element;
    },
  },
  SidebarHeader: { new: () => header() },
  SidebarFooter: { new: () => footer() },
  SidebarToggleButton: { new: () => toggle() },
});
