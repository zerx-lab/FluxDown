// 引擎等用户选择的请求：画质与同名文件。种子的文件清单由 `features/p2p` 登记。
// 插件类请求（`variant`、`plugin`）没有界面，由主机按默认处理（CONTRACT §3.9）。
import { registerSelection } from "../../shell";
import { ConflictSheet } from "./ConflictSheet";
import { QualitySheet } from "./QualitySheet";

/** 登记本域的页面与扩展点。 */
export function register(): void {
  registerSelection({ type: "hls", component: QualitySheet });
  registerSelection({ type: "fileExists", grouped: true, component: ConflictSheet });
}
