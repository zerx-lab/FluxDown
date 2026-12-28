import { Text } from "nsh";
import { Checkbox as BaseCheckbox } from "nsh/base";
import { Icon } from "./Icon";
import { controlHeight, TOUCH_TARGET, touch } from "./responsive";
import { theme, withAlpha } from "./theme";

export function Checkbox(props: {
  checked: boolean;
  onChange: (checked: boolean) => void;
  label?: string;
  disabled?: boolean;
  accessibilityLabel?: string;
  testID?: string;
}) {
  return (
    <BaseCheckbox
      testID={props.testID}
      checked={props.checked}
      disabled={props.disabled}
      accessibilityLabel={props.accessibilityLabel ?? props.label}
      onChange={({ checked }) => props.onChange(checked)}
      style={{
        flexDirection: "row",
        alignItems: "center",
        gap: theme().space.sm,
        opacity: props.disabled ? 0.5 : 1,
        // 触屏上整行可点，不只是方框本身。
        ...(touch() ? { minHeight: controlHeight(), minWidth: TOUCH_TARGET, ...(props.label ? {} : { justifyContent: "center" }) } : {}),
      }}
      focusVisibleStyle={{ borderRadius: theme().radius.sm, boxShadow: `0 0 0 2px ${withAlpha(theme().color.ring, 0.55)}` }}
      indicatorStyle={{
        width: theme().check,
        height: theme().check,
        flexShrink: 0,
        alignItems: "center",
        justifyContent: "center",
        borderRadius: Math.min(theme().radius.md, 4),
        borderWidth: 1,
        borderColor: props.checked ? theme().color.primary : theme().color.input,
        backgroundColor: props.checked ? theme().color.primary : "#00000000",
      }}
      indicator={
        <If when={props.checked}>
          <Icon name="check" size={12} color={theme().color.primaryForeground} />
        </If>
      }
    >
      <If when={props.label}>
        {(label) => (
          <Text style={{ ...theme().text.sm, color: theme().color.foreground, flexShrink: 1 }}>{label()}</Text>
        )}
      </If>
    </BaseCheckbox>
  );
}
