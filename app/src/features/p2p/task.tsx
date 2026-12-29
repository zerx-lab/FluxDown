// BT / eD2K 的任务详情分段、做种的动作与筛选，以及列表行与传输面板里的补充句。
import { Haptics } from "nsh/mobile";
import { fmt, t } from "../../i18n";
import { btTaskRunning, canResumeSeeding, detectProtocol, isSeeding, stateOfStatus } from "../../shared/downloads";
import { SEEDING_STATUS, type TaskDto } from "../../shared/protocol";
import {
  registerResumeAllNote,
  registerSheet,
  registerTaskAction,
  registerTaskBlock,
  registerTaskFilter,
  registerTaskNote,
  registerTaskSection,
  registerTransferNote,
  type TaskActionEntry,
  type TaskActionState,
  toast,
} from "../../shell";
import { session, taskView } from "../../store";
import { attempt } from "../group/actions";
import { Ed2kSection } from "./task/Ed2kSection";
import { RenameFileSheet } from "./task/FileSheet";
import { FilesSection } from "./task/FilesSection";
import { PeersSection } from "./task/PeersSection";
import { SeedingSection, shareRatio } from "./task/SeedingSection";
import type { SeedLimitId } from "./task/seedLimits";
import { SeedLimitSheet } from "./task/SeedLimitSheet";
import { UploadLimitSheet } from "./task/SpeedLimit";
import { TrackersSection } from "./task/TrackersSection";

declare module "../../shell/routes" {
  interface Sheets {
    /** 种子任务自己的上传限速。 */
    btUploadLimit: { taskId: string };
    /** 改一项停止做种的条件。 */
    btSeedLimit: { taskId: string; limit: SeedLimitId };
    /** 给种子里的一个文件改名；`path` 是它现在的路径。 */
    btRenameFile: { taskId: string; index: number; path: string };
  }
}

const isBt = (task: TaskDto): boolean => detectProtocol(task.url, task.fileName) === "bt";

const seeding = (task: TaskDto): boolean =>
  isSeeding({ source: "local", state: stateOfStatus(task.status), seedingStatus: task.seedingStatus });

/** 做种停下了，而且文件还在。 */
const seedingStopped = (task: TaskDto): boolean =>
  canResumeSeeding({
    source: "local",
    state: stateOfStatus(task.status),
    seedingStatus: task.seedingStatus,
    fileMissing: task.fileMissing,
  });

/** 主机关掉 BT 以后，BT 任务既不下载也不做种，请求会被拒绝。eD2K 没有这样的开关。 */
const btOff = (task: TaskDto): string | null =>
  isBt(task) && session.current().settings.value("bt_enabled") === false ? t("appPeerBtOff") : null;

function seedingState(tasks: readonly TaskDto[]): TaskActionState {
  const [first] = tasks;
  if (first === undefined) return "hidden";
  if (session.readonly()) return { reason: t("appActionOffline") };
  const reason = btOff(first);
  return reason === null ? "ready" : { reason };
}

/** 对做种的任务，主机把「暂停」当作停止做种，「继续」当作继续做种。 */
async function changeSeeding(action: "pause" | "resume", tasks: readonly TaskDto[]): Promise<boolean> {
  const { task: rpc } = session.rpc.daemon;
  const taskIds = tasks.map((task) => task.taskId);
  const [only] = taskIds;
  if (only === undefined) return false;
  Haptics.impact("light");
  if (taskIds.length === 1) return attempt(() => rpc[action]({ taskId: only }));
  if (!(await attempt(() => (action === "pause" ? rpc.pauseMany(taskIds) : rpc.resumeMany(taskIds))))) return false;
  toast.show({ text: t(action === "pause" ? "appPeerSeedStopped" : "appPeerSeedResumed", { n: taskIds.length }) });
  return true;
}

const stopSeeding: TaskActionEntry = {
  id: "seedStop",
  section: "transfer",
  order: 0,
  places: { list: "menu", selection: "menu" },
  swipe: true,
  icon: () => "pause",
  label: () => t("btSeedStopSeeding"),
  state: (tasks) => seedingState(tasks.filter(seeding)),
  run: (tasks) => changeSeeding("pause", tasks.filter(seeding)),
};

const resumeSeeding: TaskActionEntry = {
  id: "seedResume",
  section: "transfer",
  order: 0,
  places: { list: "menu", selection: "menu" },
  swipe: true,
  icon: () => "play",
  label: () => t("seedingResume"),
  state: (tasks) => seedingState(tasks.filter(seedingStopped)),
  run: (tasks) => changeSeeding("resume", tasks.filter(seedingStopped)),
};

/** 已完成又没在做种的任务没有连接，也不再汇报。 */
function hasSwarm(task: TaskDto): boolean {
  const state = stateOfStatus(task.status);
  return isBt(task) && (state !== "completed" || btTaskRunning({ state, seedingStatus: task.seedingStatus }));
}

/** 上传速度与分享率；没有在上传也没有在做种时不补充。 */
function uploadNote(task: TaskDto): string | null {
  if (!isBt(task)) return null;
  const speed = taskView(task.taskId)?.uploadSpeed ?? 0;
  const parts: string[] = [];
  if (seeding(task)) {
    parts.push(t(task.seedingStatus === SEEDING_STATUS.queued ? "seedingStatusQueued" : "seedingStatusSeeding"));
  }
  if (speed > 0) parts.push(t("appPeerNoteUpload", { speed: fmt.speed(speed) }));
  const ratio = shareRatio(task);
  if (seeding(task) && ratio !== null) parts.push(t("appPeerNoteRatio", { ratio }));
  return parts.length > 0 ? parts.join(" · ") : null;
}

/**
 * 「全部恢复」时引擎也重新开始用户停下的做种（`resume_user_stopped_seeds`），这里照同样的条件数：
 * 因达到限制而停的不动；关掉 BT 或「完成后自动做种」时一个都不动。
 */
function reseedNote(tasks: readonly TaskDto[], text: string | null): string | null {
  const { settings } = session.current();
  if (!settings.flag("bt_enabled") || !settings.flag("bt_seed_enabled")) return text;
  const n = tasks.filter((task) => task.seedingStatus === SEEDING_STATUS.userStopped && seedingStopped(task)).length;
  if (n === 0) return text;
  return text === null ? t("appPeerReseeded", { n }) : t("appPeerReseededToo", { text, n });
}

/** 登记本域的页面与扩展点。 */
export function register(): void {
  registerTaskBlock(btOff);
  registerTaskAction(stopSeeding);
  registerTaskAction(resumeSeeding);
  registerTaskSection({ id: "bt-files", order: 20, title: () => t("btTabFiles"), visible: isBt, component: FilesSection });
  registerTaskSection({ id: "bt-peers", order: 30, title: () => t("btTabPeers"), visible: hasSwarm, component: PeersSection });
  registerTaskSection({
    id: "ed2k-sources",
    order: 30,
    title: () => t("ed2kTabSources"),
    visible: (task) => detectProtocol(task.url, task.fileName) === "ed2k",
    component: Ed2kSection,
  });
  registerTaskSection({
    id: "bt-trackers",
    order: 32,
    title: () => t("btTabTrackers"),
    visible: hasSwarm,
    component: TrackersSection,
  });
  registerTaskSection({ id: "bt-seeding", order: 34, title: () => t("appPeerSeeding"), visible: isBt, component: SeedingSection });
  registerSheet("btUploadLimit", UploadLimitSheet, { hostScoped: true });
  registerSheet("btSeedLimit", SeedLimitSheet, { hostScoped: true });
  registerSheet("btRenameFile", RenameFileSheet, { hostScoped: true });
  registerTaskFilter({ id: "seeding", order: 50, label: () => t("seedingStatusSeeding"), matches: seeding });
  registerTaskNote(uploadNote);
  registerResumeAllNote(reseedNote);
  registerTransferNote(({ uploadBps }) =>
    uploadBps > 0 ? t("appPeerNoteUpload", { speed: fmt.speed(uploadBps) }) : null,
  );
}
