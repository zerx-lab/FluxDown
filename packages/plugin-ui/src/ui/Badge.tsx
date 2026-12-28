import { Text, View } from "nsh";
import { theme, withAlpha } from "./theme";

export function Badge(props: { text: string; color: string; testID?: string }) {
  return (
    <View
      testID={props.testID}
      style={{
        flexShrink: 0,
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
