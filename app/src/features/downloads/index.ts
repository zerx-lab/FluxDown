// 下载标签：根页、任务动作、删除确认、筛选面板。
import { t } from "../../i18n";
import { registerCommand, registerSheet, registerTab, selections } from "../../shell";
import { session } from "../../store";
import type { IconName } from "../../ui";
import { clearFinished, otherHost, pauseAll, registerTaskActions, resumeAll } from "./actions";
import { DeleteTasksSheet } from "./DeleteTasksSheet";
import { DownloadsPage } from "./DownloadsPage";
import { FilterSheet } from "./FilterSheet";
import { applyOpenStatus } from "./openStatus";

/** 对整台主机生效的动作，在搜索里写明是哪台机器。 */
function registerHostCommand(id: string, title: () => string, icon: IconName, run: () => Promise<boolean>): void {
  registerCommand({
    id,
    icon,
    title: () => {
      const host = otherHost();
      return host === null ? title() : `${title()} · ${host}`;
    },
    available: () => (session.readonly() ? t("appActionOffline") : null),
    run: () => void run(),
  });
}

/** 登记本域的页面与扩展点。 */
export function register(): void {
  registerTab("downloads", { page: DownloadsPage, badge: () => selections.waiting().length > 0 });
  registerSheet("deleteTasks", DeleteTasksSheet, { hostScoped: true });
  registerSheet("downloadFilters", FilterSheet);
  registerTaskActions();
  registerHostCommand("pauseAll", () => t("pauseAll"), "pause", () => pauseAll({ announce: true }));
  registerHostCommand("resumeAll", () => t("resumeAll"), "play", resumeAll);
  registerHostCommand("clearFinished", () => t("mobileClearFinishedTitle"), "eraser", clearFinished);
  applyOpenStatus();
}
