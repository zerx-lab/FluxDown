// 后台动作的失败没有界面可以显示，记进外壳日志。只记错误码：消息里可能带有地址。
import type { Bridge } from "../bridge";
import { BridgeError } from "../bridge";
import { RpcError } from "../shared/reducer";

export function asBridgeError(error: unknown): BridgeError {
  return error instanceof BridgeError ? error : new BridgeError("internal", String(error));
}

function codeOf(error: unknown): string {
  if (error instanceof BridgeError) return error.code;
  if (error instanceof RpcError) return error.appCode ?? "unknown";
  return error instanceof Error ? error.name : "unknown";
}

export function logFailure(source: Bridge, action: string, error: unknown): void {
  source.native.log.write({ level: "warn", message: `${action} failed: ${codeOf(error)}` }).catch(() => {
    // 日志本身写不进去，没有别的出口。
  });
}
