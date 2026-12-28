import { Text } from "nsh";
import { Switch as BaseSwitch } from "nsh/base";
import { controlHeight, TOUCH_TARGET, touch } from "./responsive";
import { theme, withAlpha } from "./theme";

export function Switch(props: {
  checked: boolean;
  onChange: (checked: boolean) => void;
  label?: string;
  disabled?: boolean;
  accessibilityLabel?: string;
  testID?: string;
}) {
  return (
    <BaseSwitch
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
        // 触屏上整行可点，不只是轨道本身。
        ...(touch() ? { minHeight: controlHeight(), minWidth: TOUCH_TARGET, ...(props.label ? {} : { justifyContent: "center" }) } : {}),
      }}
      focusVisibleStyle={{ borderRadius: theme().radius.sm, boxShadow: `0 0 0 2px ${withAlpha(theme().color.ring, 0.55)}` }}
      trackStyle={{
        width: 36,
        height: 20,
        padding: 2,
        flexShrink: 0,
        borderRadius: 9999,
        backgroundColor: props.checked ? theme().color.primary : withAlpha(theme().color.mutedForeground, 0.4),
      }}
      thumbClass="transition-transform duration-150 motion-reduce:transition-none checked:translate-x-4"
      thumbStyle={{ width: 16, height: 16, borderRadius: 9999, backgroundColor: theme().color.primaryForeground }}
    >
      <If when={props.label}>
        {(label) => (
          <Text style={{ ...theme().text.sm, color: theme().color.foreground, flexShrink: 1 }}>{label()}</Text>
        )}
      </If>
    </BaseSwitch>
  );
}
