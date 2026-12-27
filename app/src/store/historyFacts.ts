// 整理历史列表时用到的任务字段。完整的 `DownloadTaskView` 每个要几微秒，10 万个任务会卡住界面，
// 所以整理只看这些字段，行的内容由界面按需读。对象同时就是列表的一行。
import type { DownloadTaskView, RowKey, TaskState } from "../shared/downloads";
import {
  addToCounts,
  buildLocalView,
  compareNatural,
  countsState,
  displayName,
  emptyGroupCounts,
  flatten,
  groupRowKey,
  isSeeding,
  localKey,
  memberDir,
  parseTimestampSecs,
  sourceSite,
  stateOfStatus,
  urlHost,
} from "../shared/downloads";
import type { GroupDto, TaskDto } from "../shared/protocol";
import { TASK_STATUS } from "../shared/protocol";
import type { DownloadOrder } from "./downloadOptions";
import type { HistoryGroup, HistoryTask } from "./historyList";
import { sameData } from "./sameData";

interface Fields {
  readonly name: string;
  readonly state: TaskState;
  readonly sizeBytes: number;
  readonly createdAtSecs: number;
  /** 没有完成时为 0。 */
  readonly completedAtSecs: number;
  readonly queueOrder: number;
  readonly queueId: string;
  /** 小写的名称与来源站点，第一次用到时才算。 */
  nameFold?: string;
  site?: string;
}

export interface TaskFacts extends HistoryTask, Fields {
  readonly preparing: boolean;
  readonly seeding: boolean;
  readonly downloadedBytes: number;
  readonly groupId: string;
  /** 本机任务；远端任务为 `null`。 */
  readonly task: TaskDto | null;
  /** 远端任务；本机任务为 `null`。 */
  readonly remote: DownloadTaskView | null;
}

/** 任务组的一行，各字段是符合筛选的成员的合计。 */
export interface GroupFacts extends HistoryGroup, Fields {}

export type Facts = TaskFacts | GroupFacts;

export function factsOfTask(task: TaskDto): TaskFacts {
  const state = stateOfStatus(task.status);
  return {
    type: "task",
    key: localKey(task.taskId),
    name: task.fileName,
    state,
    preparing: task.status === TASK_STATUS.preparing,
    seeding: isSeeding({ source: "local", state, seedingStatus: task.seedingStatus }),
    sizeBytes: Math.max(0, task.totalBytes),
    downloadedBytes: Math.max(0, task.downloadedBytes),
    createdAtSecs: parseTimestampSecs(task.createdAt),
    completedAtSecs: state === "completed" ? Math.max(0, parseTimestampSecs(task.completedAt)) : 0,
    queueOrder: task.queueOrder,
    queueId: task.queueId,
    groupId: task.groupId,
    task,
    remote: null,
  };
}

export function factsOfRemote(remote: DownloadTaskView): TaskFacts {
  const { key, name, state, preparing, sizeBytes, downloadedBytes } = remote;
  const { createdAtSecs, completedAtSecs, queueOrder, queueId } = remote;
  return {
    type: "task",
    key,
    name,
    state,
    preparing,
    seeding: false,
    sizeBytes,
    downloadedBytes,
    createdAtSecs,
    completedAtSecs,
    queueOrder,
    queueId,
    groupId: "",
    task: null,
    remote,
  };
}

/**
 * `members` 不为空，次序不限。规则同网页端的任务组行：大小相加，完成时间取最晚，添加时间缺失时取成员最早的。
 * 成员分属几个队列时算作最早添加的那个的，换排序方式不会跟着变。
 */
export function factsOfGroup(group: GroupDto, members: readonly TaskFacts[], compare: Compare): GroupFacts {
  const { groupId, saveDir } = group;
  const counts = emptyGroupCounts();
  let sizeBytes = 0;
  let completedAtSecs = 0;
  let earliest = Number.POSITIVE_INFINITY;
  let queueOrder = Number.POSITIVE_INFINITY;
  let oldest = members[0];
  for (const member of members) {
    addToCounts(counts, member);
    sizeBytes += member.sizeBytes;
    completedAtSecs = Math.max(completedAtSecs, member.completedAtSecs);
    if (member.createdAtSecs > 0) earliest = Math.min(earliest, member.createdAtSecs);
    queueOrder = Math.min(queueOrder, member.queueOrder);
    if (newestFirst(member, oldest) > 0) oldest = member;
  }
  const createdAtSecs = Number(group.createdAt) || 0;
  let keys: readonly RowKey[] | null = null;
  return {
    type: "group",
    key: groupRowKey(groupId),
    groupId,
    name: displayName(group.name, saveDir, groupId),
    count: members.length,
    orderedKeys: () => (keys ??= orderedKeys(saveDir, [...members].sort(compare))),
    state: countsState(counts),
    sizeBytes,
    createdAtSecs: createdAtSecs > 0 ? createdAtSecs : Number.isFinite(earliest) ? earliest : 0,
    completedAtSecs,
    queueOrder,
    queueId: oldest.queueId,
    site: urlHost(group.sourceUrl),
  };
}

/** 同一目录里同名的按 `members` 原来的次序。 */
function orderedKeys(saveDir: string, members: readonly TaskFacts[]): RowKey[] {
  const items = members.map((member) => ({
    dir: memberDir(saveDir, member.task?.saveDir ?? ""),
    nameFold: foldOf(member),
    sizeBytes: member.sizeBytes,
  }));
  return flatten(items, () => false).flatMap((item) => (item.type === "member" ? [members[item.index].key] : []));
}

/** 名单、位置与标题都不受影响。只有进度变了时为真。 */
export function sameFacts(left: TaskFacts, right: TaskFacts): boolean {
  return (
    left.state === right.state &&
    left.preparing === right.preparing &&
    left.seeding === right.seeding &&
    left.sizeBytes === right.sizeBytes &&
    left.createdAtSecs === right.createdAtSecs &&
    left.completedAtSecs === right.completedAtSecs &&
    left.queueOrder === right.queueOrder &&
    left.queueId === right.queueId &&
    left.groupId === right.groupId &&
    left.name === right.name &&
    left.remote?.url === right.remote?.url &&
    left.remote?.toDevice === right.remote?.toDevice &&
    sameSource(left.task, right.task)
  );
}

function sameSource(left: TaskDto | null, right: TaskDto | null): boolean {
  if (left === right || left === null || right === null) return left === right;
  return (
    sameData(left.properties, right.properties) &&
    left.url === right.url &&
    left.originUrl === right.originUrl &&
    left.referrer === right.referrer &&
    left.saveDir === right.saveDir
  );
}

/** 按分类规则判断时才需要的完整视图。 */
export const viewOf = (facts: TaskFacts): DownloadTaskView | null =>
  facts.remote ?? (facts.task === null ? null : buildLocalView(facts.task, null, false, null, undefined, false));

export const tagsOf = (facts: TaskFacts): readonly string[] =>
  (facts.task ?? facts.remote?.dto)?.properties?.tags ?? [];

export function siteOf(facts: Facts): string {
  if (facts.site === undefined) {
    const { task, remote } = facts as TaskFacts;
    if (remote !== null) facts.site = sourceSite(remote);
    else facts.site = task === null ? "" : urlHost(task.referrer) || urlHost(task.url);
  }
  return facts.site;
}

const foldOf = (facts: Fields): string => (facts.nameFold ??= facts.name.toLowerCase());

export type Compare = (left: Facts, right: Facts) => number;

const byText = (left: string, right: string): number => (left < right ? -1 : left > right ? 1 : 0);

/** 后加的在前；同时添加的再按键，保证顺序唯一。 */
const newestFirst: Compare = (left, right) =>
  right.createdAtSecs - left.createdAtSecs || right.queueOrder - left.queueOrder || byText(left.key, right.key);

/** 规则同网页端的 `compareViews`。 */
export function comparator({ sortKey, sortDir }: Pick<DownloadOrder, "sortKey" | "sortDir">): Compare {
  const sign = sortDir === "asc" ? 1 : -1;
  switch (sortKey) {
    case "completed_at":
      return (left, right) => {
        const [a, b] = [left.completedAtSecs, right.completedAtSecs];
        if (a === b) return newestFirst(left, right);
        // 没有完成时间的恒在最后，与方向无关。
        return a === 0 ? 1 : b === 0 ? -1 : sign * (a - b);
      };
    case "created":
      return (left, right) => sign * (left.createdAtSecs - right.createdAtSecs) || newestFirst(left, right);
    case "size":
      return (left, right) => sign * (left.sizeBytes - right.sizeBytes) || newestFirst(left, right);
    case "name":
      return (left, right) => {
        const [a, b] = [foldOf(left), foldOf(right)];
        return sign * (compareNatural(a, b) || byText(a, b)) || newestFirst(left, right);
      };
  }
}
