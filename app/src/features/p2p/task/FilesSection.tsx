// 任务详情「文件」：目录树、是否下载、优先级、重命名，以及这个任务的下载方式。
import type { JSX } from "nsh";
import { computed, List, signal, untracked, View } from "nsh";
import { fmt, t, translate } from "../../../i18n";
import {
  btMetadataReady,
  canForceRecheck,
  canSetPiecePicking,
  PRIORITY_LEVELS,
  priorityLabelKey,
} from "../../../shared/downloads";
import { type BtDirectory, type BtTreeRow, btTreeView, buildBtTree } from "../../../shared/files";
import type { BtFilesDto, BtTaskFileDto } from "../../../shared/protocol";
import { activeComputed, toast, usePageState } from "../../../shell";
import { session, task, taskView } from "../../../store";
import {
  type ActionEntry,
  ActionMenu,
  Button,
  Checkbox,
  ContextMenu,
  EmptyState,
  FileIcon,
  Icon,
  IconButton,
  Row,
  SearchField,
  Section,
} from "../../../ui";
import { attempt } from "../../group/actions";
import { AdjustSheet } from "./AdjustSheet";
import { checkOf, filesByIndex, indexDirectories, type RowStats, sameShape, statsOfRow } from "./fileIndex";
import { FileSheet } from "./FileSheet";
import { fileBlock, openFile, percent, setPriority, shareFile, useFiles, wanted } from "./files";
import { PollStatus } from "./parts";
import type { Poll } from "./poll";
import { SpeedLimitRow } from "./SpeedLimit";
import { createTaskSwitch } from "./switches";

const SEARCH_FROM = 13;
const MAX_INDENT = 4;

export function FilesSection(props: { taskId: string }): JSX.Element {
  const view = () => taskView(props.taskId);
  const ready = () => {
    const current = view();
    return current !== undefined && btMetadataReady(current);
  };
  return (
    <View class="gap-6 self-stretch">
      <If when={ready()} else={<NoMetadata taskId={props.taskId} />}>
        <FileTable taskId={props.taskId} />
      </If>
      <Picking taskId={props.taskId} />
    </View>
  );
}

/** 磁力链接还没换到种子信息：说明在等什么、现在能做什么。 */
function NoMetadata(props: { taskId: string }): JSX.Element {
  const running = () => {
    const state = taskView(props.taskId)?.state;
    return state === "downloading" || state === "pending";
  };
  return (
    <EmptyState
      icon={running() ? "loader-circle" : "folder-tree"}
      title={running() ? t("appPeerMetaWaiting") : t("appPeerMetaStopped")}
      message={running() ? t("appPeerMetaWaitingMessage") : t("appPeerMetaStoppedMessage")}
      actions={
        running() || task(props.taskId) === undefined
          ? []
          : [
              {
                label: t("appPeerMetaStart"),
                icon: "play",
                disabled: session.readonly(),
                onPress: () => void attempt(() => session.rpc.daemon.task.resume({ taskId: props.taskId })),
              },
            ]
      }
    />
  );
}

function FileTable(props: { taskId: string }): JSX.Element {
  const poll = useFiles(() => props.taskId);
  const query = usePageState("btFilesQuery", () => "");
  const collapsed = usePageState<ReadonlySet<string>>("btFilesCollapsed", () => new Set());
  const adjusting = signal(false);
  const chosen = signal<number | null>(null);
  const chosenOpen = signal(false);

  const files = () => poll.data()?.files ?? [];
  // 每轮的进度都不同；各行只在这两个结论真的变化时才换控件。
  const editable = computed(() => poll.data()?.editable === true && !session.readonly());
  const blocked = computed(() => {
    const owner = task(props.taskId);
    return owner === undefined ? undefined : fileBlock(owner);
  });
  const byIndex = activeComputed(() => filesByIndex(files()));
  let shape: { files: readonly BtTaskFileDto[]; tree: BtDirectory } | null = null;
  const tree = activeComputed(() => {
    if (shape === null || !sameShape(shape.files, files())) shape = { files: files(), tree: buildBtTree(files()) };
    return shape.tree;
  });
  const view = activeComputed(() =>
    btTreeView(tree(), { query: query(), category: "all", extension: "" }, { column: "name", direction: "ascending" }, collapsed()),
  );
  const included = activeComputed(() => (query().trim() === "" ? null : new Set(view().matching)));
  const directories = activeComputed(() => indexDirectories(tree(), byIndex(), included()));
  const picked = activeComputed(() => {
    let count = 0;
    let size = 0;
    for (const file of files()) {
      if (!wanted(file)) continue;
      count += 1;
      size += Math.max(0, file.size);
    }
    return { count, size };
  });

  const toggle = (path: string) => {
    const next = new Set(collapsed());
    if (!next.delete(path)) next.add(path);
    collapsed.set(next);
  };
  const edit = (index: number) => {
    chosen.set(index);
    chosenOpen.set(true);
  };
  const use = (index: number, action: typeof openFile) => {
    const file = byIndex()[index];
    const owner = task(props.taskId);
    if (file !== undefined && owner !== undefined) void action(owner, files(), file);
  };

  return (
    <>
      <PollStatus poll={poll} />
      <If when={poll.data()}>
        <Section
          title={t("appPeerFilesCount", { n: files().length })}
          description={[t("appPeerFilesPicked", { n: picked().count, size: fmt.bytes(picked().size) }), blocked()].filter(Boolean).join("\n")}
          action={
            editable() && files().length > 1 ? (
              <Button variant="ghost" size="sm" label={t("appPeerAdjust")} onPress={() => adjusting.set(true)} />
            ) : undefined
          }
          plain
        >
          <If when={files().length >= SEARCH_FROM}>
            <SearchField value={query()} onChange={(value) => query.set(value)} placeholder={t("btFileSearchPlaceholder")} />
          </If>
          <Section>
            <List
              viewport="parent"
              each={view().rows}
              keyExtractor={(row) => row.key}
              estimatedItemSize={64}
              testID="bt-files"
              empty={<EmptyState icon="search" title={t("appPeerFilesNoMatch")} />}
            >
              {(row, index) => (
                <TreeRow
                  row={row()}
                  first={index() === 0}
                  stats={statsOfRow(row(), directories(), byIndex())}
                  poll={poll}
                  taskId={props.taskId}
                  editable={editable()}
                  present={blocked() === null}
                  onToggle={toggle}
                  onEdit={edit}
                  onOpen={(index) => use(index, openFile)}
                  onShare={(index) => use(index, shareFile)}
                />
              )}
            </List>
          </Section>
        </Section>
      </If>
      <AdjustSheet
        open={adjusting()}
        onClose={() => adjusting.set(false)}
        taskId={props.taskId}
        poll={poll}
        tree={tree()}
        byIndex={byIndex()}
      />
      <FileSheet
        open={chosenOpen()}
        onClose={() => chosenOpen.set(false)}
        file={byIndex()[chosen() ?? -1]}
        taskId={props.taskId}
        poll={poll}
      />
    </>
  );
}

function TreeRow(props: {
  row: BtTreeRow;
  first: boolean;
  stats: RowStats;
  poll: Poll<BtFilesDto>;
  taskId: string;
  editable: boolean;
  /** 下载完的文件就在这部手机上。 */
  present: boolean;
  onToggle: (path: string) => void;
  onEdit: (index: number) => void;
  onOpen: (index: number) => void;
  onShare: (index: number) => void;
}): JSX.Element {
  const indices = () => (props.row.type === "dir" ? props.row.indices : [props.row.file.index]);
  const checked = () => checkOf(props.stats);
  const level = () => props.stats.level;
  const detail = () => {
    const { downloaded } = props.stats;
    const size = props.row.type === "dir" ? props.row.size : props.row.file.size;
    const parts: string[] = [];
    if (props.row.type === "dir") parts.push(t("appPeerFilesCount", { n: indices().length }));
    parts.push(fmt.bytes(size));
    if (checked() === false) parts.push(t("btFilePrioritySkip"));
    else if (downloaded < size) parts.push(percent(downloaded, size));
    const shared = level();
    if (shared === "high" || shared === "maximum") {
      parts.push(t("appPeerPriority", { level: translate(priorityLabelKey(shared)) }));
    }
    return parts.join(" · ");
  };
  /** 没有选择下载的文件不在磁盘上。 */
  const usable = computed(() => props.present && props.row.type !== "dir" && checked() !== false);
  const press = () => {
    const { row } = props;
    if (row.type === "dir") props.onToggle(row.path);
    else if (props.editable) props.onEdit(row.file.index);
    else props.onOpen(row.file.index);
  };
  const hint = () => {
    if (props.row.type === "dir") return t(props.row.collapsed ? "appPeerExpand" : "appPeerCollapse");
    return props.editable ? undefined : t("openFile");
  };
  const items = (): ActionEntry[] => {
    const { row } = props;
    if (props.editable || row.type === "dir") {
      return PRIORITY_LEVELS.map((item) => ({
        id: item,
        label: translate(priorityLabelKey(item)),
        checked: level() === item,
        onSelect: () => void setPriority(props.poll, props.taskId, new Set(indices()), item),
      }));
    }
    const { index } = row.file;
    return [
      { id: "open", label: t("openFile"), icon: "external-link", onSelect: () => props.onOpen(index) },
      { id: "share", label: t("appShareFile"), icon: "share-2", onSelect: () => props.onShare(index) },
    ];
  };
  return (
    <View style={{ paddingLeft: Math.min(props.row.depth, MAX_INDENT) * 16 }}>
      <ContextMenu title={props.row.name} surface="card" disabled={!props.editable && !usable()} items={items()}>
        <Row
          title={props.row.name}
          description={detail()}
          leading={
            props.row.type === "dir" ? (
              <Icon name={props.row.collapsed ? "folder" : "folder-open"} size={24} tone="muted" />
            ) : (
              <FileIcon name={props.row.name} />
            )
          }
          control={
            props.editable ? (
              <Checkbox
                checked={checked()}
                onChange={(on) => void setPriority(props.poll, props.taskId, new Set(indices()), on ? "normal" : "skip")}
                accessibilityLabel={t("appPeerDownloadThis", { name: props.row.name })}
                testID={`bt-want-${props.row.key}`}
              />
            ) : usable() ? (
              <ActionMenu
                title={props.row.name}
                trigger={
                  <IconButton
                    icon="ellipsis"
                    label={`${t("moreActions")} ${props.row.name}`}
                    testID={`bt-more-${props.row.key}`}
                  />
                }
                items={items()}
              />
            ) : undefined
          }
          accessory="none"
          separator={!props.first}
          accessibilityHint={hint()}
          onPress={props.row.type === "dir" || props.editable || usable() ? press : undefined}
        />
      </ContextMenu>
    </View>
  );
}

/** 只影响这个任务的下载方式；完成后不再适用。 */
function Picking(props: { taskId: string }): JSX.Element {
  const taskId = untracked(() => props.taskId);
  const view = () => taskView(taskId);
  const shown = () => {
    const current = view();
    return current !== undefined && canSetPiecePicking([current]) ? current : undefined;
  };
  const sequential = createTaskSwitch(
    () => view()?.btSequential === true,
    (calls, next) => calls.setPiecePicking({ taskId, sequential: next }),
  );
  const endsFirst = createTaskSwitch(
    () => view()?.btFirstLastPiecesFirst === true,
    (calls, next) => calls.setPiecePicking({ taskId, firstLastPiecesFirst: next }),
  );
  const recheck = async () => {
    if (await attempt(() => session.rpc.daemon.task.recheck({ taskId }))) {
      toast.show({ text: t("btForceRecheckStarted", { name: view()?.name ?? "" }) });
    }
  };
  return (
    <If when={shown()}>
      {(current) => (
        <Section title={t("appPeerPicking")}>
          <Row
            title={t("btSequentialDownload")}
            description={t("appPeerSequentialHint")}
            toggle={sequential}
            readOnly={session.readonly()}
          />
          <Row
            title={t("btFirstLastPiecesFirst")}
            description={t("appPeerFirstLastHint")}
            toggle={endsFirst}
            readOnly={session.readonly()}
          />
          <SpeedLimitRow taskId={taskId} kind="download" />
          <If when={canForceRecheck([current()]) && btMetadataReady(current())}>
            <Row
              title={t("btForceRecheck")}
              description={t("appPeerRecheckHint")}
              accessory="none"
              tone="primary"
              readOnly={session.readonly()}
              onPress={() => void recheck()}
            />
          </If>
        </Section>
      )}
    </If>
  );
}
