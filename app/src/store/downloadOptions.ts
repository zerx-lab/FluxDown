// 下载页历史列表的筛选、排序与分组选项。
import type { DownloadStatusFilter, TaskState } from "../shared/downloads";

export const GROUP_BY_OPTIONS = ["date", "none", "status", "type", "queue", "site"] as const;
export type DownloadGroupBy = (typeof GROUP_BY_OPTIONS)[number];

export const SORT_KEY_OPTIONS = ["completed_at", "created", "name", "size"] as const;
export type DownloadSortKey = (typeof SORT_KEY_OPTIONS)[number];

export const SORT_DIRS = ["desc", "asc"] as const;

export interface DownloadOrder {
  groupBy: DownloadGroupBy;
  /** `completed_at` 时没有完成时间的始终在最后。 */
  sortKey: DownloadSortKey;
  sortDir: (typeof SORT_DIRS)[number];
}

/** 各项同时满足；`null` = 不限。 */
export interface DownloadFilters {
  /** `incomplete` = 下载、准备、等待、暂停，不含失败。 */
  status: DownloadStatusFilter;
  category: string | null;
  queueId: string | null;
  tag: string | null;
  /** `LOCAL_DEVICE` 或云设备 id。 */
  deviceId: string | null;
}

export const NO_FILTERS: DownloadFilters = {
  status: "all",
  category: null,
  queueId: null,
  tag: null,
  deviceId: null,
};

/** 计数的单位：任务状态，另加做种（做种的任务同时也是已完成）。 */
export type Tallied = TaskState | "seeding";

/** 每个状态筛选包含什么。「未完成」含已暂停的，与网页端不同。 */
export const STATUS_STATES: Readonly<Record<DownloadStatusFilter, readonly Tallied[]>> = {
  all: ["downloading", "pending", "paused", "completed", "failed"],
  incomplete: ["downloading", "pending", "paused"],
  completed: ["completed"],
  seeding: ["seeding"],
  failed: ["failed"],
  paused: ["paused"],
};
