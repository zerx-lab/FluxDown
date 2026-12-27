// 同步测试的公共部分：保存范围、待处理与云端推送状态的假主机，改动后与引擎一样推送。
import { createFakeHost } from "../../../bridge/fake/host";
import type {
  AgentSessionDto,
  CloudNotifyStateDto,
  SyncCollectionPolicyDto,
  SyncHistoryEntryDto,
  SyncPendingDto,
  SyncScopeGroupDto,
  SyncScopeItemDto,
} from "../../../shared/protocol";
import { openFixture, openUnqueued, type ScreenOptions, type Shell } from "../../../shell/__tests__/harness";
import { signedIn } from "../../account/__tests__/harness";

export const POLICY: SyncCollectionPolicyDto = { incoming: "auto", deletes: "follow", rssAutoDownload: false, syncCredentials: false };

export const item = (key: string, patch: Partial<SyncScopeItemDto> = {}): SyncScopeItemDto => {
  const synced = patch.synced ?? true;
  return { key, kind: "setting", label: key, synced, defaultSynced: true, overridden: false, state: synced ? "synced" : "local", ...patch };
};

export const collection = (key: string, patch: Partial<SyncScopeItemDto> = {}) => item(key, { kind: "collection", policy: POLICY, ...patch });

export interface Options {
  /** 启动时的当前主机，缺省为本机。 */
  hostId?: string;
  session?: AgentSessionDto | null;
  enabled?: boolean;
  /** 订阅一组的策略。 */
  rssPolicy?: Partial<SyncCollectionPolicyDto>;
  proxySynced?: boolean;
  pending?: SyncPendingDto[];
  history?: SyncHistoryEntryDto[];
  push?: Partial<CloudNotifyStateDto>;
  entry?: "sync" | "full";
  /** 确认框开着时也要送达推送。 */
  unqueued?: boolean;
  open?: ScreenOptions;
}

export interface Opened extends Shell {
  /** 主机收到的同步与推送请求，不含读取。 */
  writes: () => { name: string; args: unknown }[];
  item: (key: string) => SyncScopeItemDto | undefined;
  /** 第一次有会话关闭之后完成：换主机时旧会话已经不能再用。 */
  closed: Promise<void>;
}

const READS: Readonly<Record<string, true>> = {
  "agent.sync.get": true,
  "agent.sync.scope": true,
  "agent.sync.pending": true,
  "agent.sync.history": true,
  "agent.cloudNotify.get": true,
};

export async function openSync(options: Options = {}): Promise<Opened> {
  const { proxySynced = true } = options;
  let groups: SyncScopeGroupDto[] = [
    { id: "appearance", items: [item("appearance.theme_mode"), item("appearance.color_scheme", { synced: false, lastDevice: "客厅电脑" })] },
    { id: "bt", items: [item("bt.enable_dht")] },
    {
      id: "proxy",
      items: [
        item("proxy.mode", { synced: proxySynced }),
        item("proxy.host", { synced: proxySynced }),
        item("proxy.protocol_bt", { synced: proxySynced }),
      ],
    },
    { id: "rss", items: [collection("rss.sources", { policy: { ...POLICY, ...options.rssPolicy } })] },
    { id: "webhooks", items: [collection("webhooks.endpoints")] },
    { id: "plugins", items: [collection("plugins.installed")] },
  ];
  let pending = options.pending ?? [];
  const fake = createFakeHost({ currentId: options.hostId });
  const core = fake.core(options.hostId);
  core.replace({
    ...core.snapshot,
    session: options.session === undefined ? signedIn() : options.session,
    sync: { enabled: options.enabled ?? true, revision: 1, dirtyKeys: [], lastError: null, connected: true, lastSyncedAtUnixMs: Date.now() - 120_000 },
    cloudNotify: { reporting: false, includeUrl: false, includeSaveDir: false, ...options.push },
  });

  const push = (patch: Partial<typeof core.snapshot.sync> = {}) => {
    const sync = { ...core.snapshot.sync, revision: core.snapshot.sync.revision + 1, pendingCount: pending.length, ...patch };
    core.push({ type: "syncChanged", data: sync });
    return sync;
  };
  const update = (key: string, patch: Partial<SyncScopeItemDto>) => {
    groups = groups.map((group) => ({ ...group, items: group.items.map((entry) => (entry.key === key ? { ...entry, ...patch } : entry)) }));
  };
  const ok = { ok: true };
  core.respond("agent.sync.scope", () => ({ groups }));
  core.respond("agent.sync.pending", () => pending);
  core.respond("agent.sync.history", () => options.history ?? []);
  core.respond("agent.sync.now", () => ok);
  core.respond("agent.sync.enable", () => {
    push({ enabled: true });
    return ok;
  });
  core.respond("agent.sync.disable", () => {
    push({ enabled: false });
    return ok;
  });
  core.respond("agent.sync.setLocalOnly", (params) => {
    const { keys, localOnly } = params as { keys: string[]; localOnly: boolean };
    for (const key of keys) update(key, { synced: !localOnly, state: localOnly ? "local" : "synced" });
    return push();
  });
  core.respond("agent.sync.setCollectionPolicy", (params) => {
    const { collection: key, policy } = params as { collection: string; policy: SyncCollectionPolicyDto };
    update(key, { policy });
    return push();
  });
  const settle = (params: unknown) => {
    const { id } = params as { id: string };
    pending = pending.filter((entry) => entry.id !== id);
    return push();
  };
  core.respond("agent.sync.acceptPending", settle);
  core.respond("agent.sync.dismissPending", settle);
  core.respond("agent.sync.revert", () => push());
  const plan = { changes: [{ key: "appearance.theme_mode", label: "appearance.theme_mode", action: "upload" }, { key: "bt.enable_dht", label: "bt.enable_dht", action: "delete" }] };
  core.respond("agent.sync.overwriteCloud", (params) => {
    const { dryRun } = params as { dryRun: boolean };
    return { ...plan, applied: !dryRun };
  });

  const notify = (patch: Partial<CloudNotifyStateDto>) => {
    const next = { reporting: false, includeUrl: false, includeSaveDir: false, ...core.snapshot.cloudNotify, ...patch };
    core.push({ type: "cloudNotifyChanged", data: next });
    return next;
  };
  core.respond("agent.cloudNotify.get", () => core.snapshot.cloudNotify);
  core.respond("agent.cloudNotify.setReporting", (params) => {
    const { enabled } = params as { enabled: boolean };
    return notify({ reporting: enabled });
  });
  core.respond("agent.cloudNotify.setPrivacy", (params) => notify(params as Partial<CloudNotifyStateDto>));
  core.respond("agent.cloudNotify.testChannel", () => ({ success: false, error: "550 mailbox full", latencyMs: 12 }));

  const close = fake.handlers["session.close"];
  const closed = new Promise<void>((resolve) => {
    fake.handlers["session.close"] = async (args) => {
      const result = await close?.(args);
      resolve();
      return result;
    };
  });

  const shell = await (options.unqueued ? openUnqueued : openFixture)(fake, `./fixtures/${options.entry ?? "sync"}.tsx`, options.open ?? { height: 2400 });
  return {
    ...shell,
    closed,
    writes: () => fake.calls.filter(({ name }) => /^agent\.(sync|cloudNotify)\./.test(name) && !(name in READS)).map(({ name, args }) => ({ name, args })),
    item: (key) => groups.flatMap((group) => group.items).find((entry) => entry.key === key),
  };
}
