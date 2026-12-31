// 历史列表的三种行：分组标题、任务、任务组。
import type { JSX } from "nsh";
import { View } from "nsh";
import { fmt, t } from "../../i18n";
import type { DownloadTaskView, RowKey } from "../../shared/downloads";
import { router, taskNotes } from "../../shell";
import { downloads, type GroupSummary, type HistoryBucket, type HistoryGroup, task } from "../../store";
import { FileIcon, Icon, IconButton, Row, Text } from "../../ui";
import { RowFrame, readerActions, type RowContext } from "./RowFrame";
import { groupRowActions, openDevice, remoteRowActions, type RowActions, type RowButton, taskRowActions } from "./rowActions";
import { displayName, failureReason, historyLine } from "./rowText";

/** 可以折叠：点标题收起这一组。 */
export function BucketHeader(props: { bucket: HistoryBucket }): JSX.Element {
  const collapsed = () => props.bucket.collapsed;
  return (
    <View
      class="min-h-12 flex-row items-center gap-2 self-stretch bg-background px-4 transition-colors duration-120 ease-out active:bg-muted @[600px]:px-6"
      onPress={() => downloads.toggleBucket(props.bucket.key)}
      accessible
      role="button"
      accessibilityLabel={`${props.bucket.label}, ${props.bucket.count}`}
      accessibilityHint={t(collapsed() ? "mobileExpand" : "mobileCollapse")}
      accessibilityState={{ expanded: !collapsed() }}
      testID={`bucket-${props.bucket.key}`}
    >
      <Text variant="meta" weight="strong" lines={1} class="shrink">
        {props.bucket.label}
      </Text>
      <Text variant="meta" tone="muted" numeric>
        {String(props.bucket.count)}
      </Text>
      <Icon name={collapsed() ? "chevron-right" : "chevron-down"} size={16} tone="muted" />
    </View>
  );
}

interface EntryProps extends RowContext {
  /** 分组里的第一行，上边没有分隔线。 */
  first: boolean;
}

function MainButton(props: { action: RowButton; name: string; testID: string }): JSX.Element {
  return (
    <IconButton
      icon={props.action.icon}
      tone="primary"
      label={`${props.action.label} ${props.name}`}
      disabled={props.action.reason !== null}
      onPress={() => void props.action.run()}
      testID={props.testID}
    />
  );
}

export function TaskRow(props: EntryProps & { rowKey: RowKey }): JSX.Element {
  return (
    <If when={downloads.view(props.rowKey)}>
      {(view) => <LoadedTask view={view()} first={props.first} picks={props.picks} hold={props.hold} />}
    </If>
  );
}

function LoadedTask(props: EntryProps & { view: DownloadTaskView }): JSX.Element {
  const view = () => props.view;
  const dto = () => (view().source === "local" ? task(view().taskId) : undefined);
  const actions = (): RowActions => {
    const current = dto();
    return current === undefined ? remoteRowActions(view()) : taskRowActions(current);
  };
  const name = () => displayName(view());
  const line = () => {
    const current = dto();
    return historyLine(view(), current === undefined ? [] : taskNotes(current), downloads.order().groupBy === "date");
  };
  const failed = () => view().state === "failed";
  const main = () => (props.picks.active() ? null : actions().main);
  const shown = () => {
    const detail = router.detail();
    return detail?.name === "task" && detail.taskId === view().taskId;
  };
  const open = () => (view().source === "local" ? router.open({ name: "task", taskId: view().taskId }) : openDevice(view()));
  return (
    <RowFrame
      id={view().key}
      keys={[view().key]}
      name={name()}
      label={`${name()}, ${failed() ? failureReason(view()) : line()}`}
      actions={actions()}
      picks={props.picks}
      hold={props.hold}
    >
      <Row
        title={name()}
        titleLines={2}
        description={line()}
        error={failed() ? failureReason(view()) : null}
        errorLines={2}
        leading={<FileIcon name={view().name} kind={view().isDirectory ? "directory" : undefined} />}
        control={
          <If when={main()}>{(action) => <MainButton action={action()} name={name()} testID={`main-${view().key}`} />}</If>
        }
        accessory={main() === null && !props.picks.active() ? "chevron" : "none"}
        onPress={open}
        actions={readerActions(actions())}
        selected={shown()}
        margin="page"
        separator={!props.first}
        testID={`row-${view().key}`}
      />
    </RowFrame>
  );
}

const EMPTY_GROUP: GroupSummary = {
  total: 0,
  completed: 0,
  failed: 0,
  downloading: 0,
  pending: 0,
  paused: 0,
  downloaded: 0,
  totalBytes: 0,
};

export function GroupRow(props: EntryProps & { row: HistoryGroup }): JSX.Element {
  const summary = () => downloads.group(props.row.groupId) ?? EMPTY_GROUP;
  const actions = () => groupRowActions(props.row.groupId, summary());
  const name = () => props.row.name;
  const line = () => {
    const { completed, total, totalBytes } = summary();
    const count = t("appGroupCount", { done: completed, total });
    return totalBytes > 0 ? `${count} · ${fmt.bytes(totalBytes)}` : count;
  };
  const failure = () => (summary().failed > 0 ? t("appGroupFailed", { n: summary().failed }) : null);
  const main = () => (props.picks.active() ? null : actions().main);
  const shown = () => {
    const detail = router.detail();
    return detail?.name === "group" && detail.groupId === props.row.groupId;
  };
  return (
    <RowFrame
      id={props.row.key}
      keys={props.row.orderedKeys()}
      name={name()}
      label={[name(), line(), failure()].filter(Boolean).join(", ")}
      actions={actions()}
      picks={props.picks}
      hold={props.hold}
    >
      <Row
        title={name()}
        titleLines={2}
        description={line()}
        error={failure()}
        leading={<FileIcon name={name()} kind="directory" />}
        control={
          <If when={main()}>{(action) => <MainButton action={action()} name={name()} testID={`main-${props.row.key}`} />}</If>
        }
        accessory={main() === null && !props.picks.active() ? "chevron" : "none"}
        onPress={() => router.open({ name: "group", groupId: props.row.groupId })}
        actions={readerActions(actions())}
        selected={shown()}
        margin="page"
        separator={!props.first}
        testID={`row-${props.row.key}`}
      />
    </RowFrame>
  );
}
