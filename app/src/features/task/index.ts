// 任务详情。
import { registerRoute, registerSheet } from "../../shell";
import type { NoParams } from "../../shell/routes";
import { LogPage } from "./Log";
import { FreeSpaceSheet, LimitSheet, RenameSheet } from "./sheets";
import { TaskPage } from "./TaskPage";

declare module "../../shell/routes" {
  interface Routes {
    /** 任务的全部日志。 */
    taskLog: { taskId: string };
  }
  interface Sheets {
    /** 重命名：文件名与扩展名分开改，可恢复自动名称。 */
    renameTask: { taskId: string };
    /** 单个任务的下载限速。 */
    taskLimit: { taskId: string };
    /** 选出要删的已完成任务，腾出空间。 */
    freeSpace: NoParams;
  }
}

/** 登记本域的页面与扩展点。 */
export function register(): void {
  registerRoute("task", TaskPage);
  registerRoute("taskLog", LogPage);
  registerSheet("renameTask", RenameSheet, { hostScoped: true });
  registerSheet("taskLimit", LimitSheet, { hostScoped: true });
  registerSheet("freeSpace", FreeSpaceSheet, { hostScoped: true });
}
