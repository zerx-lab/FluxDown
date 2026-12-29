// `GridLayout` / `GridItem` / `GridDragHandle` / `GridLayoutState`：脚本拥有项与限制，用户拥有位置。
import { type Accessor, computed, context, effect, signal, untracked, View, type ViewStyle } from "nsh";
import type { Element, Node } from "../../element";
import { Kids } from "../../render/draw";
import { call } from "../../render/events";
import { report } from "../../scope";
import { withAlpha } from "../../../ui/theme";
import { colors } from "../../theme";
import { component, type DrawProps, elementId, listen, type Method, provide } from "../registry";
import { bool, flag, nonEmpty, num, refused, Retained, stateOf, typedChild, UNDECLARED } from "./common";
import { type Area, type Compaction, moveItem, normalize, reflowed, resizeItem, type Rules } from "./grid_engine";

const COMPACTIONS = ["vertical", "horizontal", "none"];

export class GridLayoutState extends Retained {
  private static next = 0;
  readonly id = ++GridLayoutState.next;
  readonly areas = signal<readonly Area[]>([]);
  readonly preview = signal<readonly Area[] | null>(null);
  readonly selected = signal<string | null>(null);
  readonly rules = signal<Rules>({ cols: 12, compaction: "vertical", prevent_collision: false });
  constructor(cols: unknown, compaction: unknown) {
    super("GridLayoutState");
    const count = cols === undefined || cols === null ? 12 : num(cols, "GridLayoutState(cols) expects a positive integer", 1, true);
    const axis = compaction ?? "vertical";
    if (!COMPACTIONS.includes(axis as string)) throw new TypeError("GridLayoutState compaction expects vertical, horizontal or none");
    this.rules.set({ cols: count, compaction: axis as Compaction, prevent_collision: false });
  }
}

interface Gesture {
  id: string;
  mode: "move" | "resize";
  x: number;
  y: number;
  from: readonly Area[];
  moved: boolean;
}

interface Grid {
  state: () => GridLayoutState;
  /** 当前显示的布局（含拖动预览与 reflow）。 */
  shown: Accessor<readonly Area[]>;
  editable: (id: string, what: "draggable" | "resizable") => boolean;
  start(id: string, mode: "move" | "resize", e: Touch): void;
  move(e: Touch): void;
  end(): void;
  select(id: string): void;
  key(id: string, e: { key: string; modifiers?: { shift?: boolean } }): void;
  area(id: string): { left: number; top: number; width: number; height: number };
}

interface Touch {
  pageX: number;
  pageY: number;
}

const GridContext = context<Grid | null>(null);

function sameAreas(a: readonly Area[], b: readonly Area[]): boolean {
  return a.length === b.length && a.every((x, i) => {
    const y = b[i]!;
    return (Object.keys(x) as (keyof Area)[]).every((key) => x[key] === y[key]);
  });
}

/** 脚本这一帧声明的项。 */
function seed(node: Node): Area {
  const p = node.props;
  const min = (p.min_span as [number, number] | undefined) ?? [1, 1];
  const max = p.max_span as [number, number] | undefined;
  return {
    id: p.grid_id as string,
    col: (p.col as number | undefined) ?? 0,
    row: (p.row as number | undefined) ?? 0,
    col_span: (p.col_span as number | undefined) ?? 1,
    row_span: (p.row_span as number | undefined) ?? 1,
    min_col: min[0],
    min_row: min[1],
    max_col: max?.[0] ?? null,
    max_row: max?.[1] ?? null,
    locked: p.locked === true,
  };
}

function GridView(props: DrawProps) {
  const node = () => props.node();
  const state = () => node().props.state as GridLayoutState;
  const width = signal(0);
  const reflow = () => node().props.reflow as number | undefined;
  const rowHeight = () => ((node().props.row_height as number | undefined) ?? 2.5) * 16;
  const gapX = () => (props.frame.style.columnGap as number | undefined) ?? 0;
  const gapY = () => (props.frame.style.rowGap as number | undefined) ?? 0;

  effect(() => {
    const current = node();
    const grid = current.props.state as GridLayoutState;
    const before = untracked(grid.rules);
    const rules: Rules = {
      cols: (current.props.cols as number | undefined) ?? before.cols,
      compaction: (current.props.compaction as Compaction | undefined) ?? before.compaction,
      prevent_collision: (current.props.prevent_collision as boolean | undefined) ?? before.prevent_collision,
    };
    if (rules.cols !== before.cols || rules.compaction !== before.compaction || rules.prevent_collision !== before.prevent_collision)
      grid.rules.set(rules);
    // 已在网格里的项保留用户给的位置与大小；限制与锁定跟随最新声明。
    const held = new Map(untracked(grid.areas).map((area) => [area.id, area]));
    const seeds = current.kids.map(seed);
    const next = normalize(
      seeds.map((item) => {
        const kept = held.get(item.id);
        return kept ? { ...item, col: kept.col, row: kept.row, col_span: kept.col_span, row_span: kept.row_span } : item;
      }),
      rules,
    );
    if (!sameAreas(next, untracked(grid.areas))) grid.areas.set(next);
  });

  const columns = () => reflow() ?? state().rules().cols;
  const shown = computed(() => {
    const grid = state();
    const narrow = reflow();
    if (narrow !== undefined) return reflowed(grid.areas(), narrow);
    return grid.preview() ?? grid.areas();
  });
  const cell = () => Math.max((width() - (columns() - 1) * gapX()) / columns(), 0);
  const declared = (id: string) => node().kids.find((kid) => kid.props.grid_id === id);

  const commit = (next: readonly Area[]) => {
    const grid = state();
    if (sameAreas(next, untracked(grid.areas))) return;
    grid.areas.set(next);
    const handler = node().on.on_change;
    if (handler) call(node(), "GridLayout.on_change", handler, next.map((a) => [a.id, a.col, a.row, a.col_span, a.row_span]));
  };

  let gesture: Gesture | null = null;
  const grid: Grid = {
    state,
    shown,
    editable: (id, what) => reflow() === undefined && node().props[what] !== false && declared(id)?.props.locked !== true,
    start(id, mode, e) {
      this.select(id);
      if (!this.editable(id, mode === "move" ? "draggable" : "resizable")) return;
      gesture = { id, mode, x: e.pageX, y: e.pageY, from: untracked(state().areas), moved: false };
    },
    move(e) {
      if (!gesture) return;
      const dx = e.pageX - gesture.x;
      const dy = e.pageY - gesture.y;
      // 小于 4 点的抖动仍算点击。
      if (!gesture.moved && Math.hypot(dx, dy) < 4) return;
      gesture.moved = true;
      const start = gesture.from.find((a) => a.id === gesture!.id);
      if (!start) return;
      const cols = Math.round(dx / Math.max(cell() + gapX(), 1));
      const rows = Math.round(dy / (rowHeight() + gapY()));
      const rules = untracked(state().rules);
      const next =
        gesture.mode === "move"
          ? moveItem(gesture.from, gesture.id, start.col + cols, start.row + rows, rules)
          : resizeItem(gesture.from, gesture.id, start.col_span + cols, start.row_span + rows, rules);
      if (next) state().preview.set(next);
    },
    end() {
      if (!gesture) return;
      gesture = null;
      const next = untracked(state().preview);
      state().preview.set(null);
      if (next) commit(next);
    },
    select(id) {
      if (untracked(state().selected) === id) return;
      state().selected.set(id);
      const handler = node().on.on_select;
      if (handler) call(node(), "GridLayout.on_select", handler, id);
    },
    key(id, e) {
      if (e.key === "Escape") return state().selected.set(null);
      const step = ({ ArrowLeft: [-1, 0], ArrowRight: [1, 0], ArrowUp: [0, -1], ArrowDown: [0, 1] } as Record<string, [number, number]>)[e.key];
      if (!step) return;
      const resize = e.modifiers?.shift === true;
      if (!this.editable(id, resize ? "resizable" : "draggable")) return;
      const areas = untracked(state().areas);
      const item = areas.find((a) => a.id === id);
      if (!item) return;
      const rules = untracked(state().rules);
      const next = resize
        ? resizeItem(areas, id, item.col_span + step[0], item.row_span + step[1], rules)
        : moveItem(areas, id, item.col + step[0], item.row + step[1], rules);
      if (next) commit(next);
    },
    area(id) {
      const a = shown().find((entry) => entry.id === id);
      if (!a) return { left: 0, top: 0, width: 0, height: 0 };
      return {
        left: a.col * (cell() + gapX()),
        top: a.row * (rowHeight() + gapY()),
        width: a.col_span * cell() + (a.col_span - 1) * gapX(),
        height: a.row_span * rowHeight() + (a.row_span - 1) * gapY(),
      };
    },
  };

  const box = (): ViewStyle => {
    const rows = shown().reduce((max, a) => Math.max(max, a.row + a.row_span), 0);
    const { columnGap, rowGap, ...style } = props.frame.style;
    return { position: "relative", alignSelf: "stretch", flexShrink: 0, height: rows ? rows * rowHeight() + (rows - 1) * gapY() : 0, ...style };
  };
  return (
    <GridContext.Provider value={grid}>
      <View
        {...(props.frame.events as object)}
        testID={props.frame.testID}
        accessibilityLabel={node().props.accessibility_label as string | undefined}
        onLayout={(e: { bounds: { size: { width: number } } }) => width.set(e.bounds.size.width)}
        style={box()}
      >
        <Kids of={() => node().kids} ink={props.ink} />
      </View>
    </GridContext.Provider>
  );
}

function ItemView(props: DrawProps) {
  const grid = GridContext();
  if (!grid) {
    report("GridItem", new Error("GridItem belongs to a GridLayout"));
    return undefined;
  }
  const node = () => props.node();
  const id = () => node().props.grid_id as string;
  const handleOnly = () => node().props.drag_handle_only === true;
  const selected = () => grid.state().selected() === id();
  const gripped = signal(false);
  return (
    <View
      testID={props.frame.testID}
      accessibilityLabel={(node().props.accessibility_label as string | undefined) ?? id()}
      accessibilityState={{ selected: selected() }}
      focusable
      onPress={() => grid.select(id())}
      onKeyDown={(e: { key: string; modifiers?: { shift?: boolean } }) => grid.key(id(), e)}
      onTouchStart={(e: Touch) => {
        if (!handleOnly()) grid.start(id(), "move", e);
      }}
      onTouchMove={(e: Touch) => grid.move(e)}
      onTouchEnd={() => grid.end()}
      onTouchCancel={() => grid.end()}
      style={{ position: "absolute", overflow: "hidden", ...grid.area(id()), ...props.frame.style, ...(selected() ? { boxShadow: `0px 0px 0px 2px ${colors().primary}` } : null) }}
      focusVisibleStyle={{ borderWidth: 1, borderColor: colors().ring }}
    >
      <Kids of={() => node().kids} ink={props.ink} />
      <If when={grid.editable(id(), "resizable")}>
        <View
          testID={`grid-resize:${id()}`}
          accessibilityLabel="Resize"
          onTouchStart={(e: Touch & { stopPropagation?: () => void }) => {
            e.stopPropagation?.();
            grid.start(id(), "resize", e);
          }}
          onTouchMove={(e: Touch) => grid.move(e)}
          onTouchEnd={() => grid.end()}
          onTouchCancel={() => grid.end()}
          onMouseEnter={() => gripped.set(true)}
          onMouseLeave={() => gripped.set(false)}
          style={{ position: "absolute", right: 0, bottom: 0, width: 16, height: 16, cursor: "nwse-resize", alignItems: "flex-end", justifyContent: "flex-end", padding: 3 }}
        >
          <View style={{ width: 6, height: 6, borderRightWidth: 2, borderBottomWidth: 2, borderColor: withAlpha(colors().muted_foreground, gripped() ? 0.9 : 0.35) }} />
        </View>
      </If>
    </View>
  );
}

function HandleView(props: DrawProps) {
  const grid = GridContext();
  const item = () => props.node().props.item as string;
  return (
    <View
      {...(props.frame.events as object)}
      testID={props.frame.testID}
      onTouchStart={(e: Touch) => grid?.start(item(), "move", e)}
      onTouchMove={(e: Touch) => grid?.move(e)}
      onTouchEnd={() => grid?.end()}
      onTouchCancel={() => grid?.end()}
      style={{ cursor: "grab", ...props.frame.style }}
    >
      <Kids of={() => props.node().kids} ink={props.ink} />
    </View>
  );
}

const whole = (name: string, min: number): Method =>
  function (this: Element, value: unknown) {
    this.node.props[name] = num(value, `${name} expects a ${min ? "positive" : "nonnegative"} integer`, min, true);
    return this;
  } as Method;

const span = (name: string): Method =>
  function (this: Element, col_span: unknown, row_span: unknown) {
    this.node.props[name] = [col_span, row_span].map((value) => num(value, `${name} expects a positive integer`, 1, true));
    return this;
  } as Method;

const labelled: Method = function (this: Element, value: unknown) {
  if (typeof value !== "string") throw new TypeError("accessibility_label expects a string");
  this.node.props.accessibility_label = value;
  return this;
} as Method;

const gridElement = component("component.GridLayout", {
  draw: GridView,
  methods: {
    ...refused("GridLayout", UNDECLARED),
    child: typedChild("GridLayout", ["GridItem"]),
    accessibility_label: labelled,
    cols: whole("cols", 1),
    reflow: whole("reflow", 1),
    compaction: function (this: Element, value: unknown) {
      if (!COMPACTIONS.includes(value as string)) throw new TypeError("compaction expects vertical, horizontal or none");
      this.node.props.compaction = value;
      return this;
    } as Method,
    row_height: function (this: Element, value: unknown) {
      this.node.props.row_height = num(value, "row_height expects a positive number", Number.MIN_VALUE);
      return this;
    } as Method,
    prevent_collision: flag("prevent_collision", "prevent_collision"),
    draggable: flag("draggable", "draggable"),
    resizable: flag("resizable", "resizable"),
    on_select: listen("on_select"),
  },
});

const gridItem = component("component.GridItem", {
  draw: ItemView,
  methods: {
    ...refused("GridItem", UNDECLARED),
    accessibility_label: labelled,
    col: whole("col", 0),
    row: whole("row", 0),
    col_span: whole("col_span", 1),
    row_span: whole("row_span", 1),
    min_span: span("min_span"),
    max_span: span("max_span"),
    locked: function (this: Element, value: unknown) {
      this.node.props.locked = bool(value, "locked");
      return this;
    } as Method,
    drag_handle_only: flag("drag_handle_only", "drag_handle_only"),
  },
});

const handle = component("component.GridDragHandle", { draw: HandleView, methods: refused("GridDragHandle", UNDECLARED) });

const stateFor = (value: unknown, api: string) => stateOf(value, GridLayoutState, api, "GridLayoutState");

provide("gpui-component", {
  GridLayoutState: { new: (cols?: unknown, compaction?: unknown) => new GridLayoutState(cols, compaction) },
  GridLayout: {
    new: (id: unknown, state: unknown) => {
      const retained = stateFor(state, "GridLayout(id, state)");
      const element = gridElement(nonEmpty(id, "GridLayout(id, state) expects a nonempty id and GridLayoutState entity"));
      element.node.props.state = retained;
      return element;
    },
  },
  GridItem: {
    new: (id: unknown) => {
      const element = gridItem(nonEmpty(id, "GridItem expects a nonempty string id"));
      element.node.props.grid_id = element.node.key;
      return element;
    },
  },
  GridDragHandle: {
    new: (state: unknown, item: unknown) => {
      stateFor(state, "GridDragHandle(state, item)");
      const name = nonEmpty(item, "GridDragHandle expects a nonempty string id");
      const element = handle(elementId(`grid-handle:${name}`));
      element.node.props.item = name;
      return element;
    },
  },
});
