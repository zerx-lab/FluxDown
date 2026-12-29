// 全部二级页（Route）与全局面板（Sheet）的参数。需要跨域打开的都在这里。
// 只在本域内打开的页面，由该域用声明合并添加，不改本文件：
//
//   declare module "../../shell/routes" {
//     interface Routes { taskHeaders: { taskId: string } }
//   }
import type { CaptureRequest } from "../bridge";

/** 四个标签，顺序即底部栏顺序。 */
export const TABS = ["downloads", "rss", "devices", "settings"] as const;
export type TabKey = (typeof TABS)[number];

/** 没有参数的分支。 */
export type NoParams = Record<never, never>;

/** 二级页与参数。参数只放 JSON 值：同一页重复打开时按值判断。 */
export interface Routes {
  /** 全局搜索。 */
  search: { query?: string };

  /** 队列管理。 */
  queues: NoParams;
  queue: { queueId: string };

  task: { taskId: string };
  /** 诊断绑定打开时的主机、任务和创建时间，不因切换主机转移授权。 */
  downloadDiagnostics: { hostId: string; taskId?: string; createdAt?: string };
  group: { groupId: string };

  rssSources: NoParams;
  rssSource: { sourceId: string };

  /** 可切换的主机，含本机。 */
  host: { hostId: string };
  /** 可下发的设备，写法同 `CaptureRequest.suggestedTarget`：`cloud:<deviceId>` 或 `link:<指纹>`。 */
  device: { target: string };

  account: NoParams;
  sync: NoParams;

  /** 已登记的设置页。`focus` 是要定位到的条目，取值见 `SettingsKeyword.focus`。 */
  settings: { page: string; focus?: string };
}

/** 全局面板与参数。 */
export interface Sheets {
  newTask: {
    /** 系统唤起带来的内容。提交成功后调用 `settleCapture(capture.id, "created")`，不调用就关闭视为放弃。 */
    capture?: CaptureRequest;
    /** 预填的输入，写法与用户自己粘贴相同。 */
    text?: string;
    /** 打开后读取一次剪贴板（「粘贴并下载」）。 */
    paste?: boolean;
    /** 打开后立即从这个来源挑选，见 `registerNewTaskSource`。 */
    source?: string;
  };

  /** 切换当前主机。 */
  hosts: NoParams;
  /** 添加设备；没有 `purpose` 时先问目的。 */
  addHost: { purpose?: "manage" | "pair" };
  /** 与另一台设备配对；没有指定对方时先发现或手动输入。 */
  pairing: { fingerprint?: string; address?: string };

  addRssSource: { url?: string };

  /** 删除确认，规则见 DESIGN §4.4。 */
  deleteTasks: { taskIds: readonly string[] };
  moveToQueue: { taskIds: readonly string[] };

  signIn: NoParams;

  /** 引擎等用户选择。由壳层按到达顺序弹出，页面用 `selections.resume()` 找回。 */
  selection: { requestId: string };
}

type Variant<Map, Name extends keyof Map> = Name extends unknown ? { name: Name } & Map[Name] : never;

export type RouteName = keyof Routes;
export type Route<Name extends RouteName = RouteName> = Variant<Routes, Name>;

export type SheetName = keyof Sheets;
export type Sheet<Name extends SheetName = SheetName> = Variant<Sheets, Name>;

/** 应用更新的设置页 id；系统通知也会打开它。 */
export const UPDATE_PAGE = "update";
