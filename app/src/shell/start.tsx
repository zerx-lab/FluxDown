// 应用入口：先登记全部公共页面，再启动壳层。
import { registerFeatures } from "../features";
import { boot } from "./boot";

export function start(): Promise<void> {
  registerFeatures();
  return boot();
}
