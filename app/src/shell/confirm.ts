// 系统确认框：只用于不可恢复或影响另一台机器的后果。
import { AlertDialog } from "nsh/base";
import { t } from "../i18n";

export interface ConfirmOptions<Id extends string> {
  /** 问的是什么；影响另一台机器时写出它的名字。 */
  title: string;
  /** 后果。 */
  message?: string;
  /** 按钮写动词。取消按钮自动补上，不用给。 */
  actions: readonly { id: Id; label: string; destructive?: boolean }[];
  /** 取消按钮的文字，缺省「取消」；不做这件事有明确的结果时写出来，如「继续编辑」。 */
  cancel?: string;
}

const CANCEL = "cancel";

/** 返回选中的动作；取消、返回键或点背景时为 null。 */
export async function confirm<Id extends string>(options: ConfirmOptions<Id>): Promise<Id | null> {
  const { action } = await AlertDialog.show({
    title: options.title,
    description: options.message,
    actions: [
      { id: CANCEL, label: options.cancel ?? t("cancel"), role: "cancel" },
      ...options.actions.map(({ id, label, destructive }) => ({
        id,
        label,
        role: destructive ? ("destructive" as const) : ("default" as const),
      })),
    ],
  });
  return options.actions.find(({ id }) => id === action)?.id ?? null;
}
