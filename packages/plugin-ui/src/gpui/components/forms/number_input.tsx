// `NumberInput`：文本仍归 InputState；步进按钮与上下键走 `step_by`，关掉内建步进后改发 `on_step`。
import { View, type ViewStyle } from "nsh";
import { Button as BaseButton, Input as BaseInput } from "nsh/base";
import { theme as uiTheme, withAlpha } from "../../../ui";
import type { Element, Node } from "../../element";
import { Draw, Kids } from "../../render/draw";
import { ownerOf } from "../../render/events";
import { inputKeys } from "../../render/input_keys";
import { colors } from "../../theme";
import { InputState } from "../input_state";
import { component, type DrawProps, listen, provide, record } from "../registry";
import { boolean, change, flag, focusRing, prop, refuse, sizeOf, stateOf, string, textProp, word } from "./common";
import { Glyph } from "./glyph";

// gpui-component 的 `input_h` / 步进按钮最小宽度 / 图标 / 字号。
const HEIGHT = { xsmall: 20, small: 24, medium: 32, large: 44 } as const;
const STEP = {
  xsmall: { width: 24, icon: 12, font: 12 },
  small: { width: 24, icon: 14, font: 14 },
  medium: { width: 32, icon: 16, font: 14 },
  large: { width: 32, icon: 24, font: 16 },
} as const;

function owned(node: Node): InputState {
  const state = node.props.state as InputState;
  state.owner = ownerOf(node);
  return state;
}

/** 走一步；到边界或禁用时什么也不做。 */
function step(node: Node, direction: 1 | -1): void {
  if (flag(node, "disabled")) return;
  if (!owned(node).step_by(direction)) change(node, direction === 1 ? "increment" : "decrement", "on_step");
}

function atBound(state: InputState, direction: 1 | -1): boolean {
  const bound = direction === 1 ? state.bounds().max : state.bounds().min;
  if (bound === null) return false;
  const value = Number(state.value());
  if (state.value().trim() === "" || Number.isNaN(value)) return direction === -1;
  return direction === 1 ? value >= bound : value <= bound;
}

/** 裸编辑框：回车、焦点与上下键都写回 InputState。 */
function Editor(props: { node: () => Node; color: string; height: number; fontSize?: number; centered?: boolean }) {
  const state = () => props.node().props.state as InputState;
  const keys = inputKeys(props.node, false);
  return (
    <BaseInput
      onCompositionChange={keys.onCompositionChange}
      ref={(ref: { focus(): void; blur(): void }) => {
        owned(props.node()).ref = ref as InputState["ref"];
      }}
      value={state().value()}
      placeholder={textProp(props.node(), "placeholder") ?? state().placeholder}
      disabled={flag(props.node(), "disabled")}
      keyboardType="numeric"
      submitBehavior="submit"
      autoCorrect={false}
      accessibilityLabel={textProp(props.node(), "accessibility_label") ?? textProp(props.node(), "placeholder") ?? state().placeholder}
      onChange={({ value }: { value: string }) => {
        const current = owned(props.node());
        // 只接受数字（含正负号、小数点与正在输入的半成品）。
        if (value === current.value() || !/^-?\d*(\.\d*)?$/.test(value)) return;
        current.edit(value);
        current.emit("change");
      }}
      onKeyPress={({ key }: { key: string }) => {
        if (key === "ArrowUp") step(props.node(), 1);
        else if (key === "ArrowDown") step(props.node(), -1);
      }}
      onSubmit={() => owned(props.node()).emit("submit")}
      onFocus={() => {
        keys.onFocus();
        owned(props.node()).emit("focus");
      }}
      onBlur={() => {
        keys.onBlur();
        const current = owned(props.node());
        const { min, max } = current.bounds();
        const value = Number(current.value());
        if (current.value().trim() !== "" && !Number.isNaN(value)) {
          const held = Math.min(max ?? value, Math.max(min ?? value, value));
          if (held !== value) {
            current.edit(String(held));
            current.emit("change");
          }
        }
        current.emit("blur");
      }}
      style={{
        flexGrow: 1,
        flexShrink: 1,
        minWidth: 0,
        height: props.height,
        paddingLeft: 8,
        paddingRight: 8,
        borderWidth: 0,
        backgroundColor: "#00000000",
        fontSize: props.fontSize ?? 14,
        textAlign: props.centered ? "center" : undefined,
        color: props.color,
        placeholderColor: colors().muted_foreground,
        caretColor: colors().primary,
      }}
    />
  );
}

function StyledNumberInput(props: DrawProps) {
  const height = () => HEIGHT[sizeOf(props.node())];
  const step_ = () => STEP[sizeOf(props.node())];
  const state = () => props.node().props.state as InputState;
  const side = (direction: 1 | -1) => {
    const off = () => flag(props.node(), "disabled") || atBound(state(), direction);
    return (
      <BaseButton
        disabled={off()}
        accessibilityLabel={word(direction === 1 ? "increase" : "decrease")}
        onPress={() => step(props.node(), direction)}
        style={{
          width: step_().width,
          height: height() - 2,
          flexShrink: 0,
          alignItems: "center",
          justifyContent: "center",
        }}
        hoverStyle={off() ? undefined : { backgroundColor: withAlpha(colors().input, 0.4) }}
        activeStyle={off() ? undefined : { backgroundColor: withAlpha(colors().input, 0.6) }}
        focusVisibleStyle={focusRing()}
      >
        <Glyph
          name={direction === 1 ? "plus" : "minus"}
          size={step_().icon}
          color={off() && !flag(props.node(), "disabled") ? withAlpha(colors().muted_foreground, 0.5) : colors().foreground}
        />
      </BaseButton>
    );
  };
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      style={{
        flexDirection: "row",
        alignItems: "center",
        // gpui-component 是 `flex_1`：放在行里占满剩余宽度。
        flexGrow: 1,
        flexShrink: 1,
        minWidth: 0,
        height: height(),
        borderWidth: 1,
        borderColor: colors().input,
        borderRadius: uiTheme().radius.md,
        backgroundColor: colors().background,
        overflow: "hidden",
        opacity: flag(props.node(), "disabled") ? 0.5 : 1,
        ...props.frame.style,
      }}
      focusWithinStyle={{ borderColor: colors().ring }}
    >
      {side(-1)}
      <Editor
        node={props.node}
        color={(props.ink().color as string | undefined) ?? colors().foreground}
        height={height() - 2}
        fontSize={step_().font}
        centered
      />
      {side(1)}
    </View>
  );
}

/** 无样式：三个插槽决定外观，按钮插槽只贡献样式、子元素与读屏名称。 */
function HeadlessNumberInput(props: DrawProps) {
  const slot = (name: string) => props.node().slots[name]?.[0];
  const side = (direction: 1 | -1) => {
    const name = direction === 1 ? "increment_button" : "decrement_button";
    return (
      <BaseButton
        disabled={flag(props.node(), "disabled") || atBound(props.node().props.state as InputState, direction)}
        accessibilityLabel={(slot(name)?.props.accessibility_label as string | undefined) ?? word(direction === 1 ? "increase" : "decrease")}
        onPress={() => step(props.node(), direction)}
        style={(slot(name)?.style ?? {}) as ViewStyle}
        hoverStyle={slot(name)?.hover as ViewStyle | undefined}
        activeStyle={slot(name)?.active as ViewStyle | undefined}
        focusVisibleStyle={focusRing()}
      >
        <Kids of={() => slot(name)?.kids ?? []} ink={() => ({ ...props.ink(), ...(slot(name)?.style.color ? { color: slot(name)!.style.color } : null) })} />
      </BaseButton>
    );
  };
  const right = () => flag(props.node(), "controls_right");
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      style={{ flexDirection: "row", alignItems: "center", flexShrink: 1, ...props.frame.style }}
    >
      <If when={!right()}>{side(-1)}</If>
      <View style={{ flexDirection: "row", flexGrow: 1, flexShrink: 1, minWidth: 0 }}>
        <If when={slot("input")} else={<Editor node={props.node} color={(props.ink().color as string | undefined) ?? colors().foreground} height={28} />}>
          <Draw node={() => slot("input")!} ink={props.ink} />
        </If>
      </View>
      <If when={right()} else={side(1)}>
        <View style={{ flexDirection: "column", flexShrink: 0 }}>
          {side(1)}
          {side(-1)}
        </View>
      </If>
    </View>
  );
}

const disabled = prop("disabled", "NumberInput.disabled", boolean);
const styled = component("component.NumberInput", {
  draw: StyledNumberInput,
  methods: {
    placeholder: prop("placeholder", "NumberInput.placeholder", string),
    accessibility_label: prop("accessibility_label", "NumberInput.accessibility_label", string),
    disabled,
    on_step: listen("on_step"),
    ...refuse("selected", "on_click"),
  },
});
const headless = component("base.NumberInput", { draw: HeadlessNumberInput, methods: { controls_right: record("controls_right") } });

function withState(make: () => Element, value: unknown) {
  const element = make();
  element.node.props.state = stateOf(value, InputState, "NumberInput.new(state)");
  return element;
}

provide("gpui-component", { NumberInput: { new: (state: unknown) => withState(styled, state) } });
provide("gpui-base", { NumberInput: { new: (state: unknown) => withState(headless, state) } });
