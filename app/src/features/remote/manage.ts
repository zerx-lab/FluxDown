// 解除配对与删除云设备：两件事，后果不同，分别确认。
import { untracked } from "nsh";
import { Haptics } from "nsh/mobile";
import { t } from "../../i18n";
import type { CloudDevice, LinkDeviceInfo } from "../../shared/protocol";
import { confirm, toast } from "../../shell";
import { hosts } from "../../store";
import type { Phone } from "../devices/phone";
import { dropRecord } from "../pairing/records";
import { savedHost } from "../pairing/save";
import { failureText } from "./device";

async function attempt(call: () => Promise<unknown>): Promise<boolean> {
  try {
    await call();
    return true;
  } catch (error) {
    Haptics.notification("error");
    toast.show({ tone: "error", text: failureText(error) });
    return false;
  }
}

/** 同一份配对也是管理这台主机的凭据：解除后主机打不开，一并移除。完成时返回 true；`started` 在确认之后、发出请求前调用。 */
export async function unpair(
  phone: Phone,
  name: string,
  { fingerprint, revoked }: LinkDeviceInfo,
  started: () => void,
): Promise<boolean> {
  const rpc = untracked(() => phone.rpc());
  if (rpc === null) return false;
  const host = untracked(() => savedHost(fingerprint));
  const alsoRemoved = host === undefined ? [] : [t("appUnpairHost", { host: host.name })];
  // 对方已经解除的记录删掉没有别的后果；保存着的主机会跟着移除时仍要先说。
  if (!revoked || host !== undefined) {
    const choice = await confirm({
      title: revoked && host !== undefined ? t("mobileHostRemoveTitle", { name: host.name }) : t("appUnpairTitle", { device: name }),
      message: [...(revoked ? [] : [t("linkedDeviceRemoveDesc", { name })]), ...alsoRemoved].join("\n"),
      actions: [{ id: "remove", label: t(revoked ? "appDeviceForget" : "linkedDeviceRemove"), destructive: true }],
    });
    if (choice === null) return false;
  }
  started();
  if (!(await attempt(() => rpc.agent.link.remove({ fingerprint })))) return false;
  dropRecord(fingerprint);
  if (host !== undefined) await attempt(() => hosts.remove(host.id));
  return true;
}

export async function deleteCloud(phone: Phone, name: string, device: CloudDevice, paired: boolean, started: () => void): Promise<boolean> {
  const rpc = untracked(() => phone.rpc());
  if (rpc === null) return false;
  const choice = await confirm({
    title: t("appCloudDeleteTitle", { device: name }),
    message: [t("appCloudDeleteMessage", { device: name }), ...(paired ? [t("appCloudDeletePaired")] : [])].join("\n"),
    actions: [{ id: "delete", label: t("accountDeviceDeleteAction"), destructive: true }],
  });
  if (choice === null) return false;
  started();
  return attempt(() => rpc.agent.device.delete({ id: device.id }));
}

export const reconnectCloud = async (phone: Phone): Promise<void> => {
  const rpc = untracked(() => phone.rpc());
  if (rpc !== null && (await attempt(() => rpc.agent.remote.reconnect()))) toast.show({ text: t("cloudConnectionRetryStarted") });
};
