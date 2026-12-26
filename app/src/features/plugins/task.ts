// 插件解析链接失败的任务：跳过插件，直接用原始链接重试。
import { untracked } from "nsh";
import { t } from "../../i18n";
import { localKey, PLUGIN_ERROR_PREFIX } from "../../shared/downloads";
import { TASK_STATUS, type TaskDto } from "../../shared/protocol";
import { confirm, registerTaskAction } from "../../shell";
import { hosts, session } from "../../store";
import { reportFailure } from "../downloads/actions/outcome";
import { expectMoves } from "../downloads/rowMotion";

/** 任务组的成员跟着整组重试，不单独给。 */
const failedInPlugin = (task: TaskDto): boolean =>
  task.status === TASK_STATUS.error && task.groupId === "" && task.errorMessage.startsWith(PLUGIN_ERROR_PREFIX);

async function retry(task: TaskDto): Promise<boolean> {
  // 确认期间可能换了主机，命令仍发往原来那台。
  const host = session.current();
  const name = untracked(() => hosts.name(host.hostId));
  const choice = await confirm({
    title: t("taskIgnorePluginRetryTitle"),
    message: t("taskIgnorePluginRetryMsg"),
    actions: [{ id: "retry", label: t("taskIgnorePluginRetry") }],
  });
  if (choice === null) return false;
  expectMoves([localKey(task.taskId)]);
  try {
    await host.rpc.daemon.plugin.ignoreRetry({ taskId: task.taskId });
    return true;
  } catch (error) {
    reportFailure(error, name);
    return false;
  }
}

export function register(): void {
  registerTaskAction({
    id: "withoutPlugin",
    section: "transfer",
    order: 2,
    places: { list: "menu", detail: "menu" },
    icon: () => "unplug",
    label: () => t("taskIgnorePluginRetry"),
    state: ([task]) => {
      if (task === undefined || !failedInPlugin(task)) return "hidden";
      return session.readonly() ? { reason: t("appActionOffline") } : "ready";
    },
    run: ([task]) => (task === undefined ? Promise.resolve(false) : retry(task)),
  });
}
