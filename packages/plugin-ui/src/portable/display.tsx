// 展示节点：badge / progress / spinner / kv / callout / empty。
import { Text, View } from "nsh";
import type { ViewNode } from "../protocol";
import { Alert, type AlertTone, Badge, Progress, Spinner, theme } from "../ui";
import { usePortable } from "./context";
import { narrow } from "./layout";
import { num, optStr, records, str } from "./props";
import { toneColor } from "./tones";

type Props = { node: () => ViewNode };

export function BadgeNode(props: Props) {
  return <Badge text={str(props.node().p, "text")} color={toneColor(props.node().p?.tone ?? "neutral")} />;
}

export function ProgressNode(props: Props) {
  const { label } = usePortable();
  const caption = () => optStr(props.node().p, "label");
  return (
    <View style={{ gap: theme().space.xs }}>
      <If when={caption()}>
        {(text) => <Text style={{ ...theme().text.xs, color: theme().color.mutedForeground }}>{text()}</Text>}
      </If>
      <Progress value={num(props.node(), "value") ?? null} accessibilityLabel={caption() ?? label("progress")} />
    </View>
  );
}

export function SpinnerNode(props: Props) {
  const { label } = usePortable();
  const caption = () => optStr(props.node().p, "label");
  return (
    <View style={{ flexDirection: "row", alignItems: "center", gap: theme().space.sm }}>
      <Spinner accessibilityLabel={caption() ?? label("loading")} />
      <If when={caption()}>
        {(text) => (
          <Text style={{ ...theme().text.sm, flexShrink: 1, color: theme().color.mutedForeground }}>{text()}</Text>
        )}
      </If>
    </View>
  );
}

export function KvNode(props: Props) {
  return (
    <View style={{ minWidth: 0, gap: theme().space.xs }}>
      <Each of={records(props.node(), "items").map((item, index) => ({ item, index }))} key={(entry) => entry.index}>
        {(entry) => (
          // 手机竖屏上键在上、值在下，值能用整行宽度。
          <View style={{ flexDirection: narrow() ? "column" : "row", gap: narrow() ? 0 : theme().space.md }}>
            <Text
              style={{
                ...(narrow() ? theme().text.xs : theme().text.sm),
                ...(narrow() ? {} : { width: (theme().control + theme().space.xs) * 4, flexShrink: 0 }),
                color: theme().color.mutedForeground,
              }}
            >
              {str(entry().item, "key")}
            </Text>
            <Text
              style={{
                ...theme().text.sm,
                ...(narrow() ? {} : { flexGrow: 1, flexShrink: 1 }),
                color: theme().color.foreground,
              }}
            >
              {str(entry().item, "value")}
            </Text>
          </View>
        )}
      </Each>
    </View>
  );
}

export function CalloutNode(props: Props) {
  const tone = (): AlertTone => {
    const name = str(props.node().p, "tone");
    return name === "success" || name === "warning" || name === "danger" ? name : "info";
  };
  return <Alert tone={tone()} title={optStr(props.node().p, "title")} text={str(props.node().p, "text")} />;
}

export function EmptyNode(props: Props) {
  return (
    <View style={{ alignSelf: "stretch", alignItems: "center", gap: theme().space.xs, padding: theme().space.lg }}>
      <Text style={{ ...theme().text.md, fontWeight: "500", textAlign: "center", color: theme().color.foreground }}>
        {str(props.node().p, "title")}
      </Text>
      <If when={optStr(props.node().p, "description")}>
        {(description) => (
          <Text style={{ ...theme().text.sm, textAlign: "center", color: theme().color.mutedForeground }}>
            {description()}
          </Text>
        )}
      </If>
    </View>
  );
}
