import { type App, describe, expect, type LayoutTreeNode, test } from "nsh/test";
import type { PrefValues } from "../../../bridge";
import type { FakeHost } from "../../../bridge/fake/host";
import { commands, enter, FILES, HOME, navigate, NEXT, openFiles, shownUrl, twoTabs, WEB } from "./harness";

/** 有网页组件的标签页数，含后台正在加载、看不见的。 */
function livePages(app: App): number {
  const count = (nodes: readonly LayoutTreeNode[]): number =>
    nodes.reduce((sum, node) => sum + (node.testID?.startsWith("web-page") ? 1 : 0) + count(node.children), 0);
  return count(app.layoutTree());
}

const isActive = (app: App): unknown => (app.nativeProps(WEB)?.props as { active?: unknown } | undefined)?.active;

describe("标签页", () => {
  test("后台打开很多标签页时最多 3 个网页同时活跃，没加载的切过去照样打开", async () => {
    const { app } = await openFiles();
    for (const index of [1, 2, 3, 4]) {
      await app.nativeEvent(WEB, "openTab", { url: `https://example.com/p${index}`, foreground: false });
    }
    expect(livePages(app)).toBe(3);
    expect(shownUrl(app)).toBe("https://example.com/files");

    await app.press("id:browser-tabs");
    await app.waitFor("id:tabs-sheet");
    expect(app.count("id:tab-row")).toBe(5);
    // 按打开的先后排在来源网页后面；最先打开的已经让出位置，没有在加载。
    await app.press("id:tab-row >> nth=1");
    await app.waitFor("id:tabs-sheet", { state: "gone" });
    expect(shownUrl(app)).toBe("https://example.com/p1");
    expect(livePages(app)).toBeLessThanOrEqual(3);
  });

  test("关闭全部要先确认；之后停在新标签页，外壳收到每个标签页的关闭", async () => {
    const { app, fake } = await twoTabs();
    await app.press("id:browser-tabs");
    await app.waitFor("id:tabs-sheet");
    let choice = "取消";
    app.onDialog(() => choice);
    await app.press("id:tabs-close-all");
    expect(app.count("id:tab-row")).toBe(2);
    expect(fake.argsOf("browser.closeTab")).toEqual([]);

    choice = "关闭全部标签页";
    await app.press("id:tabs-close-all");
    await app.waitFor("id:tabs-sheet", { state: "gone" });
    await app.waitFor("id:browser-start");
    expect(livePages(app)).toBe(0);
    expect(fake.argsOf("browser.closeTab").length).toBe(2);
  });

  test("应用退到后台、打开别的页面时网页暂停，回来继续", async () => {
    const { app, fake } = await openFiles();
    expect(isActive(app)).toBe(true);
    fake.emit("lifecycle", { visible: false });
    await app.waitUntil(() => isActive(app) === false);
    fake.emit("lifecycle", { visible: true });
    await app.waitUntil(() => isActive(app) === true);
  });
});

describe("外壳要求关闭标签页", () => {
  /** 到现在为止存下的偏好，下次启动时就是这些。 */
  const savedPrefs = (fake: FakeHost): PrefValues =>
    Object.assign({}, ...fake.argsOf<{ values: PrefValues }>("prefs.set").map(({ values }) => values));

  const tabCount = async (app: App): Promise<number> => {
    await app.press("id:browser-tabs");
    await app.waitFor("id:tabs-sheet");
    return app.count("id:tab-row");
  };

  test("只触发了下载的换成起始页，别的标签页不动；重启后不再请求那个文件", async () => {
    const file = "https://example.com/release/big.zip";
    const { app, fake } = await openFiles();
    await app.press("id:browser-tabs");
    await app.press("id:tabs-new");
    await app.waitFor("id:tabs-sheet", { state: "gone" });
    await app.press("id:browser-start-address");
    await app.type("id:browser-address-input", file);
    await app.submit("id:browser-address-input");
    await app.waitUntil(() => shownUrl(app) === file);
    // 服务器答复得慢，这时地址已经存下了。
    await app.waitUntil(() => JSON.stringify(savedPrefs(fake)).includes(file));

    await app.nativeEvent(WEB, "close", { blank: true });
    await app.waitFor("id:browser-start");
    expect(await tabCount(app)).toBe(2);

    const { app: next } = await enter("打开浏览器", {}, savedPrefs(fake));
    await next.waitFor(WEB);
    expect(shownUrl(next)).toBe(FILES);
    expect(await tabCount(next)).toBe(1);
  });

  test("离开浏览器之后才要求的也照办", async () => {
    const { app, fake } = await twoTabs();
    const { tabId } = app.nativeProps(WEB)?.props as { tabId: string };
    await app.press("id:browser-tabs");
    await app.press("id:tabs-sheet >> text:发布页");
    await app.waitUntil(() => shownUrl(app) === FILES);
    await app.waitFor("id:tabs-sheet", { state: "gone" });
    await app.back();
    await app.waitFor(WEB, { state: "gone" });
    fake.emit("browser.closed", { tabId, blank: false });
    await app.waitUntil(() => fake.argsOf("browser.closeTab").length === 1);
    await app.press(HOME);
    await app.waitFor(WEB);
    expect(await tabCount(app)).toBe(1);
  });
});

describe("其他应用交来的网页", () => {
  test("在新标签页打开；返回时关掉它并回到那个应用，原来的标签页还在", async () => {
    const { app, fake } = await openFiles();
    fake.emit("open", { target: "browser", url: NEXT });
    await app.waitUntil(() => shownUrl(app) === NEXT);
    await navigate(app, { url: NEXT, title: "第二页" });

    await app.back();
    await app.waitUntil(() => fake.argsOf("system.leave").length === 1);
    await app.waitUntil(() => shownUrl(app) === FILES);
    expect(fake.argsOf("browser.closeTab").length).toBe(1);
  });

  test("网页自己能后退时先后退；没有别的网页时，下次回到应用是下载页", async () => {
    const { app, fake } = await enter("打开浏览器");
    fake.emit("open", { target: "browser", url: NEXT });
    await app.waitUntil(() => shownUrl(app) === NEXT);
    await navigate(app, { url: `${NEXT}/2`, canGoBack: true });
    await app.back();
    expect(commands(app).at(-1)).toBe("back");
    expect(fake.argsOf("system.leave")).toEqual([]);

    await navigate(app, { url: NEXT });
    await app.back();
    await app.waitUntil(() => fake.argsOf("system.leave").length === 1);
    await app.waitFor(HOME);
  });
});

describe("页内查找", () => {
  test("写出第几处、共几处，能往前往后找", async () => {
    const { app, until, says } = await openFiles();
    await app.press("id:browser-more");
    await app.press("role:menuitem[页内查找]");
    await app.waitFor("id:find-text");
    expect(app.enabled("role:button[下一处]")).toBe(false);

    await app.type("id:find-text", "iso");
    expect(app.nativeCommands(WEB)?.at(-1)).toEqual({ name: "find", args: { text: "iso" } });
    await app.nativeEvent(WEB, "findResult", { index: 0, count: 12 });
    await until("1/12");
    await app.press("role:button[下一处]");
    expect(app.nativeCommands(WEB)?.at(-1)).toEqual({ name: "findNext", args: { forward: true } });
    await app.nativeEvent(WEB, "findResult", { index: 1, count: 12 });
    await until("2/12");
    await app.press("role:button[上一处]");
    expect(app.nativeCommands(WEB)?.at(-1)).toEqual({ name: "findNext", args: { forward: false } });

    await app.nativeEvent(WEB, "findResult", { index: 0, count: 0 });
    await until("没有找到");
    expect(app.enabled("role:button[下一处]")).toBe(false);

    await app.press("id:find-close");
    await app.waitFor("id:find-text", { state: "gone" });
    expect(commands(app).at(-1)).toBe("clearFind");
    expect(says("没有找到")).toBe(false);
  });
});

describe("工具栏随滚动收起", () => {
  const scroll = (app: App, direction: "up" | "down" | "end") => app.nativeEvent(WEB, "scroll", { direction });
  const barShown = (app: App): boolean => app.viewStyle("id:browser-bar")?.effectiveOpacity === 1;
  const pageHeight = (app: App): number => app.layout(WEB)?.height ?? 0;

  test("手机上往下滚时收起、网页占满，往上滚或换网页时出现", async () => {
    const { app } = await openFiles();
    const before = pageHeight(app);
    await scroll(app, "down");
    expect(barShown(app)).toBe(false);
    expect(pageHeight(app)).toBeGreaterThan(before);

    await scroll(app, "up");
    expect(barShown(app)).toBe(true);
    await app.waitUntil(() => pageHeight(app) === before);

    await scroll(app, "down");
    await navigate(app, { url: NEXT, loading: true, progress: 10 });
    expect(barShown(app)).toBe(true);
  });

  test("滚到底时出现；网页因此变矮、又滚下去一点时不再收起", async () => {
    const { app } = await openFiles();
    await scroll(app, "down");
    await scroll(app, "end");
    expect(barShown(app)).toBe(true);
    await scroll(app, "down");
    expect(barShown(app)).toBe(true);
    await scroll(app, "up");
    await scroll(app, "down");
    expect(barShown(app)).toBe(false);
  });

  test("平板上一直显示", async () => {
    const { app } = await openFiles({ width: 1024, height: 768 });
    const before = pageHeight(app);
    await scroll(app, "down");
    expect(barShown(app)).toBe(true);
    expect(pageHeight(app)).toBe(before);
  });
});
