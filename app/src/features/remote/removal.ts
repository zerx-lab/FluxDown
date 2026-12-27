// 删除下发到其他设备的任务时，那台设备上会怎样。下载列表与设备页用同一份判断。
//
// 这里的记录随时能删。「连文件一起删」只有在任务没结束、设备又在线时才送得到：
// 任务结束（完成、失败、取消）后账号服务不再通知设备；设备没连上账号时，这个选择也不会留到它连上。
import { t } from "../../i18n";
import type { DownloadTaskView } from "../../shared/downloads";
import type { Receiver } from "./device";

export type Removal =
  /** 设备随即移除任务，并按选择处理文件。 */
  | "now"
  /** 不知道命令送不送得到：送得到时同 `now`，否则同 `later`。 */
  | "unsure"
  /** 送不到：设备连上账号后才移除任务，下载完的文件留下。 */
  | "later"
  /** 任务已经结束：设备上的任务与文件都不动。 */
  | "never";

export function removalOf({ state }: DownloadTaskView, { online }: Receiver): Removal {
  // 已取消的任务也显示为失败。
  if (state === "completed" || state === "failed") return "never";
  if (online === null) return "unsure";
  return online ? "now" : "later";
}

/** 能不能选「连文件一起删」；不能时只能删记录。 */
export const takesFiles = (removal: Removal): boolean => removal === "now" || removal === "unsure";

const CONSEQUENCE = {
  now: "appRemoteDeleteMessage",
  unsure: "appRemoteDeleteUnsure",
  later: "appRemoteDeleteOffline",
  never: "appRemoteDeleteEnded",
} as const;

/** 删除一个任务的后果。 */
export const removalText = (removal: Removal, device: string): string => t(CONSEQUENCE[removal], { device });
