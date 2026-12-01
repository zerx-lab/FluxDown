import type { SniffShareDisplayStatus } from "@/background/protocol";
import { t } from "@/utils/i18n";

/** 分享状态显示名：Record 保证新增状态时编译期补齐。在渲染中调用（组件已 useT() 订阅语言切换）。 */
export function shareStatusLabels(): Record<SniffShareDisplayStatus, string> {
  return {
    pending: t("rules.share.status.pending"),
    active: t("rules.share.status.active"),
    rejected: t("rules.share.status.rejected"),
    delisted: t("rules.share.status.delisted"),
    withdrawn: t("rules.share.status.withdrawn"),
  };
}

export const SHARE_STATUS_TONES: Record<SniffShareDisplayStatus, "neutral" | "accent" | "success" | "warning" | "danger"> = {
  pending: "warning",
  active: "success",
  rejected: "danger",
  delisted: "danger",
  withdrawn: "neutral",
};
