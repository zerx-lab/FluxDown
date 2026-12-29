// 容器节点：stack / scroll / card / section / divider。
import type { JSX, ViewStyle } from "nsh";
import { Scroll, Text, View } from "nsh";
import type { ViewNode } from "../protocol";
import { theme } from "../ui";
import { compact, touch } from "../ui/responsive";
import { usePortable } from "./context";
import { bool, num, optStr, str } from "./props";

type ContainerProps = { node: () => ViewNode; children?: JSX.Element };

const ALIGN: Record<string, ViewStyle["alignItems"]> = { start: "flex-start", center: "center", end: "flex-end" };
const JUSTIFY: Record<string, ViewStyle["justifyContent"]> = {
  center: "center",
  end: "flex-end",
  between: "space-between",
};
const GAPS = ["none", "xs", "sm", "md", "lg", "xl"] as const;

/** 手机竖屏上并排放不下的节点。 */
const BLOCKS: Record<string, true> = { card: true, section: true, table: true, list: true };

/** 手机竖屏（触屏且窄）：横向排布按需换行或改为纵向。 */
export const narrow = (): boolean => touch() && compact();

/** 这个 stack 实际是否横向：手机竖屏上含卡片、分区、表格或列表的一行改为纵向。 */
export function isRow(node: ViewNode): boolean {
  if (str(node.p, "direction") !== "row") return false;
  // `k` 是插件给的字符串，只认自有键。
  return !(narrow() && node.c?.some((child) => Object.hasOwn(BLOCKS, child.k)));
}

/** 间距档位；未知值按 `fallback`。 */
function spacing(name: string, fallback: (typeof GAPS)[number]): number {
  const step = GAPS.find((gap) => gap === name) ?? fallback;
  return theme().space[step];
}

export function StackNode(props: ContainerProps) {
  return (
    <View
      style={{
        flexGrow: 1,
        minWidth: 0,
        flexDirection: isRow(props.node()) ? "row" : "column",
        gap: spacing(str(props.node().p, "gap"), "sm"),
        padding: spacing(str(props.node().p, "padding"), "none"),
        alignItems: ALIGN[str(props.node().p, "align")] ?? "stretch",
        justifyContent: JUSTIFY[str(props.node().p, "justify")] ?? "flex-start",
        // 手机竖屏上一行放不下就换行，不横向溢出。
        flexWrap: bool(props.node(), "wrap") || (narrow() && isRow(props.node())) ? "wrap" : "nowrap",
        ...(bool(props.node(), "grow") ? { flexBasis: 0, minHeight: 0 } : {}),
      }}
    >
      {props.children}
    </View>
  );
}

export function ScrollNode(props: ContainerProps) {
  const { fill } = usePortable();
  const maxHeight = () => num(props.node(), "maxHeight");
  return (
    <Scroll
      testID={`${props.node().id}:scroll`}
      // 软键盘弹出时点按钮直接生效，不只是收起键盘。
      keyboardShouldPersistTaps="handled"
      style={
        maxHeight() !== undefined
          ? { flexGrow: 0, maxHeight: maxHeight() }
          : fill()
            ? { flexGrow: 1, flexShrink: 1, flexBasis: 0, minHeight: 0 }
            : { flexGrow: 0 }
      }
      contentStyle={{ gap: theme().space.sm }}
    >
      {props.children}
    </Scroll>
  );
}

export function CardNode(props: ContainerProps) {
  return (
    <View
      style={{
        flexGrow: 1,
        minWidth: 0,
        gap: theme().space.sm,
        padding: spacing(str(props.node().p, "padding"), "md"),
        borderWidth: 1,
        borderColor: theme().color.border,
        borderRadius: theme().radius.md,
        backgroundColor: theme().color.surface,
      }}
    >
      <If when={optStr(props.node().p, "title")}>
        {(title) => (
          <Text style={{ ...theme().text.md, fontWeight: "600", color: theme().color.foreground }}>{title()}</Text>
        )}
      </If>
      {props.children}
    </View>
  );
}

export function SectionNode(props: ContainerProps) {
  return (
    <View style={{ flexGrow: 1, minWidth: 0, gap: theme().space.sm }}>
      <Text
        role="header"
        accessibilityLevel={2}
        style={{ ...theme().text.lg, fontWeight: "600", color: theme().color.foreground }}
      >
        {str(props.node().p, "title")}
      </Text>
      <If when={optStr(props.node().p, "description")}>
        {(description) => (
          <Text style={{ ...theme().text.sm, color: theme().color.mutedForeground }}>{description()}</Text>
        )}
      </If>
      {props.children}
    </View>
  );
}

export function DividerNode(_: { node: () => ViewNode }) {
  return <View style={{ alignSelf: "stretch", height: 1, backgroundColor: theme().color.border }} />;
}
