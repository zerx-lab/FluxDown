// `Textarea`（gpui-base / gpui-component）与 `InputGroupTextarea`。
import { effect, signal, untracked, View, type ViewStyle } from "nsh";
import { Input as BaseInput } from "nsh/base";
import { theme as uiTheme } from "../../../ui";
import type { Element } from "../../element";
import { Kids } from "../../render/draw";
import { call, ownerOf } from "../../render/events";
import { inputKeys } from "../../render/input_keys";
import { textStyle } from "../../render/text";
import { colors } from "../../theme";
import { component, type DrawProps, listen, type Method, provide } from "../registry";
import { boolean, flag, focusRing, integer, prop, refuse, stateOf, string, textProp } from "./common";
import { type TextareaOptions, TextareaState } from "./textarea_state";

const LINE = 20;
// gpui-component 的 `input_py`（medium）。
const PAD = 8;

interface Chrome {
  /** 边框与底色；`InputGroup` 里由组提供。 */
  bordered: boolean;
  defaultRows: number;
}

/** 多行文本本体；`box` 是外层样式（覆盖默认）。 */
function TextareaField(props: DrawProps & Chrome & { box: () => ViewStyle }) {
  const node = () => props.node();
  const state = () => node().props.state as TextareaState;
  const content = signal(0);
  // 元素上的 `value(...)` / `placeholder(...)` 优先于状态。
  effect(() => {
    const value = textProp(node(), "value");
    if (value !== undefined && value !== untracked(() => state().value())) state().set_value(value);
  });
  const height = () => {
    const grow = (node().props.auto_grow as { min: number; max: number } | undefined) ?? state().grow();
    if (!grow) return ((node().props.rows as number | undefined) ?? state().rows() ?? props.defaultRows) * LINE + 2 * PAD;
    const lines = state().value().split("\n").length * LINE;
    return Math.min(grow.max * LINE, Math.max(grow.min * LINE, content(), lines)) + 2 * PAD;
  };
  const owned = () => {
    const current = state();
    current.owner = ownerOf(node());
    return current;
  };
  const keys = inputKeys(props.node, true);
  return (
    <BaseInput
      {...props.frame.events}
      onCompositionChange={keys.onCompositionChange}
      ref={(ref: { focus(): void; blur(): void }) => {
        owned().ref = ref as TextareaState["ref"];
      }}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      multiline
      value={state().value()}
      placeholder={textProp(node(), "placeholder") ?? state().placeholder}
      disabled={flag(node(), "disabled")}
      readonly={node().props.readonly === true}
      submitBehavior={state().submitOnEnter() ? "submit" : "newline"}
      autoCapitalize="none"
      autoCorrect={false}
      accessibilityLabel={textProp(node(), "accessibility_label") ?? textProp(node(), "placeholder") ?? state().placeholder}
      accessibilityState={{ disabled: flag(node(), "disabled") }}
      onContentSizeChange={({ size }: { size: { height: number } }) => content.set(size.height)}
      onChange={({ value }: { value: string }) => {
        const current = owned();
        const before = current.value();
        if (value === before) return;
        current.edit(value);
        current.emit("change");
        if (node().on.on_change) call(node(), "on_change", node().on.on_change!, value);
        // 回车换行后 gpui 也报 `submit`：这里认“恰好多了一个换行”。
        if (!current.submitOnEnter() && value.length === before.length + 1 && value.replace("\n", "") !== value) {
          const at = [...value].findIndex((char, i) => char !== before[i]);
          if (value[at] === "\n") current.emit("submit", { shift: false });
        }
      }}
      onSubmit={() => {
        if (state().submitOnEnter()) owned().emit("submit", { shift: false });
      }}
      onFocus={() => {
        keys.onFocus();
        owned().emit("focus");
      }}
      onBlur={() => {
        keys.onBlur();
        owned().emit("blur");
      }}
      onSelectionChange={({ start, end }: { start: number; end: number }) => state().select(start, end)}
      style={{
        flexShrink: 0,
        minWidth: 0,
        height: height(),
        paddingTop: PAD,
        paddingBottom: PAD,
        paddingLeft: 10,
        paddingRight: 10,
        fontSize: 14,
        lineHeight: LINE,
        color: (textStyle(props.ink()).color as string | undefined) ?? colors().foreground,
        placeholderColor: colors().muted_foreground,
        caretColor: colors().primary,
        opacity: flag(node(), "disabled") ? 0.5 : 1,
        ...(props.bordered
          ? { borderWidth: 1, borderColor: colors().input, borderRadius: uiTheme().radius.md, backgroundColor: colors().background }
          : { borderWidth: 0, backgroundColor: "#00000000" }),
        ...props.box(),
      }}
      focusStyle={props.bordered ? { borderColor: colors().ring, ...focusRing(), ...props.frame.focusStyle } : props.frame.focusStyle}
      hoverStyle={props.frame.hoverStyle}
    />
  );
}

function StyledTextarea(props: DrawProps) {
  const bare = () => props.node().props.appearance === false || props.node().props.bordered === false;
  return (
    <TextareaField
      {...props}
      bordered={!bare()}
      defaultRows={2}
      box={() => ({ width: "100%", ...props.frame.style })}
    />
  );
}

function GroupTextarea(props: DrawProps) {
  return <TextareaField {...props} bordered={false} defaultRows={2} box={() => ({ flexGrow: 1, ...props.frame.style })} />;
}

/** 无样式：元素样式画在外框上，文本框铺满。默认一行。 */
function HeadlessTextarea(props: DrawProps) {
  const state = () => props.node().props.state as TextareaState;
  return (
    <View
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      onPress={() => state().focus()}
      focusable={false}
      style={{ flexDirection: "row", alignItems: "flex-start", alignSelf: "stretch", flexShrink: 1, ...props.frame.style }}
      hoverStyle={props.frame.hoverStyle}
      activeStyle={props.frame.activeStyle}
    >
      <TextareaField {...props} frame={{ ...bareFrame, events: {} }} bordered={false} defaultRows={1} box={() => ({ flexGrow: 1, flexShrink: 1 })} />
      <Kids of={() => props.node().kids} ink={props.ink} />
    </View>
  );
}

const bareFrame = { style: {}, hoverStyle: undefined, activeStyle: undefined, focusStyle: undefined, testID: undefined, tooltip: undefined };

const tokens: Record<string, Method> = {
  // 行内标记不能渲染：文字原样显示，回调登记但不会触发。
  token: listen("token"),
  on_token_click: listen("on_token_click"),
  on_token_hover: listen("on_token_hover"),
};

const shared: Record<string, Method> = {
  disabled: prop("disabled", "Textarea.disabled", boolean),
  readonly: prop("readonly", "Textarea.readonly", boolean),
  aria_label: prop("accessibility_label", "Textarea.aria_label", string),
  on_change: listen("on_change"),
  ...tokens,
  ...refuse("selected", "on_click"),
};

const styled = component("component.Textarea", {
  draw: StyledTextarea,
  methods: {
    ...shared,
    appearance: prop("appearance", "Textarea.appearance", boolean),
    bordered: prop("bordered", "Textarea.bordered", boolean),
  },
});
const grouped = component("component.InputGroupTextarea", {
  draw: GroupTextarea,
  methods: {
    ...shared,
    accessibility_id: prop("accessibility_id", "InputGroupTextarea.accessibility_id", string),
    value: prop("value", "InputGroupTextarea.value", string),
    placeholder: prop("placeholder", "InputGroupTextarea.placeholder", string),
    rows: prop("rows", "InputGroupTextarea.rows", integer),
    auto_grow: function (this: Element, min: unknown, max: unknown) {
      const rows = { min: integer(min, "InputGroupTextarea.auto_grow"), max: integer(max, "InputGroupTextarea.auto_grow") };
      if (rows.max < rows.min) throw new TypeError("InputGroupTextarea.auto_grow needs min_rows <= max_rows");
      this.node.props.auto_grow = rows;
      return this;
    } as Method,
  },
});
const headless = component("base.Textarea", { draw: HeadlessTextarea, methods: tokens });

function withState(make: typeof styled, value: unknown, api: string) {
  const element = make();
  element.node.props.state = stateOf(value, TextareaState, api);
  return element;
}

provide("gpui-component", {
  TextareaState: {
    new: (initial?: unknown) =>
      new TextareaState({ value: initial === undefined || initial === null ? undefined : string(initial, "TextareaState(initial_value)") }),
  },
  Textarea: { new: (state: unknown) => withState(styled, state, "Textarea.new(state)") },
  InputGroupTextarea: { new: (state: unknown) => withState(grouped, state, "InputGroupTextarea.new(state)") },
});
provide("gpui-base", {
  TextareaState: { new: (options?: TextareaOptions) => new TextareaState(options) },
  Textarea: { new: (state: unknown) => withState(headless, state, "Textarea.new(state)") },
});
