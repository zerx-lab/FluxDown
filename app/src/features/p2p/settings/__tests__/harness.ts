// P2P 设置测试的公共部分：能应答防吸血方法的假主机。
import { createFakeHost, type FakeHost } from "../../../../bridge/fake/host";
import type { BtGuardEntryDto, BtGuardStateDto, PreferencesPatchParams } from "../../../../shared/protocol";
import { openFixture, pressScrolling, type ScreenOptions } from "../../../../shell/__tests__/harness";
import { DAEMON_SYNC_KEYS } from "../../../../shared/settings";
import { setConfig } from "../../../settings/host/__tests__/harness";

const KEY_OF = new Map(Object.entries(DAEMON_SYNC_KEYS).map(([key, name]) => [name as string, key]));

const STATE: BtGuardStateDto = {
  enabled: true,
  sessionActive: true,
  stats: { todayObserved: 3, todayEnforced: 1, todayBlockedConnections: 2, todayRefusedBytes: 1024 },
  cloud: { sequence: 0, updatedAt: 0, expiresAt: 0, entries: 0, clientRules: 0, stale: false },
  filterSources: [],
  counts: { allow: 0, manual: 1, auto: 1, cloud: 1, file: 0 },
};

export const entry = (id: number, patch: Partial<BtGuardEntryDto> = {}): BtGuardEntryDto => ({ id, layer: "manual", cidr: `10.0.0.${id}`, action: "ban", createdAt: 0, ...patch });

/** 与测试界面里的入口按钮一致。 */
export type P2pPage =
  | "bt" | "btStop" | "btPort" | "btPeers" | "btI2p" | "btGuard" | "btBans" | "ed2k" | "ed2kServers" | "ed2kNodes"
  | "proxyProtocols" | "speed";

export interface P2pOptions {
  page: P2pPage;
  config?: Record<string, string>;
  entries?: readonly BtGuardEntryDto[];
  before?: (fake: FakeHost) => void;
  screen?: ScreenOptions;
}

function answer(fake: FakeHost, hostId: string, entries: readonly BtGuardEntryDto[]): void {
  const core = fake.core(hostId);
  let listed = [...entries];
  core.respond("daemon.bt.guard.state", () => STATE);
  core.respond("daemon.bt.guard.entries.list", (params) => {
    const { offset, limit, layer } = params as { offset: number; limit: number; layer?: string };
    const found = listed.filter((item) => layer === undefined || item.layer === layer);
    return { total: found.length, items: found.slice(offset, offset + limit) };
  });
  core.respond("daemon.bt.guard.entries.remove", (params) => {
    const { ids } = params as { ids: number[] };
    const before = listed.length;
    listed = listed.filter((item) => !ids.includes(item.id));
    return { removed: before - listed.length };
  });
  core.respond("agent.preferences.patch", (params) => {
    const { values } = params as PreferencesPatchParams;
    setConfig(fake, hostId, Object.fromEntries(Object.entries(values).map(([name, value]) => [KEY_OF.get(name) ?? name, String(value)])));
    return { ok: true, revision: 1 };
  });
  core.respond("daemon.bt.guard.events.list", () => ({ total: 0, items: [] }));
  core.respond("daemon.bt.portStatus", () => ({ running: false }));
}

export async function openP2p({ page, config, entries = [], before, screen }: P2pOptions) {
  const fake = createFakeHost();
  const core = fake.core();
  for (const id of ["local", "nas"]) answer(fake, id, entries);
  if (config) setConfig(fake, "local", config);
  before?.(fake);
  const shell = await openFixture(fake, "./fixtures/p2p.tsx", { height: 5000, ...screen });
  await pressScrolling(shell.app, `打开 ${page}`);
  return { ...shell, core, config: () => core.snapshot.daemon.config.values };
}

type Opened = Awaited<ReturnType<typeof openP2p>>;

/** 先按下换到「书房 NAS」，等返回的函数才连上，中间可以继续操作旧主机的页面。 */
export async function startSwitch({ app, fake }: Opened, page: string): Promise<() => Promise<void>> {
  await app.back();
  const release = fake.hold("session.open");
  await app.press("换到书房");
  await app.press(`打开 ${page}`);
  return async () => {
    release();
    await app.waitUntil(() => fake.sessions("nas") > 0 && fake.sessions("local") === 0);
  };
}
