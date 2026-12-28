// `OtpState` / `OtpInput`：格子、光标与粘贴交给 `nsh/base` 的 OtpInput。
import { signal } from "nsh";
import { OtpInput as BaseOtpInput, type OtpInputRef } from "nsh/base";
import { theme as uiTheme, withAlpha } from "../../../ui";
import type { Listener, Node } from "../../element";
import { ownerOf } from "../../render/events";
import { inputKeys } from "../../render/input_keys";
import { splitStyle, textStyle } from "../../render/text";
import type { Style } from "../../style";
import { colors } from "../../theme";
import { component, type DrawProps, provide } from "../registry";
import { boolean, clickThrough, flag, integer, prop, refuse, RetainedState, sizeOf, stateOf } from "./common";

type OtpEvent = "change" | "complete" | "focus" | "blur";

export class OtpState extends RetainedState<OtpEvent> {
  private readonly digits = signal("");
  private readonly hidden = signal(false);
  private ref: OtpInputRef | undefined;
  private pendingFocus = false;

  constructor(
    private readonly length: number,
    options: { value?: string; masked?: boolean } = {},
  ) {
    super("OtpState", ["change", "complete", "focus", "blur"]);
    this.digits.set(options.value ?? "");
    this.hidden.set(options.masked === true);
  }

  value(): string {
    this.live();
    return this.digits();
  }
  /** 脚本赋值不过滤：超出长度的部分只保存不显示。 */
  set_value(next: string): void {
    this.live();
    if (typeof next !== "string") throw new TypeError("set_value(next) expects a string");
    this.digits.set(next);
  }
  len(): number {
    this.live();
    return this.length;
  }
  is_masked(): boolean {
    this.live();
    return this.hidden();
  }
  set_masked(masked: boolean): void {
    this.live();
    this.hidden.set(boolean(masked, "set_masked(masked)"));
  }
  focus(): void {
    this.live();
    if (this.ref) this.ref.focus();
    else this.pendingFocus = true;
  }
  on(event: OtpEvent, handler: Listener): boolean {
    return this.subscribe(event, handler);
  }

  attach(ref: OtpInputRef): void {
    this.ref = ref;
    if (this.pendingFocus) {
      this.pendingFocus = false;
      ref.focus();
    }
  }
  typed(value: string): void {
    if (value === this.digits()) return;
    this.digits.set(value);
    this.dispatch("change", {});
    if (value.length === this.length) this.dispatch("complete", {});
  }
  focused(event: "focus" | "blur"): void {
    this.dispatch(event, {});
  }
}

const CELL = { xsmall: 24, small: 24, medium: 32, large: 44 } as const;

/** `cell_active_style` 只能用类名变体表达，支持颜色与边框宽度。 */
function activeClass(style: Style | undefined): string | undefined {
  if (!style) return;
  const classes: string[] = [];
  if (typeof style.borderColor === "string") classes.push(`focus:border-[${style.borderColor}]`);
  if (typeof style.backgroundColor === "string") classes.push(`focus:bg-[${style.backgroundColor}]`);
  if (typeof style.color === "string") classes.push(`focus:text-[${style.color}]`);
  if (typeof style.borderTopWidth === "number") classes.push(`focus:border-[${style.borderTopWidth}px]`);
  return classes.join(" ") || undefined;
}

/** 有激活样式覆盖的颜色改由类名给出，否则内联样式会盖住变体。 */
function cellBase(style: Style, active: Style | undefined): { style: Style; class: string } {
  const out = { ...style };
  const classes = ["items-center justify-center"];
  if (typeof out.borderColor === "string" && active?.borderColor) {
    classes.push(`border-[${out.borderColor}]`);
    delete out.borderColor;
  }
  if (typeof out.backgroundColor === "string" && active?.backgroundColor) {
    classes.push(`bg-[${out.backgroundColor}]`);
    delete out.backgroundColor;
  }
  return { style: out, class: classes.join(" ") };
}

function shared(props: DrawProps) {
  const state = () => props.node().props.state as OtpState;
  const owned = (node: Node) => {
    const current = state();
    current.owner = ownerOf(node);
    return current;
  };
  // 原生验证码框只吃数字与退格，其余按键照常到祖先与快捷键。
  const keys = inputKeys(props.node, false, { full: () => state().value().length >= state().len() });
  return {
    state,
    ref: (ref: OtpInputRef) => owned(props.node()).attach(ref),
    onChange: ({ value }: { value: string }) => owned(props.node()).typed(value),
    onFocus: () => {
      keys.onFocus();
      owned(props.node()).focused("focus");
    },
    onBlur: () => {
      keys.onBlur();
      owned(props.node()).focused("blur");
    },
    onCompositionChange: keys.onCompositionChange,
    onMouseUp: (e: Parameters<typeof clickThrough>[1]) => clickThrough(props.node(), e),
  };
}

function OtpView(props: DrawProps) {
  const { state, ref, onChange, ...input } = shared(props);
  const size = () => CELL[sizeOf(props.node())];
  return (
    <BaseOtpInput
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      ref={ref}
      length={state().len()}
      value={state().value()}
      masked={state().is_masked()}
      disabled={flag(props.node(), "disabled")}
      groups={Math.min((props.node().props.groups as number | undefined) ?? 2, state().len())}
      accessibilityLabel="OTP"
      onChange={onChange}
      {...input}
      style={{ flexDirection: "row", flexWrap: "wrap", columnGap: 20, rowGap: 8, flexShrink: 1, opacity: flag(props.node(), "disabled") ? 0.5 : 1, ...props.frame.style }}
      groupStyle={{ flexDirection: "row", columnGap: 4 }}
      cellClass="items-center justify-center border border-input focus:border-ring"
      cellStyle={{
        width: size(),
        height: size(),
        borderRadius: uiTheme().radius.md,
        backgroundColor: colors().background,
        color: colors().foreground,
        fontSize: size() >= 44 ? 18 : 14,
        textAlign: "center",
      }}
      caretStyle={{ width: 1, height: size() / 2, backgroundColor: colors().primary }}
    />
  );
}

/** 无样式：外观全部来自脚本的 `cell_style` / `cell_active_style` / `caret_style`。 */
function HeadlessOtp(props: DrawProps) {
  const { state, ref, onChange, ...input } = shared(props);
  const parts = () => props.node().parts;
  const cell = () => splitStyle(parts()?.cell_style);
  const base = () => cellBase({ ...cell().box, ...textStyle({ ...props.ink(), ...cell().text }) }, parts()?.cell_active_style);
  return (
    <BaseOtpInput
      testID={props.frame.testID}
      tooltip={props.frame.tooltip}
      ref={ref}
      length={state().len()}
      value={state().value()}
      masked={state().is_masked()}
      disabled={flag(props.node(), "disabled")}
      accessibilityLabel="OTP"
      onChange={onChange}
      {...input}
      style={{ flexDirection: "row", flexShrink: 1, ...props.frame.style }}
      cellClass={[base().class, activeClass(parts()?.cell_active_style)].filter(Boolean).join(" ")}
      cellStyle={base().style}
      caretStyle={(parts()?.caret_style ?? { width: 1, height: 16, backgroundColor: withAlpha(colors().foreground, 0.8) }) as Style}
    />
  );
}

const otp = component("component.OtpInput", {
  draw: OtpView,
  methods: {
    groups: prop("groups", "OtpInput.groups", integer),
    disabled: prop("disabled", "OtpInput.disabled", boolean),
    ...refuse("selected", "on_click"),
  },
});
const baseOtp = component("base.OtpInput", { draw: HeadlessOtp });

function withState(make: typeof otp, value: unknown) {
  const element = make();
  element.node.props.state = stateOf(value, OtpState, "OtpInput.new(state)");
  return element;
}

provide("gpui-component", {
  OtpState: { new: (length: unknown) => new OtpState(integer(length, "OtpState")) },
  OtpInput: { new: (state: unknown) => withState(otp, state) },
});
provide("gpui-base", {
  OtpState: {
    new: (length: unknown, options?: { value?: string; masked?: boolean }) => {
      if (typeof length !== "number" || !Number.isInteger(length) || length < 1 || length > 64)
        throw new TypeError("OtpState.new(length) expects a whole number between 1 and 64");
      return new OtpState(length, options);
    },
  },
  OtpInput: { new: (state: unknown) => withState(baseOtp, state) },
});
