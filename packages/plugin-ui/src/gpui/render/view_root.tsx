// 一个视图实体的画面：版本号或脚本读过的信号变化时重新执行 render，再按键增量更新。
import { type Accessor, cleanup, computed, signal, Text, untracked, View } from "nsh";
import { prefetchClipboard } from "../clipboard";
import { blank, type Node } from "../element";
import type { FocusHandle } from "../handles";
import { dispatchAction } from "./events";
import type { Style } from "../style";
import { theme } from "../theme";
import type { ViewEntity } from "../view";
import { Kids } from "./draw";
import { textStyle } from "./text";
import { windowEvents } from "./window_events";

/** 当前挂载着的视图树，`window.dispatch_action` 从这里找处理器。 */
const trees = new Set<Accessor<Node>>();

function search(node: Node, test: (node: Node) => boolean): Node | undefined {
  if (test(node)) return node;
  for (const child of [...node.kids, ...Object.values(node.slots).flat()]) {
    const found = search(child, test);
    if (found) return found;
  }
  return undefined;
}

/** 从焦点元素出发派发；没有焦点时找任一声明了该动作的元素。 */
export function dispatchFromRoots(action: string): void {
  const roots = [...trees].map((tree) => untracked(tree));
  const focused = (n: Node) => (n.props.track_focus as FocusHandle | undefined)?.focused() === true;
  for (const root of roots) {
    const from = untracked(() => search(root, focused));
    if (from && dispatchAction(from, action) !== null) return;
  }
  for (const root of roots) {
    const from = search(root, (n) => `on_action:${action}` in n.on);
    if (from && dispatchAction(from, action) !== null) return;
  }
}

export function ViewRoot(props: { entity: ViewEntity; ink: Accessor<Style>; fill?: boolean; also?: Accessor<number>; host?: Accessor<Node> }) {
  const entity = props.entity;
  cleanup(entity.mounted());
  const failure = signal<string | null>(null);
  let last = blank("div");
  const tree = computed((): Node => {
    entity.version();
    props.also?.();
    theme();
    if (entity.released) return blank("div");
    try {
      const next = entity.render();
      failure.set(null);
      last = next;
    } catch (error) {
      console.error(`gpui: error in render: ${error instanceof Error ? `${error.message}\n${error.stack ?? ""}` : String(error)}`);
      failure.set(error instanceof Error ? error.message : String(error));
    }
    return last;
  });
  // 子视图的根接到承载它的 `#view` 节点上：事件、动作与键上下文沿整条链向上。
  const linked = computed((): Node => {
    const root = tree();
    root.parent = props.host?.() ?? null;
    return root;
  });
  trees.add(linked);
  cleanup(() => trees.delete(linked));
  const list = computed(() => [linked()]);
  return (
    <View
      style={{ flexDirection: "column", minWidth: 0, minHeight: 0, ...(props.fill ? { flexGrow: 1, width: "100%", height: "100%" } : null) }}
      onMouseMove={windowEvents.onMouseMove}
      onMouseUp={windowEvents.onMouseUp}
      onTouchStart={prefetchClipboard}
      onTouchStartCapture={windowEvents.onTouchStartCapture}
      onFocusIn={prefetchClipboard}
    >
      <If when={failure()}>
        {(message) => <Text style={textStyle({ ...props.ink(), color: theme().colors.destructive, fontSize: 12 })}>{message()}</Text>}
      </If>
      <Kids of={list} ink={props.ink} />
    </View>
  );
}
