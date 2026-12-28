// 节点分发。每个节点按 `id + kind` 保持身份：新帧只更新变化的绑定，输入焦点、滚动位置不丢。
import type { Component, ViewStyle } from "nsh";
import { context, Text, untracked, View } from "nsh";
import type { ViewNode } from "../protocol";
import { theme } from "../ui";
import { CodeNode, HeadingNode, ImageNode, LinkNode, MarkdownNode, TextNode } from "./content";
import { usePortable } from "./context";
import {
  ButtonNode,
  CheckboxNode,
  InputNode,
  SelectNode,
  SwitchNode,
  TabsNode,
  TextareaNode,
} from "./controls";
import { ListNode, TableNode } from "./data";
import { BadgeNode, CalloutNode, EmptyNode, KvNode, ProgressNode, SpinnerNode } from "./display";
import { CardNode, DividerNode, isRow, narrow, ScrollNode, SectionNode, StackNode } from "./layout";
import { bool, num } from "./props";

type Props = { node: () => ViewNode };

const container = (Body: Component<Props & { children?: import("nsh").JSX.Element }>, row: (node: ViewNode) => boolean) =>
  function Container(props: Props) {
    return (
      <Body node={props.node}>
        <InRow.Provider value={() => row(props.node())}>
          <Children node={props.node} />
        </InRow.Provider>
      </Body>
    );
  };

const column = () => false;

const KINDS: Record<string, Component<Props>> = {
  stack: container(StackNode, isRow),
  scroll: container(ScrollNode, column),
  card: container(CardNode, column),
  section: container(SectionNode, column),
  divider: DividerNode,
  text: TextNode,
  heading: HeadingNode,
  markdown: MarkdownNode,
  code: CodeNode,
  link: LinkNode,
  image: ImageNode,
  badge: BadgeNode,
  progress: ProgressNode,
  spinner: SpinnerNode,
  kv: KvNode,
  callout: CalloutNode,
  empty: EmptyNode,
  button: ButtonNode,
  switch: SwitchNode,
  checkbox: CheckboxNode,
  select: SelectNode,
  input: InputNode,
  textarea: TextareaNode,
  tabs: TabsNode,
  table: TableNode,
  list: ListNode,
};

/** 父节点是否为横向 stack。 */
const InRow = context<() => boolean>(() => false);

/** 这些节点在 GPUI 里占满可用宽度。 */
const FULL_WIDTH = new Set([
  "scroll",
  "markdown",
  "code",
  "progress",
  "callout",
  "empty",
  "select",
  "input",
  "textarea",
  "table",
  "list",
  "divider",
]);

function Unsupported(props: Props) {
  return (
    <Text style={{ ...theme().text.xs, color: theme().color.mutedForeground }}>
      {`[unsupported node: ${props.node().k}]`}
    </Text>
  );
}

export function NodeView(props: Props) {
  const { fill } = usePortable();
  const inRow = InRow();
  // kind 是身份键的一部分，组件生命周期内不变。
  const kind = untracked(() => props.node().k);
  const Kind = Object.hasOwn(KINDS, kind) ? KINDS[kind]! : Unsupported;
  const placement = (): ViewStyle => {
    const node = props.node();
    const grow =
      (kind === "stack" && bool(node, "grow")) || (kind === "scroll" && fill() && num(node, "maxHeight") === undefined);
    // 手机竖屏上留出起码的宽度，让同行的按钮换到下一行而不是把它挤没。
    const basis = inRow() && narrow() ? 160 : 0;
    if (grow) return { flexGrow: 1, flexShrink: 1, flexBasis: basis, minWidth: 0, ...(fill() ? { minHeight: 0 } : {}) };
    if (!inRow()) return { minWidth: 0, ...(FULL_WIDTH.has(kind) ? { alignSelf: "stretch" } : {}) };
    return FULL_WIDTH.has(kind)
      ? { flexGrow: 1, flexShrink: 1, flexBasis: basis, minWidth: 0 }
      : { flexShrink: 1, minWidth: 0 };
  };
  return (
    <View testID={props.node().id} style={placement()}>
      <Kind node={props.node} />
    </View>
  );
}

function Children(props: Props) {
  return (
    <Each of={props.node().c ?? []} key={(node) => `${node.id}\u0000${node.k}`}>
      {(child) => <NodeView node={child} />}
    </Each>
  );
}
