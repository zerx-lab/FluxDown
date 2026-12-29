// `Label`：次要文字、遮盖与高亮。
import { computed, Text, View, type ViewStyle } from "nsh";
import { theme as uiTheme } from "../../../ui";
import type { Element } from "../../element";
import { textStyle } from "../../render/text";
import { colors } from "../../theme";
import { component, type DrawProps, type Method, provide } from "../registry";
import { boolean, flag, prop, refuse, string, textProp } from "./common";

interface Span {
  text: string;
  color?: string;
}

/** 按 gpui 规则切段：次要文字变淡，匹配文字（不分大小写）高亮，高亮优先。 */
function spans(label: string, secondary: string | undefined, masked: boolean, search: string | undefined, muted: string, mark: string): Span[] {
  const full = secondary === undefined ? label : `${label} ${secondary}`;
  const chars = [...full];
  if (masked) return [{ text: "•".repeat(chars.length) }];
  const colorsOf: (string | undefined)[] = chars.map((_, i) => (secondary !== undefined && i > [...label].length ? muted : undefined));
  const needle = [...(search ?? "")].map((c) => c.toLowerCase()).join("");
  if (needle) {
    // 小写化可能改变长度：记下小写串每个单元对应的原字符下标。
    let lower = "";
    const owner: number[] = [];
    chars.forEach((c, i) => {
      const folded = c.toLowerCase();
      lower += folded;
      for (let k = 0; k < folded.length; k++) owner.push(i);
    });
    for (let at = lower.indexOf(needle); at >= 0; at = lower.indexOf(needle, at + 1))
      for (let i = owner[at]!; i <= owner[at + needle.length - 1]!; i++) colorsOf[i] = mark;
  }
  const out: Span[] = [];
  chars.forEach((c, i) => {
    const last = out[out.length - 1];
    if (last && last.color === colorsOf[i]) last.text += c;
    else out.push({ text: c, color: colorsOf[i] });
  });
  return out;
}

function LabelView(props: DrawProps) {
  const node = () => props.node();
  const parts = computed(() =>
    spans(
      textProp(node(), "text")!,
      textProp(node(), "secondary"),
      flag(node(), "masked"),
      textProp(node(), "highlights"),
      colors().muted_foreground,
      uiTheme().color.info,
    ),
  );
  const style = () =>
    textStyle({
      ...props.ink(),
      color: (node().style.color as string | undefined) ?? colors().foreground,
      lineHeight: props.ink().lineHeight ?? 20,
      flexShrink: 1,
    }) as ViewStyle;
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      style={{ flexShrink: 1, minWidth: 0, ...props.frame.style }}
      hoverStyle={props.frame.hoverStyle}
      activeStyle={props.frame.activeStyle}
    >
      <Text style={style()}>
        <Each of={parts()} key={(_: Span, i: number) => i}>
          {(span: () => Span) => <Text style={{ color: span().color }}>{span().text}</Text>}
        </Each>
      </Text>
    </View>
  );
}

const label = component("component.Label", {
  draw: LabelView,
  methods: {
    secondary: prop("secondary", "Label.secondary", string),
    highlights: prop("highlights", "Label.highlights", string),
    masked: prop("masked", "Label.masked", boolean),
    // gpui-shell 的 Label 物化器不读 `disabled` 与 `on_click`：照常校验参数，不起作用。
    disabled: function (this: Element, value: unknown) {
      boolean(value, "Label.disabled");
      return this;
    } as Method,
    on_click: function (this: Element, handler: unknown) {
      if (typeof handler !== "function") throw new TypeError("on_click(handler) expects a function");
      return this;
    } as Method,
    ...refuse("selected"),
  },
});

provide("gpui-component", {
  Label: {
    new: (text: unknown) => {
      const element = label();
      element.node.props.text = string(text, "Label.new(text)");
      return element;
    },
  },
});
