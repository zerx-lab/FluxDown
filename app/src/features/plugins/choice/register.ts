// 插件带来的选择：清晰度 / 来源（`variant`）、多个插件择一（`plugin`），以及新建下载里一个链接的文件清单。
import { t } from "../../../i18n";
import { registerLinkFiles, registerSelection } from "../../../shell";
import { findFiles } from "./files";
import { PluginPickSheet } from "./PluginPickSheet";
import { VariantSheet } from "./VariantSheet";

/** 登记本域的页面与扩展点。 */
export function register(): void {
  registerSelection({ type: "variant", component: VariantSheet });
  registerSelection({ type: "plugin", component: PluginPickSheet });
  registerLinkFiles({ checking: () => t("manifestResolvingLabel"), find: findFiles });
}
