// 网页资源、长按菜单、接管下载与打开其他应用。标签页与主页面只从这里引用。
import { registerSheet } from "../../../shell";
import { PressSheet } from "./PressSheet";

export { askExternal } from "./external";
export { receiveDownload, watchDownloads } from "./handoff";
export { showPressMenu } from "./press";
export { ResourcesSheet, type ResourcesSheetProps } from "./ResourcesSheet";
export { forgetTab, receiveResources, resourceCount } from "./resources";
export { tapMedia } from "./tap";

export function registerMedia(): void {
  registerSheet("pagePress", PressSheet);
}
