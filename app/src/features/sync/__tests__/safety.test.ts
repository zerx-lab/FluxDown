import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../bridge/error";
import type { CloudNotifyOverviewDto, SyncScopeItemDto } from "../../../shared/protocol";
import { collection, item, type Opened, openSync, POLICY } from "./harness";

const SHARING = { policy: { ...POLICY, syncCredentials: true } };
const MEMBER = `rss.sources.${"a".repeat(24)}`;
const member = (patch: Partial<SyncScopeItemDto> = {}) => item(MEMBER, { kind: "member", label: "番剧", ...patch });

const cloud: CloudNotifyOverviewDto = {
  enabled: true,
  maxChannels: 3,
  accountEmail: "zero@example.com",
  usage: { dailyUsed: 0, dailyLimit: 0, monthlyUsed: 0, monthlyLimit: 0, dailyResetAt: "2026-12-25T00:00:00Z", monthlyResetAt: "2027-01-01T00:00:00Z" },
  channels: [],
};

/** 「书房 NAS」用同一账号登录；返回它收到的写请求。 */
function nasWrites({ fake }: Opened, methods: readonly string[]): string[] {
  const nas = fake.core("nas");
  const { session, sync, cloudNotify } = fake.core().snapshot;
  nas.replace({ ...nas.snapshot, session, sync, cloudNotify });
  nas.respond("agent.sync.scope", () => ({ groups: [] }));
  nas.respond("agent.sync.pending", () => []);
  nas.respond("agent.cloudNotify.get", () => nas.snapshot.cloudNotify);
  const seen: string[] = [];
  for (const method of methods) {
    nas.respond(method, () => {
      seen.push(method);
      return { ok: true };
    });
  }
  return seen;
}

/** 像点了另一台主机的通知一样换主机，等旧会话关闭。 */
async function switchToNas({ fake, closed }: Opened): Promise<void> {
  fake.emit("open", { target: "downloads", hostId: "nas" });
  await closed;
}

describe("批量删除的方向", () => {
  const pending = (id: string) => [
    { id, kind: "bulkDelete" as const, key: "rss.sources", label: "rss.sources", members: ["番剧", "播客", "新闻", "音乐"] },
  ];

  test("在这台主机删的：「其他设备也删除」才推送删除", async () => {
    const { app, says, writes } = await openSync({ pending: pending("bulkDelete:rss.sources:out") });
    await app.press("打开同步");
    await app.press("id:sync-pending");
    await app.waitFor("id:sync-follow");
    expect(says("这台主机删除了 4 项")).toBe(true);
    expect(says("只在这台主机删除")).toBe(true);
    expect(says("恢复到这台主机")).toBe(true);
    expect(says("这台主机也删除")).toBe(false);
    await app.press("其他设备也删除");
    await app.waitUntil(() => writes().length === 1);
    expect(writes()[0]?.args).toEqual({ id: "bulkDelete:rss.sources:out", action: "follow" });
  });

  test("其他设备删的：「这台主机也删除」只影响本机", async () => {
    const { app, says } = await openSync({ pending: pending("bulkDelete:rss.sources:in") });
    await app.press("打开同步");
    await app.press("id:sync-pending");
    await app.waitFor("id:sync-follow");
    expect(says("其他设备删除了 4 项")).toBe(true);
    expect(says("这台主机也删除")).toBe(true);
    expect(says("只留在这台主机")).toBe(true);
    expect(says("在所有设备上恢复")).toBe(true);
    expect(says("其他设备也删除")).toBe(false);
  });
});

describe("留在云端的凭据", () => {
  test("总开关：没有列出的内容带着凭据时，开和关都要问", async () => {
    const opened = await openSync({ enabled: false });
    const { app, fake, writes } = opened;
    fake.core().respond("agent.sync.scope", () => ({
      groups: [
        { id: "rss", items: [collection("rss.sources")] },
        { id: "plugins", items: [collection("plugins.settings", SHARING)] },
      ],
    }));
    const seen: string[] = [];
    let answer = "取消";
    app.onDialog((dialog) => {
      seen.push(dialog.message ?? "");
      return answer;
    });
    await app.press("打开同步");
    await app.press("id:sync-enabled");
    await app.waitUntil(() => seen.length === 1);
    expect(seen[0]).toContain("没有在这里列出");
    expect(seen[0]?.includes("插件")).toBe(false);
    expect(writes()).toHaveLength(0);

    answer = "开启并同步凭据";
    await app.press("id:sync-enabled");
    await app.waitFor("id:sync-now");
    answer = "清除凭据并停止";
    await app.press("id:sync-enabled");
    await app.waitFor("id:sync-now", { state: "gone" });
    expect(seen).toHaveLength(3);
    expect(writes().map(({ name }) => name)).toEqual([
      "agent.sync.enable",
      "agent.sync.setCollectionPolicy",
      "agent.sync.now",
      "agent.sync.disable",
    ]);
    expect(writes()[1]?.args).toEqual({ collection: "plugins.settings", policy: POLICY });
  });

  test("单独停用一条：先说明云端会保留它的凭据，取消就不发请求", async () => {
    const { app, fake, writes } = await openSync();
    fake.core().respond("agent.sync.scope", () => ({
      groups: [{ id: "rss", items: [collection("rss.sources", { ...SHARING, children: [member()] })] }],
    }));
    const seen: string[] = [];
    let answer = "取消";
    app.onDialog((dialog) => {
      seen.push(dialog.message ?? "");
      return answer;
    });
    await app.press("打开同步");
    await app.waitFor("id:sync-open-rss");
    await app.press("id:sync-open-rss");
    await app.waitFor(`id:sync-item-${MEMBER}`);
    await app.press(`id:sync-item-${MEMBER}`);
    await app.waitUntil(() => seen.length === 1);
    expect(seen[0]).toContain("云端会保留它的凭据");
    expect(seen[0]).toContain("同时同步凭据");
    expect(writes()).toHaveLength(0);

    answer = "停止同步";
    await app.press(`id:sync-item-${MEMBER}`);
    await app.waitUntil(() => writes().length === 1);
    expect(writes()[0]).toEqual({ name: "agent.sync.setLocalOnly", args: { keys: [MEMBER], localOnly: true } });
  });
});

test("整组已关、仍单独同步的一条：写明数量，也能关掉", async () => {
  const { app, fake, writes, says } = await openSync();
  fake.core().respond("agent.sync.scope", () => ({
    groups: [
      { id: "rss", items: [collection("rss.sources", { synced: false, state: "local", children: [member({ overridden: true })] })] },
    ],
  }));
  await app.press("打开同步");
  await app.waitFor("id:sync-open-rss");
  expect(says("仍有 1 条在单独同步")).toBe(true);
  await app.press("id:sync-open-rss");
  await app.waitFor(`id:sync-item-${MEMBER}`);
  expect(app.accessibility(`id:sync-item-${MEMBER}`)?.disabled).toBe(false);
  await app.press(`id:sync-item-${MEMBER}`);
  await app.waitUntil(() => writes().length === 1);
  expect(writes()[0]?.args).toEqual({ keys: [MEMBER], localOnly: true });
});

test("要装插件才能创建的订阅：手机上装不了，只写不支持", async () => {
  const { app, fake, says } = await openSync();
  fake.core().respond("agent.sync.scope", () => ({
    groups: [{ id: "rss", items: [collection("rss.sources", { children: [member({ state: "pending", reason: "needsPlugin" })] })] }],
  }));
  await app.press("打开同步");
  await app.waitFor("id:sync-open-rss");
  await app.press("id:sync-open-rss");
  await app.waitFor(`id:sync-item-${MEMBER}`);
  expect(says("此设备不支持")).toBe(true);
  expect(says("插件")).toBe(false);
});

describe("操作期间换了主机", () => {
  test("同意上传凭据之前换了主机：新主机收不到请求，提示写出原来的主机", async () => {
    const opened = await openSync({ unqueued: true });
    const { app, until } = opened;
    const seen = nasWrites(opened, ["agent.sync.setCollectionPolicy"]);
    app.onDialog(async () => {
      await switchToNas(opened);
      return "开启并同步凭据";
    });
    await app.press("打开同步");
    await app.waitUntil(() => app.shows("id:sync-open-rss"));
    await app.press("id:sync-open-rss");
    await app.waitUntil(() => app.shows("id:sync-policy-syncCredentials"));
    await app.press("id:sync-policy-syncCredentials");
    await until("没有连上「本机」，这次操作没有发出");
    expect(seen).toEqual([]);
  });

  test("同意上报之前换了主机：新主机不会开始上报", async () => {
    const opened = await openSync({ unqueued: true, push: { catalog: [{ kind: "email", available: true }], overview: cloud } });
    const { app, until } = opened;
    const seen = nasWrites(opened, ["agent.cloudNotify.setReporting"]);
    app.onDialog(async () => {
      await switchToNas(opened);
      return "开启";
    });
    await app.press("打开推送");
    await app.waitUntil(() => app.shows("id:push-reporting"));
    await app.press("id:push-reporting");
    await until("没有连上「本机」，这次操作没有发出");
    expect(seen).toEqual([]);
  });

  test("覆盖云端的清单属于原来的主机：换主机后面板关闭", async () => {
    const opened = await openSync();
    const { app, writes, until } = opened;
    const seen = nasWrites(opened, ["agent.sync.overwriteCloud"]);
    await app.press("打开同步");
    await app.waitFor("id:sync-overwrite");
    await app.press("id:sync-overwrite");
    await until("另有 1 项");
    opened.fake.emit("open", { target: "selection", hostId: "nas", requestId: "r1" });
    await app.waitFor("id:sync-bulk-apply", { state: "gone" });
    expect(seen).toEqual([]);
    expect(writes().map(({ args }) => args)).toEqual([{ dryRun: true }]);
  });
});

test("离开之后才失败：用提示说明没有完成", async () => {
  const { app, fake, writes, until } = await openSync();
  const release = fake.hold("agent.sync.setCollectionPolicy");
  await app.press("打开同步");
  await app.waitFor("id:sync-open-rss");
  await app.press("id:sync-open-rss");
  await app.waitFor("id:sync-policy-deletes");
  fake.fail("agent.sync.setCollectionPolicy", new BridgeError("invalidArgument", "refused", { reason: "rateLimited", retryable: false }));
  await app.press("id:sync-policy-deletes");
  await app.waitUntil(() => writes().length === 1);
  await app.back();
  await app.waitFor("id:sync-policy-deletes", { state: "gone" });
  release();
  await until("「本机」上的操作没有完成");
});
