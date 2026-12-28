// 停靠区的外观回调：调脚本处理器得到记录树，再把元素上的命令（`select_tab` …）接到布局编辑上。
import { callContext } from "../../context";
import { inLayout, inPass, type Node, rootNode } from "../../element";
import { ownerOf } from "../../render/events";
import { report } from "../../scope";
import type { DockArea } from "./dock_area";
import type { DockSide } from "./dock_model";

type Group = ReturnType<DockArea["groupData"]>;
type Region = ReturnType<DockArea["dockData"]>;

export const DRAG_PREFIX = "dock:";

/** 拖放值沿用 `drag_paths` 通道：`dock:<区域>:<面板>`。 */
export function draggedPanel(area: DockArea, value: unknown): number | undefined {
  const path = (value as { paths?: unknown[] } | null)?.paths?.[0];
  const prefix = `${DRAG_PREFIX}${area.key}:`;
  return typeof path === "string" && path.startsWith(prefix) ? Number(path.slice(prefix.length)) : undefined;
}

function listen(node: Node, name: string, body: (...args: unknown[]) => void): void {
  const previous = node.on[name] as ((...args: unknown[]) => void) | undefined;
  node.on[name] = (previous
    ? (...args: unknown[]) => {
        previous(...args);
        body(...args);
      }
    : body) as Node["on"][string];
}

function wire(node: Node, area: DockArea, state: { contents: number }): void {
  const p = node.props;
  if (p.select_tab) {
    const [group, index] = p.select_tab as [Group, number];
    p.role ??= "tab";
    p.aria_selected ??= group.tabs[index]?.active === true;
    listen(node, "on_click", () => area.select(group.node, index));
  }
  if (p.close_panel) {
    const [group, panel] = p.close_panel as [Group, number];
    p.role ??= "button";
    p.accessibility_label ??= "Close panel";
    listen(node, "on_click", () => area.close(group.node, panel));
  }
  if (p.toggle_zoom) {
    const [group] = p.toggle_zoom as [Group];
    listen(node, "on_click", () => area.toggleZoom(group.node));
  }
  if (p.toggle_dock) {
    const [dock] = p.toggle_dock as [Region];
    listen(node, "on_click", () => area.toggle_dock(dock.placement));
  }
  if (p.drag_tab) {
    const [group, index] = p.drag_tab as [Group, number];
    const tab = group.tabs[index];
    if (group.draggable && tab) p.drag_paths = [`${DRAG_PREFIX}${area.key}:${tab.id}`];
  }
  if (p.drop_tab) {
    const [group, index] = p.drop_tab as [Group, number | undefined];
    if (group.droppable)
      listen(node, "on_drop", (value) => {
        const panel = draggedPanel(area, value);
        if (panel !== undefined) area.move(panel, group.node, null, index);
      });
  }
  if (p.resize_dock) {
    const [dock] = p.resize_dock as [Region];
    p.resize_side = dock.placement as DockSide;
    node.kind = "base.dock_resize";
  }
  if (node.kind === "base.dock_content" && ++state.contents > 1) {
    report("dock_content", new Error("dock_content() may be placed only once inside a dock's chrome"));
    p.ignored = true;
  }
  for (const kid of node.kids) wire(kid, area, state);
  for (const slot in node.slots) for (const child of node.slots[slot]!) wire(child, area, state);
}

/** 调一个外观回调；返回 0 或 1 个根节点。在绑定里调用，读到的信号会让它重跑。 */
export function chrome(areaNode: Node, area: DockArea, name: "tab_bar" | "empty_group" | "drop_indicator" | "dock", payload: unknown): Node[] {
  const handler = areaNode.on[name] as ((payload: unknown, cx: unknown) => unknown) | undefined;
  if (!handler) return [];
  try {
    return inLayout(areaNode, () =>
      inPass(() => {
        const produced = handler(payload, callContext(ownerOf(areaNode)));
        if (produced === null || produced === undefined) return [];
        const root = rootNode(produced);
        root.parent = areaNode;
        wire(root, area, { contents: 0 });
        return [root];
      }),
    );
  } catch (error) {
    report(`dock ${name} handler`, error);
    return [];
  }
}
