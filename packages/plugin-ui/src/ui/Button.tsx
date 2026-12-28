// 按钮：primary / outline / ghost / danger 四种变体，两档高度；触屏上两档都不低于 44。
import type { ViewStyle } from "nsh";
import { Text } from "nsh";
import { Button as BaseButton } from "nsh/base";
import { controlHeight, TOUCH_TARGET, touch } from "./responsive";
import { Spinner } from "./Spinner";
import { theme, withAlpha } from "./theme";

export type ButtonVariant = "primary" | "outline" | "ghost" | "danger";

const CLEAR = "#00000000";

export function Button(props: {
  label: string;
  variant?: ButtonVariant;
  size?: "md" | "sm";
  /** 覆盖文字色（表格里的危险行操作）。 */
  color?: string;
  disabled?: boolean;
  loading?: boolean;
  onPress: () => void;
  testID?: string;
  style?: ViewStyle;
}) {
  const look = () => {
    const c = theme().color;
    switch (props.variant ?? "outline") {
      case "primary":
        return { bg: c.primary, fg: c.primaryForeground, border: c.primary, hover: withAlpha(c.primary, 0.9), press: withAlpha(c.primary, 0.8) };
      case "danger":
        return { bg: c.destructive, fg: c.destructiveForeground, border: c.destructive, hover: withAlpha(c.destructive, 0.9), press: withAlpha(c.destructive, 0.8) };
      case "ghost":
        return { bg: CLEAR, fg: c.foreground, border: CLEAR, hover: withAlpha(c.foreground, 0.07), press: withAlpha(c.foreground, 0.12) };
      default:
        return { bg: CLEAR, fg: c.foreground, border: c.input, hover: withAlpha(c.foreground, 0.06), press: withAlpha(c.foreground, 0.11) };
    }
  };
  const small = () => props.size === "sm";
  const off = () => props.disabled === true || props.loading === true;
  return (
    <BaseButton
      testID={props.testID}
      disabled={off()}
      busy={props.loading}
      accessibilityLabel={props.label}
      onPress={() => {
        if (!off()) props.onPress();
      }}
      style={{
        flexDirection: "row",
        flexShrink: 0,
        // 文字再长也不超出所在的一行，放不下时省略。
        ...(touch() ? { maxWidth: "100%" } : {}),
        alignItems: "center",
        justifyContent: "center",
        gap: 6,
        height: small() && !touch() ? 24 : controlHeight(),
        ...(touch() ? { minWidth: TOUCH_TARGET } : {}),
        paddingLeft: small() ? 8 : 10,
        paddingRight: small() ? 8 : 10,
        borderRadius: theme().radius.md,
        borderWidth: 1,
        borderColor: look().border,
        backgroundColor: look().bg,
        opacity: props.disabled ? 0.5 : props.loading ? 0.75 : 1,
        ...props.style,
      }}
      hoverStyle={off() ? undefined : { backgroundColor: look().hover }}
      activeStyle={off() ? undefined : { backgroundColor: look().press }}
      focusVisibleStyle={{ boxShadow: `0 0 0 2px ${withAlpha(theme().color.ring, 0.55)}` }}
    >
      <If when={props.loading}>
        <Spinner size={12} color={look().fg} />
      </If>
      <Text style={{ ...theme().text.sm, numberOfLines: 1, flexShrink: 1, color: props.color ?? look().fg, fontWeight: "500" }}>
        {props.label}
      </Text>
    </BaseButton>
  );
}
