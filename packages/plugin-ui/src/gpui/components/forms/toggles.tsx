// `Checkbox` / `Switch` / `Toggle` / `ToggleGroup`：gpui-component 带外观，gpui-base 只给行为。
import { Text, type ViewStyle } from "nsh";
import { Checkbox as BaseCheckbox, Switch as BaseSwitch, Toggle as BaseToggle, ToggleGroup as BaseToggleGroup } from "nsh/base";
import { theme as uiTheme, withAlpha } from "../../../ui";
import { Kids } from "../../render/draw";
import { pointerPress, PressLayer } from "../../render/press";
import { textStyle } from "../../render/text";
import { colors } from "../../theme";
import { component, type DrawProps, elementId, listen, provide, record } from "../registry";
import { accessibleName, change, flag, focusRing, refuse, sizeMethod, sizeOf, textProp } from "./common";
import { Glyph } from "./glyph";

// 尺寸同 gpui-component 的 checkbox.rs / switch.rs / button/toggle.rs。
const BOX = {
  xsmall: { box: 12, mark: 8, font: 12 },
  small: { box: 14, mark: 10, font: 14 },
  medium: { box: 16, mark: 12, font: 14 },
  large: { box: 18, mark: 14, font: 16 },
} as const;
const TRACK = {
  xsmall: { width: 28, height: 16, thumb: 12, slide: "checked:translate-x-3", font: 12 },
  small: { width: 28, height: 16, thumb: 12, slide: "checked:translate-x-3", font: 14 },
  medium: { width: 36, height: 20, thumb: 16, slide: "checked:translate-x-4", font: 14 },
  large: { width: 44, height: 24, thumb: 20, slide: "checked:translate-x-5", font: 16 },
} as const;
const TOGGLE = {
  xsmall: { height: 20, padding: 2, font: 12 },
  small: { height: 24, padding: 4, font: 14 },
  medium: { height: 32, padding: 8, font: 14 },
  large: { height: 36, padding: 12, font: 16 },
} as const;

const row: ViewStyle = {
  flexDirection: "row",
  alignItems: "center",
  columnGap: 8,
  flexShrink: 1,
  minWidth: 0,
};

/** 控件后面的文字与子元素；`muted` 时（禁用）文字变淡，控件本体另行处理。 */
function Caption(props: DrawProps & { font: number; muted?: boolean }) {
  const ink = () => ({ ...props.ink(), ...(props.muted ? { color: colors().muted_foreground } : null) });
  return (
    <>
      <If when={textProp(props.node(), "label") !== undefined}>
        <Text style={textStyle({ ...ink(), fontSize: props.font, lineHeight: Math.round(props.font * 1.25), flexShrink: 1 }) as ViewStyle}>
          {textProp(props.node(), "label")}
        </Text>
      </If>
      <Kids of={() => props.node().kids} ink={ink} />
    </>
  );
}

function CheckboxView(props: DrawProps) {
  const size = () => BOX[sizeOf(props.node())];
  const checked = () => flag(props.node(), "checked");
  const disabled = () => flag(props.node(), "disabled");
  const press = pointerPress(props.node);
  const faded = (color: string) => (disabled() ? withAlpha(color, 0.5) : color);
  return (
    <BaseCheckbox
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      checked={checked()}
      disabled={disabled()}
      accessibilityLabel={accessibleName(props.node())}
      onChange={({ checked: next }) => press.activate(() => change(props.node(), next))}
      style={{ ...row, ...props.frame.style }}
      hoverStyle={props.frame.hoverStyle}
      activeStyle={props.frame.activeStyle}
      focusVisibleStyle={{ borderRadius: uiTheme().radius.sm, ...focusRing() }}
      indicatorStyle={{
        width: size().box,
        height: size().box,
        flexShrink: 0,
        alignItems: "center",
        justifyContent: "center",
        borderRadius: Math.min(uiTheme().radius.sm, 4),
        borderWidth: 1,
        borderColor: faded(checked() ? colors().primary : colors().muted_foreground),
        backgroundColor: checked() ? faded(colors().primary) : colors().background,
      }}
      indicator={
        <If when={checked()}>
          <Glyph name="check" size={size().mark} color={faded(colors().primary_foreground)} />
        </If>
      }
    >
      <Caption {...props} font={size().font} muted={disabled()} />
      {/* 原生指针按下不移动焦点（含禁用时）。 */}
      <PressLayer node={props.node} keepFocus press={press} />
    </BaseCheckbox>
  );
}

function SwitchView(props: DrawProps) {
  const size = () => TRACK[sizeOf(props.node())];
  const checked = () => flag(props.node(), "checked");
  const disabled = () => flag(props.node(), "disabled");
  const press = pointerPress(props.node);
  return (
    <BaseSwitch
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      checked={checked()}
      disabled={disabled()}
      accessibilityLabel={accessibleName(props.node())}
      onChange={({ checked: next }) => press.activate(() => change(props.node(), next))}
      style={{ ...row, ...props.frame.style }}
      hoverStyle={props.frame.hoverStyle}
      activeStyle={props.frame.activeStyle}
      focusVisibleStyle={{ borderRadius: uiTheme().radius.sm, ...focusRing() }}
      trackStyle={{
        width: size().width,
        height: size().height,
        padding: 2,
        flexShrink: 0,
        borderRadius: 9999,
        backgroundColor: checked() ? colors().primary : withAlpha(colors().muted_foreground, 0.4),
        opacity: disabled() ? 0.5 : 1,
      }}
      thumbClass={`transition-transform duration-150 motion-reduce:transition-none ${size().slide}`}
      thumbStyle={{ width: size().thumb, height: size().thumb, borderRadius: 9999, backgroundColor: colors().background }}
    >
      <Caption {...props} font={size().font} muted={disabled()} />
      <PressLayer node={props.node} swallow={disabled()} press={press} />
    </BaseSwitch>
  );
}

function ToggleView(props: DrawProps) {
  const size = () => TOGGLE[sizeOf(props.node())];
  const pressed = () => flag(props.node(), "checked");
  const disabled = () => flag(props.node(), "disabled");
  const ink = () => ({ ...props.ink(), color: (props.node().style.color as string | undefined) ?? colors().foreground });
  const press = pointerPress(props.node);
  return (
    <BaseToggle
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      pressed={pressed()}
      disabled={disabled()}
      accessibilityLabel={accessibleName(props.node())}
      onChange={({ pressed: next }) => press.activate(() => change(props.node(), next))}
      style={{
        flexDirection: "row",
        alignItems: "center",
        justifyContent: "center",
        flexShrink: 0,
        opacity: disabled() ? 0.5 : 1,
        height: size().height,
        minWidth: size().height,
        paddingLeft: size().padding,
        paddingRight: size().padding,
        borderRadius: uiTheme().radius.md,
        borderWidth: flag(props.node(), "outline") ? 1 : 0,
        borderColor: colors().border,
        backgroundColor: pressed() ? colors().accent : flag(props.node(), "outline") ? colors().background : "#00000000",
        ...props.frame.style,
      }}
      hoverStyle={disabled() || pressed() ? props.frame.hoverStyle : ({ backgroundColor: colors().accent, ...props.frame.hoverStyle } as ViewStyle)}
      activeStyle={props.frame.activeStyle}
      focusVisibleStyle={focusRing()}
    >
      <Caption {...props} ink={ink} font={size().font} />
      <PressLayer node={props.node} swallow={disabled()} press={press} />
    </BaseToggle>
  );
}

const onChange = listen("on_change");
const stateful = {
  label: record("label", ""),
  size: sizeMethod,
  on_change: onChange,
  ...refuse("selected", "on_click"),
};
const checkbox = component("component.Checkbox", { draw: CheckboxView, methods: stateful });
const toggleSwitch = component("component.Switch", { draw: SwitchView, methods: stateful });
const toggle = component("component.Toggle", { draw: ToggleView, methods: { ...stateful, outline: record("outline") } });

provide("gpui-component", {
  Checkbox: { new: (id: unknown) => checkbox(elementId(id)) },
  Switch: { new: (id: unknown) => toggleSwitch(elementId(id)) },
  Toggle: { new: (id: unknown) => toggle(elementId(id)) },
});

function HeadlessCheckbox(props: DrawProps) {
  const press = pointerPress(props.node);
  return (
    <BaseCheckbox
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      checked={flag(props.node(), "checked")}
      indeterminate={flag(props.node(), "indeterminate")}
      disabled={flag(props.node(), "disabled")}
      accessibilityLabel={accessibleName(props.node())}
      onChange={({ checked }) => press.activate(() => change(props.node(), checked))}
      style={{ flexShrink: 1, ...props.frame.style }}
      hoverStyle={props.frame.hoverStyle}
      activeStyle={props.frame.activeStyle}
      focusStyle={props.frame.focusStyle}
    >
      <Kids of={() => props.node().kids} ink={props.ink} />
      <PressLayer node={props.node} press={press} />
    </BaseCheckbox>
  );
}

function HeadlessSwitch(props: DrawProps) {
  const press = pointerPress(props.node);
  return (
    <BaseSwitch
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      checked={flag(props.node(), "checked")}
      disabled={flag(props.node(), "disabled")}
      accessibilityLabel={accessibleName(props.node())}
      onChange={({ checked }) => press.activate(() => change(props.node(), checked))}
      style={{ flexShrink: 1, ...props.frame.style }}
      hoverStyle={props.frame.hoverStyle}
      activeStyle={props.frame.activeStyle}
    >
      <Kids of={() => props.node().kids} ink={props.ink} />
      <PressLayer node={props.node} swallow={flag(props.node(), "disabled")} press={press} />
    </BaseSwitch>
  );
}

function HeadlessToggle(props: DrawProps) {
  const press = pointerPress(props.node);
  return (
    <BaseToggle
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      pressed={flag(props.node(), "pressed")}
      disabled={flag(props.node(), "disabled")}
      accessibilityLabel={accessibleName(props.node())}
      onChange={({ pressed }) => press.activate(() => change(props.node(), pressed))}
      style={{ flexShrink: 1, ...props.frame.style }}
      hoverStyle={props.frame.hoverStyle}
      activeStyle={props.frame.activeStyle}
      focusStyle={props.frame.focusStyle}
    >
      <Kids of={() => props.node().kids} ink={props.ink} />
      <PressLayer node={props.node} swallow={flag(props.node(), "disabled")} press={press} />
    </BaseToggle>
  );
}

function HeadlessToggleGroup(props: DrawProps) {
  return (
    <BaseToggleGroup
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      axis={(props.node().props.axis as "horizontal" | "vertical" | undefined) ?? "horizontal"}
      disabled={flag(props.node(), "disabled")}
      style={{ flexShrink: 1, ...props.frame.style }}
      hoverStyle={props.frame.hoverStyle}
    >
      <Kids of={() => props.node().kids} ink={props.ink} />
    </BaseToggleGroup>
  );
}

const baseCheckbox = component("base.Checkbox", { draw: HeadlessCheckbox });
const baseSwitch = component("base.Switch", { draw: HeadlessSwitch });
const baseToggle = component("base.Toggle", { draw: HeadlessToggle });
const baseToggleGroup = component("base.ToggleGroup", { draw: HeadlessToggleGroup });

provide("gpui-base", {
  Checkbox: { new: (id: unknown) => baseCheckbox(elementId(id)) },
  Switch: { new: (id: unknown) => baseSwitch(elementId(id)) },
  Toggle: { new: (id: unknown) => baseToggle(elementId(id)) },
  ToggleGroup: { new: (id: unknown) => baseToggleGroup(elementId(id)) },
});
