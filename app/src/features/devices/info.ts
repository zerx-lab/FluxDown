// 已保存主机的近况：版本、有没有更新、它是账号里的哪台设备。
// 界面可见时各连一次，取到就断开，不轮询，静置时不耗电；结果存在本机，主机关机后仍认得出它。
import { computed, effect, signal, untracked } from "nsh";
import { launch, LOCAL_HOST_ID } from "../../bridge";
import { currentDeviceId } from "../../shared/downloads";
import { hosts, hostUpdate, prefs, session, type TargetSession } from "../../store";

type Data = TargetSession["data"];

export interface HostInfo {
  /** 主机上 FluxDown 的版本。 */
  version: string;
  /** 可以更新到的版本。 */
  latest: string | null;
  /** 它登录账号后的设备 id，用来与账号设备归一。 */
  deviceId: string | null;
}

interface Check {
  running: boolean;
  /** 上次有结果的时刻，Unix 毫秒；成败看 `hosts.failure`。 */
  at: number | null;
}

const KEY = "ui.hosts.info";
/** 刚查过的主机不再连。 */
const FRESH_MS = 60_000;

const stored = computed((): Readonly<Record<string, HostInfo>> => {
  const text = prefs.get(KEY, "");
  return text === "" ? {} : (JSON.parse(text) as Record<string, HostInfo>);
});

const checks = signal<ReadonlyMap<string, Check>>(new Map());

export const hostCheck = (hostId: string): Check | undefined => checks().get(hostId);

export function readInfo(data: Data): HostInfo | null {
  const hello = data.hello();
  if (hello === null) return null;
  const update = data.agentField("update");
  return {
    version: hello.serviceVersion,
    latest: update?.hasUpdate ? update.latestVersion : null,
    deviceId: currentDeviceId(data.agentField("session") ?? null, data.agentField("cloudDevices") ?? []),
  };
}

/** 当前主机是实时的，其他主机是上次连上时的样子；从没连上过时为 null。 */
export function hostInfo(hostId: string): HostInfo | null {
  if (hostId === LOCAL_HOST_ID) return { version: launch.appVersion, latest: null, deviceId: null };
  const known = stored()[hostId] ?? null;
  // 协议不同的主机打不开会话，版本由更新专用的连接读到。
  const update = hostUpdate.of(hostId);
  if (update !== null && update.hostVersion !== null) {
    const latest = update.status?.hasUpdate ? update.status.latestVersion : null;
    return { version: update.hostVersion, latest, deviceId: known?.deviceId ?? null };
  }
  const live = hostId === session.hostId() ? readInfo(session.current().data) : null;
  return live ?? known;
}

/** 顺带清掉已移除的主机。 */
export function rememberInfo(hostId: string, info: HostInfo): void {
  const before = untracked(stored);
  if (JSON.stringify(before[hostId]) === JSON.stringify(info)) return;
  const known = new Set(untracked(() => hosts.list()).map((host) => host.id));
  const kept = Object.entries({ ...before, [hostId]: info }).filter(([id]) => known.has(id));
  void prefs.set(KEY, JSON.stringify(Object.fromEntries(kept)));
}

function note(hostId: string, check: Check): void {
  checks.set(new Map(untracked(checks)).set(hostId, check));
}

async function check(hostId: string): Promise<void> {
  const before = untracked(() => hostCheck(hostId));
  if (before?.running) return;
  note(hostId, { running: true, at: before?.at ?? null });
  try {
    const target = await session.openTarget(hostId);
    const info = untracked(() => readInfo(target.data));
    if (info !== null) rememberInfo(hostId, info);
    await target.close();
  } catch {
    // 原因已经记在 `hosts.failure` 里。
  }
  note(hostId, { running: false, at: Date.now() });
}

/** 地址或密钥刚变过，之前的结果不算数。 */
export function recheckHost(hostId: string): Promise<void> {
  const rest = new Map(untracked(checks));
  rest.delete(hostId);
  checks.set(rest);
  return hostId === untracked(() => session.hostId()) ? Promise.resolve() : check(hostId);
}

/** 当前主机一直连着，不用另查。 */
const others = () => hosts.list().filter((host) => host.id !== LOCAL_HOST_ID && host.id !== session.hostId());

/** `force`：刚查过的也重新连，用于下拉刷新。 */
export async function checkHosts(force = false): Promise<void> {
  const now = Date.now();
  const due = untracked(others).filter(({ id }) => force || now - (untracked(() => hostCheck(id))?.at ?? 0) >= FRESH_MS);
  await Promise.all(due.map(({ id }) => check(id)));
}

/** 组件体内调用。`active` 期间各主机查一次，名册变化时补查新的。 */
export function useHostChecks(active: () => boolean): void {
  const roster = computed(() => others().map((host) => host.id).join("\n"));
  effect(() => {
    if (!active()) return;
    roster();
    untracked(() => void checkHosts());
  });
  // 版本不同的主机更新好了：重新取它的版本。
  const mismatched = computed(() => others().filter((host) => hostUpdate.of(host.id) !== null).map((host) => host.id).join("\n"));
  let before: readonly string[] = [];
  effect(() => {
    const now = mismatched().split("\n");
    if (!active()) return;
    const resolved = before.filter((id) => id !== "" && !now.includes(id));
    before = now;
    untracked(() => resolved.forEach((id) => void recheckHost(id)));
  });
  effect(() => {
    const hostId = session.hostId();
    if (!active() || hostId === LOCAL_HOST_ID) return;
    const info = readInfo(session.current().data);
    if (info !== null) untracked(() => rememberInfo(hostId, info));
  });
}
