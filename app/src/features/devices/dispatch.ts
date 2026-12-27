// 「可下发」名单：账号设备与局域网配对按 shared 的规则合并，再去掉已经列在「主机」里的机器。
import { currentDeviceId, visibleRemoteTasks } from "../../shared/downloads";
import { buildRemoteTargets, type RemoteTarget } from "../../shared/links";
import { cloudPresenceKnown } from "../../shared/settings";
import type { HostEntry, TargetSession } from "../../store";
import { ended } from "../remote/device";
import type { HostInfo } from "./info";

type Data = TargetSession["data"];

export interface DispatchDevice {
  /** `Routes.device` 的写法。 */
  value: string;
  name: string;
  platform: string | null;
  online: boolean | null;
  viaAccount: boolean;
  viaLan: boolean;
  /** 发过去还没结束的任务数。 */
  active: number;
  /** 对方已解除配对：不能再下发，只剩一条记录。 */
  revoked: boolean;
}

export function targetsOf(data: Data): RemoteTarget[] {
  const local = !data.readonly();
  const cloud = cloudPresenceKnown(data.agentField("cloudConnection"), local);
  return buildRemoteTargets(data.agentField("cloudDevices") ?? [], data.agentField("linkedDevices") ?? [], { cloud, local });
}

/** 名单的次序：在线的在前，其余按名称。 */
export const byPresence = (a: Pick<RemoteTarget, "online" | "name">, b: Pick<RemoteTarget, "online" | "name">): number =>
  Number(b.online === true) - Number(a.online === true) || a.name.localeCompare(b.name);

/** 这个下发目标与这台主机是不是同一台机器。 */
export function isSameMachine(target: RemoteTarget, host: HostEntry, info: HostInfo | null): boolean {
  if (host.linkFingerprint !== null && target.linkFingerprint === host.linkFingerprint) return true;
  return target.kind === "cloud" && info !== null && info.deviceId === target.id;
}

/** `pending`：正在配对或「已配对，待连接」的设备指纹，它们也列在「主机」里。 */
export function dispatchDevices(
  data: Data,
  hosts: readonly HostEntry[],
  infoOf: (hostId: string) => HostInfo | null,
  pending: ReadonlySet<string>,
): DispatchDevice[] {
  const clouds = data.agentField("cloudDevices") ?? [];
  const links = data.agentField("linkedDevices") ?? [];
  const self = currentDeviceId(data.agentField("session") ?? null, clouds);
  const tasks = visibleRemoteTasks(data.agentField("remoteTasks") ?? [], self).filter((task) => !ended(task));
  const listed = (fingerprint: string | null) =>
    fingerprint !== null && (pending.has(fingerprint) || hosts.some((host) => host.linkFingerprint === fingerprint));

  const devices = targetsOf(data)
    .filter((target) => !listed(target.linkFingerprint) && !hosts.some((host) => isSameMachine(target, host, infoOf(host.id))))
    .map((target): DispatchDevice => {
      const link = links.find((item) => item.fingerprint === target.linkFingerprint);
      const cloud = target.kind === "cloud" ? clouds.find((item) => item.deviceId === target.id) : undefined;
      return {
        value: target.value,
        name: target.name,
        platform: cloud?.platform ?? link?.platform ?? null,
        online: target.online,
        viaAccount: cloud !== undefined,
        viaLan: link !== undefined,
        active: tasks.filter((task) => cloud !== undefined && task.toDevice === cloud.deviceId).length,
        revoked: false,
      };
    });
  const revoked = links
    .filter((link) => link.revoked && !listed(link.fingerprint))
    .map((link): DispatchDevice => ({
      value: `link:${link.fingerprint}`,
      name: link.name,
      platform: link.platform ?? null,
      online: null,
      viaAccount: false,
      viaLan: true,
      active: 0,
      revoked: true,
    }));

  return [...devices.sort(byPresence), ...revoked.sort(byPresence)];
}
