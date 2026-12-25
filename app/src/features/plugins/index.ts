// 插件与外部组件的全部动作与说明。只由 App.tsx 引入；商店版（App.store.tsx）的模块图里没有它。
// 公共页面不引用这里，这里经登记接入公共页面。
import * as components from "./components";
import * as task from "./task";

export function registerPlugins(): void {
  for (const module of [task, components]) module.register();
}
