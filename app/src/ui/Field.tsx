// 文字输入：单行、搜索、多行。
import type { InputRef, JSX, ViewRef } from "nsh";
import { effect, fontScale, signal, untracked, View } from "nsh";
import { Input } from "nsh/base";
import { IconButton } from "./Button";
import { FieldFrame, type FieldFrameProps, InputBox } from "./FieldFrame";
import { Icon } from "./Icon";
import type { IconName } from "./icons.gen";
import { uiStrings } from "./strings";
import { Text } from "./Text";

/** 输入内容的类型：决定键盘；除 `text` 外都关闭自动大写与纠错。 */
export type FieldKind = "text" | "search" | "url" | "email" | "code" | "number" | "decimal" | "phone";

export interface FieldProps extends FieldFrameProps {
  value: string;
  onChange: (value: string) => void;
  placeholder?: string;
  /** 默认 `text`；路径、密钥、命令用 `code`（等宽字体）。 */
  kind?: FieldKind;
  /** 密码、令牌：默认遮住，尾部有显示开关。 */
  secret?: boolean;
  icon?: IconName;
  /** 有内容时尾部显示清除按钮。 */
  clearable?: boolean;
  /** 尾部的控件（粘贴、扫码等 `IconButton`）。 */
  trailing?: JSX.Element;
  disabled?: boolean;
  /** 可选中复制，不能改。 */
  readOnly?: boolean;
  autoFocus?: boolean;
  /** 获得焦点时全选已有文字，直接输入就替换，如地址栏。 */
  selectOnFocus?: boolean;
  maxLength?: number;
  autoComplete?: "username" | "current-password" | "new-password" | "email" | "url" | "off";
  returnKey?: "done" | "next" | "go" | "search" | "send";
  onSubmit?: () => void;
  onFocus?: () => void;
  onBlur?: () => void;
  ref?: (input: InputRef) => void;
  testID?: string;
}

const KEYBOARDS = {
  text: "default",
  search: "default",
  url: "url",
  email: "email-address",
  code: "default",
  number: "number-pad",
  decimal: "decimal-pad",
  phone: "phone-pad",
} as const;

const literal = (props: { kind?: FieldKind; secret?: boolean }) => props.secret === true || (props.kind ?? "text") !== "text";

const INPUT = "min-w-0 flex-1 text-body text-foreground placeholder:text-muted-foreground caret-primary";

/**
 * 拼音还没上屏时，系统先不显示从外面给的新值，清空、粘贴之后输入框里会留着旧文字。
 * 值不是用户刚输入的那个时结束组合，让显示与表单一致。返回的函数要在 `onChange` 里先调用。
 */
function useOutsideValue(value: () => string, input: () => InputRef | undefined): (typed: string) => void {
  let shown = untracked(value);
  effect(() => {
    const next = value();
    if (next === shown) return;
    shown = next;
    input()?.commitComposition();
  });
  return (typed) => {
    shown = typed;
  };
}

export function Field(props: FieldProps): JSX.Element {
  const revealed = signal(false);
  const line = signal<ViewRef | null>(null);
  let input: InputRef | undefined;
  const typing = useOutsideValue(
    () => props.value,
    () => input,
  );
  return (
    <FieldFrame
      label={props.label}
      hideLabel={props.hideLabel}
      hint={props.hint}
      error={props.error}
      describe={(view) => line.set(view)}
      content={props.value}
      locked={props.disabled || props.readOnly}
    >
      <SingleLine error={props.error} disabled={props.disabled} icon={props.icon}>
        <Input
          ref={(node) => {
            input = node;
            props.ref?.(node);
          }}
          value={props.value}
          onChange={({ value }) => {
            typing(value);
            props.onChange(value);
          }}
          placeholder={props.placeholder}
          masked={props.secret === true && !revealed()}
          keyboardType={KEYBOARDS[props.kind ?? "text"]}
          autoCapitalize={literal(props) ? "none" : "sentences"}
          autoCorrect={!literal(props)}
          autoComplete={props.autoComplete}
          autoFocus={props.autoFocus}
          selectTextOnFocus={props.selectOnFocus}
          maxLength={props.maxLength}
          readonly={props.readOnly}
          disabled={props.disabled}
          returnKeyType={props.returnKey ?? "done"}
          onSubmit={() => props.onSubmit?.()}
          onFocus={() => props.onFocus?.()}
          onBlur={() => props.onBlur?.()}
          accessibilityLabel={props.label}
          accessibilityDescribedBy={line()}
          accessibilityState={{ invalid: Boolean(props.error) }}
          testID={props.testID}
          class={`${INPUT} self-stretch py-3 ${props.kind === "code" && props.value !== "" ? "font-mono" : ""}`}
        />
        <If when={props.clearable && props.value !== "" && !props.disabled && !props.readOnly}>
          <IconButton
            icon="x"
            tone="muted"
            label={`${uiStrings().clear} ${props.label}`}
            onPress={() => {
              props.onChange("");
              input?.focus();
            }}
          />
        </If>
        <If when={props.secret}>
          <IconButton
            icon={revealed() ? "eye-off" : "eye"}
            tone="muted"
            label={revealed() ? uiStrings().hideSecret : uiStrings().showSecret}
            onPress={() => revealed.update((shown) => !shown)}
          />
        </If>
        {props.trailing}
      </SingleLine>
    </FieldFrame>
  );
}

function SingleLine(props: { error?: string | null; disabled?: boolean; icon?: IconName; children: JSX.Element }): JSX.Element {
  return (
    <InputBox class="items-center pl-3" error={props.error} disabled={props.disabled}>
      <If when={props.icon}>
        {(name) => <Icon name={name()} size={20} tone="muted" class="mr-2" />}
      </If>
      {props.children}
    </InputBox>
  );
}

export interface SearchFieldProps {
  value: string;
  onChange: (value: string) => void;
  /** 占位与读屏名称，默认「搜索」。 */
  placeholder?: string;
  autoFocus?: boolean;
  onSubmit?: () => void;
  ref?: (input: InputRef) => void;
  testID?: string;
}

export function SearchField(props: SearchFieldProps): JSX.Element {
  return (
    <Field
      label={props.placeholder ?? uiStrings().search}
      hideLabel
      placeholder={props.placeholder ?? uiStrings().search}
      value={props.value}
      onChange={props.onChange}
      kind="search"
      icon="search"
      clearable
      autoFocus={props.autoFocus}
      returnKey="search"
      onSubmit={props.onSubmit}
      ref={props.ref}
      testID={props.testID}
    />
  );
}

export interface TextAreaProps extends FieldFrameProps {
  value: string;
  onChange: (value: string) => void;
  placeholder?: string;
  /** 默认 `text`；请求头等用 `code`；链接清单用 `links`，等宽字加网址键盘，标点不会变成全角。 */
  kind?: "text" | "code" | "links";
  /** 最少显示的行数，默认 3。 */
  rows?: number;
  /** 内容更多时最多增高到的行数，默认 10，再多在框内滚动。两者都按标准字号计。 */
  maxRows?: number;
  /** 叠在右下角的控件（粘贴等）。 */
  trailing?: JSX.Element;
  /**
   * 给出说明时先遮住内容，只写这句说明；按下显示才出现、才能改，读屏也一样。
   * 要在打开时定好：跟着输入变的话，用户正在写的内容会中途被遮住。
   */
  conceal?: string;
  disabled?: boolean;
  readOnly?: boolean;
  autoFocus?: boolean;
  onFocus?: () => void;
  onBlur?: () => void;
  ref?: (input: InputRef) => void;
  testID?: string;
}

const LINE = 22;

/** 若干行文字连同上下留白的高度。行高随系统字号变，不然大字号时最后一行会被切掉半截。 */
const heightOf = (rows: number) => rows * LINE * fontScale() + 24;

export function TextArea(props: TextAreaProps): JSX.Element {
  const line = signal<ViewRef | null>(null);
  const revealed = signal(false);
  const plain = () => (props.kind ?? "text") === "text";
  let input: InputRef | undefined;
  const typing = useOutsideValue(
    () => props.value,
    () => input,
  );
  const minHeight = () => heightOf(props.rows ?? 3);
  return (
    <FieldFrame
      label={props.label}
      hideLabel={props.hideLabel}
      hint={props.hint}
      error={props.error}
      describe={(view) => line.set(view)}
      content={props.value}
      locked={props.disabled || props.readOnly}
    >
      <InputBox class="items-end" error={props.error} disabled={props.disabled}>
        <If
          when={props.conceal === undefined || revealed()}
          else={
            <View
              class="min-w-0 flex-1 justify-center px-3 py-3"
              style={{ minHeight: minHeight() }}
              accessible
              accessibilityLabel={`${props.label}, ${props.conceal}`}
            >
              <Text tone="muted">{props.conceal}</Text>
            </View>
          }
        >
          <Input
            ref={(node) => {
              input = node;
              props.ref?.(node);
            }}
            multiline
            value={props.value}
            onChange={({ value }) => {
              typing(value);
              props.onChange(value);
            }}
            placeholder={props.placeholder}
            keyboardType={props.kind === "links" ? "url" : "default"}
            autoCapitalize={plain() ? "sentences" : "none"}
            autoCorrect={plain()}
            autoFocus={props.autoFocus}
            readonly={props.readOnly}
            disabled={props.disabled}
            onFocus={() => props.onFocus?.()}
            onBlur={() => props.onBlur?.()}
            accessibilityLabel={props.label}
            accessibilityDescribedBy={line()}
            accessibilityState={{ invalid: Boolean(props.error) }}
            testID={props.testID}
            class={`${INPUT} px-3 py-3 ${plain() || props.value === "" ? "" : "font-mono"}`}
            style={{ minHeight: minHeight(), maxHeight: heightOf(props.maxRows ?? 10) }}
          />
        </If>
        <If when={props.conceal !== undefined}>
          <IconButton
            icon={revealed() ? "eye-off" : "eye"}
            tone="muted"
            label={`${revealed() ? uiStrings().hideSecret : uiStrings().showSecret} ${props.label}`}
            onPress={() => revealed.update((shown) => !shown)}
          />
        </If>
        {props.trailing}
      </InputBox>
    </FieldFrame>
  );
}
