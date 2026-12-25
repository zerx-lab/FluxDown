import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../../bridge";
import type { FakeHost } from "../../../../bridge/fake/host";
import type { Shell } from "../../../../shell/__tests__/harness";
import { answer } from "../../../devices/__tests__/harness";
import { CLEAR_ON_EXIT } from "../clearing";
import { SEARCH_ENGINE } from "../engine";
import { BOOKMARKS_KEY } from "../library";
import { POPUPS, THIRD_PARTY_COOKIES } from "../SettingsPage";
import { GO, INPUT, navigate, openLibrary, pages, press, savedPref, savedVisits, shownUrl, WEB } from "./harness";

const FILES = "https://example.com/files";
const ON = { [CLEAR_ON_EXIT]: true };
const EVERYTHING = { cookies: true, storage: true, cache: true };

const cleared = (fake: FakeHost): unknown[] => fake.argsOf("browser.clearData");

/** 时间由测试推进。 */
const screen = { clock: {} };

/** 执行 `act` 引出一次清除，把它停住：做完之前网页不出现，做完才出现。 */
async function waitsForClearing({ app, fake }: Shell, act: () => Promise<void>): Promise<void> {
  const before = cleared(fake).length;
  const release = fake.hold("browser.clearData");
  await act();
  await app.clock!.runFor(1000);
  expect(cleared(fake).length).toBe(before + 1);
  expect(app.shows(WEB)).toBe(false);
  release();
  await app.waitFor(WEB);
}

describe("退出时清除", () => {
  test("关掉全部标签页时清除，书签保留；再打开的网页等清除做完", async () => {
    const shell = await openLibrary(null, { prefs: ON, bookmarks: pages(1), screen });
    const { app, fake, files } = shell;
    await waitsForClearing(shell, () => press(app, "打开网页"));
    await navigate(app, FILES, "发布页");
    await app.clock!.runFor(1500);
    await app.waitUntil(() => savedVisits(files).length === 1);
    await app.back();
    // 离开浏览器不算退出，标签页还在。
    await app.waitFor(WEB, { state: "gone" });
    expect(cleared(fake).length).toBe(1);

    await waitsForClearing(shell, () => press(app, "关闭后马上打开"));
    // 新标签页等的是同一次清除，没有再清一次。
    expect(cleared(fake)).toEqual([EVERYTHING, EVERYTHING]);
    expect(files.contents.size).toBe(0);
    expect(savedPref(fake, BOOKMARKS_KEY)).toBeUndefined();
  });

  test("只触发了下载的标签页换成起始页，不算退出，登录状态还在", async () => {
    const { app, fake } = await openLibrary("打开网页", { prefs: ON, screen });
    await app.waitFor(WEB);
    expect(cleared(fake).length).toBe(1);
    await app.nativeEvent(WEB, "close", { blank: true });
    await app.waitFor("id:browser-start");
    await app.clock!.runFor(1000);
    expect(cleared(fake).length).toBe(1);
  });

  test("上次直接退出应用的，下次创建网页之前清除", async () => {
    const shell = await openLibrary(null, { prefs: ON, visits: pages(3), screen });
    const { app, fake, files } = shell;
    // 只启动应用、没进浏览器时不碰网页数据。
    await app.clock!.runFor(1000);
    expect(cleared(fake)).toEqual([]);
    await waitsForClearing(shell, () => press(app, "打开网页"));
    expect(cleared(fake)).toEqual([EVERYTHING]);
    expect(files.contents.size).toBe(0);
  });

  test("没清掉也能打开网页，下次再清", async () => {
    const { app, fake } = await openLibrary("打开网页", {
      prefs: ON,
      before: (host) => host.fail("browser.clearData", new BridgeError("internal", "busy")),
    });
    await app.waitFor(WEB);
    expect(cleared(fake).length).toBe(1);
    await app.back();
    await press(app, "关闭全部标签页");
    await app.waitUntil(() => cleared(fake).length === 2);
  });

  test("没有开启时都不清除", async () => {
    const { app, fake, files } = await openLibrary("打开网页", { visits: pages(3), screen });
    await app.waitFor(WEB);
    await app.back();
    await press(app, "关闭全部标签页");
    await app.clock!.runFor(1000);
    expect(cleared(fake)).toEqual([]);
    expect(savedVisits(files).length).toBe(3);
  });
});

describe("设置页", () => {
  test("开关写进外壳读的键，默认都是关", async () => {
    const { app, fake } = await openLibrary("打开设置");
    for (const [title, key] of [
      ["允许第三方 Cookie", THIRD_PARTY_COOKIES],
      ["允许弹出窗口", POPUPS],
      ["退出时清除", CLEAR_ON_EXIT],
    ] as const) {
      await app.waitFor(`role:switch[/${title}/]`);
      await app.press(`role:switch[/${title}/]`);
      expect(savedPref(fake, key)).toBe(true);
    }
  });

  test("换了搜索引擎，输入页随之改变", async () => {
    const { app, fake, until } = await openLibrary("打开设置");
    await until("DuckDuckGo");
    await app.press(`id:${SEARCH_ENGINE}-duckduckgo`);
    expect(savedPref(fake, SEARCH_ENGINE)).toBe("duckduckgo");
    await app.back();
    await press(app, "打开浏览器");
    await app.waitFor("id:browser-start-address");
    await app.press("id:browser-start-address");
    await app.waitFor(INPUT);
    await app.type(INPUT, "nightly build");
    expect(app.texts(GO).join("")).toContain("搜索引擎：DuckDuckGo");
    await app.submit(INPUT);
    await app.waitUntil(() => String(shownUrl(app)).startsWith("https://duckduckgo.com/?q=nightly"));
  });
});

describe("立即清除", () => {
  test("默认不清 Cookie；选了才清，并先说明要重新登录", async () => {
    const shell = await openLibrary("打开设置", { visits: pages(3), bookmarks: pages(1) });
    const { app, fake, files, until } = shell;
    const dialogs = answer(shell, "清除");
    await until("共 3 条");
    await app.press("id:clear-selected");
    await app.waitUntil(() => cleared(fake).length === 1);
    expect(cleared(fake)).toEqual([{ cookies: false, storage: false, cache: true }]);
    await until("共 0 条");
    expect(files.contents.size).toBe(0);
    expect(savedPref(fake, BOOKMARKS_KEY)).toBeUndefined();
    expect(dialogs[0]?.message).not.toContain("重新登录");

    await app.press("id:clear-sites");
    await app.press("id:clear-selected");
    await app.waitUntil(() => cleared(fake).length === 2);
    expect(cleared(fake).at(-1)).toEqual(EVERYTHING);
    expect(dialogs[1]?.message).toContain("重新登录");
  });

  test("只选历史时不动网页数据；取消时什么都不做；都没选时不能按", async () => {
    const shell = await openLibrary("打开设置", { visits: pages(3) });
    const { app, fake, files, until } = shell;
    await until("共 3 条");
    const dialogs = answer(shell, "取消");
    await app.press("id:clear-cache");
    await app.press("id:clear-selected");
    await app.waitUntil(() => dialogs.length === 1);
    expect(savedVisits(files).length).toBe(3);

    answer(shell, "清除");
    await app.press("id:clear-selected");
    await until("共 0 条");
    expect(cleared(fake)).toEqual([]);

    await app.press("id:clear-history");
    expect(app.enabled("id:clear-selected")).toBe(false);
  });

  test("网页数据没清掉时写明原因，历史照常清除", async () => {
    const shell = await openLibrary("打开设置", {
      visits: pages(3),
      before: (host) => host.fail("browser.clearData", new BridgeError("unavailable", "updating", undefined, "系统 WebView 正在更新")),
    });
    answer(shell, "清除");
    await shell.until("共 3 条");
    await shell.app.press("id:clear-selected");
    await shell.until("系统 WebView 正在更新");
    expect(shell.files.contents.size).toBe(0);
  });

  test("历史没删掉时照实说明，条数不变", async () => {
    const shell = await openLibrary("打开设置", { visits: pages(3) });
    const { app, files, says, until } = shell;
    answer(shell, "清除");
    await until("共 3 条");
    files.failNext("unlink");
    await app.press("id:clear-selected");
    await until("操作失败，请重试。");
    expect(says("共 3 条")).toBe(true);
    expect(savedVisits(files).length).toBe(3);
  });
});
