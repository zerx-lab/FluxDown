// 键控数据节点：table / list。行按 `key` 复用单元格，大数据只渲染可见行。
import { computed, List, Text, View } from "nsh";
import type { ViewNode } from "../protocol";
import { Badge, Button, DataTable, Progress, type TableColumn, theme } from "../ui";
import { controlHeight, TOUCH_TARGET, touch } from "../ui/responsive";
import { usePortable } from "./context";
import { cellText } from "./format";
import { optStr, type Record_, records, str } from "./props";
import { toneColor } from "./tones";

type Props = { node: () => ViewNode };

interface Column extends TableColumn {
  kind: string;
}

const MAX_VISIBLE_ROWS = 12;

/** 行操作按钮的估算宽度：表头要留出同样宽的占位，而文字宽度无法同步测量。 */
function actionsWidth(actions: readonly Record_[]): number {
  let width = 8;
  for (const action of actions) {
    let text = 0;
    for (const char of str(action, "label")) text += char.codePointAt(0)! >= 0x2e80 ? 13 : 7.5;
    const button = Math.ceil(text) + 18;
    width += (touch() ? Math.max(TOUCH_TARGET, button) : button) + 4;
  }
  return width;
}

function Cell(props: { column: () => Column; row: () => Record_; stacked: boolean }) {
  const { session } = usePortable();
  const kind = computed(() => props.column().kind);
  const value = () => props.row()[props.column().key];
  return (
    <>
      {kind() === "progress" && Number.isFinite(value()) ? (
        <ProgressCell value={value()} title={props.column().title} />
      ) : kind() === "badge" ? (
        <BadgeCell value={value()} />
      ) : (
        <Text
          style={{
            ...theme().text.sm,
            // 卡片里长文件名换行显示全；表格行定高，省略。
            ...(props.stacked ? {} : { numberOfLines: 1 }),
            color: theme().color.foreground,
          }}
        >
          {cellText(kind(), value(), session.frame()?.fileSizeUnits ?? "legacy")}
        </Text>
      )}
    </>
  );
}

function ProgressCell(props: { value: unknown; title: string }) {
  const fraction = () => (typeof props.value === "number" ? Math.min(1, Math.max(0, props.value)) : 0);
  return <Progress value={fraction()} accessibilityLabel={`${props.title} ${Math.round(fraction() * 100)}%`} />;
}

function BadgeCell(props: { value: unknown }) {
  const badge = () => {
    const value = props.value;
    if (typeof value === "string") return { text: value, tone: "neutral" };
    const source = typeof value === "object" && value !== null ? (value as Record_) : undefined;
    return { text: str(source, "text"), tone: str(source, "tone") };
  };
  return (
    <If when={badge().text}>
      <View style={{ alignItems: "flex-start" }}>
        <Badge text={badge().text} color={toneColor(badge().tone)} />
      </View>
    </If>
  );
}

export function TableNode(props: Props) {
  const { session, label } = usePortable();
  const columns = computed<Column[]>(() =>
    records(props.node(), "columns").map((column) => ({
      key: str(column, "key"),
      title: str(column, "title"),
      kind: str(column, "kind") || "text",
      width: typeof column.width === "number" ? column.width : undefined,
    })),
  );
  const rows = computed(() => records(props.node(), "rows"));
  const actions = computed(() => records(props.node(), "rowActions"));
  return (
    <DataTable
      columns={columns()}
      rows={rows()}
      rowKey={(row) => str(row, "key")}
      empty={optStr(props.node().p, "emptyText")}
      maxVisibleRows={MAX_VISIBLE_ROWS}
      accessibilityLabel={label("table")}
      onRowPress={(key) => session.send(props.node().id, { type: "select", key })}
      cell={(row, column, stacked) => <Cell row={row} column={column} stacked={stacked} />}
      actions={
        actions().length === 0
          ? undefined
          : {
              width: actionsWidth(actions()),
              render: (row) => (
                <Each of={actions()} key={(action) => str(action, "id")}>
                  {(action) => (
                    <Button
                      size="sm"
                      label={str(action(), "label")}
                      variant={str(action(), "tone") === "danger" ? "danger" : "ghost"}
                      onPress={() =>
                        session.send(props.node().id, {
                          type: "rowAction",
                          key: str(row(), "key"),
                          action: str(action(), "id"),
                        })
                      }
                    />
                  )}
                </Each>
              ),
            }
      }
    />
  );
}

export function ListNode(props: Props) {
  const { session, label } = usePortable();
  const items = computed(() => records(props.node(), "items"));
  const rowHeight = () => Math.round((controlHeight() + theme().space.xs) * 1.5);
  return (
    <If when={items().length > 0}>
      <List
        each={items()}
        keyExtractor={(item) => str(item, "key")}
        estimatedItemSize={rowHeight()}
        role="list"
        accessibilityLabel={label("list")}
        style={{ height: rowHeight() * Math.min(items().length, MAX_VISIBLE_ROWS) }}
      >
        {(item) => (
          <View
            role="button"
            onPress={() => session.send(props.node().id, { type: "select", key: str(item(), "key") })}
            style={{
              flexDirection: "row",
              alignItems: "center",
              justifyContent: "space-between",
              gap: theme().space.md,
              height: rowHeight(),
              paddingLeft: theme().space.sm,
              paddingRight: theme().space.sm,
              borderBottomWidth: 1,
              borderColor: theme().color.border,
            }}
            hoverStyle={{ backgroundColor: theme().color.rowHover }}
            activeStyle={{ backgroundColor: theme().color.rowHover }}
            focusVisibleStyle={{ backgroundColor: theme().color.rowHover }}
          >
            <View style={{ flexGrow: 1, flexShrink: 1, minWidth: 0 }}>
              {/* 触屏上没有悬停提示可看全标题，允许两行。 */}
              <Text style={{ ...theme().text.sm, numberOfLines: touch() ? 2 : 1, color: theme().color.foreground }}>
                {str(item(), "title")}
              </Text>
              <If when={str(item(), "description")}>
                <Text style={{ ...theme().text.xs, numberOfLines: 1, color: theme().color.mutedForeground }}>
                  {str(item(), "description")}
                </Text>
              </If>
            </View>
            <If when={str(item(), "badge")}>
              <Badge text={str(item(), "badge")} color={toneColor(str(item(), "tone") || "neutral")} />
            </If>
          </View>
        )}
      </List>
    </If>
  );
}
