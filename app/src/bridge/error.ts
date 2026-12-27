// 桥接失败的还原。外壳以错误消息返回 JSON 文本 `{"code","message","text","data"}`（CONTRACT §3）。
import type { ApplicationErrorCode, RpcErrorData } from "../shared/protocol";
import { APPLICATION_ERROR_CODE, APPLICATION_ERROR_CODES } from "../shared/protocol";
import { RpcError } from "../shared/reducer";

/**
 * 外壳调用失败。`code` 是协议错误码，或外壳自有的 `permissionDenied`、`ioError`。
 * `message` 是给开发者看的原文，只进日志；`text` 是能直接显示的本地化句子，没有时按 `code` 说明。
 */
export class BridgeError extends Error {
  readonly code: string;
  readonly data: unknown;
  readonly text: string | null;

  constructor(code: string, message: string, data?: unknown, text: string | null = null) {
    super(message);
    this.name = "BridgeError";
    this.code = code;
    this.data = data;
    this.text = text;
  }
}

/** NSH 自己给出的失败（调用没有到达外壳，或外壳没有按时回答）。 */
const RUNTIME_CODES: Readonly<Record<string, string>> = {
  ETIMEDOUT: "timeout",
  ERR_ACCESS_DENIED: "unsupported",
  ERR_FEATURE_UNAVAILABLE_ON_PLATFORM: "unsupported",
  ERR_NSH_QUOTA_EXCEEDED: "unavailable",
};

/** `host.call` 的拒绝值 → `BridgeError`。 */
export function restoreError(error: unknown): BridgeError {
  if (error instanceof BridgeError) return error;
  if (!(error instanceof Error)) return new BridgeError("internal", String(error));
  const runtimeCode = "code" in error && typeof error.code === "string" ? error.code : "";
  const mapped = RUNTIME_CODES[runtimeCode];
  if (mapped !== undefined) return new BridgeError(mapped, error.message);
  try {
    const failure = JSON.parse(error.message) as { code: string; message: string; text?: string; data?: unknown };
    return new BridgeError(failure.code, failure.message, failure.data, failure.text ?? null);
  } catch {
    // 不是约定的 JSON：外壳没有这个处理函数，或处理函数自身崩溃。原文保留作诊断。
    return new BridgeError("internal", error.message);
  }
}

/** `core.invoke` 的失败 → 协议错误，供 `src/shared` 里按 `RpcError` 判断的代码使用。 */
export function toRpcError(error: BridgeError, method: string): RpcError {
  const code: ApplicationErrorCode =
    error.code in APPLICATION_ERROR_CODES ? (error.code as ApplicationErrorCode) : "internal";
  // Rust 核心给出的附加信息就是协议的 `RpcErrorData` 字段；外壳自己产生的失败没有。
  const detail = error.data as Partial<RpcErrorData> | null | undefined;
  return new RpcError({
    code: APPLICATION_ERROR_CODE,
    message: error.message,
    method,
    data: { ...detail, code, retryable: detail?.retryable ?? false },
  });
}

/** 用户主动取消（关掉系统选择器、放弃验证）：界面不提示。 */
export function isCancelled(error: unknown): boolean {
  if (error instanceof BridgeError) return error.code === "cancelled";
  return error instanceof RpcError && error.is("cancelled");
}
