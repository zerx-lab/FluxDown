// 现在为什么不能操作这台主机，以及一次请求没有结果意味着什么。文字里都写出主机名。
import { BridgeError } from "../bridge";
import { t } from "../i18n";
import { RpcError } from "../shared/reducer";
import { hosts, type SessionPhase } from "../store";
import { hostErrorText } from "./hostText";

export interface OfflineReason {
  title: string;
  message: string;
  /** 不会自己恢复，要由用户重试。 */
  ended: boolean;
}

export interface HostState {
  hostId: string;
  data: { phase: () => SessionPhase; error: () => BridgeError | null; readonly: () => boolean };
}

/** 能操作时为 null；响应式。 */
export function offlineReason({ hostId, data }: HostState): OfflineReason | null {
  if (!data.readonly()) return null;
  const name = hosts.name(hostId);
  const error = data.phase() === "failed" ? data.error() : null;
  if (error === null) return { title: t("appHostReconnecting", { name }), message: t("appHostReadonly"), ended: false };
  return { title: t("appHostDisconnected", { name }), message: `${hostErrorText(hostId, error)}\n${t("appHostReadonly")}`, ended: true };
}

/** 请求没有发到主机：确定没有生效。 */
function notSent(error: RpcError | BridgeError): boolean {
  if (error instanceof RpcError) return error.requestDelivery === "notSent" || error.data?.dispatchNotDelivered === true;
  return error.code === "unavailable";
}

/** 断线或超时的请求：说清有没有生效。其他失败，以及外壳另有说明的，为 null。 */
export function lostRequestText(error: unknown, name: string): string | null {
  if (!(error instanceof RpcError || error instanceof BridgeError)) return null;
  if (error instanceof BridgeError && error.text !== null) return null;
  const code = error instanceof RpcError ? error.appCode : error.code;
  if (code !== "unavailable" && code !== "timeout") return null;
  if (notSent(error)) return t("appHostNotSent", { name });
  return t(code === "timeout" ? "appHostNoAnswer" : "appHostAnswerLost", { name });
}
