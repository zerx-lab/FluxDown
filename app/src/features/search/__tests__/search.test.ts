import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../bridge/error";
import { createFakeHost, type FakeHost } from "../../../bridge/fake/host";
import { sampleTask } from "../../../bridge/fake/samples";
import type { SettingsPageEntry } from "../../../shell";
import { openFixture, type Shell } from "../../../shell/__tests__/harness";
import { excerpt, settingCandidates, splitHits } from "../model";

/** 时钟由测试推进：停顿后才进行的匹配不会抢在下一步操作之前。 */
async function openSearch(before?: (fake: FakeHost) => void): Promise<Shell> {
  const fake = createFakeHost();
  before?.(fake);
  const shell = await openFixture(fake, "./fixtures/search.tsx", { height: 1200, clock: {} });
  await shell.app.press("打开搜索");
  await shell.app.waitFor("id:search-input");
  return shell;
}

describe("命中文字", () => {
  test("不分大小写切开全部命中", () => {
    expect(splitHits("Ubuntu-ubuntu.iso", "UBUNTU")).toEqual([
      { text: "Ubuntu", hit: true },
      { text: "-", hit: false },
      { text: "ubuntu", hit: true },
      { text: ".iso", hit: false },
    ]);
  });

  test("小写后长度会变的文字不高亮，也不错位", () => {
    expect(splitHits("İstanbul.zip", "zip")).toEqual([{ text: "İstanbul.zip", hit: false }]);
  });

  test("长链接保留命中处", () => {
    expect(excerpt(`https://example.com/${"a".repeat(80)}/needle`, "needle").endsWith("aaaa/needle")).toBe(true);
  });
});

describe("现在不能用的设置页", () => {
  const page = (id: string, reason: string | null, instead?: string): SettingsPageEntry => ({
    id,
    scope: "app",
    group: "system",
    title: () => id,
    icon: "globe",
    keywords: () => [],
    available: () => reason,
    component: () => null,
    instead: () => (instead === undefined ? null : { page: instead, hint: (title) => `请用「${title}」` }),
  });
  const found = (...pages: SettingsPageEntry[]) => settingCandidates(pages).map(({ reason, opens }) => ({ reason, opens }));

  test("写明改用哪一页，点按打开的就是它", () => {
    expect(found(page("a", "没有", "b"), page("b", null))).toEqual([
      { reason: "没有\n请用「b」", opens: { page: "b" } },
      { reason: null, opens: { page: "b" } },
    ]);
  });

  test("那一页也不能用、或没有出现时，不提它也不跳转", () => {
    const blocked = { reason: "没有", opens: null };
    expect(found(page("a", "没有", "b"), page("b", "没有", "a"))).toEqual([blocked, blocked]);
    expect(found(page("a", "没有", "b"))).toEqual([blocked]);
  });
});

describe("搜索页", () => {
  test("没有输入时给出常用动作，不列不能用的", async () => {
    const { app, says } = await openSearch();
    await app.waitUntil(() => says("常用动作"));
    expect(app.shows("id:command:pause")).toBe(true);
    expect(says("最近搜索")).toBe(false);
  });

  test("输完立刻回车：打开第一项任务，并记住这次搜索", async () => {
    const { app, says } = await openSearch();
    await app.type("id:search-input", "UBUNTU");
    await app.submit("id:search-input");
    await app.waitUntil(() => says("任务 t-iso"));
    await app.back();
    await app.clear("id:search-input");
    await app.waitUntil(() => says("最近搜索"));
    expect(app.shows("id:recent:UBUNTU")).toBe(true);
  });

  test("列着上一次的结果时接着输入并立刻回车：不打开已经不匹配的那一项", async () => {
    const { app, until } = await openSearch((host) => {
      const core = host.core();
      const tasks = ["alphabet.zip", "alpha.iso"].map((name) => sampleTask({ taskId: name, fileName: name, status: 3 }));
      core.replace({ ...core.snapshot, daemon: { ...core.snapshot.daemon, tasks } });
    });
    await app.type("id:search-input", "alpha");
    await app.waitFor("id:task:l:alpha.iso");
    await app.type("id:search-input", "bet");
    expect(app.shows("id:task:l:alpha.iso")).toBe(true);
    await app.submit("id:search-input");
    await until("任务 alphabet.zip");
  });

  test("设置按别名找到并定位到条目", async () => {
    const { app, says } = await openSearch();
    await app.type("id:search-input", "socks");
    await app.waitFor("id:setting:network/proxy_mode");
    expect(says("网络与代理")).toBe(true);
    await app.press("id:setting:network/proxy_mode");
    await app.waitUntil(() => says("定位 proxy_mode"));
  });

  test("不能用的设置说明原因，回车跳过它", async () => {
    const { app, says } = await openSearch();
    await app.type("id:search-input", "浏览器");
    await app.waitUntil(() => says("仅 Android 可用"));
    await app.submit("id:search-input");
    await app.wait(200);
    expect(says("设置 browser")).toBe(false);
  });

  test("不能用的设置能改去别的页：点按就去，回车不替用户跳", async () => {
    const { app, until } = await openSearch();
    await app.type("id:search-input", "接口");
    await until("要联网，请用「网络与代理」");
    await app.submit("id:search-input");
    await app.wait(200);
    expect(app.shows("id:setting:api")).toBe(true);
    await app.press("id:setting:api");
    await until("设置 network");
  });

  test("动作执行后留在原处；失败时说明", async () => {
    const { app, says } = await openSearch();
    await app.type("id:search-input", "停止");
    await app.submit("id:search-input");
    await app.waitUntil(() => says("已执行暂停"));
    await app.clear("id:search-input");
    await app.type("id:search-input", "检查更新");
    await app.submit("id:search-input");
    await app.waitUntil(() => says("操作失败"));
  });

  test("名称里没有命中时写出命中的链接；没有结果时给出建议", async () => {
    const { app, says } = await openSearch();
    await app.type("id:search-input", "vendor.example");
    await app.waitUntil(() => says("update-3.2.bin"));
    expect(says("链接：")).toBe(true);
    await app.clear("id:search-input");
    await app.type("id:search-input", "没有这个东西");
    await app.waitUntil(() => says("没有找到「没有这个东西」"));
  });

  test("主机连不上、任务没有载入时写明原因，不说没有找到", async () => {
    const { app, says, until } = await openSearch((host) =>
      host.fail("session.open:local", new BridgeError("unavailable", "refused", { retryable: true }), Infinity),
    );
    await app.type("id:search-input", "ubuntu");
    await until("无法连接「本机」");
    expect(says("没有找到")).toBe(false);
    expect(app.shows("role:button[重试]")).toBe(true);
  });

  test("大量匹配：收起时只列五个最新的，展开有上限并说明", async () => {
    const { app, fake, says } = await openSearch((host) => {
      const core = host.core();
      const tasks = Array.from({ length: 1_000 }, (_, index) =>
        sampleTask({ taskId: `n${index}`, fileName: `报告-${index}.pdf`, status: 3, createdAt: String(1_700_000_000 + index) }),
      );
      core.replace({ ...core.snapshot, daemon: { ...core.snapshot.daemon, tasks } });
    });
    await app.type("id:search-input", "报告");
    await app.waitFor("id:search-more");
    expect(says("查看全部 200+ 个任务")).toBe(true);
    const shown = Array.from({ length: 10 }, (_, index) => 990 + index).filter((index) => app.shows(`id:task:l:n${index}`));
    expect(shown).toEqual([995, 996, 997, 998, 999]);
    await app.press("id:search-more");
    await app.waitUntil(() => !app.shows("id:search-more"));
    await app.scroll("id:search-results", 16_000);
    await app.waitUntil(() => says("只显示最新的 200 个匹配"));
    await app.type("id:search-input", "-99");
    await app.waitUntil(() => says("查看全部 11 个任务"));
    fake.core().daemon({ type: "taskChanged", data: sampleTask({ taskId: "late", fileName: "报告-99-补.pdf", status: 3 }) });
    await app.waitUntil(() => says("查看全部 12 个任务"));
  });
});
