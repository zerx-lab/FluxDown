// 打开应用时先显示哪个筛选。只在冷启动时用一次，之后跟随用户的选择。
import { untracked } from "nsh";
import type { DownloadStatusFilter } from "../../shared/downloads";
import { downloads, prefs } from "../../store";

export const OPEN_STATUSES = ["all", "incomplete", "completed", "failed", "paused"] as const satisfies readonly DownloadStatusFilter[];
export type OpenStatus = (typeof OPEN_STATUSES)[number];

const KEY = "ui.downloads.open_status";

export const openStatus = (): OpenStatus => prefs.choice(KEY, OPEN_STATUSES, "all");

export const setOpenStatus = (status: OpenStatus): Promise<void> => prefs.set(KEY, status);

export function applyOpenStatus(): void {
  downloads.setFilters({ status: untracked(openStatus) });
}
