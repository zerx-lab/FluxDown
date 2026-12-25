// 主机诊断里外部组件的说明。共用的写法让人去「设置 › 组件」，手机上没有这一页，改用能照做的说法。
import { t } from "../../i18n";
import { registerComponentHints } from "../settings/services/diagnosis";

export function register(): void {
  registerComponentHints({
    component_blocked: () => t("appMaintenanceComponentBlocked"),
    component_blocked_fixable: () => t("appMaintenanceComponentFixable"),
    component_broken: () => t("appMaintenanceComponentBroken"),
  });
}
