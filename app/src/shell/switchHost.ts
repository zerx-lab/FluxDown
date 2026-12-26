// 换到另一台主机，没换成功时说明原因。
import { untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import { t } from "../i18n";
import { hosts, session } from "../store";
import { hostErrorText } from "./hostText";
import { router } from "./router";
import { currentSheet } from "./sheets";
import { openEntries } from "./stacks";
import { toast } from "./toast";
import { agreeToSwitch } from "./unsaved";

/** 换主机会丢掉页面与面板里没保存的内容：连上之后、换过去之前先问。 */
export function confirmSwitch(hostId: string): Promise<boolean> {
  return agreeToSwitch(hostId, () => {
    const sheet = currentSheet();
    return sheet === null ? openEntries() : [...openEntries(), sheet];
  });
}

/** 用提示条写明哪台主机没有连上与原因，并给出切换主机的入口。 */
export function showSwitchFailure(hostId: string, reason: string): void {
  toast.show({
    tone: "error",
    text: t("mobileHostSwitchFailed", { name: untracked(() => hosts.name(hostId)), reason }),
    action: { label: t("mobileHostSwitchTitle"), onPress: () => router.present({ name: "hosts" }) },
  });
}

/**
 * 返回是否已经换过去。没有连上时调用 `onFailure`，缺省用提示条说明；
 * 用户选择留在原主机，或等待期间又选了别的主机时不调用。
 */
export async function switchHost(hostId: string, onFailure: (hostId: string, reason: string) => void = showSwitchFailure): Promise<boolean> {
  const result = await session.switchTo(hostId);
  if (result === "switched") Haptics.notification("success");
  if (result !== "failed") return result === "switched";
  Haptics.notification("error");
  const error = untracked(() => hosts.failure(hostId));
  onFailure(hostId, error === null ? t("mobileHostConnFailed") : hostErrorText(hostId, error));
  return false;
}
