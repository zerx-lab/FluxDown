// 可下发的设备：设备页、远程任务与下发。
import { registerRoute, registerSheet } from "../../shell";
import { DevicePage } from "./DevicePage";
import { DispatchSheet } from "./DispatchSheet";
import { RenameSheet } from "./RenameSheet";
import { TaskSheet } from "./TaskSheet";
import { TasksPage } from "./TasksPage";

declare module "../../shell/routes" {
  // `target` 的写法同 `Routes.device`。
  interface Routes {
    /** 一台设备上的全部远程任务。 */
    remoteTasks: { target: string };
  }
  interface Sheets {
    /** 向一台设备下发新任务。 */
    dispatch: { target: string };
    /** `hostId`：改这台主机配对名册里的备注；省略时改的是这部手机上的设备。 */
    renameDevice: { target: string; hostId?: string };
    remoteTask: { target: string; taskId: string };
  }
}

/** 登记本域的页面与扩展点。 */
export function register(): void {
  registerRoute("device", DevicePage);
  registerRoute("remoteTasks", TasksPage);
  registerSheet("dispatch", DispatchSheet);
  registerSheet("renameDevice", RenameSheet);
  registerSheet("remoteTask", TaskSheet);
}
