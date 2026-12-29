// 界面的数据入口（CONTRACT §4）。访问器都是响应式的：在绑定、`computed`、`effect` 里读，数据变化时更新。
import { bridge } from "../bridge";
import type { DownloadTaskView } from "../shared/downloads";
import type { AgentSnapshot, DaemonSnapshot, TaskDto, TaskRuntimeDto } from "../shared/protocol";
import { createStore } from "./create";
import { prefs } from "./devicePrefs";
import type { QueueCount } from "./queueIndex";
import type { TransferTotals } from "./transfers";

export const { session, hosts, hostUpdate, settings, appearance, downloads, drafts, recentSearches } = createStore(
  bridge,
  prefs,
);
export { prefs };
export { saveFailure } from "./saveFailure";

/** 当前主机的整份快照，还没有数据时为 `null`。每批推送都会更新；只用个别字段时用 `agentField`。 */
export const agent = (): AgentSnapshot | null => session.current().data.snapshot();

/** 同 `agent`，下载服务的部分；只用个别字段时用 `daemonField`。 */
export const daemon = (): DaemonSnapshot | null => agent()?.daemon ?? null;

/** 快照里的一个字段；只在它变化时更新。 */
export const agentField = <K extends keyof AgentSnapshot>(key: K): AgentSnapshot[K] | undefined =>
  session.current().data.agentField(key);

export const daemonField = <K extends keyof DaemonSnapshot>(key: K): DaemonSnapshot[K] | undefined =>
  session.current().data.daemonField(key);

/** 一个任务；只在它变化时更新。 */
export const task = (taskId: string): TaskDto | undefined => session.current().data.task(taskId);

/** 一个任务的连接、分段等运行信息；只在它变化时更新。 */
export const taskRuntime = (taskId: string): TaskRuntimeDto | undefined => session.current().data.taskRuntime(taskId);

/** 一个任务的展示视图，含实时速度；`src/shared` 的文案与判定函数用它。 */
export const taskView = (taskId: string): DownloadTaskView | undefined => session.current().data.taskView(taskId);

/** 任务组的成员 id；只在成员增减时更新。 */
export const groupTaskIds = (groupId: string): readonly string[] => session.current().data.groupTaskIds(groupId);

/** 队列的任务数：全部，与未完成的（含失败）；只在数目变化时更新。 */
export const queueCount = (queueId: string): QueueCount => session.current().data.queues.count(queueId);

/** 队列里等待中与已暂停的任务，次序不定；只在它们变化时更新，其他任务的进度不会引起重算。 */
export const startableTasks = (queueId: string): readonly TaskDto[] =>
  session.current().data.queues.startable(queueId);

/** 「传输中」列表：正在下载或准备的任务 id，按开始的先后。 */
export const transferIds = (): readonly string[] => session.current().data.transfers.ids();

/** 「传输中」的合计；没有任务时 `count` 为 0。 */
export const transfers = (): TransferTotals => session.current().data.transfers.totals();

export { COLOR_SCHEMES } from "./appearance";
export { GROUP_BY_OPTIONS, SORT_KEY_OPTIONS } from "./downloadOptions";
export type { ColorScheme } from "./appearance";
export type { DownloadFilters, DownloadGroupBy, DownloadOrder, DownloadSortKey } from "./downloadOptions";
export type { GroupSummary } from "./downloads";
export type { HistoryBucket, HistoryGroup, HistoryList, HistoryRow, HistoryTask } from "./historyList";
export type { HostEntry } from "./hosts";
export type { HostUpdateStage, HostUpdateState } from "./hostUpdate";
export type { PluginEvent, SessionPhase, SessionRevoked } from "./projection";
export type { QueueCount } from "./queueIndex";
export type { SessionRpc } from "./rpc";
export type { SwitchResult, TargetOptions, TargetSession } from "./session";
export type { SettingsAccess } from "./settings";
export type { TaskActivityListener } from "./taskJournal";
export type { TransferTotals } from "./transfers";
