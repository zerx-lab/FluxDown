// `Rating`：每颗星一个按钮；点已计入的星回退到它前一颗。
import { effect, signal, untracked, View } from "nsh";
import { Button as BaseButton } from "nsh/base";
import { theme as uiTheme } from "../../../ui";
import type { Element } from "../../element";
import { pointerPress, PressLayer } from "../../render/press";
import { colors, theme } from "../../theme";
import { parseColor } from "../display/palette";
import { component, type DrawProps, elementId, listen, type Method, provide } from "../registry";
import { boolean, change, flag, focusRing, integer, prop, refuse, sizeMethod, sizeOf, star } from "./common";
import { Glyph } from "./glyph";

const ICON = { xsmall: 12, small: 14, medium: 16, large: 24 } as const;

function RatingView(props: DrawProps) {
  const max = () => (props.node().props.max as number | undefined) ?? 5;
  const prop_ = () => Math.min((props.node().props.value as number | undefined) ?? 0, max());
  // 原生记住上次的 `value`：外部值一变就丢掉点击结果（改回原值也一样），否则保留。
  const clicked = signal<number | null>(null);
  let seen = untracked(prop_);
  effect(() => {
    const next = prop_();
    if (next === seen) return;
    seen = next;
    clicked.set(null);
  });
  const value = () => clicked() ?? prop_();
  // 点星原生不截断，祖先的 `on_click` 照常；禁用时 NSH 把点按直接交给祖先。
  const press = pointerPress(props.node);
  const hovered = signal(0);
  const disabled = () => flag(props.node(), "disabled");
  // 缺省是 gpui-component 主题的 `yellow`(亮 600、暗 400),不是宿主的 warning 令牌。
  const active = () => (props.node().props.color as string | undefined) ?? (theme().is_dark ? "#facc15" : "#ca8a04");
  const size = () => ICON[sizeOf(props.node())];
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      onMouseLeave={() => hovered.set(0)}
      style={{ flexDirection: "row", alignItems: "center", flexShrink: 0, opacity: disabled() ? 0.5 : 1, ...props.frame.style }}
    >
      <Each of={Array.from({ length: max() }, (_, i) => i + 1)} key={(i: number) => i}>
        {(index: () => number) => (
          <BaseButton
            disabled={disabled()}
            accessibilityLabel={star(index(), max())}
            accessibilityState={{ selected: index() <= value() }}
            onMouseEnter={() => hovered.set(disabled() ? 0 : index())}
            onPress={() =>
              press.activate(() => {
                const next = value() >= index() ? index() - 1 : index();
                clicked.set(next);
                change(props.node(), next);
              })
            }
            style={{ padding: 2, flexShrink: 0, borderRadius: uiTheme().radius.sm }}
            focusVisibleStyle={focusRing()}
          >
            <Glyph
              name={index() <= value() ? "starFill" : "star"}
              size={size()}
              color={index() <= value() || index() <= hovered() ? active() : ((props.ink().color as string | undefined) ?? colors().foreground)}
            />
            <PressLayer node={props.node} press={press} />
          </BaseButton>
        )}
      </Each>
    </View>
  );
}

// 与 gpui-shell 一致按调用顺序钳制：`value` 受当时的 `max`（默认 5）限制。
const setValue: Method = function (this: Element, value: unknown) {
  this.node.props.value = Math.min(integer(value, "Rating.value(value)", 0), (this.node.props.max as number | undefined) ?? 5);
  return this;
} as Method;
const setMax: Method = function (this: Element, value: unknown) {
  const max = integer(value, "Rating.max(max)", 0);
  this.node.props.max = max;
  this.node.props.value = Math.min((this.node.props.value as number | undefined) ?? 0, max);
  return this;
} as Method;

const rating = component("component.Rating", {
  draw: RatingView,
  methods: {
    value: setValue,
    max: setMax,
    color: function (this: Element, value: unknown) {
      this.node.props.color = parseColor(value, "Rating.color(color)");
      return this;
    } as Method,
    size: sizeMethod,
    disabled: prop("disabled", "Rating.disabled", boolean),
    on_change: listen("on_change"),
    ...refuse("selected", "on_click"),
  },
});

provide("gpui-component", { Rating: { new: (id: unknown) => rating(elementId(id)) } });
