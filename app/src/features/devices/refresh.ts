// 下拉刷新时重新取账号设备与配对设备的在线状态；结果随快照事件到达。
import { untracked } from "nsh";
import { LOCAL_HOST_ID } from "../../bridge";
import { reasonOf, toast } from "../../shell";
import { hosts } from "../../store";
import type { Phone } from "./phone";

/** 不拒绝；失败用提示条说明。 */
export async function refreshDevices(phone: Phone): Promise<void> {
  const link = untracked(phone.session);
  if (link === null) {
    phone.retry();
    return;
  }
  const signedIn = untracked(() => link.data.agentField("session")) !== null;
  const results = await Promise.allSettled([
    link.rpc.agent.link.refresh(),
    ...(signedIn ? [link.rpc.agent.device.list()] : []),
  ]);
  const failed = results.find((result) => result.status === "rejected");
  if (failed !== undefined) toast.show({ tone: "error", text: reasonOf(failed.reason, untracked(() => hosts.name(LOCAL_HOST_ID))) });
}
