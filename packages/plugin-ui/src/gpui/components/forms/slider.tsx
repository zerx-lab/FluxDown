// `Slider`：拖动、键盘与读屏交给 `nsh/base` 的 Slider。gpui-base 的四个部件按脚本的嵌套
// 收集成它的轨道 / 凹槽 / 填充 / 滑块样式。
import { computed, View, type ViewStyle } from "nsh";
import { Slider as BaseSlider } from "nsh/base";
import { theme as uiTheme, withAlpha } from "../../../ui";
import type { Element, Node } from "../../element";
import { Kids } from "../../render/draw";
import { ownerOf } from "../../render/events";
import { splitStyle } from "../../render/text";
import { colors } from "../../theme";
import { component, type DrawProps, provide, record } from "../registry";
import { boolean, flag, focusRing, prop, refuse, stateOf, string } from "./common";
import { componentSliderState, type SliderOptions, SliderState, type SliderValue } from "./slider_state";

const stateProp = (node: Node) => node.props.state as SliderState;

function handlers(node: () => Node) {
  return {
    onChange: ({ value }: { value: SliderValue }) => {
      const state = stateProp(node());
      state.owner = ownerOf(node());
      state.drag(value);
    },
    onChangeEnd: ({ value }: { value: SliderValue }) => {
      const state = stateProp(node());
      state.owner = ownerOf(node());
      state.commit(value);
    },
  };
}

/** `color` 以 `alpha` 叠在 `base` 上的不透明色。 */
function blend(color: string, base: string, alpha: number): string {
  const channel = (hex: string, at: number) => parseInt(hex.slice(at, at + 2), 16);
  return `#${[1, 3, 5].map((at) => Math.round(channel(color, at) * alpha + channel(base, at) * (1 - alpha)).toString(16).padStart(2, "0")).join("")}`;
}

function SliderView(props: DrawProps) {
  const state = () => stateProp(props.node());
  const vertical = () => flag(props.node(), "vertical");
  const disabled = () => flag(props.node(), "disabled");
  // gpui-component：凹槽是主色 20%，填充是主色。反向时填充在滑块之后，所以凹槽涂主色、
  // 起点到滑块的区间盖一层不透明的凹槽色。
  const dim = () => blend(colors().primary, colors().background, 0.2);
  const fill = () => (flag(props.node(), "reverse") ? dim() : colors().primary);
  const groove = () => (flag(props.node(), "reverse") ? colors().primary : withAlpha(colors().primary, 0.2));
  return (
    <BaseSlider
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      value={state().value()}
      min={state().min}
      max={state().max}
      step={state().step}
      scale={state().scale}
      axis={vertical() ? "vertical" : "horizontal"}
      disabled={disabled()}
      accessibilityLabel={props.node().props.accessibility_label as string | undefined}
      {...handlers(props.node)}
      // 禁用的滑块保持原样，只是拖不动（同 gpui-component）。
      style={{
        ...(vertical()
          ? { height: 120, width: 24, flexShrink: 0, alignItems: "center" }
          : { width: "100%", flexGrow: 1, flexShrink: 1, minWidth: 0, height: 24, justifyContent: "center" }),
        ...props.frame.style,
      }}
      trackStyle={vertical() ? { width: 24, height: "100%", alignItems: "center" } : { height: 24, justifyContent: "center" }}
      indicatorStyle={{
        ...(vertical() ? { width: 6, height: "100%" } : { height: 6, width: "100%" }),
        borderRadius: 9999,
        backgroundColor: groove(),
      }}
      rangeStyle={{ borderRadius: 9999, backgroundColor: fill() }}
      thumbStyle={{
        width: 16,
        height: 16,
        borderRadius: 9999,
        borderWidth: 1,
        borderColor: withAlpha(colors().primary, 0.5),
        backgroundColor: "#ffffff",
      }}
      focusVisibleStyle={{ borderRadius: uiTheme().radius.sm, ...focusRing() }}
    />
  );
}

const PARTS = ["base.SliderTrack", "base.SliderIndicator", "base.SliderThumb"];

interface Parts {
  track?: Node;
  indicator?: Node;
  thumbs: Node[];
  /** 不是部件的子节点，原样画在滑块里。 */
  rest: Node[];
}

function collect(root: Node): Parts {
  const parts: Parts = { thumbs: [], rest: [] };
  const visit = (node: Node) => {
    if (node.kind === "base.SliderTrack") parts.track = node;
    else if (node.kind === "base.SliderIndicator") parts.indicator = node;
    else if (node.kind === "base.SliderThumb") {
      parts.thumbs.push(node);
      return;
    }
    for (const kid of node.kids) {
      if (PARTS.includes(kid.kind)) visit(kid);
      else parts.rest.push(kid);
    }
  };
  visit(root);
  return parts;
}

/** 部件的盒子样式；滑块位置由渲染器决定，脚本为居中写的外边距要去掉。 */
function box(node: Node | undefined, positioned = false): ViewStyle {
  const style = { ...splitStyle(node?.style).box };
  if (positioned)
    for (const key of ["marginLeft", "marginRight", "marginTop", "marginBottom", "left", "right", "top", "bottom", "position"]) delete style[key];
  return style as ViewStyle;
}

/** 四个部件任意一个作为最外层都走这里。 */
function HeadlessSlider(props: DrawProps) {
  const parts = computed(() => collect(props.node()));
  const state = () => stateProp(props.node());
  const all = () => [props.node(), parts().track, parts().indicator, ...parts().thumbs];
  const vertical = () => all().some((n) => n?.props.axis === "vertical");
  const thumb = (start: boolean) => parts().thumbs.find((n) => (n.props.start === true) === start) ?? parts().thumbs[0];
  return (
    <BaseSlider
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      value={state().value()}
      min={state().min}
      max={state().max}
      step={state().step}
      scale={state().scale}
      axis={vertical() ? "vertical" : "horizontal"}
      disabled={all().some((n) => n?.props.disabled === true)}
      accessibilityLabel={props.node().props.accessibility_label as string | undefined}
      {...handlers(props.node)}
      style={props.node().kind === "base.Slider" ? { flexShrink: 1, ...props.frame.style } : undefined}
      trackStyle={props.node().kind === "base.SliderTrack" ? props.frame.style : box(parts().track)}
      indicatorStyle={box(parts().indicator)}
      rangeStyle={(parts().indicator?.parts?.range_style ?? undefined) as ViewStyle | undefined}
      thumbStyle={box(thumb(false), true)}
      renderThumb={({ start }) => (
        <View style={{ flexGrow: 1, alignSelf: "stretch", alignItems: "center", justifyContent: "center" }}>
          <Kids of={() => thumb(start)?.kids ?? []} ink={props.ink} />
        </View>
      )}
    >
      <Kids of={() => parts().rest} ink={props.ink} />
    </BaseSlider>
  );
}

const slider = component("component.Slider", {
  draw: SliderView,
  methods: {
    vertical: record("vertical"),
    reverse: record("reverse"),
    accessibility_label: prop("accessibility_label", "Slider.accessibility_label", string),
    disabled: prop("disabled", "Slider.disabled", boolean),
    ...refuse("selected", "on_click"),
  },
});

const kinds = {
  Slider: component("base.Slider", { draw: HeadlessSlider }),
  SliderTrack: component("base.SliderTrack", { draw: HeadlessSlider }),
  SliderIndicator: component("base.SliderIndicator", { draw: HeadlessSlider }),
  SliderThumb: component("base.SliderThumb", { draw: HeadlessSlider }),
};

function withState(make: () => Element, value: unknown, api: string) {
  const element = make();
  element.node.props.state = stateOf(value, SliderState, api);
  return element;
}

provide("gpui-component", {
  SliderState: { new: componentSliderState },
  Slider: { new: (state: unknown) => withState(slider, state, "Slider.new(state)") },
});
provide("gpui-base", {
  SliderState: { new: (options?: SliderOptions) => new SliderState(options) },
  ...Object.fromEntries(
    Object.entries(kinds).map(([name, make]) => [name, { new: (state: unknown) => withState(make, state, `${name}.new(state)`) }]),
  ),
});
