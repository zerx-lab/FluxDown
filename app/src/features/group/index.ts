// 任务组。
import { registerRoute, registerSheet } from "../../shell";
import { DeleteGroupSheet } from "./DeleteGroup";
import { GroupPage } from "./GroupPage";

/** 登记本域的页面与扩展点。 */
export function register(): void {
  registerRoute("group", GroupPage);
  registerSheet("deleteGroup", DeleteGroupSheet, { hostScoped: true });
}
