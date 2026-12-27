// 主机地址的输入说明与连接失败的解释，添加主机与修改地址共用。
import type { BridgeError } from "../../bridge";
import { t } from "../../i18n";
import { hostErrorText } from "../../shell";
import type { BannerProps } from "../../ui";
import { parseEndpoint } from "../pairing/endpoint";
import { isUnreachable } from "./connection";

const LOCAL_NAME = /\.(local|lan|home|internal|home\.arpa|ts\.net)$/;

/** 明文密钥会经过公网。局域网与 Tailscale 等组网的地址不算。 */
export function crossesInternet(host: string): boolean {
  const name = host.toLowerCase().replace(/^\[|\]$/g, "");
  if (name.includes(":")) return !/^(::1$|f[cd]|fe[89ab])/.test(name);
  const match = /^(\d+)\.(\d+)\.\d+\.\d+$/.exec(name);
  if (match === null) return name.includes(".") && !LOCAL_NAME.test(name);
  const [a, b] = [Number(match[1]), Number(match[2])];
  return !(
    a === 10 ||
    a === 127 ||
    (a === 172 && b >= 16 && b <= 31) ||
    (a === 192 && b === 168) ||
    (a === 169 && b === 254) ||
    (a === 100 && b >= 64 && b <= 127)
  );
}

/** 输入框下的说明：能识别时写出补全了协议、端口与路径的地址。 */
export function addressHint(input: string): string {
  const parsed = parseEndpoint(input);
  if (parsed === null) return t("localPairingAddressHint");
  const target = t("appAddWillConnect", { address: parsed.endpoint });
  return parsed.cleartext && crossesInternet(parsed.host) ? `${target}\n${t("mobileHostCleartext")}` : target;
}

/** 提示条里的一句原因；`hostId` 为 null 是还没添加的主机。版本不同时只说不同，这时还不知道该更新哪一端。 */
export function connectReason(hostId: string | null, error: BridgeError): string {
  return error.code === "protocolIncompatible" ? t("appAddMismatch") : hostErrorText(hostId ?? "", error);
}

/** 密钥不对写在密钥框下，其余用横幅说明；版本不同与连不上时各有自己的出路，由调用方给出按钮。 */
export function connectBanner(error: BridgeError, actions: BannerProps["actions"] = []): BannerProps {
  if (error.code === "protocolIncompatible") {
    return { tone: "warning", title: t("appAddMismatch"), message: t("appAddMismatchHint"), actions };
  }
  if (isUnreachable(error)) {
    return { tone: "error", title: t("appAddUnreachable"), message: t("appHostUnreachableHint"), actions };
  }
  return { tone: "error", title: t("mobileHostConnFailed"), message: error.text ?? t("localServiceActionFailed"), actions };
}
