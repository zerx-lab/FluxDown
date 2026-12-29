// `GroupBox` / `StatusBar` / `TitleBar` / `Toolbar`。
import { computed, Text, View } from "nsh";
import { Toolbar } from "nsh/base";
import { type Element, fill } from "../../element";
import { Kids } from "../../render/draw";
import { call } from "../../render/events";
import { colors } from "../../theme";
import { component, type DrawProps, elementId, listen, type Method, provide } from "../registry";
import { oneOf, set, str } from "./args";
import { Glyph } from "./glyph";
import { barBackground, inked, label, radius } from "./look";

const GROUP_VARIANTS = ["normal", "fill", "outline"] as const;

function GroupBoxView(props: DrawProps) {
  const p = () => props.node().props;
  const variant = () => (p().variant as (typeof GROUP_VARIANTS)[number] | undefined) ?? "normal";
  const title = () => p().title as string | undefined;
  const titleInk = inked(props, () => ({ color: colors().muted_foreground, lineHeightRatio: 1.25 }));
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      role="group"
      accessibilityLabel={title()}
      style={{ width: "100%", flexDirection: "column", rowGap: variant() === "normal" ? 16 : 12, ...props.frame.style }}
    >
      <If when={title() !== undefined}>
        <Text style={label(titleInk())}>{title()}</Text>
      </If>
      <View
        style={{
          flexDirection: "column",
          rowGap: 16,
          borderRadius: radius().md,
          padding: variant() === "normal" ? 0 : 16,
          borderWidth: variant() === "outline" ? 1 : 0,
          borderColor: colors().border,
          backgroundColor: variant() === "fill" ? colors().muted : "#00000000",
        }}
      >
        <Kids of={() => props.node().kids} ink={props.ink} />
      </View>
    </View>
  );
}

function StatusBarView(props: DrawProps) {
  const left = () => props.node().slots.left ?? [];
  const right = () => props.node().slots.right ?? [];
  const ink = inked(props, () => ({ color: colors().muted_foreground, fontSize: 12 }));
  const region = { flexDirection: "row", alignItems: "center", columnGap: 8, overflow: "hidden", minWidth: 0 } as const;
  // 中间区的对齐取决于两端是否有内容：两端都有居中，只有左侧靠后，否则靠前。
  const center = () => (left().length === 0 ? "flex-start" : right().length === 0 ? "flex-end" : "center");
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      style={{
        flexDirection: "row",
        alignItems: "center",
        columnGap: 8,
        paddingTop: 4,
        paddingBottom: 4,
        paddingLeft: 8,
        paddingRight: 8,
        borderTopWidth: 1,
        borderColor: colors().border,
        backgroundColor: barBackground(),
        ...props.frame.style,
      }}
    >
      <If when={left().length > 0}>
        <View style={region}>
          <Kids of={left} ink={ink} />
        </View>
      </If>
      <View style={{ ...region, flexGrow: 1, flexShrink: 1, flexBasis: 0, justifyContent: center() }}>
        <Kids of={() => props.node().kids} ink={ink} />
      </View>
      <If when={right().length > 0}>
        <View style={region}>
          <Kids of={right} ink={ink} />
        </View>
      </If>
    </View>
  );
}

function TitleBarView(props: DrawProps) {
  const closable = () => props.node().on.on_close_window !== undefined;
  const close = () => {
    const node = props.node();
    const handler = node.on.on_close_window;
    if (handler) call(node, "on_close_window", handler);
  };
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      style={{
        width: "100%",
        flexDirection: "row",
        alignItems: "center",
        minHeight: 34,
        flexShrink: 0,
        paddingLeft: 12,
        borderBottomWidth: 1,
        borderColor: colors().border,
        backgroundColor: barBackground(),
        ...props.frame.style,
      }}
    >
      <View style={{ flexGrow: 1, flexShrink: 1, minWidth: 0, flexDirection: "row", alignItems: "center", justifyContent: "space-between" }}>
        <Kids of={() => props.node().kids} ink={props.ink} />
      </View>
      <If when={closable()}>
        <View
          role="button"
          testID="gpui-close-window"
          accessibilityLabel="Close window"
          onPress={close}
          style={{ width: 34, height: 34, flexShrink: 0, alignItems: "center", justifyContent: "center" }}
          hoverStyle={{ backgroundColor: colors().muted }}
          focusVisibleStyle={{ boxShadow: `inset 0 0 0 2px ${colors().ring}` }}
        >
          <Glyph name="x" color={colors().foreground} />
        </View>
      </If>
    </View>
  );
}

function ToolbarView(props: DrawProps) {
  const ink = inked(props, () => ({ fontSize: 14 }));
  // gpui 的 `Toolbar` 默认 `Size::Small`。
  return (
    <Toolbar
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      style={{ flexDirection: "row", alignItems: "center", flexShrink: 0, minHeight: 32, padding: 4, columnGap: 4, ...props.frame.style }}
    >
      <Kids of={() => props.node().kids} ink={ink} />
    </Toolbar>
  );
}

const append = (slot: string): Method =>
  function (this: Element, element?: unknown) {
    fill(this.node, slot, element);
    return this;
  } as Method;

const groupBox = component("component.GroupBox", {
  draw: GroupBoxView,
  methods: {
    title: set("title", (v) => str(v, "GroupBox.title(title) expects a string")),
    variant: set("variant", (v) => oneOf(GROUP_VARIANTS, v, "GroupBox.variant")),
  },
});
const statusBar = component("component.StatusBar", {
  draw: StatusBarView,
  methods: { left_content: append("left"), right_content: append("right") },
});
const titleBar = component("component.TitleBar", { draw: TitleBarView, methods: { on_close_window: listen("on_close_window") } });
const toolbar = component("component.Toolbar", { draw: ToolbarView });

provide("gpui-component", {
  GroupBox: { new: () => groupBox() },
  StatusBar: { new: () => statusBar() },
  TitleBar: { new: () => titleBar() },
  Toolbar: { new: (id: unknown) => toolbar(elementId(id)) },
});
