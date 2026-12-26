// 一台可下发的设备：账号设备与局域网配对合并后的样子。数据来自这部手机自己的引擎。
import { untracked } from "nsh";
import { LOCAL_HOST_ID } from "../../bridge";
import { t, translate } from "../../i18n";
import { currentDeviceId, visibleRemoteTasks } from "../../shared/downloads";
import { buildRemoteTargets, type RemoteTarget, resolveTargetValue } from "../../shared/links";
import type { CloudDevice, LinkDeviceInfo, RemoteTaskDto } from "../../shared/protocol";
import { RpcError } from "../../shared/reducer";
import { accountErrorKey, cloudPresenceKnown } from "../../shared/settings";
import { reasonOf } from "../../shell";
import { hosts, type TargetSession } from "../../store";

type Data = TargetSession["data"];

/** 经账号接收命令的一方。 */
export interface Receiver {
  /** 同名设备已加以区分；不在名册里时是它的 id。 */
  name: string;
  /** 收不收得到命令；`null` 为不知道，由账号服务收到命令时判断。 */
  online: boolean | null;
  /** 收不到的原因。 */
  reason: string | null;
}

export interface Device {
  name: string;
  /** 对方已解除配对时没有下发目标，只剩一条记录。 */
  target: RemoteTarget | null;
  /** 远程任务的命令与进度都经账号往来：能不能操作看它，不看合并了局域网直连的 `target.online`。 */
  receiver: Receiver;
  cloud: CloudDevice | undefined;
  link: LinkDeviceInfo | undefined;
}

const NO_CLOUD: readonly CloudDevice[] = [];
const NO_LINK: readonly LinkDeviceInfo[] = [];

interface Roster {
  clouds: readonly CloudDevice[];
  links: readonly LinkDeviceInfo[];
  /** 账号里的在线状态现在可信。 */
  known: boolean;
  /** 账号设备与局域网配对合并后的全部下发目标。 */
  targets: readonly RemoteTarget[];
}

function rosterOf(data: Data): Roster {
  const clouds = data.agentField("cloudDevices") ?? NO_CLOUD;
  const links = data.agentField("linkedDevices") ?? NO_LINK;
  const local = !data.readonly();
  const known = cloudPresenceKnown(data.agentField("cloudConnection"), local);
  return { clouds, links, known, targets: buildRemoteTargets(clouds, links, { cloud: known, local }) };
}

function receiverOf({ clouds, known }: Roster, { kind, id, name, linkOnline }: RemoteTarget): Receiver {
  const online = kind === "cloud" && known ? (clouds.find((device) => device.deviceId === id)?.isOnline ?? null) : null;
  const key = linkOnline === true ? "appRemoteLanOnly" : "appRemoteOffline";
  return { name, online, reason: online === false ? t(key, { device: name }) : null };
}

/** 按设备 id 查它收不收得到命令；成批判断时只取一次。响应式。 */
export function receivers(data: Data): (deviceId: string) => Receiver {
  const roster = rosterOf(data);
  const found = new Map(roster.targets.map((target) => [target.id, receiverOf(roster, target)]));
  return (deviceId) => found.get(deviceId) ?? { name: deviceId, online: null, reason: null };
}

/** `value` 写法见 `Routes.device`。还没有数据时为 undefined，设备已不在时为 null。 */
export function findDevice(data: Data | null, value: string): Device | null | undefined {
  if (data === null || data.phase() === "connecting") return undefined;
  const roster = rosterOf(data);
  const target = resolveTargetValue(value, roster.targets);
  if (target !== null) {
    return {
      name: target.name,
      target,
      receiver: receiverOf(roster, target),
      cloud: target.kind === "cloud" ? roster.clouds.find((item) => item.deviceId === target.id) : undefined,
      link: roster.links.find((item) => item.fingerprint === target.linkFingerprint),
    };
  }
  const revoked = roster.links.find((item) => item.revoked && value === `link:${item.fingerprint}`);
  if (revoked === undefined) return null;
  const name = revoked.name || t("accountDeviceDetailTitle");
  return { name, target: null, receiver: { name, online: null, reason: null }, cloud: undefined, link: revoked };
}

const ENDED: ReadonlySet<RemoteTaskDto["status"]> = new Set(["completed", "failed", "canceled"]);
export const ended = (task: RemoteTaskDto): boolean => ENDED.has(task.status);

/** 发给这台设备的任务：没结束的在前，各自新的在前。直连发出的任务不在这里，协议不回报它们的进度。 */
export function tasksOf(data: Data | null, device: Device | null | undefined): readonly RemoteTaskDto[] {
  const target = device?.target;
  if (data === null || target?.kind !== "cloud") return [];
  const self = currentDeviceId(data.agentField("session") ?? null, data.agentField("cloudDevices") ?? NO_CLOUD);
  return visibleRemoteTasks(data.agentField("remoteTasks") ?? [], self)
    .filter((task) => task.toDevice === target.id)
    .sort((a, b) => Number(ended(a)) - Number(ended(b)) || b.createdAt.localeCompare(a.createdAt));
}

/** 失败原因：账号与直连给出的原因优先，其余按通用说法。`host` 是请求发往的主机名，缺省为这部手机自己。 */
export const failureText = (error: unknown, host: string = untracked(() => hosts.name(LOCAL_HOST_ID))): string =>
  error instanceof RpcError && error.reason !== undefined ? translate(accountErrorKey(error, "generic")) : reasonOf(error, host);

export function presenceText(online: boolean | null): string {
  if (online === null) return t("devicePresenceUnknown");
  return online ? t("deviceOnline") : t("deviceOffline");
}
