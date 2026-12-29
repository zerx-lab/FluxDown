// `Table` 系列：gpui-component 带外观，gpui-base 只有语义；两者都用 nsh/base 的表格原语。
import type { Accessor, ViewStyle } from "nsh";
import { Table, TableBody, TableCaption, TableCell, TableFooter, TableHead, TableHeader, TableRow } from "nsh/base";
import { withAlpha } from "../../../ui/theme";
import type { Element } from "../../element";
import { Kids } from "../../render/draw";
import type { Style } from "../../style";
import { colors, hosted } from "../../theme";
import { component, type DrawProps, elementId, type Method, provide } from "../registry";
import { ancestor, inkWith, num, refused, typedChild, UNDECLARED } from "./common";

type Part = "Table" | "TableHeader" | "TableBody" | "TableFooter" | "TableRow" | "TableHead" | "TableCell" | "TableCaption";

const PARTS = {
  Table,
  TableHeader,
  TableBody,
  TableFooter,
  TableRow,
  TableHead,
  TableCell,
  TableCaption,
} as const;

/** `(纵向, 横向)` 单元格内边距（`Size::table_cell_padding`）。 */
const PADDING = { xsmall: [2, 4], small: [3, 6], medium: [4, 8], large: [8, 12] } as const;
const SIZES = Object.keys(PADDING);
const MIN_CELL_WIDTH = 100;

const cellSize = (props: DrawProps) =>
  PADDING[(ancestor(props.node(), "component.Table")?.props.size as keyof typeof PADDING | undefined) ?? "medium"];

/** 组件版各部件的默认盒子与文字样式。 */
function look(part: Part, props: DrawProps): { box: ViewStyle; ink?: Style } {
  // `table_head` / `table_foot` 是半透明的 muted,`table_row_border` 是淡化的 border。
  const band = () => withAlpha(colors().muted, 0.5);
  // FluxDown 主题下行线透明、表头与内容同底色(见 `hosted`)。
  const rule = () => (hosted() ? "transparent" : withAlpha(colors().border, 0.7));
  switch (part) {
    case "Table":
      return {
        box: { width: "100%", flexShrink: 1, overflow: "hidden", backgroundColor: colors().background },
        ink: { fontSize: 14 },
      };
    case "TableHeader":
      return {
        box: { alignSelf: "stretch", backgroundColor: hosted() ? "transparent" : band(), borderBottomWidth: 1, borderColor: rule() },
        ink: { color: colors().muted_foreground },
      };
    case "TableFooter":
      return {
        box: { alignSelf: "stretch", backgroundColor: band(), borderTopWidth: 1, borderColor: rule() },
        ink: { color: colors().muted_foreground },
      };
    case "TableRow":
      return {
        box: {
          flexDirection: "row",
          alignSelf: "stretch",
          borderColor: rule(),
          borderTopWidth: props.node().parent?.kids[0] === props.node() ? 0 : 1,
        },
      };
    case "TableHead":
    case "TableCell": {
      const span = (props.node().props.col_span as number | undefined) ?? 1;
      const [paddingVertical, paddingHorizontal] = cellSize(props);
      const sized = props.node().style.width !== undefined;
      const align = props.ink().textAlign ?? props.node().style.textAlign;
      return {
        box: {
          flexDirection: "row",
          alignItems: "center",
          justifyContent: align === "center" ? "center" : align === "right" ? "flex-end" : "flex-start",
          ...(sized ? { flexShrink: 0 } : { flexGrow: span, flexShrink: 1, flexBasis: 0 }),
          minWidth: MIN_CELL_WIDTH * span,
          overflow: "hidden",
          paddingVertical,
          paddingHorizontal,
        },
        // 长文本在单元格内换行，不撑破行。
        ink: { flexShrink: 1, minWidth: 0 },
      };
    }
    case "TableCaption": {
      const [paddingVertical, paddingHorizontal] = cellSize(props);
      return {
        box: { alignSelf: "stretch", paddingVertical, paddingHorizontal },
        ink: { color: colors().muted_foreground, textAlign: "center" },
      };
    }
    default:
      return { box: {} };
  }
}

function PartView(props: DrawProps & { part: Part; styled: boolean }) {
  // 各部件原语的属性一致，只有根表格多一个无障碍名称。
  const Root = PARTS[props.part] as typeof Table;
  const appearance = () => (props.styled ? look(props.part, props) : { box: undefined, ink: undefined });
  const ink: Accessor<Style> = inkWith(props, () => appearance().ink ?? {});
  const label = () => props.node().props.accessibility_label as string | undefined;
  return (
    <Root
      {...(props.frame.events as object)}
      testID={props.frame.testID}
      {...(props.part === "Table" ? { accessibilityLabel: label() ?? null } : null)}
      style={{ ...appearance().box, ...props.frame.style }}
    >
      <Kids of={() => props.node().kids} ink={ink} />
    </Root>
  );
}

const colSpan: Method = function (this: Element, span: unknown) {
  this.node.props.col_span = num(span, "col_span(span) expects a positive integer", 1, true);
  return this;
} as Method;

const tableSize: Method = function (this: Element, size: unknown) {
  if (!SIZES.includes(size as string)) throw new TypeError("Table.size(size) expects a size literal");
  this.node.props.size = size;
  return this;
} as Method;

const tableLabel: Method = function (this: Element, value: unknown) {
  if (typeof value !== "string") throw new TypeError("Table.accessibility_label(label) expects a string");
  this.node.props.accessibility_label = value;
  return this;
} as Method;

const styledMethods: Record<Part, Record<string, Method>> = {
  Table: {
    size: tableSize,
    accessibility_label: tableLabel,
    child: typedChild("Table", ["TableHeader", "TableBody", "TableFooter", "TableCaption"]),
  },
  TableHeader: { child: typedChild("TableHeader", ["TableRow"]) },
  TableBody: { child: typedChild("TableBody", ["TableRow"]) },
  TableFooter: { child: typedChild("TableFooter", ["TableRow"]) },
  TableRow: { child: typedChild("TableRow", ["TableHead", "TableCell"]) },
  TableHead: { col_span: colSpan },
  TableCell: { col_span: colSpan },
  TableCaption: {},
};

const styled: Record<string, unknown> = {};
for (const part of Object.keys(PARTS) as Part[]) {
  const make = component(`component.${part}`, {
    draw: (props) => <PartView {...props} part={part} styled />,
    methods: { ...refused(part, UNDECLARED), ...styledMethods[part] },
  });
  styled[part] = { new: () => make() };
}
provide("gpui-component", styled);

const bare: Record<string, unknown> = {};
for (const part of Object.keys(PARTS).filter((name) => name !== "TableFooter") as Part[]) {
  const make = component(`base.${part}`, { draw: (props) => <PartView {...props} part={part} styled={false} /> });
  const indexed = part === "TableRow" ? "row_index" : part === "TableHead" || part === "TableCell" ? "column_index" : undefined;
  bare[part] = {
    new: (id: unknown, index?: unknown) => {
      if (indexed) num(index, `${part}.new(id, ${indexed}) expects a positive integer ${indexed}`, 1, true);
      return make(elementId(id));
    },
  };
}
provide("gpui-base", bare);
