import { expect, open, test } from "nsh/test";
import { createFakeHost } from "./src/bridge/fake/host";
import { numbered, openMenu, setTasks } from "./src/features/downloads/__tests__/harness";
import { SEEDING_STATUS, TASK_STATUS } from "./src/shared/protocol";
import { openFixture } from "./src/shell/__tests__/harness";

const FLAVORS = [
  ["./App.tsx", "full"],
  ["./App.store.tsx", "store"],
] as const;

// 没有外壳时界面用内存里的样例主机。两个入口各走一遍四个标签，手机与平板两种排法都看。
for (const entry of ["./App.tsx", "./App.store.tsx"]) {
  for (const [device, size] of [
    ["手机", { width: 390, height: 844 }],
    ["平板", { width: 1024, height: 768 }],
  ] as const) {
    test(`${entry} 在${device}上四个标签都能打开`, async () => {
      const app = await open(entry, { ...size, platform: "android", locale: "zh-CN" });
      for (const tab of ["下载", "订阅", "设备", "设置"]) {
        // 导航项可能带数量，如「下载，2」。
        await app.press(`role:tab[/^${tab}/]`);
        expect(app.texts()).not.toContain("这个页面出错了");
      }
      await app.press("role:button[新建下载]");
      await app.waitUntil(() => app.shows("role:button[关闭]"));
      expect(app.texts()).not.toContain("这个页面出错了");
    });
  }
}

// 新建按钮新建的是当前页的内容（DESIGN §3.1），同一屏不再有第二个相同的动作。
for (const [device, bar, size] of [
  ["手机", "id:dock", { width: 390, height: 844 }],
  ["平板", "id:side-rail", { width: 1024, height: 768 }],
] as const) {
  test(`${device}上新建按钮跟着标签页走`, async () => {
    const { app } = await openFixture(createFakeHost(), "./App.tsx", size);
    for (const [tab, label, sheet] of [
      ["下载", "新建下载", "id:new-input"],
      ["订阅", "添加订阅源", "id:rss-new-url"],
      ["设备", "添加设备", "id:add-purpose-manage"],
      ["设置", "新建下载", "id:new-input"],
    ] as const) {
      await app.press(`role:tab[/^${tab}/]`);
      expect([tab, app.count(`role:button[${label}]`)]).toEqual([tab, 1]);
      await app.press(`${bar} >> role:button[${label}]`);
      await app.waitFor(sheet);
      await app.back();
      await app.waitFor(sheet, { state: "gone" });
    }
  });
}

test("长按新建按钮：新建下载有快捷菜单，别的内容没有", async () => {
  const { app } = await openFixture(createFakeHost(), "./App.tsx");
  await app.longPress("id:dock >> role:button[新建下载]");
  await app.waitUntil(() => app.texts().includes("粘贴并下载"));
  await app.back();
  await app.press("role:tab[/^订阅/]");
  await app.longPress("id:dock >> role:button[添加订阅源]");
  expect(app.texts()).not.toContain("粘贴并下载");
});

test("当前主机断开时，订阅页的新建按钮只说明原因，不打开面板", async () => {
  const fake = createFakeHost({ currentId: "nas" });
  const { app } = await openFixture(fake, "./App.tsx");
  const reasons = () => app.texts().filter((text) => text.includes("与「书房 NAS」的连接断开了")).length;
  await app.press("role:tab[/^订阅/]");
  fake.core("nas").disconnect();
  await app.waitUntil(() => app.texts().some((text) => text.includes("正在重连")));
  const before = reasons();
  await app.press("id:dock >> role:button[添加订阅源]");
  expect([reasons() - before, app.shows("id:rss-new-url")]).toEqual([1, false]);
});

// 内置浏览器只有 Android 完整版有；没有时下载页不出现图标，设置里也没有这一页。
for (const [entry, platform, included] of [
  ["./App.tsx", "android", true],
  ["./App.tsx", "ios", false],
  ["./App.store.tsx", "ios", false],
] as const) {
  test(`${entry} 在 ${platform} 上${included ? "有" : "没有"}内置浏览器的入口`, async () => {
    const fake = createFakeHost({ params: { platform } });
    const { app } = await openFixture(fake, entry, { platform });
    await app.waitFor("id:open-search");
    if (included) await app.waitFor("id:open-browser");
    expect(app.shows("id:open-browser")).toBe(included);
    // 没有浏览器的平台不向外壳询问，之后也不会冒出入口。
    expect(fake.argsOf("browser.available").length > 0).toBe(included);
    await app.press("role:tab[/^设置/]");
    await app.waitFor("外观");
    expect(app.texts().includes("内置浏览器")).toBe(included);
  });
}

// 连着的主机可能在做种、给队列设了上传限速；商店版对 BT 一个字都不提。
for (const [entry, flavor] of FLAVORS) {
  const full = flavor === "full";
  test(`${entry}：队列的上传限速、搜索与详情里的 BT 状态${full ? "都写出来" : "不出现"}`, async () => {
    const fake = createFakeHost({ params: { flavor } });
    const url = `magnet:?xt=urn:btih:${"a".repeat(40)}`;
    setTasks(fake.core(), [numbered(0, { url, seedingStatus: SEEDING_STATUS.seeding, autoRoute: "bt:direct" })]);
    const { app } = await openFixture(fake, entry, { height: 2400 });
    const mentions = () => app.texts().filter((text) => /BT|做种|上传限速/.test(text));

    await app.waitFor("id:open-more");
    await app.press("id:open-more");
    await app.press("管理队列");
    await app.waitFor("夜间");
    await app.press("夜间");
    await app.waitFor("id:queue-speed");
    expect(app.shows("id:queue-upload")).toBe(full);
    if (full) {
      await app.type("id:queue-upload", "1");
      await app.submit("id:queue-upload");
      await app.waitUntil(() => fake.argsOf("daemon.queue.update").length === 1);
      expect(fake.argsOf("daemon.queue.update")[0]).toMatchObject({ uploadLimitKbps: 1024 });
    } else expect(mentions()).toEqual([]);
    await app.back();
    await app.back();

    await app.press("id:open-search");
    await app.type("id:search-input", "文件-0");
    await app.waitFor("id:task:l:n-0");
    expect(app.texts().some((text) => /^已完成 .*做种中/.test(text))).toBe(full);
    if (!full) expect(mentions()).toEqual([]);

    await app.press("id:task:l:n-0");
    await app.waitFor("id:task-tabs");
    if (full) {
      await app.press("id:task-tab-bt-peers");
      await app.waitFor("BT · 直连");
    } else expect(mentions()).toEqual([]);
  });
}

// 连着的主机可能装了插件；商店版对它一个字都不提。
for (const [entry, flavor] of FLAVORS) {
  test(`${entry}：插件解析失败的任务${flavor === "full" ? "可以忽略插件重试" : "不提插件"}`, async () => {
    const fake = createFakeHost({ params: { flavor } });
    setTasks(fake.core(), [numbered(0, { status: TASK_STATUS.error, completedAt: "", errorMessage: "[插件] 解析失败" })]);
    const shell = await openFixture(fake, entry);
    await shell.app.waitFor("id:row-l:n-0");
    const menu = await openMenu(shell, "id:row-l:n-0");
    expect(menu.includes("忽略插件重试")).toBe(flavor === "full");
    expect(shell.says("插件")).toBe(flavor === "full");
  });
}

test("小屏大字号：地球图标晚于标题出现，两者也不重叠", async () => {
  const { app } = await openFixture(createFakeHost(), "./App.tsx", { width: 320, height: 640, fontScale: 1.6 });
  await app.waitFor("id:open-browser");
  const title = app.layout("role:header[下载]")!;
  const more = app.layout("id:open-more")!;
  expect(title.x + title.width).toBeLessThanOrEqual(app.layout("id:open-browser")!.x);
  expect(more.x + more.width).toBeLessThanOrEqual(320);
});
