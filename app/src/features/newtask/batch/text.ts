// 批量添加的结果要说的话：没有成功的原因，以及面板关掉之后的提示。
import { untracked } from "nsh";
import { BridgeError } from "../../../bridge";
import { t } from "../../../i18n";
import { APPLICATION_ERROR_CODE, type ApplicationErrorCode } from "../../../shared/protocol";
import { RpcError } from "../../../shared/reducer";
import { downloadsVisible, hostErrorText, reasonOf, router, switchHost, type ToastOptions } from "../../../shell";
import { hosts, session } from "../../../store";
import type { Failure } from "./records";

export function failureOf(error: unknown): Failure {
  if (error instanceof RpcError) return { code: error.appCode ?? "internal", reason: error.reason ?? null };
  return { code: error instanceof BridgeError ? error.code : "internal", reason: null };
}

export function reasonText(hostId: string, { code, reason }: Failure): string {
  switch (code) {
    // 主机的问题要说清是连不上、超时还是密钥不对。
    case "unavailable":
    case "timeout":
    case "unauthorized":
    case "protocolIncompatible":
      return hostErrorText(hostId, new BridgeError(code, ""));
    default: {
      const data = { code: code as ApplicationErrorCode, retryable: false, ...(reason === null ? {} : { reason }) };
      return reasonOf(new RpcError({ code: APPLICATION_ERROR_CODE, message: "", data }), hosts.name(hostId));
    }
  }
}

/** 批次里剩下的链接为什么没有添加。 */
export function missedReason({ hostId, failure, stopped }: { hostId: string; failure: Failure | null; stopped: boolean }): string {
  if (failure?.code === "notFound") return t("appHostGone");
  if (stopped) return t("appBatchStopped");
  return failure === null ? t("appBatchInterrupted") : reasonText(hostId, failure);
}

/** 新任务已经在眼前的列表里时没有「查看」。 */
export function doneToast(hostId: string, count: number): ToastOptions {
  return untracked(() => {
    const here = session.hostId() === hostId;
    const text = here ? t("appBatchDone", { n: count }) : t("appBatchDoneOn", { n: count, host: hosts.name(hostId) });
    if (here && downloadsVisible()) return { tone: "success", text };
    return { tone: "success", text, action: { label: t("appView"), onPress: () => void showDownloads(hostId) } };
  });
}

async function showDownloads(hostId: string): Promise<void> {
  if (await switchHost(hostId)) router.showDownloads();
}
