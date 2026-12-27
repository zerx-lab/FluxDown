// BT 文件选择：种子元数据到达后，由用户挑选要下载的文件。
import { registerSelection } from "../../shell";
import { BtSheet } from "./selection/BtSheet";

/** 登记本域的页面与扩展点。 */
export function register(): void {
  registerSelection({ type: "bt", component: BtSheet });
}
