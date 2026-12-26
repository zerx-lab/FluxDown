// 下载页的滚动内容。传输面板与筛选条都在列表头里，和行一起滚动；只创建看得见的行。
import type { JSX } from "nsh";
import { computed, effect, List } from "nsh";
import type { RowKey } from "../../shared/downloads";
import type { HistoryBucket, HistoryGroup, HistoryRow } from "../../store";
import { downloads } from "../../store";
import { usePageScroll } from "../../ui";
import { isJustCreated } from "../newtask/created";
import { EmptyHistory } from "./EmptyHistory";
import { FilterBar } from "./FilterBar";
import { useLiveConditions } from "./filters";
import { BucketHeader, GroupRow, TaskRow } from "./HistoryRow";
import type { RowContext } from "./RowFrame";
import { useRowMotion } from "./rowMotion";
import { TransferPanel } from "./TransferPanel";

const ROW_HEIGHT = 72;

const bucketOf = (row: HistoryRow): HistoryBucket | undefined => (row.type === "bucket" ? row : undefined);
const groupOf = (row: HistoryRow): HistoryGroup | undefined => (row.type === "group" ? row : undefined);
const taskOf = (row: HistoryRow): RowKey | undefined => (row.type === "task" ? row.key : undefined);

export function HistoryList(props: RowContext): JSX.Element {
  const rows = () => downloads.history();
  const page = usePageScroll(rows, (row) => row.key);
  // 列表刚变短时，还没回收的行拿着旧的下标。
  const first = (index: number) => index === 0 || index > rows().length || rows().at(index - 1).type === "bucket";
  useRowMotion();
  useLiveConditions();
  // 刚建的任务在传输面板里亮一次（DESIGN §5）；已经滚下去时先回到顶部，否则看不见。
  const created = computed(() => downloads.panel().some(isJustCreated));
  effect(() => {
    if (created()) page.toTop();
  });
  return (
    <List
      {...page.list}
      class="flex-1"
      estimatedItemSize={ROW_HEIGHT}
      stickyHeaderIndices={rows().headers}
      onTouchStart={() => props.hold("touch", true)}
      onTouchEnd={(event) => props.hold("touch", event.touches.length > 0)}
      onTouchCancel={() => props.hold("touch", false)}
      onScrollDragStart={() => {
        page.list.onScrollDragStart();
        props.hold("drag", true);
      }}
      onScrollDragEnd={() => props.hold("drag", false)}
      header={
        <>
          {page.header()}
          <TransferPanel picks={props.picks} hold={props.hold} />
          <FilterBar />
        </>
      }
      empty={<EmptyHistory />}
      testID="history"
    >
      {(row, index) => (
        <>
          <If when={bucketOf(row())}>{(bucket) => <BucketHeader bucket={bucket()} />}</If>
          <If when={taskOf(row())}>
            {(key) => <TaskRow rowKey={key()} first={first(index())} picks={props.picks} hold={props.hold} />}
          </If>
          <If when={groupOf(row())}>
            {(group) => <GroupRow row={group()} first={first(index())} picks={props.picks} hold={props.hold} />}
          </If>
        </>
      )}
    </List>
  );
}
