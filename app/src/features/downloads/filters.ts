// 筛选条与筛选面板共用：状态名称，可选的分类、队列、标签与设备，以及已生效的条件。
import { effect, untracked } from "nsh";
import { t, translate } from "../../i18n";
import type { DownloadStatusFilter } from "../../shared/downloads";
import {
  categoriesFromPreference,
  CategoryIndex,
  categoryLabel,
  LOCAL_DEVICE,
  queueLabelById,
} from "../../shared/downloads";
import { taskFilters } from "../../shell";
import type { DownloadFilters } from "../../store";
import { agentField, daemonField, downloads, hosts, session, settings } from "../../store";

export interface Option {
  id: string;
  label: string;
}

const STATUS_LABELS: Record<DownloadStatusFilter, () => string> = {
  all: () => t("tabAll"),
  incomplete: () => t("statusIncomplete"),
  completed: () => t("tabCompleted"),
  failed: () => t("tabError"),
  paused: () => t("tabPaused"),
  // 做种只在登记了 P2P 的版本里出现，名称由它给出。
  seeding: () => taskFilters().find((entry) => entry.id === "seeding")?.label() ?? "",
};

export const statusLabel = (status: DownloadStatusFilter): string => STATUS_LABELS[status]();

/** 用户可以在外观设置里隐藏状态筛选，此时一律显示全部任务。 */
export const statusBarShown = (): boolean => settings.flag("ui.show_sidebar_status");

const ALWAYS: readonly DownloadStatusFilter[] = ["all", "incomplete", "completed", "failed"];
const isStatus = (id: string): id is DownloadStatusFilter => id in STATUS_LABELS;

/** 筛选条上的状态：已暂停与扩展登记的状态（如做种）有任务或正被选中时才出现。 */
export function statusOptions(): readonly DownloadStatusFilter[] {
  const selected = downloads.filters().status;
  const extra: DownloadStatusFilter[] = ["paused"];
  for (const { id } of taskFilters()) if (isStatus(id)) extra.push(id);
  return [...ALWAYS, ...extra.filter((status) => status === selected || downloads.count(status) > 0)];
}

export function categoryOptions(): Option[] {
  const saved = agentField("preferences")?.values["custom_categories"];
  return new CategoryIndex(categoriesFromPreference(saved))
    .visible()
    .filter(({ dto }) => dto.builtinType !== "all")
    .map(({ dto }) => ({ id: dto.id, label: categoryLabel(translate, dto) }));
}

export function queueOptions(): Option[] {
  const queues = daemonField("queues") ?? [];
  return queues.map(({ queueId }) => ({ id: queueId, label: queueLabelById(translate, queues, queueId) }));
}

/** 用得多的在前。要扫一遍全表，只在打开筛选面板时取一次。 */
export function tagOptions(): Option[] {
  const uses = new Map<string, number>();
  for (const { properties } of untracked(() => daemonField("tasks") ?? [])) {
    for (const tag of properties?.tags ?? []) uses.set(tag, (uses.get(tag) ?? 0) + 1);
  }
  return [...uses].sort(([a, left], [b, right]) => right - left || (a < b ? -1 : 1)).map(([tag]) => ({ id: tag, label: tag }));
}

export const deviceName = (deviceId: string): string =>
  agentField("cloudDevices")?.find((device) => device.deviceId === deviceId)?.name || deviceId;

/** 当前主机与接收过下发任务的设备；没有下发过任务时为空。 */
export function deviceOptions(): Option[] {
  const targets = new Set(agentField("remoteTasks")?.map((task) => task.toDevice));
  if (targets.size === 0) return [];
  return [
    { id: LOCAL_DEVICE, label: hosts.name(session.hostId()) },
    ...[...targets].map((id) => ({ id, label: deviceName(id) })),
  ];
}

export type ConditionKey = Exclude<keyof DownloadFilters, "status">;

export interface Condition {
  key: ConditionKey;
  label: string;
}

const labelOf = (options: readonly Option[], id: string): string => options.find((option) => option.id === id)?.label ?? id;

/** 状态之外已生效的条件，按面板里的次序。 */
export function conditions(): Condition[] {
  const { category, queueId, tag, deviceId } = downloads.filters();
  const active: Condition[] = [];
  if (category !== null) active.push({ key: "category", label: labelOf(categoryOptions(), category) });
  if (queueId !== null) active.push({ key: "queueId", label: labelOf(queueOptions(), queueId) });
  if (tag !== null) active.push({ key: "tag", label: `#${tag}` });
  if (deviceId !== null) active.push({ key: "deviceId", label: labelOf(deviceOptions(), deviceId) });
  return active;
}

/**
 * 在下载页里调用一次：正在筛选的分类或队列被删除（分类也可能被隐藏），或设备没有下发任务可看了之后，去掉这个条件，
 * 否则列表一直是空的，标签上只剩内部 id。主机的数据没到齐时名单可能是空的，不能当作已删除。
 */
export function useLiveConditions(): void {
  effect(() => {
    if (session.phase() !== "ready") return;
    const { category, queueId, deviceId } = downloads.filters();
    const gone = (options: () => readonly Option[], id: string | null) => id !== null && !options().some((option) => option.id === id);
    const change: Partial<DownloadFilters> = {
      ...(gone(categoryOptions, category) ? { category: null } : {}),
      ...(gone(queueOptions, queueId) ? { queueId: null } : {}),
      ...(gone(deviceOptions, deviceId) ? { deviceId: null } : {}),
    };
    if (Object.keys(change).length > 0) untracked(() => downloads.setFilters(change));
  });
}

/** 只清除条件，保留所选状态。 */
export const clearConditions = (): void =>
  downloads.setFilters({ category: null, queueId: null, tag: null, deviceId: null });
