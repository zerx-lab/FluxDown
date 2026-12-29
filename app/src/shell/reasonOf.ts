// 一次请求为什么没有成功，写成能直接显示的一句话。
import { untracked } from "nsh";
import { BridgeError } from "../bridge";
import { toRpcError } from "../bridge/error";
import { type MessageKey, t, translate } from "../i18n";
import { RpcError } from "../shared/reducer";
import { RPC_ERROR_KEYS, rpcErrorKind, rpcErrorText } from "../shared/settings";
import { hosts } from "../store";
import { lostRequestText } from "./offlineReason";

const SENTENCES: Readonly<Record<string, MessageKey>> = {
  notFound: "appErrorNotFound",
  permissionDenied: "appErrorDenied",
  unsupported: "appErrorUnsupported",
  ioError: "appErrorIo",
  invalidArgument: "appErrorRefused",
  unauthorized: "webLoginInvalidKey",
  protocolIncompatible: "mobileHostErrIncompatible",
};

/** 协议给出的具体原因（`data.reason`）；没有或不认识时为 null。 */
function specificText(error: RpcError): string | null {
  const text = rpcErrorText(new RpcError({ code: error.code, message: "", method: error.method, data: error.data }), translate);
  return text === translate(RPC_ERROR_KEYS[rpcErrorKind(error)]) ? null : text;
}

/**
 * `host` 是请求发往的主机名，缺省为当前主机；等待期间可能换主机的，要给出原来那台。
 * 外壳给了 `text` 就用它，其余按错误码说明。`message` 是给开发者看的原文，从不显示。
 */
export function reasonOf(error: unknown, host: string = untracked(() => hosts.current().name)): string {
  if (error instanceof BridgeError && error.text !== null) return error.text;
  const lost = lostRequestText(error, host);
  if (lost !== null) return lost;
  const failure = error instanceof BridgeError ? toRpcError(error, "") : error;
  if (!(failure instanceof RpcError)) return t("appErrorInternal");
  const specific = specificText(failure);
  if (specific !== null) return specific;
  const code = error instanceof BridgeError ? error.code : (failure.appCode ?? "");
  // 主机的冲突是设置在别处改过；外壳的冲突是同一件事已经在做。
  if (code === "conflict") return t(error instanceof BridgeError ? "appErrorBusy" : "localServiceConflict");
  return t(SENTENCES[code] ?? "appErrorInternal");
}
