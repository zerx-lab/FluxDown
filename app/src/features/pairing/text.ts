// 配对失败的原因与短码的写法。
import { BridgeError, launch } from "../../bridge";
import { t, translate } from "../../i18n";
import { RpcError } from "../../shared/reducer";
import { accountErrorKey } from "../../shared/settings";
import { hostErrorText } from "../../shell";
import { hostUpdate } from "../../store";

export function pairingErrorText(error: unknown): string {
  if (error instanceof RpcError) return translate(accountErrorKey(error, "pairing"));
  if (error instanceof BridgeError) {
    return error.code === "unauthorized" ? t("mobileHostRepairNeeded") : hostErrorText("", error);
  }
  return t("localServiceActionFailed");
}

/** 配对已成立、保存为主机时失败的原因。 */
export function saveErrorText(error: unknown, device: string): string {
  const wrongDevice = error instanceof RpcError && error.reason === "pairingSignatureInvalid";
  return wrongDevice ? t("appPairWrongDevice", { device }) : pairingErrorText(error);
}

/** 双方版本与该更新哪一端；还没查出来时只说要更新。 */
export function versionText(hostId: string): string {
  const update = hostUpdate.of(hostId);
  const versions = update?.hostVersion ? t("appHostVersions", { host: update.hostVersion, app: launch.appVersion }) : "";
  switch (update?.stage) {
    case "appOlder":
      return versions + t("appHostUpdateApp");
    case "unreadable":
      return t("appHostUpdateBoth");
    case "checking":
      return t("appHostUpdateChecking");
    default:
      return versions + t("appHostUpdateHost");
  }
}

/** 三位一组，便于逐位核对：`482 913`。 */
export const groupDigits = (sas: string): string => sas.replace(/\s/g, "").replace(/(.{3})(?=.)/g, "$1 ");

/** 读屏逐位念出。 */
export const spellDigits = (sas: string): string => [...sas.replace(/\s/g, "")].join(" ");
