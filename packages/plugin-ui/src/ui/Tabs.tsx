// 分段标签条；内容由调用方按选中值渲染。
import { Text } from "nsh";
import { Tab, Tabs as BaseTabs } from "nsh/base";
import type { Option } from "./Select";
import { theme, withAlpha } from "./theme";

export function Tabs(props: {
  items: readonly Option[];
  /** 不在 `items` 里时选中第一项。 */
  value: string;
  onChange: (value: string) => void;
  accessibilityLabel: string;
  testID?: string;
}) {
  const selected = () =>
    props.items.some((item) => item.value === props.value) ? props.value : props.items[0]?.value;
  return (
    <BaseTabs
      testID={props.testID}
      orientation="horizontal"
      accessibilityLabel={props.accessibilityLabel}
      style={{
        flexDirection: "row",
        flexWrap: "wrap",
        alignItems: "center",
        gap: theme().space.xxs,
        padding: theme().space.xxs,
        borderRadius: theme().radius.md,
        backgroundColor: theme().color.muted,
      }}
    >
      <Each of={props.items} key={(item) => item.value}>
        {(item) => (
          <Tab
            selected={item().value === selected()}
            onPress={() => props.onChange(item().value)}
            style={{
              alignItems: "center",
              justifyContent: "center",
              height: theme().control - theme().space.xxs * 2,
              paddingLeft: theme().space.md,
              paddingRight: theme().space.md,
              borderRadius: theme().radius.sm,
              backgroundColor:
                item().value === selected() ? (theme().dark ? theme().color.background : theme().color.surface) : "#00000000",
              boxShadow: item().value === selected() ? "0 1px 2px #00000026" : "none",
            }}
            focusVisibleStyle={{ boxShadow: `0 0 0 2px ${withAlpha(theme().color.ring, 0.55)}` }}
          >
            <Text
              style={{
                ...theme().text.sm,
                numberOfLines: 1,
                fontWeight: item().value === selected() ? "500" : "400",
                color: item().value === selected() ? theme().color.foreground : theme().color.mutedForeground,
              }}
            >
              {item().label}
            </Text>
          </Tab>
        )}
      </Each>
    </BaseTabs>
  );
}
