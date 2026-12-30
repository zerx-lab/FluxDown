// 登记任务动作：出现在哪里、什么时候能用、不能用时的原因。列表、多选、详情页都从登记表取。
import { launch } from "../../../bridge";
import { t } from "../../../i18n";
import { canRename, isBtUrl, isRecording } from "../../../shared/downloads";
import type { TaskDto } from "../../../shared/protocol";
import {
  registerTaskAction,
  router,
  type Sheet,
  type TaskActionEntry,
  type TaskActionState,
  taskBlock,
} from "../../../shell";
import { session, taskView } from "../../../store";
import type { IconName } from "../../../ui";
import { awaitsRetry } from "../../task/model";
import { isOpenRecording } from "../../task/rules";
import { pauseTasks, redownloadTasks, resumeTasks, toggleBoost } from "./commands";
import {
  copyLinks,
  copyNames,
  copyPaths,
  onThisPhone,
  openFolder,
  openTask,
  pathIsUseful,
  shareable,
  shareFiles,
  shareLinks,
} from "./files";
import { deleteBehavior, removeTasks } from "./remove";
import {
  browserOnly,
  filePath,
  hasFile,
  linkOf,
  pausable,
  redownloadable,
  resumable,
  stateOf,
} from "./rules";

const readyIf = (usable: boolean): TaskActionState => (usable ? "ready" : "hidden");

/** 要主机执行的动作：断线期间照常显示，写明重连后可用。 */
const onHost = (state: TaskActionState): TaskActionState =>
  state === "ready" && session.readonly() ? { reason: t("appActionOffline") } : state;

/** 主机现在都不会下载时停用并写明原因；能下载其中一部分时照常可用，执行时说明跳过了几个。 */
function unlessBlocked(tasks: readonly TaskDto[]): TaskActionState {
  let state: TaskActionState = "hidden";
  for (const task of tasks) {
    const reason = taskBlock(task);
    if (reason === null) return "ready";
    if (state === "hidden") state = { reason };
  }
  return state;
}

/** 改动由面板完成，打开它时还没有生效。 */
function present(sheet: Sheet): Promise<boolean> {
  router.present(sheet);
  return Promise.resolve(false);
}

/** 只对单个任务有意义的动作。 */
const single =
  (state: (task: TaskDto) => TaskActionState): TaskActionEntry["state"] =>
  (tasks) => {
    const [only] = tasks;
    return tasks.length === 1 && only !== undefined ? state(only) : "hidden";
  };

const unfinished = (task: TaskDto): boolean => stateOf(task) !== "completed";

// —— 与状态对应的那一个动作 ——

type Main = "open" | "pause" | "stopRecording" | "resume" | "retry" | "redownload";

/** 列表行右侧与详情页主按钮；没有合适的动作时为 `null`（如另一台主机上已完成的任务）。 */
function mainOf(task: TaskDto): Main | null {
  switch (stateOf(task)) {
    case "completed":
      if (task.fileMissing) return redownloadable(task) ? "redownload" : null;
      return onThisPhone() ? "open" : null;
    case "paused":
      return "resume";
    case "failed":
      return browserOnly(task) ? null : "retry";
    default:
      return recording(task) ? "stopRecording" : "pause";
  }
}

const recording = (task: TaskDto): boolean => {
  const view = taskView(task.taskId);
  return view !== undefined && isRecording(view);
};
const pauseLabel = (tasks: readonly TaskDto[]): string => {
  const active = tasks.filter(pausable);
  return t(active.length > 0 && active.every(recording) ? "stopAndSaveRecording" : "pause");
};

const openLabel = (task: TaskDto): string => (task.isDirectory ? t("openFileFolder") : t("openFile"));

const MAIN: Record<Main, { icon: IconName; label: (task: TaskDto) => string; run: (task: TaskDto) => Promise<boolean> }> = {
  open: { icon: "external-link", label: openLabel, run: openTask },
  pause: { icon: "pause", label: () => t("pause"), run: (task) => pauseTasks([task]) },
  stopRecording: { icon: "square-check", label: () => t("stopAndSaveRecording"), run: (task) => pauseTasks([task]) },
  resume: { icon: "play", label: () => t("resume"), run: (task) => resumeTasks([task]) },
  retry: { icon: "rotate-cw", label: () => t("mobileRetry"), run: (task) => resumeTasks([task]) },
  redownload: { icon: "refresh-cw", label: () => t("redownloadTask"), run: (task) => redownloadTasks([task]) },
};

/** 登记表只会在 `state` 为可用后读图标与文字，此时一定有动作。 */
const mainLook = (tasks: readonly TaskDto[]) => MAIN[(tasks[0] && mainOf(tasks[0])) ?? "open"];

const main: TaskActionEntry = {
  id: "main",
  section: "use",
  order: 0,
  places: { list: "bar", detail: "bar" },
  icon: (tasks) => mainLook(tasks).icon,
  label: (tasks) => mainLook(tasks).label(tasks[0]!),
  state: single((task) => {
    const action = mainOf(task);
    if (action === null) return "hidden";
    if (action === "open") return "ready";
    return onHost(action === "pause" || action === "stopRecording" ? "ready" : unlessBlocked([task]));
  }),
  run: (tasks) => mainLook(tasks).run(tasks[0]!),
};

// —— 使用 ——

const open: TaskActionEntry = {
  id: "open",
  section: "use",
  order: 1,
  places: { list: "menu" },
  icon: () => "external-link",
  label: (tasks) => openLabel(tasks[0]!),
  state: single((task) => readyIf(hasFile(task) && onThisPhone())),
  run: (tasks) => openTask(tasks[0]!),
};

const folder: TaskActionEntry = {
  id: "folder",
  section: "use",
  order: 3,
  places: { list: "menu", detail: "bar" },
  icon: () => "folder-open",
  label: () => (launch.platform === "ios" ? t("mobileShowInFiles") : t("openFolder")),
  state: single((task) => readyIf(onThisPhone() && task.saveDir !== "")),
  run: (tasks) => openFolder(tasks[0]!),
};

const shareFile: TaskActionEntry = {
  id: "shareFile",
  section: "use",
  order: 2,
  places: { list: "menu", selection: "bar" },
  icon: () => "share-2",
  label: () => t("appShareFile"),
  state: (tasks) => {
    if (!onThisPhone() || !tasks.some(hasFile)) return "hidden";
    return tasks.some(shareable) ? "ready" : { reason: t("appShareFolderOpen") };
  },
  run: shareFiles,
};

const shareLink: TaskActionEntry = {
  id: "shareLink",
  section: "use",
  order: 4,
  places: { list: "menu", selection: "menu" },
  icon: () => "link",
  label: () => t("mobileShareLink"),
  state: (tasks) => readyIf(tasks.some((task) => linkOf(task) !== "")),
  run: shareLinks,
};

/** 能分享文件时分享文件，否则分享链接；文字写明是哪一种。 */
const shareInDetail: TaskActionEntry = {
  id: "share",
  section: "use",
  order: 2,
  places: { detail: "bar" },
  icon: () => "share-2",
  label: (tasks) => (onThisPhone() && tasks.some(shareable) ? t("appShareFile") : t("mobileShareLink")),
  state: single((task) => readyIf((onThisPhone() && shareable(task)) || linkOf(task) !== "")),
  run: (tasks) => (onThisPhone() && tasks.some(shareable) ? shareFiles(tasks) : shareLinks(tasks)),
};

const copyLink: TaskActionEntry = {
  id: "copyLink",
  section: "use",
  order: 5,
  places: { list: "menu", detail: "menu", selection: "menu" },
  icon: () => "copy",
  label: () => t("detailActionCopyLink"),
  state: (tasks) => readyIf(tasks.some((task) => linkOf(task) !== "")),
  run: copyLinks,
};

// —— 传输 ——

const pause: TaskActionEntry = {
  id: "pause",
  section: "transfer",
  order: 1,
  places: { list: "menu", selection: "bar" },
  swipe: true,
  icon: (tasks) => { const active = tasks.filter(pausable); return active.length > 0 && active.every(recording) ? "square-check" : "pause"; },
  label: pauseLabel,
  state: (tasks) => onHost(readyIf(tasks.some(pausable))),
  run: (tasks) => pauseTasks(tasks),
};

const resume: TaskActionEntry = {
  id: "resume",
  section: "transfer",
  order: 0,
  places: { list: "menu", selection: "bar" },
  swipe: true,
  icon: (tasks) => (tasks.length === 1 && stateOf(tasks[0]!) === "failed" ? "rotate-cw" : "play"),
  label: (tasks) => (tasks.length === 1 && stateOf(tasks[0]!) === "failed" ? t("mobileRetry") : t("resume")),
  state: (tasks) => onHost(unlessBlocked(tasks.filter(resumable))),
  run: (tasks) => resumeTasks(tasks),
};

/** 主机不接受把等自动重试的任务设为优先；已经优先的照常能取消。 */
function boostable(task: TaskDto): boolean {
  if (!unfinished(task) || stateOf(task) === "failed") return false;
  const view = taskView(task.taskId);
  return view === undefined || view.boosted || !awaitsRetry(view);
}

const boost: TaskActionEntry = {
  id: "boost",
  section: "transfer",
  order: 3,
  places: { list: "menu", detail: "menu" },
  icon: () => "zap",
  label: (tasks) => (taskView(tasks[0]!.taskId)?.boosted ? t("appBoostCancel") : t("boostDownload")),
  state: single((task) => onHost(readyIf(boostable(task)))),
  run: (tasks) => toggleBoost(tasks[0]!),
};

const moveToQueue: TaskActionEntry = {
  id: "moveToQueue",
  section: "transfer",
  order: 4,
  places: { list: "menu", detail: "menu", selection: "menu" },
  icon: () => "layers",
  label: () => t("moveToQueueAction"),
  state: (tasks) => onHost(readyIf(tasks.some(unfinished))),
  run: (tasks) => present({ name: "moveToQueue", taskIds: tasks.filter(unfinished).map((task) => task.taskId) }),
};

const limit: TaskActionEntry = {
  id: "limit",
  section: "transfer",
  order: 5,
  places: { list: "menu", detail: "menu" },
  icon: () => "gauge",
  label: () => t("speedLimitTitle"),
  state: single((task) => onHost(readyIf(unfinished(task) && !isOpenRecording(task)))),
  run: (tasks) => present({ name: "taskLimit", taskId: tasks[0]!.taskId }),
};

// —— 编辑 ——

const rename: TaskActionEntry = {
  id: "rename",
  section: "edit",
  order: 0,
  places: { list: "menu", detail: "menu" },
  icon: () => "pencil",
  label: () => t("renameTask"),
  state: single((task) => {
    if (task.fileName === "" || task.fileMissing || isBtUrl(task.url) || isOpenRecording(task)) return "hidden";
    const view = taskView(task.taskId);
    return onHost(view !== undefined && canRename(view) ? "ready" : { reason: t("appRenamePauseFirst") });
  }),
  run: (tasks) => present({ name: "renameTask", taskId: tasks[0]!.taskId }),
};

const redownload: TaskActionEntry = {
  id: "redownload",
  section: "edit",
  order: 1,
  places: { list: "menu", selection: "menu" },
  icon: () => "refresh-cw",
  label: () => t("redownloadTask"),
  state: (tasks) => tasks.some((task) => task.recordFlv) ? "hidden" : onHost(unlessBlocked(tasks.filter(redownloadable))),
  run: (tasks) => tasks.some((task) => task.recordFlv) ? Promise.resolve(false) : redownloadTasks(tasks.filter(redownloadable)),
};

const copyName: TaskActionEntry = {
  id: "copyName",
  section: "edit",
  order: 2,
  places: { list: "menu", detail: "menu", selection: "menu" },
  icon: () => "file-text",
  label: () => t("appCopyName"),
  state: (tasks) => readyIf(tasks.some((task) => task.fileName !== "")),
  run: copyNames,
};

const copyPath: TaskActionEntry = {
  id: "copyPath",
  section: "edit",
  order: 3,
  places: { list: "menu", detail: "menu", selection: "menu" },
  icon: () => "folder",
  label: () => t("appCopyPath"),
  state: (tasks) => readyIf(pathIsUseful() && tasks.some((task) => filePath(task) !== "")),
  run: copyPaths,
};

const remove: TaskActionEntry = {
  id: "delete",
  section: "delete",
  places: { list: "menu", detail: "menu", selection: "bar" },
  icon: () => "trash-2",
  // 免确认时，文字直接写明会不会删文件。
  label: (tasks) => {
    const behavior = deleteBehavior(tasks);
    if (behavior === "ask") return t("delete");
    return behavior === "deleteFiles" ? t("deleteTaskAndFile") : t("deleteTask");
  },
  destructive: true,
  state: () => onHost("ready"),
  run: removeTasks,
};

/** 详情页的主按钮、次按钮已经给出的动作，不在它的菜单里再出现一次。 */
const onlyInDetailMenu = (entry: TaskActionEntry, shown: (task: TaskDto) => boolean): TaskActionEntry => ({
  ...entry,
  id: `${entry.id}.detail`,
  places: { detail: "menu" },
  state: (tasks) => (tasks.some(shown) ? "hidden" : entry.state(tasks)),
});

export function registerTaskActions(): void {
  const entries = [
    main,
    open,
    folder,
    shareFile,
    shareLink,
    shareInDetail,
    copyLink,
    pause,
    resume,
    boost,
    moveToQueue,
    limit,
    rename,
    redownload,
    copyName,
    copyPath,
    remove,
    onlyInDetailMenu(shareLink, (task) => !(onThisPhone() && shareable(task))),
    onlyInDetailMenu(redownload, (task) => mainOf(task) === "redownload"),
  ];
  for (const entry of entries) registerTaskAction(entry);
}
