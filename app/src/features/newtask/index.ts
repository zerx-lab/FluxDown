// 新建下载。
import { registerSheet } from "../../shell";
import { registerBatch } from "./batch";
import { NewTaskSheet } from "./NewTaskSheet";

/** 登记本域的页面与扩展点。 */
export function register(): void {
  registerSheet("newTask", NewTaskSheet);
  registerBatch();
}
