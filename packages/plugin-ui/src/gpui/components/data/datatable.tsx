// `DataTable` / `DataTableState`：nsh/base 的虚拟化 DataTable；单元格只为可见行调用 `render_cell`。
import { type Accessor, computed, signal, Text, untracked, View, type ViewStyle } from "nsh";
import { DataTable, type DataTableColumn, type DataTableRef, type DataTableSelection } from "nsh/base";
import { withAlpha } from "../../../ui/theme";
import { callContext } from "../../context";
import { type Element, inLayout, inPass, type Node, rootNode, text } from "../../element";
import { Kids } from "../../render/draw";
import { ownerOf } from "../../render/events";
import { textStyle } from "../../render/text";
import { report } from "../../scope";
import type { Style } from "../../style";
import { colors, hosted } from "../../theme";
import { component, type DrawProps, type Method, provide } from "../registry";
import { flag, inkWith, refused, Retained, stateOf, UNDECLARED } from "./common";

/** `Size::table_row_height` 与表头高度(medium)。 */
const ROW = 32;
/** 末尾的空列:与 gpui 一样让表头与行线铺满整个表格宽度。 */
const FILL = "\u0000fill";
const FILL_COLUMN: DataTableColumn = { key: FILL, title: "", width: 0, minWidth: 0, grow: 1, fixed: "right", resizable: false, movable: false, selectable: false, sortable: false };

type Rows = (cx: unknown) => readonly unknown[];
type RenderCell = (row: unknown, column: string, cx: unknown) => unknown;

/** gpui-component 的 `Column::new` 默认值：宽 100（20 ~ 1200），可拖宽、可移动、可选，不带排序。 */
export class DataTableState extends Retained {
  private static next = 0;
  readonly id = ++DataTableState.next;
  readonly columns: DataTableColumn[];
  /** 选中项与滚动位置归状态对象，表格重新挂载后还原（gpui 存在 `TableState` 里）。 */
  selection: DataTableSelection | null = null;
  offset: { x: number; y: number } | null = null;
  constructor(keys: unknown) {
    super("DataTableState");
    if (!Array.isArray(keys) || !keys.every((key) => typeof key === "string")) throw new TypeError("DataTableState expects a string array");
    if (new Set(keys).size !== keys.length) throw new TypeError("DataTableState column keys must be unique");
    this.columns = (keys as string[]).map((key) => ({ key, title: key, width: 100, minWidth: 20, maxWidth: 1200, selectable: true, sortable: false }));
  }
}

/**
 * 原生表格的回写接线：每次挂载还原状态里的选中与滚动，之后只回写。
 * 首次布局（第一个 `onScroll`）后才能滚到原处，在那之前报的偏移是 0，不能覆盖记录。
 */
function retain(state: DataTableState) {
  let table: DataTableRef | undefined;
  let fresh = false;
  return {
    ref: (ref: DataTableRef) => {
      table = ref;
      fresh = true;
    },
    onSelectionChange: ({ selection }: { selection: DataTableSelection | null }) => {
      state.selection = selection;
    },
    onScroll: ({ offset }: { offset: { x: number; y: number } }) => {
      if (fresh) {
        fresh = false;
        if (state.selection) table!.select(state.selection);
        if (state.offset) return table!.scrollToOffset(state.offset, false);
      }
      state.offset = offset;
    },
  };
}

function Cell(props: { table: Accessor<Node>; rows: Accessor<readonly unknown[]>; row: number; column: string; ink: Accessor<Style> }) {
  const nodes = computed((): Node[] => {
    const table = props.table();
    const data = props.rows();
    if (props.row >= data.length) return [];
    try {
      return inLayout(table, () =>
        inPass(() => {
          const produced = (table.props.render_cell as RenderCell)(data[props.row], props.column, callContext(ownerOf(table)));
          if (produced === undefined || produced === null) return [];
          const node = rootNode(produced);
          node.parent = table;
          return [node];
        }),
      );
    } catch (error) {
      report("DataTable cell renderer", error);
      return [text(`Failed to render DataTable cell: ${error instanceof Error ? error.message : String(error)}`)];
    }
  });
  return <Kids of={nodes} ink={props.ink} />;
}

function TableView(props: DrawProps) {
  const node = () => props.node();
  const state = () => node().props.state as DataTableState;
  const snapshot = computed((): { rows: readonly unknown[]; error?: string } => {
    const table = node();
    try {
      const produced = inLayout(table, () => (table.props.rows as Rows)(callContext(ownerOf(table))));
      if (!Array.isArray(produced)) throw new TypeError("component delegate snapshot callback must return an array of rows");
      // 与原生一样每次渲染取快照：脚本原地增删后引用不变，交出原数组 NSH 会当作没变。
      return { rows: produced.slice() };
    } catch (error) {
      report("DataTable rows", error);
      const message = error instanceof Error ? error.message : String(error);
      return { rows: [], error: `DataTable rows callback must return an array of rows: ${message}` };
    }
  });
  const rows = () => snapshot().rows;
  const retained = retain(untracked(state));
  const columns = computed(() => [...state().columns, FILL_COLUMN]);
  const option = (name: string, fallback: boolean) => (node().props[name] as boolean | undefined) ?? fallback;
  const scrollbars = () => node().props.scrollbar_visible as [boolean, boolean] | undefined;
  // gpui 单元格不换行(`whitespace_nowrap`),超长内容省略。
  const ink = inkWith(props, () => ({ fontSize: 14, whiteSpace: "nowrap" as const, flexShrink: 1, minWidth: 0 }));
  const height = signal(0);
  // `table_head` / `table_even` 是半透明的 muted,`table_row_border` 是淡化的 border;类名取的是宿主主题,这里用脚本主题。
  // FluxDown 主题下表格不画网格与条纹,只靠悬停和选中底色区分行。
  const band = () => (hosted() ? "transparent" : withAlpha(colors().muted, 0.5));
  const rule = () => (hosted() ? "transparent" : withAlpha(colors().border, 0.7));
  const selected = () => ({ backgroundColor: hosted() ? colors().accent : withAlpha(colors().primary, 0.1) });
  const bordered = () => option("bordered", true);
  const edge = () => (bordered() ? 1 : 0);
  // 条纹表在最后一行之下继续画空行直到视口底部(`StripeFill`)。
  const filler = computed((): number[] => {
    const count = rows().length;
    const gap = height() - 2 * edge() - ROW - count * ROW;
    if (!option("stripe", false) || count === 0 || gap <= 0) return [];
    return Array.from({ length: Math.ceil(gap / ROW) }, (_, i) => count + i);
  });
  return (
    <View
      testID={props.frame.testID}
      {...(props.frame.events as object)}
      onLayout={(e: { bounds: { size: { height: number } } }) => height.set(e.bounds.size.height)}
      style={{ flexGrow: 1, flexShrink: 1, alignSelf: "stretch", minHeight: 0, minWidth: 0, ...props.frame.style }}
    >
      {/* 与原生一样，取行失败时表格原位换成错误文字。 */}
      <If
        when={snapshot().error}
        else={
          <DataTable
            {...retained}
            style={{ flexGrow: 1, flexShrink: 1, minHeight: 0 }}
            columns={columns()}
            data={rows() as unknown[]}
            rowHeight={ROW}
            // 表头下边线另占 1。
            headerHeight={ROW - 1}
            accessibilityLabel={(node().props.accessibility_label as string | undefined) ?? null}
            stripe={option("stripe", false)}
            rowSelectable={option("row_selectable", true)}
            columnSelectable={option("column_selectable", true)}
            cellSelectable={option("cell_selectable", false)}
            rowHeader={option("cell_selectable", false) && option("row_header", true)}
            resizableColumns={option("column_resizable", true)}
            movableColumns={option("column_movable", true)}
            verticalScrollbar={scrollbars()?.[0] ?? null}
            horizontalScrollbar={scrollbars()?.[1] ?? null}
            classes={{
              root: bordered() ? "border rounded-md overflow-hidden" : "",
              header: "border-b",
              headerCell: "px-2 text-sm",
              row: "border-b",
              cell: "px-2",
              cellActive: "border",
            }}
            styles={{
              root: { backgroundColor: colors().background, borderColor: colors().border },
              header: { backgroundColor: band(), borderColor: rule() },
              headerCell: { color: colors().muted_foreground },
              headerCellSelected: selected(),
              resizeHandle: { backgroundColor: rule() },
              fixedEdge: { backgroundColor: "transparent" },
              row: { borderColor: rule() },
              rowHover: { backgroundColor: colors().muted },
              rowOdd: { backgroundColor: band() },
              rowSelected: selected(),
              cellSelected: selected(),
              cellActive: { borderColor: colors().ring },
            }}
            renderCell={(cell: { row: number; key: string }) =>
              cell.key === FILL ? undefined : <Cell table={props.node} rows={rows} row={cell.row} column={cell.key} ink={ink} />
            }
          />
        }
      >
        <Text style={textStyle(props.ink()) as ViewStyle}>{snapshot().error}</Text>
      </If>
      <If when={filler().length}>
        <View
          accessibilityElementsHidden
          style={{ position: "absolute", left: edge(), right: edge(), bottom: edge(), top: edge() + ROW + rows().length * ROW, overflow: "hidden", pointerEvents: "none" }}
        >
          <Each of={filler()} key={(row: number) => row}>
            {(row: Accessor<number>) => (
              <View
                style={{ height: ROW, flexShrink: 0, borderBottomWidth: 1, borderColor: rule(), backgroundColor: row() % 2 ? band() : "transparent" }}
              />
            )}
          </Each>
        </View>
      </If>
    </View>
  );
}

const labelled: Method = function (this: Element, value: unknown) {
  if (typeof value !== "string") throw new TypeError("DataTable.accessibility_label(label) expects a string");
  this.node.props.accessibility_label = value;
  return this;
} as Method;

const scrollbarVisible: Method = function (this: Element, vertical: unknown, horizontal: unknown) {
  if (typeof vertical !== "boolean" || typeof horizontal !== "boolean") throw new TypeError("DataTable.scrollbar_visible expects two booleans");
  this.node.props.scrollbar_visible = [vertical, horizontal];
  return this;
} as Method;

const FLAGS = [
  "stripe", "bordered", "row_selectable", "column_selectable", "cell_selectable", "row_header", "sortable", "column_resizable", "column_movable",
] as const;

const table = component("component.DataTable", {
  draw: TableView,
  methods: {
    ...refused("DataTable", UNDECLARED),
    ...Object.fromEntries(FLAGS.map((name) => [name, flag(name, `DataTable.${name}`)])),
    accessibility_label: labelled,
    scrollbar_visible: scrollbarVisible,
  },
});

provide("gpui-component", {
  DataTableState: { new: (columns: unknown) => new DataTableState(columns) },
  DataTable: {
    new: (state: unknown, rows: unknown, render_cell: unknown) => {
      if (typeof rows !== "function" || typeof render_cell !== "function")
        throw new TypeError("DataTable expects DataTableState, rows callback and cell renderer");
      const retained = stateOf(state, DataTableState, "DataTable(state, rows, render_cell)", "DataTableState");
      const element = table(`datatable:${retained.id}`);
      Object.assign(element.node.props, { state: retained, rows, render_cell });
      return element;
    },
  },
});
