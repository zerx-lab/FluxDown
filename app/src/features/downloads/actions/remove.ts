// 删除的规则（DESIGN §4.4）：哪些情况要先问，哪些按「删除任务时」的设置直接执行。
import { Haptics } from "nsh/mobile";
import { t } from "../../../i18n";
import type { DownloadTaskView } from "../../../shared/downloads";
import type { TaskDto } from "../../../shared/protocol";
import { router, toast } from "../../../shell";
import { prefs } from "../../../store";
import { deleteTasks } from "./commands";
import { onThisPhone } from "./files";
import { reportFailure } from "./outcome";
import { stateOf } from "./rules";

const BEHAVIORS = ["ask", "keepFiles", "deleteFiles"] as const;
type Behavior = (typeof BEHAVIORS)[number];

/**
 * 批量、另一台主机、任务组的成员始终询问。没下载完的任务，主机删除时会清掉半成品，
 * 「保留文件」做不到，也要询问。
 */
export function deleteBehavior(tasks: readonly TaskDto[]): Behavior {
  const [only] = tasks;
  if (tasks.length !== 1 || only === undefined || only.groupId !== "" || !onThisPhone()) return "ask";
  const saved = prefs.choice("mobile.delete_behavior", BEHAVIORS, "ask");
  return saved === "keepFiles" && stateOf(only) !== "completed" ? "ask" : saved;
}

/** `remote`：下发到其他设备的任务。 */
export const askToDelete = (tasks: readonly TaskDto[], remote: readonly DownloadTaskView[] = []): void =>
  router.present({ name: "deleteTasks", taskIds: [...tasks, ...remote].map(({ taskId }) => taskId) });

/**
 * 点按删除：设置了免确认的直接执行，其余打开确认面板。
 * 滑到底触发的删除容易误触，多选操作条上的按钮只有图标，都不走这里，一律用 `askToDelete`。
 * 打开了确认面板时返回假：此刻还什么都没删。
 */
export async function removeTasks(tasks: readonly TaskDto[]): Promise<boolean> {
  const behavior = deleteBehavior(tasks);
  const [only] = tasks;
  if (behavior === "ask" || only === undefined) {
    askToDelete(tasks);
    return false;
  }
  const deleteFiles = behavior === "deleteFiles";
  const { failed, error } = await deleteTasks([only.taskId], [], deleteFiles);
  if (failed > 0) {
    reportFailure(error);
    return false;
  }
  Haptics.notification("success");
  toast.show({ text: deleteFiles ? t("mobileTaskFileDeleted") : t("appDeletedKeptFile") });
  return true;
}
