import { Text, View } from "nsh";
import { touch } from "./responsive";
import { theme, withAlpha } from "./theme";

export function Badge(props: { text: string; color: string; testID?: string }) {
  return (
    <View
      testID={props.testID}
      style={{
        // 触屏上很长的徽标省略，不把旁边的标题挤没。
        ...(touch() ? { flexShrink: 1, maxWidth: "100%" } : { flexShrink: 0 }),
        paddingLeft: theme().space.sm,
        paddingRight: theme().space.sm,
        paddingTop: 1,
        paddingBottom: 1,
        borderRadius: 9999,
        backgroundColor: withAlpha(props.color, 0.15),
      }}
    >
      <Text style={{ ...theme().text.xs, numberOfLines: 1, color: props.color }}>
        {props.text}
      </Text>
    </View>
  );
}
