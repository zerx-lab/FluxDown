// 全局搜索。
import { registerRoute } from "../../shell";
import { SearchPage } from "./SearchPage";

export function register(): void {
  registerRoute("search", SearchPage);
}
