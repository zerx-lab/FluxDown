// 「下载到」的候选：此手机、已保存的主机、可下发的设备。同一台机器只出现一次，以主机为准。
// 设备来自这部手机的名册；正在管理另一台主机时再加上它的名册，只有它认识的设备由它把链接发过去。
import { LOCAL_HOST_ID } from "../../bridge";
import { t } from "../../i18n";
import type { RemoteTarget } from "../../shared/links";
import type { LinkDeviceInfo } from "../../shared/protocol";
import { hosts } from "../../store";
import { byPresence, isSameMachine, targetsOf } from "../devices/dispatch";
import { hostInfo } from "../devices/info";
import type { HostLink } from "../devices/link";
import { offlineDispatch } from "../remote/commands";

/** 选主机时用它的完整能力建任务；选设备时只能把链接发过去，可以选几台。 */
export type Destination = { kind: "host"; hostId: string } | { kind: "devices"; values: readonly string[] };

/** 能把链接发给设备的主机；能发给谁看它自己的名册。 */
export interface Sender {
  hostId: string;
  link: HostLink;
}

/** 名册里的一台机器。除 `value` 与 `name` 外，都是发出方名册里的样子。 */
export interface DeviceTarget extends RemoteTarget {
  /** 由哪台主机把链接发过去。 */
  via: string;
  /** 两份名册里对它的全部写法；规则、草稿与发送记录里存的可能是其中任何一个。 */
  aliases: readonly string[];
  /** 它就是这部手机或已保存的主机，选它等于选那台主机；都不是时为 null。 */
  hostId: string | null;
}

type IsThisPhone = (device: Pick<LinkDeviceInfo, "fingerprint" | "cloudDeviceId">) => boolean;

/** 一台主机的名册；还没有载入时为 null。 */
function rosterOf({ hostId: via, link }: Sender, isThisPhone: IsThisPhone): DeviceTarget[] | null {
  const data = link.data();
  if (data === null || data.phase() === "connecting") return null;
  const links = data.agentField("linkedDevices") ?? [];
  return targetsOf(data).map((target) => {
    const { linkFingerprint } = target;
    const cloudDeviceId = target.kind === "cloud" ? target.id : links.find((item) => item.fingerprint === linkFingerprint)?.cloudDeviceId;
    const saved = hosts.list().find((host) => host.id !== LOCAL_HOST_ID && isSameMachine(target, host, hostInfo(host.id)));
    return {
      ...target,
      via,
      aliases: [...(cloudDeviceId ? [`cloud:${cloudDeviceId}`] : []), ...(linkFingerprint === null ? [] : [`link:${linkFingerprint}`])],
      hostId: isThisPhone({ fingerprint: linkFingerprint ?? "", cloudDeviceId }) ? LOCAL_HOST_ID : (saved?.id ?? null),
    };
  });
}

const isSame = (a: DeviceTarget, b: DeviceTarget): boolean => a.aliases.some((alias) => b.aliases.includes(alias));

/** 现在肯定发不过去：发出方自己断了，或只能直连而对方不在线。 */
const isCutOff = (sender: Sender | undefined, device: DeviceTarget): boolean =>
  (sender?.link.error() ?? null) !== null || offlineDispatch(device) === "blocked";

/**
 * 两份名册里的全部机器，第一个发出方是这部手机。同一台只留一条，优先由手机发；
 * 手机发不过去而当前主机可以时，由当前主机发。
 */
export function knownMachines([phone, host]: readonly [Sender, Sender?], isThisPhone: IsThisPhone): DeviceTarget[] {
  const own = rosterOf(phone, isThisPhone);
  // 等手机的名册到了再列，免得先写成由当前主机发送，随即又改口。
  if (own === null && phone.link.error() === null) return [];
  const mine = own ?? [];
  const others = host === undefined ? [] : (rosterOf(host, isThisPhone) ?? []);
  const merged = mine.map((device): DeviceTarget => {
    const other = others.find((item) => isSame(item, device));
    if (other === undefined) return device;
    return {
      ...(isCutOff(phone, device) && !isCutOff(host, other) ? other : device),
      value: device.value,
      name: device.name,
      aliases: [...new Set([...device.aliases, ...other.aliases])],
      hostId: device.hostId ?? other.hostId,
    };
  });
  const rest = others.filter((item) => !mine.some((device) => isSame(item, device)));
  const relayed = (device: DeviceTarget) => Number(device.via !== LOCAL_HOST_ID);
  return [...merged, ...rest].sort((a, b) => relayed(a) - relayed(b) || byPresence(a, b));
}

export const findMachine = (value: string, machines: readonly DeviceTarget[]): DeviceTarget | undefined =>
  machines.find((item) => item.value === value) ?? machines.find((item) => item.aliases.includes(value));

/** 规则或草稿里的写法现在指的去处；那台机器不在名单里时为 null。`machines` 只在需要时读取。 */
export function findDestination(value: string, machines: () => readonly DeviceTarget[]): Destination | null {
  if (value.startsWith("host:")) {
    const hostId = value.slice("host:".length);
    return hosts.get(hostId) === undefined ? null : { kind: "host", hostId };
  }
  const found = findMachine(value, machines());
  if (found === undefined) return null;
  return found.hostId === null ? { kind: "devices", values: [found.value] } : { kind: "host", hostId: found.hostId };
}

export const destinationValues = (destination: Destination): readonly string[] =>
  destination.kind === "host" ? [`host:${destination.hostId}`] : destination.values;

export function destinationName(destination: Destination, devices: readonly RemoteTarget[]): string {
  if (destination.kind === "host") return hosts.name(destination.hostId);
  const names = destination.values.map((value) => devices.find((device) => device.value === value)?.name ?? "");
  return names.length === 1 ? names[0]! : t("appNewDevices", { n: names.length });
}

/** 替手机发送的主机。手机自己发时为 null；几台设备走法不同时也为 null，由名单逐台写明。 */
export function relayOf(destination: Destination, devices: readonly DeviceTarget[]): string | null {
  if (destination.kind === "host") return null;
  const [via, ...others] = new Set(destination.values.map((value) => devices.find((device) => device.value === value)?.via));
  return via === undefined || via === LOCAL_HOST_ID || others.length > 0 ? null : via;
}

/** 连不上发出方的原因；不是这部手机时写明是哪台主机。 */
export const senderReason = (hostId: string, reason: string): string =>
  hostId === LOCAL_HOST_ID ? reason : t("appBatchDeviceReason", { device: hosts.name(hostId), reason });
