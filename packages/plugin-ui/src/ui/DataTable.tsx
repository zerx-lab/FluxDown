// 数据表格：表头 + 虚拟滚动的定高行。列宽为固定像素或均分剩余空间，行操作列定宽以与表头对齐。
// 触屏或窄屏上放不下时改为逐行卡片：第一列作标题，其余列写「列名：值」，操作在卡片底部。
import type { JSX } from "nsh";
import { List, platform, Scroll, signal, Text, View, windowSize } from "nsh";
import { Table, TableBody, TableCell, TableHead, TableHeader, TableRow } from "nsh/base";
import { compact, controlHeight, touch } from "./responsive";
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
  /** `stacked`：这次画在窄屏卡片里，长内容可以换行。 */
  cell: (row: () => T, column: () => C, stacked: boolean) => JSX.Element;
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
  const rowHeight = () => controlHeight() + theme().space.xs;
  const visibleRows = () => props.maxVisibleRows ?? 12;
  // 量到之前按整个界面的宽度估。
  const measured = signal(0);
  const stacked = () => {
    const available = measured() || windowSize().width;
    // 每列至少留这么宽；写了更窄的 `width` 时按它算。
    const least = touch() ? 120 : 64;
    let needed = props.actions?.width ?? 0;
    for (const column of props.columns) needed += Math.min(column.width || least, least);
    return needed > available && (touch() || compact());
  };
  const emptyText = () => (
    <If when={props.empty}>
      {(empty) => (
        <Text style={{ ...theme().text.sm, color: theme().color.mutedForeground, padding: theme().space.md }}>
          {empty()}
        </Text>
      )}
    </If>
  );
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

  const card = (row: () => T) => (
    <View
      onPress={props.onRowPress ? () => props.onRowPress?.(props.rowKey(row())) : undefined}
      style={{
        alignSelf: "stretch",
        flexShrink: 0,
        gap: theme().space.xs,
        padding: theme().space.md,
        marginBottom: theme().space.sm,
        borderWidth: 1,
        borderColor: theme().color.border,
        borderRadius: theme().radius.md,
      }}
      activeStyle={props.onRowPress ? { backgroundColor: theme().color.rowHover } : undefined}
      focusVisibleStyle={{ backgroundColor: theme().color.rowHover }}
    >
      <Each of={props.columns} key={(column) => column.key}>
        {(column, index) => (
          <If
            when={index() > 0}
            else={<View style={{ alignSelf: "stretch", minWidth: 0 }}>{props.cell(row, column, true)}</View>}
          >
            <View style={{ flexDirection: "row", alignItems: "center", gap: theme().space.sm }}>
              <Text
                style={{ ...theme().text.xs, width: "35%", flexShrink: 0, color: theme().color.mutedForeground }}
              >
                {column().title}
              </Text>
              <View style={{ flexGrow: 1, flexShrink: 1, flexBasis: 0, minWidth: 0 }}>
                {props.cell(row, column, true)}
              </View>
            </View>
          </If>
        )}
      </Each>
      <If when={props.actions}>
        {(actions) => (
          <View
            style={{
              flexDirection: "row",
              flexWrap: "wrap",
              alignItems: "center",
              justifyContent: "flex-end",
              gap: theme().space.xs,
            }}
          >
            {actions().render(row)}
          </View>
        )}
      </If>
    </View>
  );

  const cards = () => (
    <View
      testID={props.testID}
      role="list"
      accessibilityLabel={props.accessibilityLabel}
      style={{ alignSelf: "stretch", minWidth: 0 }}
    >
      <If when={props.rows.length > 0} else={emptyText()}>
        <If
          when={props.rows.length > visibleRows()}
          else={
            // 卡片高度随内容变化：按内容撑开，超过屏高的七成后在表内滚动。
            <Scroll style={{ flexGrow: 0, maxHeight: Math.round(windowSize().height * 0.7) }}>
              <Each of={props.rows} key={props.rowKey}>
                {(row) => card(row)}
              </Each>
            </Scroll>
          }
        >
          <List
            each={props.rows}
            keyExtractor={props.rowKey}
            estimatedItemSize={rowHeight() * 3}
            style={{ height: Math.round(windowSize().height * 0.7) }}
          >
            {(row) => card(row)}
          </List>
        </If>
      </If>
    </View>
  );

  const table = () => (
    <Table
      // iOS 上有标签的表格会被旁白读成一个元素，行内按钮按不到。
      accessible={platform.os === "ios" ? false : undefined}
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
        <If when={props.rows.length > 0} else={emptyText()}>
          <List
            each={props.rows}
            keyExtractor={props.rowKey}
            estimatedItemSize={rowHeight()}
            style={{ height: rowHeight() * Math.min(props.rows.length, visibleRows()) }}
          >
            {(row) => (
              <View
                role="row"
                onPress={props.onRowPress ? () => props.onRowPress?.(props.rowKey(row())) : undefined}
                style={{ flexDirection: "row", alignItems: "stretch", height: rowHeight() }}
                hoverStyle={{ backgroundColor: theme().color.rowHover }}
                activeStyle={touch() && props.onRowPress ? { backgroundColor: theme().color.rowHover } : undefined}
                focusVisibleStyle={{ backgroundColor: theme().color.rowHover }}
              >
                <Each of={props.columns} key={(column) => column.key}>
                  {(column) => (
                    <TableCell style={cellStyle(column().width)}>{props.cell(row, column, false)}</TableCell>
                  )}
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

  return (
    <View style={{ alignSelf: "stretch", minWidth: 0 }} onLayout={({ bounds }) => measured.set(bounds.size.width)}>
      <If when={stacked()} else={table()}>
        {cards()}
      </If>
    </View>
  );
}
