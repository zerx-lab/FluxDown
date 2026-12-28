// 数据表格：表头 + 虚拟滚动的定高行。列宽为固定像素或均分剩余空间，行操作列定宽以与表头对齐。
import type { JSX } from "nsh";
import { List, Text, View } from "nsh";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "nsh/base";
import { theme } from "./theme";

export interface TableColumn {
  key: string;
  title: string;
  width?: number;
}

export function DataTable<T, C extends TableColumn>(props: {
  columns: readonly C[];
  rows: readonly T[];
  rowKey: (row: T) => string;
  cell: (row: () => T, column: () => C) => JSX.Element;
  /** 行尾操作区；`width` 同时用于表头占位。 */
  actions?: { width: number; render: (row: () => T) => JSX.Element };
  onRowPress?: (key: string) => void;
  /** 没有行时显示的文字；不传则只显示表头。 */
  empty?: string;
  /** 超过这么多行后在表内滚动。 */
  maxVisibleRows?: number;
  accessibilityLabel: string;
  testID?: string;
}) {
  const rowHeight = () => theme().control + theme().space.xs;
  const cellStyle = (width: number | undefined) => ({
    paddingLeft: theme().space.sm,
    paddingRight: theme().space.sm,
    minWidth: 0,
    overflow: "hidden" as const,
    justifyContent: "center" as const,
    ...(width !== undefined && width > 0
      ? { width, flexGrow: 0, flexShrink: 1 }
      : { flexGrow: 1, flexShrink: 1, flexBasis: 0 }),
  });
  return (
    <Table
      testID={props.testID}
      accessibilityLabel={props.accessibilityLabel}
      style={{
        alignSelf: "stretch",
        minWidth: 0,
        overflow: "hidden",
        borderWidth: 1,
        borderColor: theme().color.border,
        borderRadius: theme().radius.md,
      }}
    >
      <TableHeader>
        <TableRow
          style={{
            flexDirection: "row",
            height: rowHeight(),
            borderBottomWidth: 1,
            borderColor: theme().color.border,
            backgroundColor: theme().color.muted,
          }}
        >
          <Each of={props.columns} key={(column) => column.key}>
            {(column) => (
              <TableHead style={cellStyle(column().width)}>
                <Text
                  style={{
                    ...theme().text.xs,
                    numberOfLines: 1,
                    fontWeight: "500",
                    color: theme().color.mutedForeground,
                  }}
                >
                  {column().title}
                </Text>
              </TableHead>
            )}
          </Each>
          <If when={props.actions}>{(actions) => <View style={{ width: actions().width, flexShrink: 0 }} />}</If>
        </TableRow>
      </TableHeader>
      <TableBody>
        <If
          when={props.rows.length > 0}
          else={
            <If when={props.empty}>
              {(empty) => (
                <Text style={{ ...theme().text.sm, color: theme().color.mutedForeground, padding: theme().space.md }}>
                  {empty()}
                </Text>
              )}
            </If>
          }
        >
          <List
            each={props.rows}
            keyExtractor={props.rowKey}
            estimatedItemSize={rowHeight()}
            style={{ height: rowHeight() * Math.min(props.rows.length, props.maxVisibleRows ?? 12) }}
          >
            {(row) => (
              <View
                role="row"
                onPress={props.onRowPress ? () => props.onRowPress?.(props.rowKey(row())) : undefined}
                style={{ flexDirection: "row", alignItems: "stretch", height: rowHeight() }}
                hoverStyle={{ backgroundColor: theme().color.rowHover }}
                focusVisibleStyle={{ backgroundColor: theme().color.rowHover }}
              >
                <Each of={props.columns} key={(column) => column.key}>
                  {(column) => <TableCell style={cellStyle(column().width)}>{props.cell(row, column)}</TableCell>}
                </Each>
                <If when={props.actions}>
                  {(actions) => (
                    <View
                      style={{ width: actions().width, flexShrink: 0, flexDirection: "row", alignItems: "center", gap: theme().space.xs }}
                    >
                      {actions().render(row)}
                    </View>
                  )}
                </If>
              </View>
            )}
          </List>
        </If>
      </TableBody>
    </Table>
  );
}
