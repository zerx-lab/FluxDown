// 任务动作的适用条件（纯函数）。状态判定与 Web 共用，这里只补上移动端的取舍。
import type { TaskState } from "../../../shared/downloads";
import {
  copyableShareUrl,
  isBrowserOnlyUrl,
  isSeeding,
  stateOfStatus,
} from "../../../shared/downloads";
import type { TaskDto } from "../../../shared/protocol";

export const stateOf = (task: TaskDto): TaskState => stateOfStatus(task.status);

/** 已完成，但主机还在为它工作。 */
export const seeding = (task: TaskDto): boolean =>
  isSeeding({ source: "local", state: stateOf(task), seedingStatus: task.seedingStatus });

/** 正在下载或等待。失败的任务不算：停下它会丢掉失败原因。 */
export const pausable = (task: TaskDto): boolean => {
  const state = stateOf(task);
  return state === "downloading" || state === "pending";
};

/** 只存在于发起它的网页里的链接，只能回到浏览器重新下载。 */
export const browserOnly = (task: TaskDto): boolean => isBrowserOnlyUrl(task.url) || isBrowserOnlyUrl(task.originUrl);

/** 已完成的任务不算：对它发「继续」会从头下载。 */
export function resumable(task: TaskDto): boolean {
  const state = stateOf(task);
  return state === "paused" || (state === "failed" && !browserOnly(task));
}

/** 文件已经下载好，而且还在原处。 */
export const hasFile = (task: TaskDto): boolean => stateOf(task) === "completed" && !task.fileMissing;

/** 有下到一半的数据：删除任务、重新下载都会丢掉它。 */
export const hasPartial = (task: TaskDto): boolean => stateOf(task) !== "completed" && task.downloadedBytes > 0;

/** 能重放原来的请求：表单提交、浏览器内存里的链接和本机导入的种子不行。 */
export function redownloadable(task: TaskDto): boolean {
  const state = stateOf(task);
  return (
    !task.recordFlv &&
    (state === "completed" || state === "failed") &&
    task.requestMethod === "" &&
    !browserOnly(task) &&
    !task.url.startsWith("torrent-file://")
  );
}

/** 可以交给别人的链接；本机导入的种子没有，为空串。 */
export const linkOf = (task: TaskDto): string => copyableShareUrl(task);

/** 主机上的完整路径，按那台主机的写法，只含一种分隔符；还没有文件名或目录时为空串。 */
export function filePath(task: Pick<TaskDto, "saveDir" | "fileName">): string {
  if (task.saveDir === "" || task.fileName === "") return "";
  if (/^(?:[a-z]:|\\\\)/i.test(task.saveDir)) {
    return `${task.saveDir.replace(/[\\/]+$/, "")}\\${task.fileName}`.replaceAll("/", "\\");
  }
  return `${task.saveDir.replace(/\/+$/, "")}/${task.fileName}`;
}
