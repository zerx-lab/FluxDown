// `dock_area(area)` / `dock_content()`：分栏、停靠边、标签拖放与放大；外观全部来自脚本回调。
import { type Accessor, computed, context, signal, Text, untracked, View, type ViewRef, type ViewStyle } from "nsh";
import { ResizablePanel, ResizablePanelGroup } from "nsh/base";
import type { Element, Node } from "../../element";
import { Kids } from "../../render/draw";
import { ownerOf } from "../../render/events";
import { textStyle } from "../../render/text";
import { ViewRoot } from "../../render/view_root";
import { report } from "../../scope";
import type { Style } from "../../style";
import { colors } from "../../theme";
import { component, type DrawProps, listen, type Method, provide } from "../registry";
import { stateOf } from "./common";
import { DockArea, registerPanel } from "./dock_area";
import { chrome, draggedPanel } from "./dock_chrome";
import { type DockPlacement, type DockSide, groups, PANEL_MIN_SIZE, type Side, type Split, type Tabs, type Tree, treeOf } from "./dock_model";

/** 收起的底部停靠区保留的标签条高度（`CLOSED_BOTTOM_STRIP`）。 */
const CLOSED_STRIP = 29;

interface Env {
  area: Accessor<DockArea>;
  node: Accessor<Node>;
  ink: Accessor<Style>;
  size: { width: number; height: number };
}
const DockContext = context<Env | null>(null);
const RegionContext = context<DockSide | null>(null);

interface Box {
  width: number;
  height: number;
}
interface Drop {
  side: Side | null;
  bounds: Box & { x: number; y: number };
  from: Box & { x: number; y: number };
  to: Box & { x: number; y: number };
}

/** gpui-base `split_placement_at`：四周各 35% 分栏，中间并入。 */
function zone(x: number, y: number, size: Box): Side | null {
  if (x < size.width * 0.35) return "left";
  if (x > size.width * 0.65) return "right";
  if (y < size.height * 0.35) return "top";
  if (y > size.height * 0.65) return "bottom";
  return null;
}

function placeholder(side: Side | null, { width, height }: Box) {
  const half = { left: [0, 0, width / 2, height], right: [width / 2, 0, width / 2, height], top: [0, 0, width, height / 2], bottom: [0, height / 2, width, height / 2] };
  const [x, y, w, h] = side ? half[side] : [0, 0, width, height];
  return { x: x!, y: y!, width: w!, height: h! };
}

function PanelBody(props: { area: DockArea; panel: number; ink: Accessor<Style> }) {
  const panel = untracked(() => props.area.panelMap.get(props.panel));
  if (!panel?.view) return <Text style={textStyle({ ...props.ink(), color: colors().muted_foreground, fontSize: 12, padding: 12 }) as ViewStyle}>{`Unknown panel: ${panel?.name ?? ""}`}</Text>;
  return <ViewRoot entity={panel.view} ink={props.ink} fill />;
}

function GroupView(props: { placement: DockPlacement; id: number }) {
  const env = DockContext()!;
  const area = env.area;
  const group = computed((): Tabs | undefined => {
    const tree = treeOf(area().layout(), props.placement);
    if (tree) for (const found of groups(tree)) if (found.id === props.id) return found;
    return undefined;
  });
  const data = computed(() => {
    const found = group();
    return found ? area().groupData(props.placement, found) : undefined;
  });
  const tabBar = computed(() => (data() ? chrome(env.node(), area(), "tab_bar", data()) : []));
  const displayed = computed(() => {
    const info = data();
    if (!info) return undefined;
    const active = info.tabs[info.active_index];
    return (active?.visible ? active : info.tabs.find((tab) => tab.visible))?.id;
  });
  const emptyChrome = computed(() => (data() && displayed() === undefined ? chrome(env.node(), area(), "empty_group", data()) : []));
  const drop = signal<Drop | null>(null);
  let content: ViewRef | undefined;
  let origin = { x: 0, y: 0 };
  const indicator = computed(() => {
    const at = drop();
    return at ? chrome(env.node(), area(), "drop_indicator", { placement: at.side, bounds: at.bounds, from: at.from, to: at.to }) : [];
  });
  const hover = (e: { value: unknown; x: number; y: number; width: number; height: number }) => {
    if (!data()?.droppable || draggedPanel(area(), e.value) === undefined) return;
    const side = zone(e.x, e.y, e);
    const current = untracked(drop);
    if (current && current.side === side) return;
    const bounds = { ...origin, width: e.width, height: e.height };
    const to = placeholder(side, e);
    drop.set({ side, bounds, from: current?.to ?? placeholder(null, e), to });
  };
  return (
    <View testID={`dock-group:${props.id}`} style={{ flexDirection: "column", flexGrow: 1, flexShrink: 1, minWidth: 0, minHeight: 0, overflow: "hidden" }}>
      <Kids of={tabBar} ink={env.ink} />
      <If when={data()?.collapsed !== true}>
        <View
          ref={(ref: ViewRef) => (content = ref)}
          role="tabpanel"
          style={{ position: "relative", flexDirection: "column", flexGrow: 1, flexShrink: 1, minHeight: 0, overflow: "hidden" }}
          onDragEnter={() => {
            content?.measure().then((m) => {
              if (m) origin = m.pagePosition;
            });
          }}
          onDragOver={hover}
          onDragLeave={() => drop.set(null)}
          onDrop={(e: { value: unknown; x: number; y: number; width: number; height: number }) => {
            drop.set(null);
            const panel = draggedPanel(area(), e.value);
            if (panel !== undefined && data()?.droppable) area().move(panel, props.id, zone(e.x, e.y, e));
          }}
        >
          <Each of={displayed() === undefined ? [] : [displayed()!]} key={(id: number) => id}>
            {(id: Accessor<number>) => <PanelBody area={area()} panel={untracked(id)} ink={env.ink} />}
          </Each>
          <Kids of={emptyChrome} ink={env.ink} />
          <If when={indicator().length}>
            <View style={{ position: "absolute", top: 0, right: 0, bottom: 0, left: 0, pointerEvents: "none" }}>
              <Kids of={indicator} ink={env.ink} />
            </View>
          </If>
        </View>
      </If>
    </View>
  );
}

function TreeView(props: { placement: DockPlacement; tree: Accessor<Tree> }) {
  const env = DockContext()!;
  const id = () => props.tree().id;
  const split = () => props.tree() as Split;
  return (
    <If when={props.tree().type === "split"} else={<Each of={[id()]} key={(n: number) => n}>{(n: Accessor<number>) => <GroupView placement={props.placement} id={untracked(n)} />}</Each>}>
      <ResizablePanelGroup
        axis={split().axis}
        disabled={env.area().locked()}
        handleStyle={{ backgroundColor: colors().border }}
        handleAccessibilityLabel="Resize panels"
        style={{ flexGrow: 1, flexShrink: 1, minWidth: 0, minHeight: 0 }}
        onResize={(e: { sizes: number[] }) => env.area().resizeSplit(props.placement, id(), e.sizes)}
      >
        <Each of={split().children} key={(child: Tree) => child.id}>
          {(child: Accessor<Tree>) => (
            <ResizablePanel
              size={split().sizes[split().children.findIndex((c) => c.id === child().id)] ?? null}
              minSize={PANEL_MIN_SIZE}
              style={{ flexDirection: "column", overflow: "hidden" }}
              onLayout={(e: { bounds: { size: Box } }) =>
                env.area().measured.set(child().id, split().axis === "horizontal" ? e.bounds.size.width : e.bounds.size.height)
              }
            >
              <TreeView placement={props.placement} tree={child} />
            </ResizablePanel>
          )}
        </Each>
      </ResizablePanelGroup>
    </If>
  );
}

function RegionView(props: { side: DockSide }) {
  const env = DockContext()!;
  const region = () => env.area().layout().docks[props.side];
  const horizontal = props.side !== "bottom";
  const extent = () => {
    const r = region()!;
    return r.open ? r.size : horizontal ? 0 : CLOSED_STRIP;
  };
  const frame = computed(() => (region() ? chrome(env.node(), env.area(), "dock", env.area().dockData(props.side)) : []));
  return (
    <If when={region() && extent() > 0}>
      <View
        testID={`dock:${props.side}`}
        style={{
          position: "relative",
          flexShrink: 0,
          overflow: "hidden",
          flexDirection: horizontal ? "row" : "column",
          ...(horizontal ? { width: extent(), alignSelf: "stretch" } : { height: extent() }),
        }}
      >
        <RegionContext.Provider value={props.side}>
          <If when={env.node().on.dock} else={<TreeView placement={props.side} tree={() => region()!.tree} />}>
            <View style={{ flexDirection: "column", flexGrow: 1, flexShrink: 1, minWidth: 0, minHeight: 0 }}>
              <Kids of={frame} ink={env.ink} />
            </View>
          </If>
        </RegionContext.Provider>
      </View>
    </If>
  );
}

function ContentView(props: DrawProps) {
  const env = DockContext();
  const side = RegionContext();
  if (!env || !side) {
    report("dock_content", new Error("dock_content() is legal only inside a dock's chrome handler"));
    return undefined;
  }
  const tree = () => env.area().layout().docks[side]?.tree;
  return (
    <If when={props.node().props.ignored !== true && tree()}>
      <View testID={props.frame.testID} style={{ flexDirection: "column", flexGrow: 1, flexShrink: 1, minWidth: 0, minHeight: 0, ...props.frame.style }}>
        <TreeView placement={side} tree={() => tree()!} />
      </View>
    </If>
  );
}

/** 带 `resize_dock(dock)` 的元素：按指针位移改停靠区尺寸。 */
function ResizeHandle(props: DrawProps) {
  const env = DockContext();
  let gesture: { pointer: number; size: number; live: number; side: DockSide } | null = null;
  const axis = (e: { pageX: number; pageY: number }, side: DockSide) => (side === "bottom" ? e.pageY : e.pageX);
  const end = () => {
    if (!gesture || !env) return;
    const { side, live, size } = gesture;
    gesture = null;
    const area = env.area();
    // 底部停靠区拖到最小值以下：离收起条近就收起，离最小值近就停在最小值。
    if (side === "bottom" && live < PANEL_MIN_SIZE) {
      const open = live >= (CLOSED_STRIP + PANEL_MIN_SIZE) / 2;
      area.resizeDock(side, PANEL_MIN_SIZE);
      if (!open) area.toggle_dock(side);
    }
    if (live !== size) area.changed();
  };
  return (
    <View
      {...(props.frame.events as object)}
      testID={props.frame.testID}
      role="adjustable"
      accessibilityLabel="Resize dock"
      onTouchStart={(e: { pageX: number; pageY: number }) => {
        const side = props.node().props.resize_side as DockSide;
        const size = env?.area().layout().docks[side]?.size;
        if (size !== undefined) gesture = { pointer: axis(e, side), size, live: size, side };
      }}
      onTouchMove={(e: { pageX: number; pageY: number }) => {
        if (!gesture || !env) return;
        const { side, pointer, size } = gesture;
        const delta = axis(e, side) - pointer;
        const docks = env.area().layout().docks;
        const opposite = side === "left" ? docks.right : side === "right" ? docks.left : undefined;
        const max = (side === "bottom" ? env.size.height : env.size.width) - (opposite?.open ? opposite.size : 0) - PANEL_MIN_SIZE;
        const wanted = size + (side === "left" ? delta : -delta);
        const floor = side === "bottom" ? CLOSED_STRIP : PANEL_MIN_SIZE;
        gesture.live = Math.max(floor, Math.min(wanted, Math.max(max, floor)));
        env.area().resizeDock(side, gesture.live);
      }}
      onTouchEnd={end}
      onTouchCancel={end}
      style={{ cursor: props.node().props.resize_side === "bottom" ? "row-resize" : "col-resize", ...props.frame.style }}
    >
      <Kids of={() => props.node().kids} ink={props.ink} />
    </View>
  );
}

function AreaView(props: DrawProps) {
  const area = () => props.node().props.area as DockArea;
  const env: Env = { area, node: props.node, ink: props.ink, size: { width: 0, height: 0 } };
  area().owner = ownerOf(untracked(props.node));
  const zoomed = () => {
    const node = area().zoomed();
    if (node === null) return undefined;
    for (const placement of ["center", "left", "right", "bottom"] as const) {
      const tree = treeOf(area().layout(), placement);
      if (tree) for (const group of groups(tree)) if (group.id === node) return { placement, node };
    }
    return undefined;
  };
  return (
    <DockContext.Provider value={env}>
      <View
        {...(props.frame.events as object)}
        testID={props.frame.testID}
        onLayout={(e: { bounds: { size: { width: number; height: number } } }) => (env.size = e.bounds.size)}
        style={{ flexDirection: "row", width: "100%", height: "100%", flexShrink: 1, minWidth: 0, minHeight: 0, overflow: "hidden", ...props.frame.style }}
      >
        <Each of={[area()]} key={(a: DockArea) => a.key}>
          {() => (
            <If
              when={zoomed()}
              else={
                <>
                  <RegionView side="left" />
                  <View style={{ flexDirection: "column", flexGrow: 1, flexShrink: 1, flexBasis: 0, minWidth: 0, minHeight: 0 }}>
                    <View style={{ flexDirection: "column", flexGrow: 1, flexShrink: 1, minHeight: 0 }}>
                      <TreeView placement="center" tree={() => area().layout().center} />
                    </View>
                    <RegionView side="bottom" />
                  </View>
                  <RegionView side="right" />
                </>
              }
            >
              {(at) => <GroupView placement={at().placement} id={untracked(at).node} />}
            </If>
          )}
        </Each>
      </View>
    </DockContext.Provider>
  );
}

const handler = (name: string): Method => listen(name);

const dockArea = component("base.dock_area", {
  draw: AreaView,
  methods: { tab_bar: handler("tab_bar"), empty_group: handler("empty_group"), drop_indicator: handler("drop_indicator"), dock: handler("dock") },
});
const dockContent = component("base.dock_content", { draw: ContentView });
component("base.dock_resize", { draw: ResizeHandle });

provide("gpui-base", {
  DockArea: {
    new: (id: unknown, options?: { version?: unknown }) => {
      if (typeof id !== "string" || id === "") throw new TypeError("DockArea.new(id) expects a non-empty string id");
      return new DockArea(id, options?.version);
    },
    register_panel: registerPanel,
  },
  dock_area: (area: unknown): Element => {
    const state = stateOf(area, DockArea, "dock_area(area)", "DockArea");
    const element = dockArea(state.key);
    element.node.props.area = state;
    return element;
  },
  dock_content: (): Element => dockContent(),
});
