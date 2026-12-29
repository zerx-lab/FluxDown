// `Tree` / `TreeItem`：nsh/base 的虚拟化 Tree（键盘、typeahead、只建可见行）。
// 与原生一样按 id 保留展开状态：脚本的 `expanded` 只决定新出现项的初始值，移除的项丢掉记录。
import { computed, Image, signal, Text, untracked, View, type ViewStyle } from "nsh";
import { Tree, type TreeItem as Item } from "nsh/base";
import { resolveAsset } from "../../assets";
import type { Element, Node } from "../../element";
import { textStyle } from "../../render/text";
import { report } from "../../scope";
import { component, type DrawProps, elementId, type Method, provide } from "../registry";
import { flag, nonEmpty, refused, typedChild, UNDECLARED } from "./common";

interface Built {
  items: Item[];
  ids: ReadonlySet<string>;
  /** 声明为展开的项。 */
  open: ReadonlySet<string>;
}

function build(nodes: readonly Node[]): Built {
  const seen = new Set<string>();
  const open = new Set<string>();
  const walk = (list: readonly Node[]): Item[] => {
    const out: Item[] = [];
    for (const node of list) {
      const id = node.props.tree_id as string;
      if (Object.keys(node.style).length) report("TreeItem", new Error("TreeItem is data and does not support shell style"));
      if (seen.has(id)) {
        report("Tree", new Error(`TreeItem id \`${id}\` is duplicated; ids must be unique within a Tree`));
        continue;
      }
      seen.add(id);
      const children = walk(node.kids);
      if (node.props.expanded === true) open.add(id);
      out.push({
        id,
        label: node.props.label as string,
        disabled: node.props.disabled === true,
        children: children.length ? children : undefined,
      });
    }
    return out;
  };
  return { items: walk(nodes), ids: seen, open };
}

function TreeView(props: DrawProps) {
  const built = computed(() => build(props.node().kids));
  /** 每项当前的展开状态（gpui 存在 `TreeItem` 上）。 */
  const held = new Map<string, boolean>();
  const toggled = signal(0);
  const expanded = computed(() => {
    const { ids, open } = built();
    toggled();
    for (const id of held.keys()) if (!ids.has(id)) held.delete(id);
    for (const id of ids) if (!held.has(id)) held.set(id, open.has(id));
    return [...ids].filter((id) => held.get(id));
  });
  const expandedSet = computed(() => new Set(expanded()));
  const color = () => props.ink().color as string;
  return (
    <Tree
      {...(props.frame.events as object)}
      testID={props.frame.testID}
      items={built().items}
      expanded={expanded()}
      onExpandedChange={(event: { expanded: string[] }) => {
        const next = new Set(event.expanded);
        const before = untracked(expandedSet);
        for (const id of next) if (!before.has(id)) held.set(id, true);
        for (const id of before) if (!next.has(id)) held.set(id, false);
        toggled.update((v) => v + 1);
      }}
      // 行用纵向布局:原语包在内容外的视图才会被拉到行宽,长文件名能省略。
      itemClass="flex-col justify-center overflow-hidden py-1 pr-3 rounded-sm hover:bg-muted selected:bg-accent disabled:opacity-50 focus-visible:border focus-visible:border-ring"
      renderItem={(entry) => (
        <View style={{ flexDirection: "row", alignItems: "center", columnGap: 8, paddingLeft: 16 * entry.depth + 12, flexGrow: 1, flexShrink: 1, minWidth: 0 }}>
          <Image
            src={resolveAsset(`icons/${!entry.folder ? "file" : expandedSet().has(entry.id) ? "folder-open" : "folder"}.svg`)}
            accessibilityElementsHidden
            style={{ width: 16, height: 16, flexShrink: 0, tintColor: color() }}
          />
          <Text style={textStyle({ ...props.ink(), numberOfLines: 1, flexGrow: 1, flexShrink: 1, flexBasis: 0, minWidth: 0 }) as ViewStyle}>{entry.label}</Text>
        </View>
      )}
      style={{ flexGrow: 1, flexShrink: 1, minHeight: 0, minWidth: 0, alignSelf: "stretch", ...props.frame.style }}
    />
  );
}

const itemRefused = refused("TreeItem", UNDECLARED.filter((name) => name !== "disabled"));

const tree = component("component.Tree", {
  draw: TreeView,
  methods: { ...refused("Tree", UNDECLARED), child: typedChild("Tree", ["TreeItem"]) },
});

const item = component("component.TreeItem", {
  draw: () => {
    report("TreeItem", new Error("TreeItem is data: add it to a Tree"));
    return undefined;
  },
  methods: {
    ...itemRefused,
    expanded: flag("expanded", "TreeItem.expanded") as Method,
    disabled: flag("disabled", "TreeItem.disabled"),
    child: typedChild("TreeItem", ["TreeItem"]),
  },
});

provide("gpui-component", {
  Tree: { new: (id: unknown): Element => tree(elementId(id)) },
  TreeItem: {
    new: (id: unknown, label: unknown): Element => {
      const message = "TreeItem expects non-empty id and label";
      const element = item(nonEmpty(id, message));
      element.node.props.tree_id = element.node.key;
      element.node.props.label = nonEmpty(label, message);
      return element;
    },
  },
});
