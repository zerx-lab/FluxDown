import { Text, View } from "nsh";
import { Select as BaseSelect } from "nsh/base";
import { Icon } from "./Icon";
import { controlHeight, touch } from "./responsive";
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
            height: controlHeight(),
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
      // 手机与平板上 NSH 把列表放进底部面板：贴边、顶部圆角，让开系统手势条。
      popupStyle={{
        padding: theme().space.xs,
        borderColor: theme().color.border,
        backgroundColor: theme().color.surface,
        boxShadow: "0 4px 12px #00000033",
        ...(touch()
          ? {
              borderTopLeftRadius: theme().radius.lg * 2,
              borderTopRightRadius: theme().radius.lg * 2,
              paddingTop: theme().space.sm,
              paddingBottom: "calc(env(safe-area-inset-bottom) + 8px)",
            }
          : { borderWidth: 1, borderRadius: theme().radius.md }),
      }}
      {...(touch() ? { backdropStyle: { backgroundColor: "#00000066" } } : {})}
      itemClass={touch() ? "justify-center rounded-md px-4 py-2 focus:bg-muted selected:bg-muted" : "justify-center rounded-sm px-2 py-1 focus:bg-muted selected:bg-muted"}
      itemStyle={{ ...theme().text.sm, minHeight: controlHeight(), color: theme().color.foreground }}
    />
  );
}
