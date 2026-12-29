// `Input` / `InputState`（gpui-base 无样式、gpui-component 带外观）与 `InputGroup` 家族。
import { computed, Image, type TextStyle, View, type ViewStyle } from "nsh";
import { Input as BaseInput } from "nsh/base";
import { theme as uiTheme, withAlpha } from "../../ui";
import { resolveAsset } from "../assets";
import { type Element, fill, type Node } from "../element";
import { Kids, Slot } from "../render/draw";
import { call, ownerOf } from "../render/events";
import { inputKeys } from "../render/input_keys";
import { textStyle } from "../render/text";
import { remSize } from "../style";
import { colors } from "../theme";
import { componentSize, StyledButton } from "./button";
import { InputState, type InputOptions } from "./input_state";
import { component, type DrawProps, elementId, listen, type Method, provide, record } from "./registry";

function state(value: unknown, api: string): InputState {
  if (!(value instanceof InputState)) throw new TypeError(`${api} expects an InputState`);
  return value;
}

/** 文本框本体；`chrome` 是外观，元素样式覆盖它。 */
function Field(props: DrawProps & { chrome?: () => TextStyle; rows?: () => number | undefined }) {
  const node = () => props.node();
  const input = () => node().props.state as InputState;
  const text = computed(() => textStyle(props.ink()));
  const keys = inputKeys(node, props.rows?.() !== undefined);
  return (
    <BaseInput
      {...props.frame.events}
      onCompositionChange={keys.onCompositionChange}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      ref={(ref: { focus(): void; blur(): void }) => {
        input().owner = ownerOf(node());
        input().ref = ref as InputState["ref"];
      }}
      value={(node().props.value as string | undefined) ?? input().text()}
      placeholder={(node().props.placeholder as string | undefined) ?? input().placeholder}
      masked={node().props.masked === true || input().masked()}
      disabled={node().props.disabled === true}
      readonly={node().props.readonly === true}
      multiline={props.rows?.() !== undefined}
      submitBehavior={props.rows?.() === undefined ? "submit" : "newline"}
      autoCapitalize="none"
      autoCorrect={false}
      accessibilityLabel={(node().props.accessibility_label as string | undefined) ?? input().placeholder}
      accessibilityState={{ disabled: node().props.disabled === true }}
      onChange={({ value }: { value: string }) => {
        const current = input();
        current.owner = ownerOf(node());
        if (value === current.text()) return;
        current.edit(value);
        current.emit("change");
        if (node().on.on_change) call(node(), "on_change", node().on.on_change!, value);
      }}
      onSubmit={() => {
        input().owner = ownerOf(node());
        input().emit("submit");
      }}
      onFocus={() => {
        keys.onFocus();
        input().owner = ownerOf(node());
        input().emit("focus");
      }}
      onBlur={() => {
        keys.onBlur();
        input().emit("blur");
      }}
      onSelectionChange={({ start, end }: { start: number; end: number }) => input().select(start, end)}
      style={{
        flexShrink: 1,
        minWidth: 0,
        fontSize: text().fontSize as number,
        color: text().color as string,
        placeholderColor: colors().muted_foreground,
        caretColor: colors().primary,
        ...props.chrome?.(),
        ...props.frame.style,
      }}
      focusStyle={props.frame.focusStyle}
      hoverStyle={props.frame.hoverStyle}
    />
  );
}

/** `text_sm`：带外观的输入框与输入组的字号（`sizing.rs` 的 `input_text_size`）。 */
const textSm = () => Math.round(remSize() * 0.875);

const fieldChrome = () => ({
  fontSize: textSm(),
  alignSelf: "stretch" as const,
  height: 32,
  paddingLeft: 10,
  paddingRight: 10,
  borderWidth: 1,
  borderColor: colors().input,
  borderRadius: uiTheme().radius.md,
  backgroundColor: colors().background,
});

function StyledInput(props: DrawProps) {
  return <Field {...props} chrome={fieldChrome} />;
}

const on_change = listen("on_change");

const inputMethods: Record<string, Method> = {
  aria_label: record("accessibility_label", ""),
  accessibility_id: record("accessibility_id", ""),
  disabled: record("disabled"),
  readonly: record("readonly"),
  masked: record("masked"),
  value: record("value", ""),
  placeholder: record("placeholder", ""),
  content_type: record("content_type", ""),
  on_change,
};

const baseInput = component("base.Input", { draw: (props) => <Field {...props} /> });
const styledInput = component("component.Input", { draw: StyledInput, methods: inputMethods });

function withState(make: () => Element, value: unknown, api: string): Element {
  const element = make();
  element.node.props.state = state(value, api);
  return element;
}

/** gpui-component 的 `InputState(placeholder, value)`。 */
function createInputState(placeholder?: unknown, value?: unknown): InputState {
  if (placeholder !== undefined && typeof placeholder !== "string") throw new TypeError("InputState(placeholder) expects a string");
  return new InputState({ placeholder, value: value === undefined ? undefined : String(value) });
}
provide("gpui-base", {
  InputState: { new: (options?: InputOptions) => new InputState(options) },
  Input: { new: (value: unknown) => withState(baseInput, value, "Input.new(state)") },
});
provide("gpui-component", {
  InputState: { new: createInputState },
  Input: { new: (value: unknown) => withState(styledInput, value, "Input.new(state)") },
});

// InputGroup：`input` 占中间，`addon` 按对齐放在前后或上下。
const SIZE_HEIGHT = { xsmall: 24, small: 28, medium: 32, large: 40 } as const;

function InputGroupView(props: DrawProps) {
  const node = () => props.node();
  const addons = (align: string) => (node().slots.addon ?? []).filter((n: Node) => ((n.props.align as string | undefined) ?? "inline-start") === align);
  const height = () => SIZE_HEIGHT[(node().props.size as keyof typeof SIZE_HEIGHT | undefined) ?? "medium"];
  const block = () => addons("block-start").length + addons("block-end").length > 0;
  const ink = computed(() => ({ ...props.ink(), fontSize: textSm() }));
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      accessibilityLabel={node().props.accessibility_label as string | undefined}
      style={{
        flexDirection: "column",
        width: "100%",
        minWidth: 0,
        flexShrink: 0,
        minHeight: height(),
        borderWidth: 1,
        borderColor: node().props.invalid === true ? colors().destructive : colors().input,
        borderRadius: uiTheme().radius.md,
        backgroundColor: node().props.disabled === true ? withAlpha(colors().input, 0.5) : colors().background,
        opacity: node().props.disabled === true ? 0.5 : 1,
        ...props.frame.style,
      }}
      focusWithinStyle={node().props.focus_ring === false ? undefined : { borderColor: colors().ring, boxShadow: `0 0 0 2px ${withAlpha(colors().ring, 0.25)}` }}
    >
      <Kids of={() => addons("block-start")} ink={ink} />
      <View style={{ flexDirection: "row", alignItems: "center", minHeight: height() - 2, columnGap: 4 }}>
        <Kids of={() => addons("inline-start")} ink={ink} />
        <View style={{ flexDirection: "row", alignItems: "center", flexGrow: 1, flexShrink: 1, minWidth: 0 }}>
          <Slot node={props.node} name="input" ink={ink} />
          <Kids of={() => node().kids} ink={ink} />
        </View>
        <Kids of={() => addons("inline-end")} ink={ink} />
      </View>
      <Kids of={() => addons("block-end")} ink={ink} />
    </View>
  );
}

function AddonView(props: DrawProps) {
  const align = () => (props.node().props.align as string | undefined) ?? "inline-start";
  const inline = () => align().startsWith("inline");
  const ink = computed(() => ({ ...props.ink(), color: (props.node().style.color as string | undefined) ?? colors().muted_foreground }));
  return (
    <View
      {...props.frame.events}
      testID={props.frame.testID}
      style={{
        flexDirection: "row",
        alignItems: "center",
        flexShrink: 0,
        columnGap: 8,
        ...(inline() ? (align() === "inline-start" ? { paddingLeft: 6 } : { paddingRight: 6 }) : { paddingLeft: 8, paddingRight: 8, paddingTop: 6, paddingBottom: 6 }),
        ...props.frame.style,
      }}
    >
      <Kids of={() => props.node().kids} ink={ink} />
    </View>
  );
}

function GroupInput(props: DrawProps) {
  return <Field {...props} chrome={() => ({ flexGrow: 1, height: 28, paddingLeft: 6, paddingRight: 6, borderWidth: 0, backgroundColor: "#00000000", fontSize: textSm() })} />;
}

function GroupButton(props: DrawProps) {
  const icon = () => props.node().props.icon as string | undefined;
  return (
    <StyledButton
      {...props}
      icon={icon}
      iconView={(color) => (
        <If when={icon()}>
          {(path) => <Image src={resolveAsset(path())} accessibilityElementsHidden style={{ width: 14, height: 14, flexShrink: 0, tintColor: color() }} />}
        </If>
      )}
    />
  );
}

function GroupText(props: DrawProps) {
  const ink = computed(() => ({ ...props.ink(), color: (props.node().style.color as string | undefined) ?? colors().muted_foreground }));
  return (
    <View testID={props.frame.testID} style={{ flexDirection: "row", alignItems: "center", flexShrink: 0, ...props.frame.style }}>
      <Kids of={() => props.node().kids} ink={ink} />
    </View>
  );
}

const sizeMethod: Method = function (this: Element, value: unknown) {
  this.node.props.size = componentSize(value);
  return this;
};

const group = component("component.InputGroup", {
  draw: InputGroupView,
  methods: {
    input: function (this: Element, element: unknown) {
      fill(this.node, "input", element);
      return this;
    },
    addon: function (this: Element, element: unknown) {
      fill(this.node, "addon", element);
      return this;
    },
    disabled: record("disabled"),
    readonly: record("readonly"),
    invalid: record("invalid"),
    focus_ring: record("focus_ring"),
    aria_label: record("accessibility_label", ""),
    size: sizeMethod,
  },
});
const addon = component("component.InputGroupAddon", {
  draw: AddonView,
  methods: {
    align: function (this: Element, value: unknown) {
      if (value !== "inline-start" && value !== "inline-end" && value !== "block-start" && value !== "block-end")
        throw new TypeError(`align(align) must be inline-start, inline-end, block-start or block-end; got ${JSON.stringify(value)}`);
      this.node.props.align = value;
      return this;
    },
  },
});
const groupInput = component("component.InputGroupInput", { draw: GroupInput, methods: inputMethods });
const groupText = component("component.InputGroupText", { draw: GroupText });

const VARIANTS = ["default", "primary", "secondary", "danger", "warning", "success", "info", "ghost", "link", "text"];
const groupButton = component("component.InputGroupButton", {
  draw: GroupButton,
  methods: {
    label: record("label", ""),
    icon: record("icon", ""),
    aria_label: record("accessibility_label", ""),
    loading: record("loading"),
    disabled: record("disabled"),
    outline: record("outline"),
    size: sizeMethod,
    variant: function (this: Element, value: unknown) {
      if (!VARIANTS.includes(value as string)) throw new TypeError(`variant(variant) must be one of ${VARIANTS.join(", ")}`);
      this.node.props.variant = value;
      return this;
    },
  },
});

provide("gpui-component", {
  InputGroup: { new: (id: unknown) => group(elementId(id)) },
  InputGroupAddon: { new: (id: unknown) => addon(elementId(id)) },
  // 组内按钮默认幽灵样式、紧凑尺寸(`input/group.rs`)。
  InputGroupButton: {
    new: (id: unknown) => {
      const element = groupButton(elementId(id));
      element.node.props.variant = "ghost";
      element.node.props.size = "small";
      return element;
    },
  },
  InputGroupInput: { new: (value: unknown) => withState(groupInput, value, "InputGroupInput.new(state)") },
  InputGroupText: { new: () => groupText() },
});
