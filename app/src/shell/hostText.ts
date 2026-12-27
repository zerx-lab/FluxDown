// 连不上主机的原因 → 一句能照做的话。横幅、切换提示与主机列表共用。
import { type BridgeError, LOCAL_HOST_ID } from "../bridge";
import { t } from "../i18n";
import { hosts } from "../store";

/** 经配对添加、控制权限已被对方撤销的主机：要重新配对，没有密钥可改。 */
export function needsPairing(hostId: string, error: BridgeError): boolean {
  return error.code === "unauthorized" && Boolean(hosts.get(hostId)?.linkFingerprint);
}

export function hostErrorText(hostId: string, error: BridgeError): string {
  if (error.text !== null) return error.text;
  if (hostId === LOCAL_HOST_ID) return t("appLocalEngineFailed");
  switch (error.code) {
    case "unauthorized":
      return t(needsPairing(hostId, error) ? "mobileHostRepairNeeded" : "webLoginInvalidKey");
    case "timeout":
      return t("mobileHostErrTimeout");
    case "unavailable":
      return t("webLoginUnreachable");
    case "protocolIncompatible":
      return t("mobileHostErrIncompatible");
    default:
      return t("localServiceActionFailed");
  }
}
