import { Text, View } from "nsh";
import { Select as BaseSelect } from "nsh/base";
import { Icon } from "./Icon";
import { theme, withAlpha } from "./theme";

export interface Option {
  value: string;
  label: string;
}

export function Select(props: {
  value: string | null;
  options: readonly Option[];
  onChange: (value: string) => void;
  placeholder?: string;
  disabled?: boolean;
  accessibilityLabel: string;
  testID?: string;
}) {
  const current = () => props.options.find((option) => option.value === props.value);
  return (
    <BaseSelect
      testID={props.testID}
      items={props.options.map((option) => ({ value: option.value, title: option.label }))}
      value={current() ? props.value : null}
      placeholder={props.placeholder}
      disabled={props.disabled}
      accessibilityLabel={props.accessibilityLabel}
      onChange={({ value }) => {
        if (value !== null) props.onChange(value);
      }}
      style={{ alignSelf: "stretch", opacity: props.disabled ? 0.5 : 1 }}
      trigger={
        <View
          style={{
            flexDirection: "row",
            alignItems: "center",
            justifyContent: "space-between",
            gap: theme().space.sm,
            height: theme().control,
            paddingLeft: theme().space.sm,
            paddingRight: theme().space.sm,
            borderWidth: 1,
            borderColor: theme().color.input,
            borderRadius: theme().radius.md,
            backgroundColor: theme().color.background,
          }}
          hoverStyle={{ backgroundColor: theme().color.muted }}
          focusVisibleStyle={{ borderColor: theme().color.ring, boxShadow: `0 0 0 2px ${withAlpha(theme().color.ring, 0.25)}` }}
        >
          <Text
            style={{
              ...theme().text.sm,
              numberOfLines: 1,
              flexShrink: 1,
              color: current() ? theme().color.foreground : theme().color.mutedForeground,
            }}
          >
            {current()?.label ?? props.placeholder ?? ""}
          </Text>
          <Icon name="chevronDown" size={14} color={theme().color.mutedForeground} />
        </View>
      }
      popupStyle={{
        padding: theme().space.xs,
        borderWidth: 1,
        borderColor: theme().color.border,
        borderRadius: theme().radius.md,
        backgroundColor: theme().color.surface,
        boxShadow: "0 4px 12px #00000033",
      }}
      itemClass="justify-center rounded-sm px-2 py-1 focus:bg-muted selected:bg-muted"
      itemStyle={{ ...theme().text.sm, minHeight: theme().control, color: theme().color.foreground }}
    />
  );
}
