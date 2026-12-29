// `Empty` 与它的部件。根节点按 header → content → 普通子元素排列。
import { View, type ViewStyle } from "nsh";
import { type Element, fill, unwrap } from "../../element";
import { Kids } from "../../render/draw";
import type { Style } from "../../style";
import { colors } from "../../theme";
import { component, type DrawProps, type Method, provide } from "../registry";
import { noChildren, oneOf, set } from "./args";
import { inked, radius } from "./look";

interface Look {
  box: (props: DrawProps) => ViewStyle;
  ink?: () => Style;
  /** 按顺序绘制的插槽；每个只取最后一次设置的值。 */
  slots?: readonly string[];
}

function part(look: Look) {
  return (props: DrawProps) => {
    const ink = look.ink ? inked(props, look.ink) : props.ink;
    const nodes = () => {
      const node = props.node();
      const out = [];
      for (const name of look.slots ?? []) {
        const last = node.slots[name]?.at(-1);
        if (last) out.push(last);
      }
      return out.concat(node.kids);
    };
    return (
      <View
        {...props.frame.events}
        testID={props.frame.testID}
        tooltip={props.frame.tooltip}
        style={{ flexDirection: "column", minWidth: 0, ...look.box(props), ...props.frame.style }}
      >
        <Kids of={nodes} ink={ink} />
      </View>
    );
  };
}

/** 具名插槽只接受对应的 Empty 部件。 */
const accepts = (slot: string, name: string): Method =>
  function (this: Element, element: unknown) {
    if (unwrap(element)?.kind !== `component.${name}`) throw new TypeError(`${slot}(element) expects a registered ${name} element`);
    fill(this.node, slot, element);
    return this;
  } as Method;

const column: ViewStyle = { alignItems: "center", width: "100%", maxWidth: 384 };

const root = component("component.Empty", {
  draw: part({
    slots: ["header", "content"],
    box: () => ({ width: "100%", flexGrow: 1, alignItems: "center", justifyContent: "center", rowGap: 16, padding: 24, borderRadius: radius().lg * 1.5, borderColor: colors().border, borderStyle: "dashed" }),
    ink: () => ({ color: colors().foreground, textAlign: "center" }),
  }),
  methods: { header: accepts("header", "EmptyHeader"), content: accepts("content", "EmptyContent") },
});
const header = component("component.EmptyHeader", {
  draw: part({ slots: ["media", "title", "description"], box: () => ({ ...column, rowGap: 8 }) }),
  methods: {
    child: noChildren("EmptyHeader does not accept children; use media, title, and description"),
    media: accepts("media", "EmptyMedia"),
    title: accepts("title", "EmptyTitle"),
    description: accepts("description", "EmptyDescription"),
  },
});
const media = component("component.EmptyMedia", {
  draw: part({
    box: (props) => ({
      flexShrink: 0,
      alignItems: "center",
      justifyContent: "center",
      marginBottom: 8,
      ...(props.node().props.variant === "icon" ? { width: 32, height: 32, borderRadius: radius().lg, backgroundColor: colors().muted } : null),
    }),
    ink: () => ({ color: colors().foreground, fontSize: 16 }),
  }),
  methods: { variant: set("variant", (v) => oneOf(["default", "icon"], v, "EmptyMedia.variant")) },
});
const title = component("component.EmptyTitle", {
  draw: part({ box: () => ({ maxWidth: "100%" }), ink: () => ({ fontSize: 14, fontWeight: 500 }) }),
});
const description = component("component.EmptyDescription", {
  draw: part({
    box: () => ({ maxWidth: "100%" }),
    ink: () => ({ fontSize: 14, lineHeight: undefined, lineHeightRatio: 1.625, color: colors().muted_foreground }),
  }),
});
const content = component("component.EmptyContent", {
  draw: part({ box: () => ({ ...column, rowGap: 10 }), ink: () => ({ fontSize: 14 }) }),
});

provide("gpui-component", {
  Empty: { new: () => root() },
  EmptyHeader: { new: () => header() },
  EmptyMedia: { new: () => media() },
  EmptyTitle: { new: () => title() },
  EmptyDescription: { new: () => description() },
  EmptyContent: { new: () => content() },
});
