// 引擎等用户选择的请求：画质与同名文件。其他种类由各自的域登记；没有登记的由主机按默认处理。
import { registerSelection } from "../../shell";
import { ConflictSheet } from "./ConflictSheet";
import { QualitySheet } from "./QualitySheet";

/** 登记本域的页面与扩展点。 */
export function register(): void {
  registerSelection({ type: "hls", component: QualitySheet });
  registerSelection({ type: "fileExists", grouped: true, component: ConflictSheet });
}
