// `DockArea`：保留的可停靠布局（用户改过的就是事实源），与 `register_panel` 的面板类登记。
import { signal } from "nsh";
import { makeContext } from "../../context";
import { isEntity } from "../../handles";
import type { Listener } from "../../element";
import { emitTo } from "../../render/events";
import { report, run } from "../../scope";
import { params } from "../../theme";
import { ViewEntity, type ViewClass } from "../../view";
import { refuseEditInRender, refuseInRender, Retained } from "./common";
import {
  compact, detach, type DockPlacement, type DockAreaState, type DockSide, fromState, groups, insertPanel, isAlone, type Layout, locateGroup,
  locatePanel, PANEL_MIN_SIZE, type PanelState, PLACEMENTS, removePanel, selectTab, setSizes, type Side, SIDES, splitAt, type Tabs, tabs, toState,
  treeOf, withTree,
} from "./dock_model";

export interface Panel {
  id: number;
  name: string;
  view: ViewEntity | null;
  closable: boolean;
  zoomable: boolean;
  visible: boolean;
  /** 保存格式里带来的数据；面板类缺席时原样带回。 */
  saved?: PanelState;
  /** 由 `load` 构造：移出布局时释放。 */
  owned: boolean;
}

const registry = new Map<string, ViewClass>();
const NAME_PREFIX = "shell:";
const namespaced = (name: string) => (name.startsWith(NAME_PREFIX) ? name : `${NAME_PREFIX}${params.identity ?? "plugin"}/${name}`);

export function registerPanel(name: unknown, Class: unknown): string {
  if (typeof name !== "string" || name === "") throw new TypeError("DockArea.register_panel(name, Class) expects a non-empty name");
  if (typeof Class !== "function") throw new TypeError("DockArea.register_panel(name, Class) expects a view class");
  const key = namespaced(name);
  registry.set(key, Class as ViewClass);
  return key;
}

function placementOf(value: unknown): DockPlacement {
  if (!PLACEMENTS.includes(value as DockPlacement)) throw new TypeError(`\`${String(value)}\` is not a dock placement`);
  return value as DockPlacement;
}

function extent(value: unknown, api: string): number {
  if (typeof value !== "number" || !Number.isFinite(value) || value < 0) throw new TypeError(`${api} must be a finite non-negative number`);
  return value;
}

type Instance = { serialize?: () => unknown; deserialize?: (data: unknown, cx: unknown) => void };

/** 与原生一样经 JSON 取快照：保存格式不能跟着脚本手里的对象继续变。 */
const snapshot = <T>(value: T): T => JSON.parse(JSON.stringify(value)) as T;

export class DockArea extends Retained {
  private static next = 0;
  private static nextPanel = 0;
  readonly key = `dock:${++DockArea.next}`;
  readonly layout = signal<Layout>({ center: tabs(), docks: {} });
  readonly locked = signal(false);
  /** 放大中的标签组节点。 */
  readonly zoomed = signal<number | null>(null);
  readonly panelMap = new Map<number, Panel>();
  /** 节点实测尺寸，保存时补齐未指定的分栏尺寸。 */
  readonly measured = new Map<number, number>();
  /** 渲染这个区域的视图：`layout_changed` 里的 `cx.notify()` 指向它。 */
  owner: ViewEntity | null = null;
  /** `since` 是订阅时的编辑序号：与 gpui 一样，订阅之前发生的编辑不通知它。 */
  private listeners: { handler: Listener; since: number }[] = [];
  private edits = 0;
  private queue: (() => void)[] = [];
  private announced = false;
  private readonly version: number | null;

  constructor(readonly id: string, version: unknown) {
    super("DockArea");
    if (version !== undefined && version !== null && !(Number.isInteger(version) && (version as number) >= 0))
      throw new RangeError("DockArea.new version expects a non-negative integer");
    this.version = (version as number | undefined) ?? null;
  }

  // ---- 布局落定 ----

  private commit(next: Layout): void {
    if (next === this.layout()) return;
    this.layout.set(next);
    const held = new Set<number>();
    for (const placement of PLACEMENTS) {
      const tree = treeOf(next, placement);
      if (tree) for (const group of groups(tree)) for (const panel of group.panels) held.add(panel);
    }
    for (const [id, panel] of this.panelMap)
      if (!held.has(id)) {
        this.panelMap.delete(id);
        if (panel.owned) panel.view?.release();
      }
    const zoomed = this.zoomed();
    if (zoomed !== null && !locateGroup(next, zoomed)) this.zoomed.set(null);
    this.changed();
  }

  /** 同一轮里的多次编辑只报一次，处理器读到的是落定后的布局。 */
  changed(): void {
    this.edits++;
    if (this.announced) return;
    this.announced = true;
    queueMicrotask(() => {
      this.announced = false;
      for (const { handler, since } of this.listeners)
        if (since < this.edits) emitTo(this.owner, 'DockArea.on("layout_changed")', handler);
    });
  }

  /** 要构造视图的编辑排队执行，调用返回后生效。 */
  private enqueue(edit: () => void): void {
    this.queue.push(edit);
    if (this.queue.length > 1) return;
    queueMicrotask(() => {
      for (const next of this.queue.splice(0)) {
        try {
          next();
        } catch (error) {
          report("DockArea edit", error);
        }
      }
    });
  }

  // ---- 界面与脚本共用的编辑 ----

  private place(panel: number, placement: DockPlacement, size?: number): void {
    let layout = this.layout();
    const held = locatePanel(layout, panel);
    if (held?.placement === placement) return this.select(held.group.id, held.group.panels.indexOf(panel));
    if (placement !== "center" && !layout.docks[placement])
      layout = { ...layout, docks: { ...layout.docks, [placement]: { tree: tabs(), size: size ?? PANEL_MIN_SIZE * 2, open: true, collapsible: true } } };
    if (held) layout = withTree(layout, held.placement, removePanel(treeOf(layout, held.placement)!, panel));
    const tree = treeOf(layout, placement)!;
    this.commit(withTree(layout, placement, insertPanel(tree, (groups(tree).next().value as Tabs).id, panel)));
  }

  select(node: number, index: number): void {
    const layout = this.layout();
    const at = locateGroup(layout, node);
    if (!at) return;
    const tree = treeOf(layout, at.placement)!;
    const next = selectTab(tree, node, index);
    if (next !== tree) this.commit(withTree(layout, at.placement, next));
  }

  /** 拖放：`side` 为空表示并进目标组（`index` 为落点），否则在那一侧分出新组。 */
  move(panel: number, node: number, side: Side | null, index?: number): void {
    const layout = this.layout();
    const target = locateGroup(layout, node);
    const source = locatePanel(layout, panel);
    if (!target || !source || this.locked()) return;
    const same = source.group.id === node;
    if (side && same && source.group.panels.length === 1) return;
    let at = index;
    if (!side && same && at !== undefined && source.group.panels.indexOf(panel) < at) at--;
    // 先从源拿掉（不收空组），放进目标后再整理两棵树。
    let next = withTree(layout, source.placement, detach(treeOf(layout, source.placement)!, panel));
    const tree = treeOf(next, target.placement)!;
    const placed = side ? splitAt(tree, node, panel, side, this.measured.get(node)) : insertPanel(tree, node, panel, at);
    next = withTree(next, target.placement, compact(placed));
    if (source.placement !== target.placement) next = withTree(next, source.placement, compact(treeOf(next, source.placement)!));
    this.commit(next);
  }

  close(node: number, panel: number): void {
    const layout = this.layout();
    const at = locateGroup(layout, node);
    if (!at || !at.group.panels.includes(panel) || !this.removable(at.placement, at.group) || !this.panelMap.get(panel)?.closable) return;
    this.commit(withTree(layout, at.placement, removePanel(treeOf(layout, at.placement)!, panel)));
  }

  toggleZoom(node: number): void {
    if (this.zoomed() === node) {
      this.zoomed.set(null);
      return this.changed();
    }
    const group = locateGroup(this.layout(), node)?.group;
    if (!group || !this.panelMap.get(group.panels[group.active]!)?.zoomable) return;
    this.zoomed.set(node);
    this.changed();
  }

  resizeSplit(placement: DockPlacement, node: number, sizes: readonly number[]): void {
    const layout = this.layout();
    this.commit(withTree(layout, placement, setSizes(treeOf(layout, placement)!, node, sizes)));
  }

  /** 拖停靠边：拖动中只改尺寸，松手时由调用者报 `changed()`。 */
  resizeDock(side: DockSide, size: number): void {
    const layout = this.layout();
    const region = layout.docks[side];
    if (region) this.layout.set({ ...layout, docks: { ...layout.docks, [side]: { ...region, size, open: true } } });
  }

  // ---- 标签组规则（gpui-base `TabGroup`） ----

  private visibleCount(group: Tabs): number {
    return group.panels.reduce((n, id) => n + (this.panelMap.get(id)?.visible ? 1 : 0), 0);
  }
  private lastPanel(placement: DockPlacement, group: Tabs): boolean {
    return isAlone(treeOf(this.layout(), placement)!, group.id) && this.visibleCount(group) <= 1;
  }
  private groupLocked(group: Tabs): boolean {
    return this.locked() || this.zoomed() === group.id;
  }
  /** 停靠区允许关掉最后一个面板，中心区不允许。 */
  private removable(placement: DockPlacement, group: Tabs): boolean {
    return !this.groupLocked(group) && (placement !== "center" || !this.lastPanel(placement, group));
  }

  groupData(placement: DockPlacement, group: Tabs) {
    const active = group.panels[group.active];
    const locked = this.groupLocked(group);
    return {
      node: group.id,
      active_index: group.active,
      zoomed: this.zoomed() === group.id,
      collapsed: placement !== "center" && this.layout().docks[placement]?.open === false,
      locked,
      draggable: !locked && !this.lastPanel(placement, group),
      droppable: !locked,
      closable: this.removable(placement, group) && this.panelMap.get(active!)?.closable === true,
      tabs: group.panels.map((id, index) => {
        const panel = this.panelMap.get(id)!;
        return { index, name: panel.name, id, active: id === active, visible: panel.visible, closable: panel.closable, zoomable: panel.zoomable };
      }),
    };
  }

  dockData(side: DockSide) {
    const region = this.layout().docks[side]!;
    return { placement: side, size: region.size, open: region.open, collapsible: region.collapsible };
  }

  // ---- 脚本接口 ----

  add_panel(view: unknown, options: unknown): void {
    this.alive();
    refuseEditInRender("add_panel(view, options)");
    if (!isEntity(view)) throw new TypeError("add_panel(view, options) expects a view from cx.new(Class)");
    const o = options as Record<string, unknown> | null;
    if (typeof o !== "object" || o === null) throw new TypeError("add_panel(view, options) expects an options object");
    if (typeof o.name !== "string" || o.name === "") throw new TypeError("add_panel(view, options) expects a non-empty name");
    const size = o.size === undefined || o.size === null ? undefined : extent(o.size, "add_panel size");
    const placement = placementOf(o.placement ?? "center");
    const id = ++DockArea.nextPanel;
    const panel: Panel = {
      id,
      name: namespaced(o.name),
      view: view as ViewEntity,
      closable: o.closable !== false,
      zoomable: o.zoomable !== false,
      visible: o.visible !== false,
      owned: false,
    };
    this.enqueue(() => {
      if (panel.view!.released) throw new Error("add_panel(view, options) was given a view that was released before the panel could be added");
      // 同一视图不重复加入：同区选中，异区搬过去。
      const held = [...this.panelMap.values()].find((other) => other.view === panel.view);
      if (held) return this.place(held.id, placement, size);
      this.panelMap.set(id, panel);
      this.place(id, placement, size);
    });
  }

  remove_panel(id: unknown): void {
    this.alive();
    refuseEditInRender("remove_panel(id)");
    const panel = extent(id, "remove_panel(id)");
    this.enqueue(() => {
      const layout = this.layout();
      const at = locatePanel(layout, panel);
      if (at) this.commit(withTree(layout, at.placement, removePanel(treeOf(layout, at.placement)!, panel)));
    });
  }

  panels() {
    this.alive();
    const layout = this.layout();
    return PLACEMENTS.flatMap((placement) => {
      const tree = treeOf(layout, placement);
      return tree
        ? [...groups(tree)].flatMap((group) =>
            this.groupData(placement, group).tabs.map((tab) => ({ ...tab, placement, node: group.id })),
          )
        : [];
    });
  }

  private dumpPanel(id: number): PanelState {
    const panel = this.panelMap.get(id)!;
    if (!panel.view) return snapshot(panel.saved!);
    const instance = panel.view.instance as Instance;
    let data: unknown = null;
    try {
      if (instance.serialize) data = snapshot(instance.serialize() ?? null);
    } catch (error) {
      report("panel serialize()", error);
    }
    return { panel_name: panel.name, children: [], info: { panel: data } };
  }

  dump(): DockAreaState {
    this.alive();
    const layout = this.layout();
    const dumpPanel = (id: number) => this.dumpPanel(id);
    const sizeOf = (node: number) => this.measured.get(node);
    let center = toState(layout.center, dumpPanel, sizeOf);
    // 中心根节点在保存格式里总是分栏。
    if (layout.center.type === "tabs") center = { panel_name: "StackPanel", children: [center], info: { stack: { sizes: [0], axis: 0 } } };
    const state: DockAreaState = { version: this.version, center };
    for (const side of SIDES) {
      const region = layout.docks[side];
      if (region) state[`${side}_dock`] = { panel: toState(region.tree, dumpPanel, sizeOf), placement: side, size: region.size, open: region.open };
    }
    return state;
  }

  load(value: unknown): void {
    this.alive();
    refuseEditInRender("load(state)");
    const given = value as Partial<DockAreaState> | null;
    if (typeof given !== "object" || given === null || !given.center) throw new TypeError("DockArea.load(state) expects a layout written by dump()");
    // 编辑排队执行：取调用这一刻的布局，之后脚本再改传入的对象不算数。
    const state = snapshot(given) as DockAreaState;
    this.enqueue(() => {
      const built: Panel[] = [];
      const build = (leaf: PanelState) => {
        const panel = this.rebuild(leaf);
        built.push(panel);
        return panel.id;
      };
      const layout: Layout = { center: fromState(state.center, build), docks: {} };
      // 单子的中心分栏就是那个标签组。
      if (layout.center.type === "split" && layout.center.children.length === 1) layout.center = layout.center.children[0]!;
      for (const side of SIDES) {
        const dock = state[`${side}_dock`];
        if (dock)
          layout.docks[side] = { tree: fromState(dock.panel, build), size: extent(dock.size, "dock size"), open: dock.open !== false, collapsible: true };
      }
      for (const panel of built) this.panelMap.set(panel.id, panel);
      this.zoomed.set(null);
      this.commit(layout);
    });
  }

  private rebuild(leaf: PanelState): Panel {
    const panel: Panel = {
      id: ++DockArea.nextPanel,
      name: leaf.panel_name,
      view: null,
      closable: true,
      zoomable: true,
      visible: true,
      saved: leaf,
      owned: true,
    };
    const Class = registry.get(leaf.panel_name);
    if (!Class) return panel;
    try {
      const view = ViewEntity.construct(Class);
      const data = "panel" in leaf.info ? leaf.info.panel : null;
      const instance = view.instance as Instance;
      if (data !== null && instance.deserialize) run("task", () => instance.deserialize!(data, makeContext(view, null)));
      panel.view = view;
    } catch (error) {
      report(`rebuilding panel ${leaf.panel_name}`, error);
    }
    return panel;
  }

  has_dock(placement: unknown): boolean {
    this.alive();
    const at = placementOf(placement);
    return at !== "center" && this.layout().docks[at] !== undefined;
  }

  is_dock_open(placement: unknown): boolean {
    this.alive();
    const at = placementOf(placement);
    return at !== "center" && this.layout().docks[at]?.open === true;
  }

  private editRegion(api: string, placement: unknown, edit: (side: DockSide, layout: Layout) => Layout): void {
    this.alive();
    refuseEditInRender(`${api}(placement)`);
    const at = placementOf(placement);
    const layout = this.layout();
    if (at !== "center" && layout.docks[at]) this.commit(edit(at, layout));
  }

  toggle_dock(placement: unknown): void {
    this.editRegion("toggle_dock", placement, (side, layout) => {
      const region = layout.docks[side]!;
      if (region.open && !region.collapsible) return layout;
      return { ...layout, docks: { ...layout.docks, [side]: { ...region, open: !region.open } } };
    });
  }

  remove_dock(placement: unknown): void {
    this.editRegion("remove_dock", placement, (side, layout) => {
      const { [side]: _removed, ...docks } = layout.docks;
      return { ...layout, docks };
    });
  }

  dock_size(placement: unknown): number | null {
    this.alive();
    const at = placementOf(placement);
    return at === "center" ? null : (this.layout().docks[at]?.size ?? null);
  }

  set_dock_size(placement: unknown, size: unknown): void {
    const next = Math.max(extent(size, "set_dock_size size"), PANEL_MIN_SIZE);
    this.editRegion("set_dock_size", placement, (side, layout) => {
      const region = layout.docks[side]!;
      return region.size === next ? layout : { ...layout, docks: { ...layout.docks, [side]: { ...region, size: next } } };
    });
  }

  set_dock_collapsible(placement: unknown, collapsible: unknown): void {
    if (typeof collapsible !== "boolean") throw new TypeError("set_dock_collapsible(placement, collapsible) expects a boolean");
    this.editRegion("set_dock_collapsible", placement, (side, layout) => ({
      ...layout,
      docks: { ...layout.docks, [side]: { ...layout.docks[side]!, collapsible } },
    }));
  }

  is_locked(): boolean {
    this.alive();
    return this.locked();
  }
  set_locked(locked: unknown): void {
    this.alive();
    refuseEditInRender("set_locked(locked)");
    if (typeof locked !== "boolean") throw new TypeError("set_locked(locked) expects a boolean");
    this.locked.set(locked);
  }
  is_zoomed(): boolean {
    this.alive();
    return this.zoomed() !== null;
  }
  zoom_out(): void {
    this.alive();
    refuseEditInRender("zoom_out()");
    if (this.zoomed() === null) return;
    this.zoomed.set(null);
    this.changed();
  }

  on(event: unknown, handler: unknown): boolean {
    this.alive();
    refuseInRender("on(event, handler)");
    if (event !== "layout_changed")
      throw new TypeError(
        `unknown dock event \`${String(event)}\`; the only one is "layout_changed", which fires on every edit, so save on a timer rather than on every one`,
      );
    if (typeof handler !== "function") throw new TypeError("on(event, handler) expects a function");
    this.listeners.push({ handler: handler as Listener, since: this.edits });
    return true;
  }

  override release(): boolean {
    if (!super.release()) return false;
    this.listeners = [];
    for (const panel of this.panelMap.values()) if (panel.owned) panel.view?.release();
    this.panelMap.clear();
    return true;
  }
}

