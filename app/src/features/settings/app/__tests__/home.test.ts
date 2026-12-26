import { describe, expect, type LayoutTreeNode, test } from "nsh/test";
import { IOS, nodeOf, openSettings } from "./harness";

/** 首页各组里的页，次序与电脑端相同；这里没有登记 P2P。 */
const EVERYWHERE = ["general", "appearance", "notify", "tasks", "files", "speed", "proxy", "sites", "webhooks", "api", "doctor", "about"];

/** 「下载接管」页上的一项。 */
const TAKEOVER = "id:capture-default";

/** 页面上的设置：共用的开关与选项以偏好键命名，存在主机上的再加 `setting-`。 */
const settingsIn = (nodes: readonly LayoutTreeNode[]): string[] =>
  nodes.flatMap(({ testID, children }) => {
    const [, onHost, onPhone] = /^setting-(?!glow$)(.+)$|^(\w+\.[\w.]+)$/.exec(testID ?? "") ?? [];
    return [onHost ?? onPhone ?? [], settingsIn(children)].flat();
  });

const ROWS = new Set([...EVERYWHERE, "capture"].map((page) => `settings-${page}`));

/** 首页上各个分类，从上到下。 */
const listed = (shell: Awaited<ReturnType<typeof openSettings>>): string[] => {
  const ids = (nodes: readonly LayoutTreeNode[]): string[] =>
    nodes.flatMap(({ testID, children }) => [...(ROWS.has(testID ?? "") ? [testID ?? ""] : []), ...ids(children)]);
  return ids(shell.app.layoutTree()).map((id) => id.slice("settings-".length));
};

describe("设置首页", () => {
  test("按次序列出全部分类，两个平台各只有自己的页", async () => {
    const android = await openSettings();
    expect(listed(android)).toEqual(EVERYWHERE.flatMap((page) => (page === "tasks" ? ["capture", page] : [page])));

    const ios = await openSettings({ params: IOS });
    expect(listed(ios)).toEqual(EVERYWHERE);
    await ios.app.press("id:settings-files");
    expect(ios.app.shows("id:settings-export")).toBe(false);
  });

  test("启动后才知道有没有的页：有了才出现在首页和搜索里，没有了就撤下", async () => {
    const { app } = await openSettings();
    const toggle = async () => {
      await app.press("role:tab[下载]");
      await app.press("切换能力");
      await app.press("role:tab[设置]");
    };
    expect(app.shows("id:settings-late")).toBe(false);
    await toggle();
    expect(app.shows("id:settings-late")).toBe(true);
    await app.type("id:settings-search", "晚到");
    await app.waitFor("id:settings-hit-late");
    await toggle();
    expect(app.shows("id:settings-hit-late")).toBe(false);
  });

  test("商店版的设置不提 P2P，子页也一样", async () => {
    const shell = await openSettings({ params: { ...IOS, flavor: "store" } });
    const { app } = shell;
    const CHILDREN: Readonly<Record<string, readonly string[]>> = {
      files: ["categories", "deviceRules"],
      speed: ["boost"],
      proxy: ["proxyServer", "proxyRules", "proxyProtocols"],
      sites: ["siteUa", "siteAuth", "siteHeaders"],
      doctor: ["maintenance"],
      about: ["update"],
    };
    const check = (page: string) => {
      const found = app.texts().filter((text) => /\bBT\b|ed2k|magnet|torrent|磁力|种子|做种/i.test(text));
      expect({ page, found }).toEqual({ page, found: [] });
    };
    for (const page of EVERYWHERE.filter((each) => each !== "api")) {
      await app.press(`id:settings-${page}`);
      check(page);
      for (const child of CHILDREN[page] ?? []) {
        await app.press(`id:settings-${child}`);
        check(child);
        await app.back();
      }
      await app.back();
    }
  });

  test("连着别的主机时写出它的名字；只管此手机的页说明原因", async () => {
    const { app, says } = await openSettings({ hostId: "nas" });
    expect(says("保存在「书房 NAS」上")).toBe(true);
    expect(app.accessibility("id:settings-capture")?.description).toContain("只用于这台设备");
    await app.press("id:settings-files");
    expect(app.accessibility("id:settings-export")?.disabled).toBe(true);
    expect(says("只用于这台设备上的下载，切换到本机后可设置")).toBe(true);
  });

  test("这部手机没有 API 服务：说明里写出「下载接管」，从首页和搜索都能点过去", async () => {
    const { app } = await openSettings();
    expect(app.accessibility("id:settings-api")?.description).toContain("请用「下载接管」");
    await app.press("id:settings-api");
    await app.waitFor(TAKEOVER);
    await app.back();
    await app.type("id:settings-search", "API");
    await app.press("id:settings-hit-api");
    await app.waitFor(TAKEOVER);

    const ios = await openSettings({ params: IOS });
    expect(ios.app.accessibility("id:settings-api")?.description).not.toContain("请用");
  });

  test("别的主机版本太旧、没有 API 服务：只说更新主机，不指到「下载接管」", async () => {
    const { app } = await openSettings({ hostId: "nas" });
    const api = app.accessibility("id:settings-api");
    expect(api?.description).toContain("更新主机后可用");
    expect(api?.description).not.toContain("浏览器接管");
    expect(api?.disabled).toBe(true);
  });

  test("看着「API 服务」时换到这部手机：说明原因，并能去「下载接管」", async () => {
    const { app, until } = await openSettings({
      page: "api",
      hostId: "nas",
      before: (fake) => fake.core("nas").hello.capabilities.push("agent.gateway"),
    });
    await app.host.send("test.switchHost", "local");
    await until("现在不能使用");
    await app.press("打开「下载接管」");
    await app.waitFor(TAKEOVER);
  });

  test("没登录时账户卡打开登录", async () => {
    const { app } = await openSettings();
    await app.press("id:settings-sign-in");
    await app.waitFor("登录面板");
  });

  test("系统通知打开应用更新页", async () => {
    const { app, fake, says } = await openSettings();
    fake.emit("open", { target: "update" });
    await app.waitFor("id:update-status");
    expect(says("0.9.0")).toBe(true);
  });

  test("复制失败的通知打开「完成后复制」，连着别的主机时先切回此手机", async () => {
    const { app, fake } = await openSettings({ hostId: "nas" });
    fake.emit("open", { target: "export", hostId: "local" });
    await app.waitFor("id:export-folder");
    await app.back();
    await app.press("id:settings-files");
    expect(app.accessibility("id:settings-export")?.disabled).not.toBe(true);
  });
});

describe("搜索设置", () => {
  /** 时钟由测试推进，高亮动画不占真实时间。 */
  const SMALL = { width: 390, height: 640, clock: {} };
  const onScreen = (shell: Awaited<ReturnType<typeof openSettings>>, testID: string): boolean => {
    const frame = nodeOf(shell, testID)?.frame;
    return frame !== undefined && frame.y >= 0 && frame.y + frame.height <= SMALL.height;
  };

  test("打开具体条目：滚到那一项并高亮；重建后不再高亮", async () => {
    const shell = await openSettings({ page: "general", screen: SMALL });
    const { app } = shell;
    expect(onScreen(shell, "setting-analytics_enabled")).toBe(false);
    expect(nodeOf(shell, "setting-glow")).toBeUndefined();
    await app.back();

    await app.type("id:settings-search", "匿名");
    await app.waitFor("id:settings-results");
    await app.press("应用 > 通用");
    await app.waitUntil(() => onScreen(shell, "setting-analytics_enabled"));
    expect(nodeOf(shell, "setting-glow")).toBeDefined();

    await app.setViewport(1000, 700);
    await app.waitUntil(() => nodeOf(shell, "setting-glow") === undefined);
    expect(nodeOf(shell, "setting-analytics_enabled")).toBeDefined();
  });

  test("每个设置都搜得到，每个搜索词都定位到页面上的那一项", async () => {
    const copying = { prefs: { "mobile.export_tree": "content://tree/x" } };
    for (const params of [copying, IOS]) {
      const shell = await openSettings({ params, screen: { clock: {} } });
      const { app } = shell;
      await app.press("role:tab[下载]");
      await app.press("列出搜索词");
      const words = app.texts().filter((text) => text.includes("|"));
      expect(words).not.toEqual([]);
      const shown = new Set<string>();
      const dangling: string[] = [];
      for (const word of words) {
        await app.press(word);
        await app.waitUntil(() => nodeOf(shell, "setting-glow") !== undefined).catch(() => dangling.push(word));
        for (const key of settingsIn(app.layoutTree())) shown.add(`${word.split("|")[0]}|${key}`);
        await app.back();
        await app.waitFor(word);
      }
      expect({ dangling, unsearchable: [...shown].filter((item) => !words.includes(item)) }).toEqual({
        dangling: [],
        unsearchable: [],
      });
    }
  });

  test("现在不能用的写明原因，按「搜索」跳过它", async () => {
    const { app, says } = await openSettings({ hostId: "nas", screen: { clock: {} } });
    await app.type("id:settings-search", "完成");
    await app.waitFor("id:settings-results");
    expect(says("只用于这台设备上的下载，切换到本机后可设置")).toBe(true);
    await app.submit("id:settings-search");
    await app.waitFor("id:mobile.notify_on_fail");
  });

  test("还没选目标文件夹时搜「保存方式」：说明先做什么，点开就是那一项", async () => {
    const shell = await openSettings({ screen: { clock: {} } });
    await shell.app.type("id:settings-search", "保存方式");
    await shell.until("先选择目标文件夹");
    await shell.app.press("role:button[保存方式]");
    await shell.app.waitFor("id:export-folder");
    expect(nodeOf(shell, "setting-glow")).toBeDefined();
  });

  test("没有结果时带着这个词去全局搜索", async () => {
    const { app, until } = await openSettings();
    await app.type("id:settings-search", "zzqq");
    await until("没有匹配「zzqq」的设置");
    await app.press("搜索全部内容");
    await until("全局搜索 zzqq");
  });
});
