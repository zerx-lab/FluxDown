// 搜索页的内容：把任务、设置、动作排成一个列表。
import { t } from "../../i18n";
import type { RowKey } from "../../shared/downloads";
import type { CommandCandidate, SettingCandidate } from "./model";

/** 最多找出的任务数。 */
export const TASK_LIMIT = 200;

/** 收起时显示的任务数，让设置与动作留在第一屏。 */
const TASKS_FOLDED = 5;

export type Entry =
  | { kind: "header"; key: string; title: string; clearable?: boolean }
  | { kind: "task"; key: string; row: RowKey }
  | { kind: "setting"; key: string; hit: SettingCandidate }
  | { kind: "command"; key: string; hit: CommandCandidate }
  | { kind: "recent"; key: string; text: string }
  | { kind: "more"; key: string; count: string }
  | { kind: "note"; key: string; text: string }
  /** 任务表没有载入、主机又连不上：写明原因，免得被当成没有这个任务。 */
  | { kind: "unreached"; key: string };

export interface Found {
  /** 比 `TASK_LIMIT` 多一个时说明还有更多。 */
  tasks: readonly RowKey[];
  settings: readonly SettingCandidate[];
  commands: readonly CommandCandidate[];
}

const commandRows = (hits: readonly CommandCandidate[]): Entry[] => hits.map((hit) => ({ kind: "command", key: `command:${hit.key}`, hit }));

export function resultEntries(
  found: Found,
  options: { host: string; expanded: boolean; loading: boolean; unreached: boolean },
): Entry[] {
  const entries: Entry[] = [];
  const { tasks, settings, commands } = found;
  if (options.unreached) entries.push({ kind: "unreached", key: "unreached" });
  if (tasks.length > 0) {
    const capped = tasks.length > TASK_LIMIT;
    const folded = !options.expanded && tasks.length > TASKS_FOLDED;
    entries.push({ kind: "header", key: "tasks", title: t("appSearchTasksOn", { host: options.host }) });
    for (const row of tasks.slice(0, folded ? TASKS_FOLDED : TASK_LIMIT)) entries.push({ kind: "task", key: `task:${row}`, row });
    if (folded) entries.push({ kind: "more", key: "more", count: capped ? `${TASK_LIMIT}+` : String(tasks.length) });
    else if (capped) entries.push({ kind: "note", key: "capped", text: t("appSearchMoreTasks", { n: TASK_LIMIT }) });
  }
  if (settings.length > 0) {
    entries.push({ kind: "header", key: "settings", title: t("searchGroupSettings") });
    for (const hit of settings) entries.push({ kind: "setting", key: `setting:${hit.key}`, hit });
  }
  if (commands.length > 0) entries.push({ kind: "header", key: "commands", title: t("appSearchActions") }, ...commandRows(commands));
  if (options.loading && !options.unreached) entries.push({ kind: "note", key: "loading", text: t("appSearchTasksLoading") });
  return entries;
}

/** 没有输入时：最近搜索与常用动作。 */
export function idleEntries(recent: readonly string[], commands: readonly CommandCandidate[]): Entry[] {
  const entries: Entry[] = [];
  if (recent.length > 0) {
    entries.push({ kind: "header", key: "recent", title: t("appSearchRecent"), clearable: true });
    for (const text of recent) entries.push({ kind: "recent", key: `recent:${text}`, text });
  }
  if (commands.length > 0) entries.push({ kind: "header", key: "common", title: t("appSearchCommon") }, ...commandRows(commands));
  return entries;
}
