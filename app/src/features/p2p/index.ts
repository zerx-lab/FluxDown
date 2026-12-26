// BT / eD2K 的全部界面与动作。只由 App.tsx 引入；商店版（App.store.tsx）的模块图里没有它。
// 公共页面不引用这里，这里经登记表接入公共页面。
import * as links from "./import";
import * as linkHandlers from "./linkHandlers";
import * as queue from "./queue";
import * as selection from "./selection";
import * as settings from "./settings";
import * as sync from "./sync";
import * as task from "./task";

export function registerP2p(): void {
  for (const module of [task, selection, links, settings, sync, queue, linkHandlers]) module.register();
}
