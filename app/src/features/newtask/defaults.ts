// 一台主机上新建下载的默认去处：保存目录、分类、队列、线程数；以及提交后记住的目录。规则与 Web 相同。
import { untracked } from "nsh";
import type { CategoryRouteDto, CustomCategoryDto, JsonValue, QueueDto } from "../../shared/protocol";
import { MAIN_QUEUE_ID } from "../../shared/protocol";
import { categoriesFromPreference } from "../../shared/downloads";
import {
  CATEGORY_SAVE_DIR_HISTORY_PREF,
  categoryModeFromPreference,
  categoryModePreference,
  type CategoryPickMode,
  LAST_CATEGORY_MODE_PREF,
  pickableCategories,
  readCategorySaveDirHistory,
  readSaveDirHistory,
  recordCategorySaveDir,
  recordSaveDir,
  routeFromCategories,
  SAVE_DIR_HISTORY_ENABLED_PREF,
  SAVE_DIR_HISTORY_PREF,
  saveDirChoices,
} from "../../shared/files";
import type { TargetSession } from "../../store";
import type { Place } from "./form";

type Data = TargetSession["data"];

export interface HostDefaults {
  /** 按分类改写之前的目录：开了「记住上次目录」用上次的，否则用主机的默认目录。 */
  saveDir: string;
  queueId: string;
  queues: readonly QueueDto[];
  /** 有自己目录、可以指定的分类。 */
  categories: readonly CustomCategoryDto[];
  /** 上次选的分类方式。 */
  category: CategoryPickMode;
  route: CategoryRouteDto;
  config: Readonly<Record<string, string>>;
}

/** `engineDir`：主机没有设置默认目录时，下载引擎自己用的目录。 */
export function hostDefaults(data: Data, engineDir: string): HostDefaults {
  const config = data.daemonField("config")?.values ?? {};
  const preferences = preferencesOf(data);
  const setting = (key: string) => (config[key] ?? "").trim();
  const last = preferences["download.last_save_dir"];
  const remembered = preferences["download.remember_last_save_dir"] === true && typeof last === "string" ? last : "";
  const queues = data.daemonField("queues") ?? [];
  const queueId = setting("default_queue_id");
  const categories = categoriesFromPreference(preferences["custom_categories"]);
  return {
    saveDir: remembered || setting("default_save_dir") || engineDir,
    queueId: queues.some((queue) => queue.queueId === queueId) ? queueId : MAIN_QUEUE_ID,
    queues,
    categories: pickableCategories(categories),
    category: categoryModeFromPreference(preferences[LAST_CATEGORY_MODE_PREF], categories),
    route: routeFromCategories(categories),
    config,
  };
}

/** 队列自己定了线程数时用队列的。 */
export function defaultSegments(defaults: HostDefaults, queueId: string): number {
  const own = defaults.queues.find((queue) => queue.queueId === queueId)?.defaultSegments ?? 0;
  return own > 0 ? own : Number.parseInt(defaults.config["default_segments"] ?? "", 10) || 0;
}

/** 最近用过的目录，这个分类用过的在前，不含当前的。 */
export function recentDirs(data: Data, categoryId: string | null, current: string): string[] {
  const preferences = preferencesOf(data);
  if (preferences[SAVE_DIR_HISTORY_ENABLED_PREF] === false) return [];
  const byCategory = readCategorySaveDirHistory(preferences[CATEGORY_SAVE_DIR_HISTORY_PREF]);
  const own = categoryId === null ? [] : (byCategory[categoryId] ?? []);
  return saveDirChoices(own, readSaveDirHistory(preferences[SAVE_DIR_HISTORY_PREF]), current);
}

/** 建好任务后记住分类方式与目录；关掉历史时只更新「上次的目录」。 */
export function rememberPlace(target: Pick<TargetSession, "data" | "settings">, place: Place): void {
  const preferences = untracked(() => preferencesOf(target.data));
  const { requestDir: dir, category, categoryId, chosen } = place;
  const save = (key: string, value: JsonValue | null) => {
    if (value !== null) void target.settings.set(key, value);
  };
  save(LAST_CATEGORY_MODE_PREF, categoryModePreference(category));
  save("download.last_save_dir", dir);
  if (preferences[SAVE_DIR_HISTORY_ENABLED_PREF] === false) return;
  save(SAVE_DIR_HISTORY_PREF, recordSaveDir(readSaveDirHistory(preferences[SAVE_DIR_HISTORY_PREF]), dir));
  if (categoryId === null || !chosen) return;
  const byCategory = readCategorySaveDirHistory(preferences[CATEGORY_SAVE_DIR_HISTORY_PREF]);
  save(CATEGORY_SAVE_DIR_HISTORY_PREF, recordCategorySaveDir(byCategory, categoryId, dir));
}

const preferencesOf = (data: Data): Readonly<Record<string, JsonValue>> => data.agentField("preferences")?.values ?? {};
