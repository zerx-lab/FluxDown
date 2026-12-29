// 单行与多行输入。值受控，焦点与回车事件交给调用方。
import { Input as BaseInput } from "nsh/base";
import { controlHeight } from "./responsive";
import { theme, withAlpha } from "./theme";

export function Input(props: {
  value: string;
  onChange: (value: string) => void;
  onFocus?: () => void;
  onBlur?: () => void;
  /** 单行回车；不传表示回车不提交。 */
  onSubmit?: () => void;
  placeholder?: string;
  masked?: boolean;
  numeric?: boolean;
  disabled?: boolean;
  /** 多行输入的可见行数；不传为单行。 */
  rows?: number;
  accessibilityLabel: string;
  testID?: string;
}) {
  const height = () =>
    props.rows === undefined ? controlHeight() : props.rows * theme().text.sm.lineHeight + theme().space.sm * 2 + 2;
  return (
    <BaseInput
      testID={props.testID}
      value={props.value}
      placeholder={props.placeholder}
      masked={props.masked}
      keyboardType={props.numeric ? "decimal-pad" : undefined}
      multiline={props.rows !== undefined}
      submitBehavior={props.rows === undefined ? "submit" : "newline"}
      autoCapitalize="none"
      autoCorrect={false}
      disabled={props.disabled}
      accessibilityLabel={props.accessibilityLabel}
      accessibilityState={{ disabled: props.disabled === true }}
      onChange={({ value }) => props.onChange(value)}
      onFocus={() => props.onFocus?.()}
      onBlur={() => props.onBlur?.()}
      onSubmit={() => props.onSubmit?.()}
      style={{
        alignSelf: "stretch",
        minWidth: 0,
        height: height(),
        paddingLeft: theme().space.sm,
        paddingRight: theme().space.sm,
        paddingTop: props.rows === undefined ? 0 : theme().space.sm,
        paddingBottom: props.rows === undefined ? 0 : theme().space.sm,
        borderWidth: 1,
        borderColor: theme().color.input,
        borderRadius: theme().radius.md,
        backgroundColor: theme().color.background,
        opacity: props.disabled ? 0.5 : 1,
        fontSize: theme().text.sm.fontSize,
        lineHeight: theme().text.sm.lineHeight,
        color: theme().color.foreground,
        placeholderColor: theme().color.mutedForeground,
        caretColor: theme().color.accentText,
      }}
      focusStyle={{ borderColor: theme().color.ring, boxShadow: `0 0 0 2px ${withAlpha(theme().color.ring, 0.25)}` }}
    />
  );
}
