// 插件操作为什么没有成功：市场的细分原因与插件的结构化诊断优先，其余按通用的错误说明。
import { toRpcError } from "../../../bridge/error";
import { BridgeError } from "../../../bridge";
import { type MessageKey, t, translate } from "../../../i18n";
import { marketReasonKey, pluginDiagnostic } from "../../../shared/plugins";
import { RpcError } from "../../../shared/reducer";
import { reasonOf } from "../../../shell";

/** `host` 是请求发往的主机名。除了脚本自己抛出的原因，插件与主机的原文从不显示。 */
export function pluginFailureText(error: unknown, host?: string): string {
  const failure = error instanceof BridgeError ? toRpcError(error, "") : error;
  if (failure instanceof RpcError) {
    if (failure.scriptMessage !== undefined) return failure.scriptMessage;
    const reason = marketReasonKey(failure.reason);
    if (reason !== null) return t(reason as MessageKey);
    const diagnostic = pluginDiagnostic(failure.data?.pluginDetail);
    if (diagnostic !== null) return translate(diagnostic.key, diagnostic.params);
  }
  return reasonOf(error, host);
}
