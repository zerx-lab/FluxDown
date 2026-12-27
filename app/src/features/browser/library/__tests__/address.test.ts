import { type App, describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../../bridge";
import { destinationOf } from "../../address";
import { GO, INPUT, navigate, openLibrary, pages, shownUrl, WEB } from "./harness";

const FILES = "https://example.com/files";
const MAGNET = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567";
const START = "id:browser-start-address";
const PILL = "id:browser-pill";
const PASTE = "id:browser-paste";

const firstRow = (app: App): string => app.texts(GO).join("\n");

async function openPanel(app: App, from: string): Promise<void> {
  await app.waitFor(from);
  await app.press(from);
  await app.waitFor(INPUT);
}

describe("第一行写的就是回车会做的事", () => {
  const cases = [
    { name: "网址", input: "example.org/docs", says: "打开 example.org", url: "https://example.org/docs" },
    { name: "文字", input: "ubuntu 下载", says: "搜索「ubuntu 下载」", url: destinationOf("ubuntu 下载", "bing")!.url },
  ];
  for (const { name, input, says, url } of cases) {
    test(`${name}：按回车与按第一行结果相同`, async () => {
      for (const act of [(app: App) => app.submit(INPUT), (app: App) => app.press(GO)]) {
        const { app } = await openLibrary("打开浏览器");
        await openPanel(app, START);
        await app.type(INPUT, input);
        expect(firstRow(app)).toContain(says);
        await act(app);
        await app.waitFor(INPUT, { state: "gone" });
        await app.waitUntil(() => shownUrl(app) === url);
      }
    });
  }

  test("网页打不开的链接交给新建下载，网页停在原处", async () => {
    const { app, until } = await openLibrary("打开网页");
    await openPanel(app, PILL);
    await app.clear(INPUT);
    await app.type(INPUT, MAGNET);
    expect(firstRow(app)).toContain("下载这个链接");
    await app.submit(INPUT);
    await until(`收到 ${MAGNET}`);
    expect(app.shows(INPUT)).toBe(false);
    expect(shownUrl(app)).toBe(FILES);
  });

  test("没有输入时回车不做事", async () => {
    const { app } = await openLibrary("打开浏览器");
    await openPanel(app, START);
    expect(app.shows(GO)).toBe(false);
    await app.submit(INPUT);
    expect(app.shows(INPUT)).toBe(true);
  });
});

describe("打开输入页", () => {
  test("网址已填好、聚焦并全选，直接输入就替换；账号密码不显示", async () => {
    const { app } = await openLibrary("打开网页");
    await app.waitFor(WEB);
    await navigate(app, "https://me:secret@example.com/files", "发布页");
    await openPanel(app, PILL);
    expect(app.value(INPUT)).toBe(FILES);
    await app.keyboard.press("x");
    expect(app.value(INPUT)).toBe("x");
  });

  test("窗口变宽、页面重建后，没提交的输入还在", async () => {
    const { app } = await openLibrary("打开浏览器", { screen: { width: 390, height: 844 } });
    await openPanel(app, START);
    await app.type(INPUT, "exam");
    await app.setViewport(844, 390);
    await app.waitFor(INPUT);
    expect(app.value(INPUT)).toBe("exam");
    await app.back();
    await app.waitFor(INPUT, { state: "gone" });
    await openPanel(app, START);
    expect(app.value(INPUT) ?? "").toBe("");
  });
});

describe("随输入筛选", () => {
  test("在网页上加入书签后，输入页能按标题找到", async () => {
    const { app } = await openLibrary("打开网页");
    await app.waitFor(WEB);
    await navigate(app, FILES, "夜间构建发布页");
    await app.press("id:browser-more");
    await app.press("role:menuitem[加入书签]");
    await openPanel(app, PILL);
    await app.clear(INPUT);
    await app.type(INPUT, "夜间构建");
    await app.waitFor(`id:bookmark:${FILES}`);
    expect(app.count(`id:visit:${FILES}`)).toBe(0);
  });

  test("无痕标签页列出书签，不列历史", async () => {
    const [bookmark, visit] = pages(2);
    const { app, says } = await openLibrary("打开无痕", { bookmarks: [bookmark!], visits: [visit!] });
    await app.waitFor(`id:tile:${bookmark!.url}`);
    expect(app.shows(`id:recent:${visit!.url}`)).toBe(false);
    // 下载的任务记录不随无痕标签页消失，要事先说清。
    expect(says("登录信息会留在下载列表里，直到删除任务")).toBe(true);
    await openPanel(app, START);
    expect(app.shows(`id:bookmark:${bookmark!.url}`)).toBe(true);
    await app.type(INPUT, "example.com");
    expect(app.shows(`id:bookmark:${bookmark!.url}`)).toBe(true);
    expect(app.shows(`id:visit:${visit!.url}`)).toBe(false);
  });

  test("500 条历史时，每次输入连同列表更新都在一帧内", async () => {
    const { app } = await openLibrary("打开浏览器", { visits: pages(500) });
    await openPanel(app, START);
    const timed = async (text: string) => {
      const start = performance.now();
      await app.type(INPUT, text);
      return performance.now() - start;
    };
    // 测试通信与别的进程抢占也算在内，取几次里最快的。
    let first = Infinity;
    let next = Infinity;
    for (let round = 0; round < 5; round += 1) {
      await app.clear(INPUT);
      first = Math.min(first, await timed("e"));
      next = Math.min(next, await timed("x"));
    }
    expect(app.shows("id:visit:https://site-0.example.com/path/0")).toBe(true);
    console.log(`开始输入 ${first.toFixed(1)} ms，接着输入 ${next.toFixed(1)} ms`);
    expect(first).toBeLessThan(16);
    expect(next).toBeLessThan(16);
  });
});

test("输入页盖住网页时，读屏只到得了输入页的按钮", async () => {
  const { app } = await openLibrary("打开网页");
  await app.waitFor(WEB);
  const TABS = "role:button[标签页：1 个]";
  expect(app.count(TABS)).toBe(1);
  await openPanel(app, PILL);
  expect(app.count(TABS)).toBe(0);
  await app.press("role:button[返回]");
  await app.waitFor(INPUT, { state: "gone" });
  expect(app.count(TABS)).toBe(1);
});

describe("粘贴并打开", () => {
  test("按下之后才读剪贴板，是网址就打开", async () => {
    const { app, fake } = await openLibrary("打开浏览器", { screen: { clock: {} } });
    await fake.handlers["clipboard.write"]!({ text: "看看这个 https://paste.example.com/x 很好用" });
    await openPanel(app, START);
    await app.clock!.runFor(1000);
    expect(fake.argsOf("clipboard.read")).toEqual([]);
    await app.press(PASTE);
    await app.waitUntil(() => shownUrl(app) === "https://paste.example.com/x");
    expect(fake.argsOf("clipboard.read").length).toBe(1);
  });

  test("不是网址时放进输入框，看过再决定；不会直接发给搜索引擎", async () => {
    const { app, fake } = await openLibrary("打开浏览器");
    await fake.handlers["clipboard.write"]!({ text: "hunter2\n correct" });
    await openPanel(app, START);
    await app.press(PASTE);
    await app.waitUntil(() => app.value(INPUT) === "hunter2 correct");
    expect(firstRow(app)).toContain("搜索「hunter2 correct」");
    expect(app.shows(WEB)).toBe(false);
  });

  test("剪贴板是空的、读不到时说明原因", async () => {
    const { app, fake, until } = await openLibrary("打开浏览器");
    await openPanel(app, START);
    await app.press(PASTE);
    await until("剪贴板");
    fake.fail("clipboard.read", new BridgeError("unavailable", "denied", undefined, "系统拒绝了读取"));
    await app.press(PASTE);
    await until("系统拒绝了读取");
  });
});

test("浏览器用不了代理时，在输入页写明", async () => {
  const { app, says } = await openLibrary("打开浏览器", {
    before: (fake) => {
      fake.handlers["browser.features"] = () =>
        Promise.resolve({ incognito: true, proxy: false, pageSniffer: true, webViewVersion: "100" });
    },
  });
  await openPanel(app, START);
  expect(says("浏览器未使用代理")).toBe(true);
});
