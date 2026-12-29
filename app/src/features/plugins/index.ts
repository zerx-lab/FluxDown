// 插件与外部组件的全部动作与说明。只由 App.tsx 引入；商店版（App.store.tsx）的模块图里没有它。
// 公共页面不引用这里，这里经登记接入公共页面。
import * as choice from "./choice/register";
import * as feeds from "./feeds";
import * as components from "./components";
import * as manage from "./manage";
import * as market from "./market";
import * as task from "./task";
import * as view from "./view/register";

export function registerPlugins(): void {
  for (const module of [task, components, feeds, view, choice, manage, market]) module.register();
}
