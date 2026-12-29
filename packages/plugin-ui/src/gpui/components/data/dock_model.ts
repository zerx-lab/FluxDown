// Dock 布局树（对应 gpui-base 的 PaneTree / DockAreaState）：不可变操作与保存格式转换。

export type DockPlacement = "center" | "left" | "right" | "bottom";
export type DockSide = Exclude<DockPlacement, "center">;
export type Side = "top" | "bottom" | "left" | "right";
export type Axis = "horizontal" | "vertical";

export interface Tabs {
  type: "tabs";
  id: number;
  panels: number[];
  active: number;
}
export interface Split {
  type: "split";
  id: number;
  axis: Axis;
  children: Tree[];
  /** `null` 表示未指定，由分栏均分。 */
  sizes: (number | null)[];
}
export type Tree = Tabs | Split;

export interface Region {
  tree: Tree;
  size: number;
  open: boolean;
  collapsible: boolean;
}
export interface Layout {
  center: Tree;
  docks: Partial<Record<DockSide, Region>>;
}

/** gpui-base `PANEL_MIN_SIZE`。 */
export const PANEL_MIN_SIZE = 100;
export const SIDES: readonly DockSide[] = ["left", "right", "bottom"];
export const PLACEMENTS: readonly DockPlacement[] = ["center", ...SIDES];

let nodes = 0;
export const tabs = (panels: number[] = [], active = 0): Tabs => ({ type: "tabs", id: ++nodes, panels, active });

export const treeOf = (layout: Layout, placement: DockPlacement): Tree | undefined =>
  placement === "center" ? layout.center : layout.docks[placement]?.tree;

export function withTree(layout: Layout, placement: DockPlacement, tree: Tree): Layout {
  if (placement === "center") return { ...layout, center: tree };
  return { ...layout, docks: { ...layout.docks, [placement]: { ...layout.docks[placement]!, tree } } };
}

export function* groups(tree: Tree): Generator<Tabs> {
  if (tree.type === "tabs") yield tree;
  else for (const child of tree.children) yield* groups(child);
}

/** 面板或节点所在的区域与标签组。 */
export function locate(layout: Layout, match: (group: Tabs) => boolean): { placement: DockPlacement; group: Tabs } | undefined {
  for (const placement of PLACEMENTS) {
    const tree = treeOf(layout, placement);
    if (!tree) continue;
    for (const group of groups(tree)) if (match(group)) return { placement, group };
  }
  return undefined;
}
export const locatePanel = (layout: Layout, panel: number) => locate(layout, (group) => group.panels.includes(panel));
export const locateGroup = (layout: Layout, node: number) => locate(layout, (group) => group.id === node);

/** 组在所属区域里没有并排项（根，或祖先分栏都只有它这一支）。 */
export const isAlone = (tree: Tree, node: number): boolean =>
  tree.type === "tabs" ? tree.id === node : tree.children.length === 1 && isAlone(tree.children[0]!, node);

function map(tree: Tree, id: number, edit: (node: Tree) => Tree): Tree {
  if (tree.id === id) return edit(tree);
  if (tree.type === "tabs") return tree;
  const children = tree.children.map((child) => map(child, id, edit));
  return children.every((child, i) => child === tree.children[i]) ? tree : { ...tree, children };
}

/** 去掉空标签组、收起单子分栏、并平同向嵌套。 */
function prune(tree: Tree): Tree | null {
  if (tree.type === "tabs") return tree.panels.length ? tree : null;
  const children: Tree[] = [];
  const sizes: (number | null)[] = [];
  tree.children.forEach((child, i) => {
    const kept = prune(child);
    if (!kept) return;
    if (kept.type === "split" && kept.axis === tree.axis) {
      children.push(...kept.children);
      sizes.push(...kept.sizes);
    } else {
      children.push(kept);
      sizes.push(tree.sizes[i] ?? null);
    }
  });
  if (children.length === 0) return null;
  return children.length === 1 ? children[0]! : { ...tree, children, sizes };
}

/** 从所在组拿掉面板，不收起空组（移动时目标还要用到节点）。 */
export function detach(tree: Tree, panel: number): Tree {
  if (tree.type === "split") {
    const children = tree.children.map((child) => detach(child, panel));
    return children.every((child, i) => child === tree.children[i]) ? tree : { ...tree, children };
  }
  const at = tree.panels.indexOf(panel);
  if (at < 0) return tree;
  const panels = tree.panels.filter((id) => id !== panel);
  return { ...tree, panels, active: Math.max(0, Math.min(at < tree.active ? tree.active - 1 : tree.active, panels.length - 1)) };
}

/** 收起空组与单子分栏；整棵树空了时留一个空组，`empty_group` 画在这里。 */
export const compact = (tree: Tree): Tree => prune(tree) ?? { ...(groups(tree).next().value as Tabs), panels: [], active: 0 };

export function removePanel(tree: Tree, panel: number): Tree {
  const next = detach(tree, panel);
  return next === tree ? tree : compact(next);
}

/** 把面板插进某组的第 `index` 个位置（缺省追加）并显示它。 */
export function insertPanel(tree: Tree, node: number, panel: number, index?: number): Tree {
  return map(tree, node, (target) => {
    const group = target as Tabs;
    const at = Math.min(index ?? group.panels.length, group.panels.length);
    return { ...group, panels: [...group.panels.slice(0, at), panel, ...group.panels.slice(at)], active: at };
  });
}

export const selectTab = (tree: Tree, node: number, index: number): Tree =>
  map(tree, node, (target) => {
    const group = target as Tabs;
    return index === group.active || !group.panels[index] ? group : { ...group, active: index };
  });

/** 在 `node` 旁边开一个只含 `panel` 的新组；`size` 是原节点的实测尺寸，对半分。 */
export function splitAt(tree: Tree, node: number, panel: number, side: Side, size?: number): Tree {
  const axis: Axis = side === "left" || side === "right" ? "horizontal" : "vertical";
  const before = side === "left" || side === "top";
  const half = size ? size / 2 : null;
  const added = tabs([panel]);
  const insert = (current: Tree): Tree => {
    if (current.type === "split") {
      const at = current.children.findIndex((child) => child.id === node);
      if (at >= 0 && current.axis === axis) {
        const children = [...current.children];
        const sizes = [...current.sizes];
        children.splice(before ? at : at + 1, 0, added);
        sizes[at] = half;
        sizes.splice(before ? at : at + 1, 0, half);
        return { ...current, children, sizes };
      }
    }
    if (current.id === node)
      return { type: "split", id: ++nodes, axis, children: before ? [added, current] : [current, added], sizes: [null, null] };
    if (current.type === "tabs") return current;
    const children = current.children.map(insert);
    return children.every((child, i) => child === current.children[i]) ? current : { ...current, children };
  };
  return insert(tree);
}

export const setSizes = (tree: Tree, node: number, sizes: readonly number[]): Tree =>
  map(tree, node, (target) => ({ ...(target as Split), sizes: [...sizes] }));

export interface PanelState {
  panel_name: string;
  children: PanelState[];
  info: { stack: { sizes: number[]; axis: number } } | { tabs: { active_index: number } } | { panel: unknown };
}
export interface DockAreaState {
  version: number | null;
  center: PanelState;
  left_dock?: DockState;
  right_dock?: DockState;
  bottom_dock?: DockState;
}
interface DockState {
  panel: PanelState;
  placement: DockSide;
  size: number;
  open: boolean;
}

export function toState(tree: Tree, dumpPanel: (id: number) => PanelState, sizeOf: (node: number) => number | undefined): PanelState {
  if (tree.type === "tabs")
    return { panel_name: "TabPanel", children: tree.panels.map(dumpPanel), info: { tabs: { active_index: tree.active } } };
  return {
    panel_name: "StackPanel",
    children: tree.children.map((child) => toState(child, dumpPanel, sizeOf)),
    info: {
      stack: { sizes: tree.children.map((child, i) => tree.sizes[i] ?? sizeOf(child.id) ?? 0), axis: tree.axis === "horizontal" ? 0 : 1 },
    },
  };
}

function checkState(value: unknown): PanelState {
  const state = value as Partial<PanelState> | null;
  if (!state || typeof state.panel_name !== "string" || !Array.isArray(state.children) || typeof state.info !== "object" || state.info === null)
    throw new TypeError("DockArea.load(state): a panel needs panel_name, children and info");
  return state as PanelState;
}

export function fromState(value: unknown, build: (leaf: PanelState) => number): Tree {
  const state = checkState(value);
  if ("stack" in state.info) {
    const { sizes, axis } = state.info.stack;
    const children = state.children.map((child) => fromState(child, build));
    if (!children.length) return tabs();
    return {
      type: "split",
      id: ++nodes,
      axis: axis === 0 ? "horizontal" : "vertical",
      children,
      sizes: children.map((_, i) => sizes[i] || null),
    };
  }
  if ("tabs" in state.info || state.panel_name === "TabPanel") {
    const panels: number[] = [];
    const active = "tabs" in state.info ? state.info.tabs.active_index : 0;
    for (const child of state.children) {
      const leaf = checkState(child);
      if (leaf.panel_name === "TabPanel") for (const nested of leaf.children) panels.push(build(checkState(nested)));
      else panels.push(build(leaf));
    }
    return tabs(panels, Math.max(0, Math.min(active, panels.length - 1)));
  }
  return tabs([build(state)]);
}
