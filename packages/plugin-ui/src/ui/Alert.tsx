// 提示条：图标 + 可选标题 + 正文，整条按色调着色。
import { Text, View } from "nsh";
import { Icon, type ICONS } from "./Icon";
import { touch } from "./responsive";
import { theme, withAlpha } from "./theme";

export type AlertTone = "info" | "success" | "warning" | "danger";

const LOOK: Record<AlertTone, { icon: keyof typeof ICONS; color: "info" | "success" | "warning" | "destructive" }> = {
  info: { icon: "info", color: "info" },
  success: { icon: "circleCheck", color: "success" },
  warning: { icon: "triangleAlert", color: "warning" },
  danger: { icon: "circleX", color: "destructive" },
};

export function Alert(props: { tone: AlertTone; text: string; title?: string; testID?: string }) {
  const color = () => theme().color[LOOK[props.tone].color];
  return (
    <View
      testID={props.testID}
      role="alert"
      style={{
        flexDirection: "row",
        alignSelf: "stretch",
        flexShrink: 0,
        gap: theme().space.md,
        paddingLeft: theme().space.lg,
        paddingRight: theme().space.lg,
        paddingTop: 10,
        paddingBottom: 10,
        borderWidth: 1,
        borderRadius: theme().radius.md,
        borderColor: withAlpha(color(), 0.3),
        backgroundColor: withAlpha(color(), 0.06),
      }}
    >
      <View style={{ paddingTop: 1 }}>
        <Icon name={LOOK[props.tone].icon} color={color()} />
      </View>
      <View style={{ flexGrow: 1, flexShrink: 1, flexBasis: 0, gap: theme().space.xxs }}>
        <If when={props.title}>
          {(title) => (
            <Text style={{ ...theme().text.sm, ...(touch() ? {} : { numberOfLines: 1 }), fontWeight: "600", color: color() }}>
              {title()}
            </Text>
          )}
        </If>
        <Text style={{ ...theme().text.sm, color: color() }}>{props.text}</Text>
      </View>
    </View>
  );
}
