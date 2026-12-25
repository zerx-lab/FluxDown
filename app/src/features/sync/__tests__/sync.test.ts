import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../bridge/error";
import type { CloudNotifyOverviewDto } from "../../../shared/protocol";
import { openSync, POLICY } from "./harness";

const refused = (reason: string, code = "invalidArgument") => new BridgeError(code, "refused", { reason, retryable: false });

describe("同步范围", () => {
  test("凭据：取消确认不发请求，确认后才发；失败时回到关闭并写明原因", async () => {
    const { app, fake, writes, says } = await openSync();
    const seen: string[] = [];
    let answer = "取消";
    app.onDialog((dialog) => {
      seen.push(dialog.message ?? "");
      return answer;
    });
    await app.press("打开同步");
    await app.waitFor("id:sync-open-rss");
    await app.press("id:sync-open-rss");
    await app.waitFor("id:sync-policy-syncCredentials");
    expect(app.accessibility("id:sync-policy-syncCredentials")?.checked).toBe("false");

    await app.press("id:sync-policy-syncCredentials");
    await app.waitUntil(() => seen.length === 1);
    expect(seen[0]).toContain("明文");
    expect(writes()).toHaveLength(0);

    answer = "开启并同步凭据";
    fake.fail("agent.sync.setCollectionPolicy", refused("rateLimited"));
    await app.press("id:sync-policy-syncCredentials");
    await app.waitUntil(() => writes().length === 1 && says("频繁"));
    expect(app.accessibility("id:sync-policy-syncCredentials")?.checked).toBe("false");

    await app.press("id:sync-policy-syncCredentials");
    await app.waitUntil(() => app.accessibility("id:sync-policy-syncCredentials")?.checked === "true");
    expect(writes()[1]).toEqual({
      name: "agent.sync.setCollectionPolicy",
      args: { collection: "rss.sources", policy: { ...POLICY, syncCredentials: true } },
    });
    expect(says("频繁")).toBe(false);
  });

  test("关闭总开关时云端还有凭据：先清除并推送，再停止", async () => {
    const { app, writes } = await openSync({ rssPolicy: { syncCredentials: true } });
    app.onDialog(() => "清除凭据并停止");
    await app.press("打开同步");
    await app.waitFor("id:sync-open-rss");
    await app.press("id:sync-enabled");
    await app.waitFor("id:sync-now", { state: "gone" });
    expect(writes().map(({ name }) => name)).toEqual(["agent.sync.setCollectionPolicy", "agent.sync.now", "agent.sync.disable"]);
    expect(writes()[0]?.args).toEqual({ collection: "rss.sources", policy: POLICY });
  });

  test("重新开启总开关时凭据同步还开着：确认之前不发请求", async () => {
    const { app, writes } = await openSync({ enabled: false, rssPolicy: { syncCredentials: true } });
    let asked = 0;
    let answer = "取消";
    app.onDialog(() => {
      asked += 1;
      return answer;
    });
    await app.press("打开同步");
    await app.waitFor("id:sync-enabled");
    await app.press("id:sync-enabled");
    await app.waitUntil(() => asked === 1);
    expect(writes()).toHaveLength(0);
    answer = "开启并同步凭据";
    await app.press("id:sync-enabled");
    await app.waitFor("id:sync-now");
    expect(writes().map(({ name }) => name)).toEqual(["agent.sync.enable"]);
  });

  test("商店版：不列出没有登记的项，关闭或恢复整组时主机上它们的选择不变", async () => {
    const { app, writes, item, says } = await openSync();
    await app.press("打开同步");
    await app.waitFor("id:sync-group-proxy");
    await app.waitFor("id:sync-open-bt", { state: "gone" });
    await app.waitFor("id:sync-open-plugins", { state: "gone" });
    await app.press("id:sync-group-proxy");
    await app.waitUntil(() => app.accessibility("id:sync-group-proxy")?.checked === "false");
    expect(writes()).toEqual([{ name: "agent.sync.setLocalOnly", args: { keys: ["proxy.mode", "proxy.host"], localOnly: true } }]);
    expect(item("proxy.protocol_bt")?.synced).toBe(true);
    expect(item("bt.enable_dht")?.synced).toBe(true);

    await app.press("id:sync-group-proxy");
    await app.waitFor("id:sync-prefer-submit");
    await app.press("id:sync-prefer-submit");
    await app.waitUntil(() => writes().length === 2);
    expect(writes()[1]?.args).toEqual({ keys: ["proxy.mode", "proxy.host"], localOnly: false, prefer: "cloud" });
    expect(says("BitTorrent")).toBe(false);
  });

  test("完整版列出 BT 与代理里的 BT 开关", async () => {
    const { app, says } = await openSync({ entry: "full" });
    await app.press("打开同步");
    await app.waitFor("id:sync-open-bt");
    await app.press("id:sync-open-proxy");
    await app.waitFor("id:sync-item-proxy.protocol_bt");
    expect(says("BitTorrent")).toBe(true);
  });

  test("恢复同步逐项选择：两边分开提交，后一半失败时重试只发剩下的", async () => {
    const { app, fake, writes } = await openSync({ proxySynced: false });
    await app.press("打开同步");
    await app.waitFor("id:sync-group-proxy");
    await app.press("id:sync-group-proxy");
    await app.waitFor("id:sync-prefer-submit");
    await app.press("逐项选择");
    await app.press("用本机 >> nth=1");
    fake.fail("agent.sync.setLocalOnly", refused("cloudUnreachable"), 1);
    await app.press("id:sync-prefer-submit");
    await app.waitUntil(() => writes().length === 1);
    await app.press("id:sync-prefer-submit");
    await app.waitFor("id:sync-prefer-submit", { state: "gone" });
    const sent = writes().map(({ args }) => args);
    expect(sent).toHaveLength(3);
    expect(sent.slice(1)).toEqual([
      { keys: ["proxy.host"], localOnly: false, prefer: "cloud" },
      { keys: ["proxy.mode"], localOnly: false, prefer: "local" },
    ]);
  });

  test("断线：保留最后的状态，开关不能改", async () => {
    const { app, fake, writes, until } = await openSync();
    await app.press("打开同步");
    await app.waitFor("id:sync-group-appearance");
    fake.core().disconnect();
    await until("连上之后才能修改");
    expect(app.accessibility("id:sync-enabled")?.checked).toBe("true");
    expect(app.accessibility("id:sync-enabled")?.disabled).toBe(true);
    await app.press("id:sync-open-appearance");
    await app.waitFor("id:sync-item-appearance.theme_mode");
    expect(app.accessibility("id:sync-item-appearance.theme_mode")?.disabled).toBe(true);
    expect(writes()).toHaveLength(0);
  });

  test("远端主机断开：横幅写出它的名称；重连中没有「重试」，已断开才有，按下后恢复", async () => {
    const { app, fake, says, until } = await openSync({ hostId: "nas" });
    await app.press("打开同步");
    await app.waitFor("id:sync-group-appearance");
    fake.core("nas").disconnect();
    await until("与「书房 NAS」的连接断开了，正在重连");
    expect(app.shows("role:button[重试]")).toBe(false);
    fake.core("nas").crash({ code: "unavailable", message: "connection reset" });
    await until("「书房 NAS」已断开");
    await app.press("role:button[重试]");
    await app.waitUntil(() => !says("「书房 NAS」已断开"));
    expect(app.accessibility("id:sync-enabled")?.disabled).toBe(false);
  });

  test("未登录：说明能同步什么并给出登录", async () => {
    const { app, says } = await openSync({ session: null });
    await app.press("打开同步");
    await app.waitFor("id:sync-sign-in");
    expect(says("外观、下载、网络、分类")).toBe(true);
    await app.waitFor("id:sync-enabled", { state: "gone" });
  });
});

describe("待处理与对齐", () => {
  test("批量删除按选择提交；插件项不出现", async () => {
    const { app, writes, says } = await openSync({
      pending: [
        { id: "p1", kind: "bulkDelete", key: "rss.sources", label: "rss.sources", members: ["番剧", "播客"], sourceDevice: "客厅电脑" },
        { id: "p2", kind: "consent", key: "plugins.installed", label: "某插件" },
      ],
    });
    await app.press("打开同步");
    await app.waitFor("id:sync-pending");
    await app.press("id:sync-pending");
    await app.waitFor("id:sync-pending-p1");
    expect(says("某插件")).toBe(false);
    expect(says("番剧")).toBe(true);
    await app.press("id:sync-keep");
    await app.waitFor("id:sync-pending-p1", { state: "gone" });
    expect(writes()).toEqual([{ name: "agent.sync.acceptPending", args: { id: "p1", action: "keep" } }]);
  });

  test("补填：没填完不能提交，地址可声明不含凭据", async () => {
    const { app, writes } = await openSync({
      pending: [{ id: "p3", kind: "credentials", key: `rss.sources.${"a".repeat(24)}`, label: "番剧", missingFields: ["url"] }],
    });
    await app.press("打开同步");
    await app.waitFor("id:sync-pending");
    await app.press("id:sync-pending");
    await app.waitFor("id:sync-fill");
    await app.press("id:sync-fill");
    await app.waitFor("id:sync-fill-url");
    expect(app.accessibility("id:sync-fill-submit")?.disabled).toBe(true);
    await app.type("id:sync-fill-url", "https://example.com/feed");
    await app.press("id:sync-fill-url-safe");
    await app.waitUntil(() => writes().length === 1);
    expect(writes()[0]?.args).toEqual({ id: "p3", values: { url: "https://example.com/feed" }, action: "urlHasNoCredentials" });
  });

  test("覆盖云端：先列清单，看过才执行；没有名称的项只计数", async () => {
    const { app, writes, until, says } = await openSync();
    await app.press("打开同步");
    await app.waitFor("id:sync-overwrite");
    await app.press("id:sync-overwrite");
    await until("另有 1 项");
    expect(says("会从云端删除 1 项")).toBe(true);
    expect(writes().map(({ args }) => args)).toEqual([{ dryRun: true }]);
    await app.press("id:sync-bulk-apply");
    await app.waitUntil(() => writes().length === 2);
    expect(writes()[1]?.args).toEqual({ dryRun: false });
  });
});

const cloud: CloudNotifyOverviewDto = {
  enabled: true,
  maxChannels: 3,
  accountEmail: "zero@example.com",
  usage: { dailyUsed: 3, dailyLimit: 50, monthlyUsed: 9, monthlyLimit: 0, dailyResetAt: "2026-12-25T00:00:00Z", monthlyResetAt: "2027-01-01T00:00:00Z" },
  channels: [
    { id: "c1", kind: "email", name: "工作邮箱", enabled: true, events: ["task.completed"], target: "zero@example.com", status: "ok", createdAt: "2026-12-01T00:00:00Z" },
  ],
};
const catalog = [
  { kind: "email", available: true },
  { kind: "telegram", available: true },
];

describe("云端推送", () => {
  test("上报要先同意；两个隐私开关各自独立，失败时回滚", async () => {
    const { app, fake, writes, says } = await openSync({ push: { catalog, overview: cloud } });
    const seen: string[] = [];
    let answer = "取消";
    app.onDialog((dialog) => {
      seen.push(dialog.message ?? "");
      return answer;
    });
    await app.press("打开推送");
    await app.waitFor("id:push-channel-c1");
    await app.press("id:push-reporting");
    await app.waitUntil(() => seen.length === 1);
    expect(seen[0]).toContain("文件名 · 大小 · 状态");
    expect(writes()).toHaveLength(0);
    answer = "开启";
    await app.press("id:push-reporting");
    await app.waitUntil(() => app.accessibility("id:push-reporting")?.checked === "true");

    fake.fail("agent.cloudNotify.setPrivacy", refused("cloudUnreachable"));
    await app.press("id:push-include-url");
    await app.waitUntil(() => says("无法连接 FluxCloud"));
    expect(app.accessibility("id:push-include-url")?.checked).toBe("false");
    await app.press("id:push-include-save-dir");
    await app.waitUntil(() => app.accessibility("id:push-include-save-dir")?.checked === "true");
    expect(writes().map(({ args }) => args)).toEqual([
      { enabled: true },
      { includeUrl: true, includeSaveDir: false },
      { includeUrl: false, includeSaveDir: true },
    ]);
  });

  test("测试没有送达：原因写在那个渠道下", async () => {
    const { app, until } = await openSync({ push: { catalog, overview: cloud } });
    await app.press("打开推送");
    await app.waitFor("id:push-test");
    await app.press("id:push-test");
    await until("550 mailbox full");
  });

  test("套餐不含：说明原因，不能新开上报，开着的可以关", async () => {
    const off = { catalog, overview: { ...cloud, enabled: false } };
    const closed = await openSync({ push: off });
    await closed.app.press("打开推送");
    await closed.until("当前套餐不含云端推送");
    expect(closed.app.accessibility("id:push-reporting")?.disabled).toBe(true);
    await closed.app.waitFor("id:push-add-email", { state: "gone" });
    await closed.app.waitFor("id:push-test", { state: "gone" });

    const open = await openSync({ push: { ...off, reporting: true } });
    await open.app.press("打开推送");
    await open.app.waitFor("id:push-reporting");
    await open.app.press("id:push-reporting");
    await open.app.waitUntil(() => open.writes().length === 1);
    expect(open.writes()[0]?.args).toEqual({ enabled: false });
  });
});
