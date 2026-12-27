import { type App, describe, expect, test } from "nsh/test";
import { answer } from "../../../devices/__tests__/harness";
import { OLD_HISTORY_KEY } from "../history";
import { BOOKMARKS_KEY, describePages } from "../library";
import { navigate, openLibrary, pages, press, savedBookmarks, savedPref, savedVisits, shownUrl, WEB } from "./harness";

const SHEET = "id:library-sheet";
const NAME = "id:library-rename-name";
const FILES = "https://example.com/files";

async function menu(app: App, title: string, item: string): Promise<void> {
  await app.press(`role:button[「${title}」的更多操作]`);
  await app.waitFor(`role:menuitem[${item}]`);
  await app.press(`role:menuitem[${item}]`);
}

async function openBookmarks(count: number, screen = {}) {
  const shell = await openLibrary("打开浏览器", { bookmarks: pages(count), screen });
  await press(shell.app, "全部书签");
  await shell.app.waitFor(SHEET);
  return shell;
}

describe("书签", () => {
  test("点开后关闭面板并打开网页", async () => {
    const { app } = await openBookmarks(3);
    await app.press("id:library:https://site-1.example.com/path/1");
    await app.waitFor(SHEET, { state: "gone" });
    await app.waitUntil(() => shownUrl(app) === "https://site-1.example.com/path/1");
  });

  test("改名：返回只退出改名，空名字不能保存", async () => {
    const { app, fake } = await openBookmarks(3);
    await menu(app, "网页 1", "重命名");
    await app.waitFor(NAME);
    await app.back();
    await app.waitFor(NAME, { state: "gone" });
    expect(app.shows(SHEET)).toBe(true);

    await menu(app, "网页 1", "重命名");
    await app.waitFor(NAME);
    await app.clear(NAME);
    expect(app.enabled("id:library-rename-save")).toBe(false);
    await app.type(NAME, "夜间构建");
    await app.press("id:library-rename-save");
    await app.waitFor(NAME, { state: "gone" });
    expect(savedBookmarks(fake)).toEqual(["网页 0", "夜间构建", "网页 2"]);
  });

  test("改名改到一半就关闭或返回：先问，选继续编辑时名字还在", async () => {
    const shell = await openBookmarks(3);
    const { app, fake } = shell;
    await menu(app, "网页 1", "重命名");
    await app.waitFor(NAME);
    await app.clear(NAME);
    await app.type(NAME, "夜间构建");
    const asked = answer(shell, "继续编辑");
    await app.press(`${SHEET} >> role:button[关闭]`);
    await app.waitUntil(() => asked.length === 1);
    expect(asked[0]?.message).toContain("重命名书签");
    expect(app.value(NAME)).toBe("夜间构建");

    answer(shell, "放弃");
    await app.back();
    await app.waitFor(NAME, { state: "gone" });
    expect(app.shows(SHEET)).toBe(true);
    expect(savedPref(fake, BOOKMARKS_KEY)).toBeUndefined();
  });

  test("窗口变宽、页面重建后，没保存的名字还在", async () => {
    const { app } = await openBookmarks(3, { width: 390, height: 844 });
    await menu(app, "网页 1", "重命名");
    await app.waitFor(NAME);
    await app.clear(NAME);
    await app.type(NAME, "夜间");
    await app.setViewport(844, 390);
    await app.waitFor(NAME);
    expect(app.value(NAME)).toBe("夜间");
  });

  test("删除后可以撤销，回到原来的位置", async () => {
    const { app, fake, until } = await openBookmarks(3);
    await menu(app, "网页 1", "删除");
    await until("已删除「网页 1」");
    expect(savedBookmarks(fake)).toEqual(["网页 0", "网页 2"]);
    await app.press("id:library-undo");
    expect(savedBookmarks(fake)).toEqual(["网页 0", "网页 1", "网页 2"]);
    expect(app.shows("id:library-undo")).toBe(false);
  });

  test("清空先确认，写明会删掉几个", async () => {
    const shell = await openBookmarks(3);
    const { app, fake, until } = shell;
    const asked = answer(shell, "取消");
    await app.press("id:library-clear");
    await app.waitUntil(() => asked.length === 1);
    expect(asked[0]?.message).toContain("3 个书签");
    expect(savedPref(fake, BOOKMARKS_KEY)).toBeUndefined();
    answer(shell, "清空书签");
    await app.press("id:library-clear");
    await until("还没有书签");
    expect(savedPref(fake, BOOKMARKS_KEY)).toBeNull();
    expect(app.shows("id:library-clear")).toBe(false);
  });
});

describe("历史", () => {
  test("按日子分组；删一条、清空都只动历史", async () => {
    const midday = new Date().setHours(12, 0, 0, 0);
    const day = 24 * 3_600_000;
    const visits = pages(3, (index) => ({ at: midday - index * day }));
    const shell = await openLibrary("打开浏览器", { visits, bookmarks: pages(1) });
    const { app, fake, files, until } = shell;
    await press(app, "全部历史");
    await app.waitFor(SHEET);
    const headers = app.texts("id:library-list >> role:header");
    expect(headers.slice(0, 2)).toEqual(["今天", "昨天"]);
    expect(headers.length).toBe(3);

    await app.press("role:button[从历史中删除「网页 0」]");
    await app.waitUntil(() => savedVisits(files).length === 2);
    expect(savedVisits(files)).toEqual(["网页 1", "网页 2"]);

    const asked = answer(shell, "清空历史");
    await app.press("id:library-clear");
    await until("没有浏览历史");
    expect(asked[0]?.message).toContain("书签、登录状态和下载的文件会保留");
    expect(files.contents.size).toBe(0);
    expect(savedPref(fake, BOOKMARKS_KEY)).toBeUndefined();
  });
});

describe("保存历史", () => {
  const screen = { clock: {} };

  test("连续的访问合并成一次写入，退到后台时立即写；账号密码不落盘", async () => {
    const { app, fake, files } = await openLibrary("打开网页", { screen });
    await app.waitFor(WEB);
    for (let index = 0; index < 5; index += 1) await navigate(app, `https://me:s3cret@example.com/${index}`, `第 ${index} 页`);
    expect(files.written).toEqual([]);
    await app.clock!.runFor(1500);
    await app.waitUntil(() => savedVisits(files).length === 5);
    expect(files.written.length).toBe(1);
    expect(savedVisits(files)).toEqual(["第 4 页", "第 3 页", "第 2 页", "第 1 页", "第 0 页"]);

    await navigate(app, "https://me:s3cret@example.com/last", "最后一页");
    fake.emit("lifecycle", { visible: false });
    await app.waitUntil(() => savedVisits(files)[0] === "最后一页");
    expect(files.written.join() + JSON.stringify(fake.calls)).not.toContain("s3cret");
  });

  test("网页不停改标题：不反复写，退到后台时存下最后的标题", async () => {
    const { app, fake, files } = await openLibrary("打开网页", { screen });
    await app.waitFor(WEB);
    await navigate(app, FILES, "收件箱");
    await app.clock!.runFor(1500);
    await app.waitUntil(() => savedVisits(files).length === 1);
    for (let unread = 1; unread <= 5; unread += 1) {
      await navigate(app, FILES, `(${unread}) 收件箱`);
      await app.clock!.runFor(1500);
    }
    expect(files.written.length).toBe(1);
    fake.emit("lifecycle", { visible: false });
    await app.waitUntil(() => savedVisits(files)[0] === "(5) 收件箱");
    expect(savedVisits(files).length).toBe(1);
  });

  test("没进浏览器时不碰文件；原来存在偏好里的搬过来，坏的条目丢掉，搬完从偏好里删除", async () => {
    const old = `{\n${describePages(pages(2))}`;
    const { app, fake, files } = await openLibrary(null, { prefs: { [OLD_HISTORY_KEY]: old } });
    expect(files.calls).toEqual([]);
    await press(app, "打开浏览器");
    await app.waitFor("id:recent:https://site-0.example.com/path/0");
    await app.waitUntil(() => savedPref(fake, OLD_HISTORY_KEY) === null);
    expect(savedVisits(files)).toEqual(["网页 0", "网页 1"]);
  });

  test("没写成时上次的还在，下次再写", async () => {
    const { app, fake, files } = await openLibrary("打开网页", { visits: pages(1), screen });
    await app.waitFor(WEB);
    files.failNext("rename");
    await navigate(app, FILES, "发布页");
    await app.clock!.runFor(1500);
    await app.waitUntil(() => files.calls.includes("rename"));
    expect(savedVisits(files)).toEqual(["网页 0"]);
    fake.emit("lifecycle", { visible: false });
    await app.waitUntil(() => savedVisits(files).length === 2);
    expect(savedVisits(files)).toEqual(["发布页", "网页 0"]);
  });
});
