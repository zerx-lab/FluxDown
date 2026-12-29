// 网页触发的下载：逐个确认、互不影响；引擎取不到的说明原因；连发很多个时能一次停下。
import type { App } from "nsh/test";
import { describe, expect, test } from "nsh/test";
import type { Shell } from "../../../../shell/__tests__/harness";
import { WEB } from "../../__tests__/harness";
import { openWeb, PAGE, requestDownload, webCapture } from "./harness";

const PANEL = "id:new-task";
const START = "role:button[开始]";

/** 等新建下载显示这个文件。 */
const shows = (app: App, name: string): Promise<void> => app.waitUntil(() => app.texts(PANEL).some((text) => text.includes(name)));

/** 不下载这一个：关掉面板并等它退场。 */
async function cancel(app: App, name: string): Promise<void> {
  await shows(app, name);
  await app.back();
  await app.waitUntil(() => !app.texts(PANEL).some((text) => text.includes(name)));
}

const requestAll = async (app: App, ids: readonly string[]): Promise<void> => {
  for (const id of ids) await requestDownload(app, id);
};

describe("逐个确认", () => {
  test("连续三个按先后打开；取消第二个不影响其他，每个都告诉外壳结果", async () => {
    const { app, fake } = await openWeb();
    await requestAll(app, ["one", "two", "three"]);
    await shows(app, "one.zip");
    expect(app.texts(PANEL).join()).not.toContain("two.zip");
    await app.press(START);
    await cancel(app, "two.zip");
    await shows(app, "three.zip");
    await app.press(START);
    await app.waitFor(PANEL, { state: "gone" });
    await app.waitUntil(() => fake.argsOf("capture.done").length === 3);
    expect(fake.argsOf("capture.done")).toEqual([
      { id: "one", result: "created" },
      { id: "two", result: "dismissed" },
      { id: "three", result: "created" },
    ]);
    expect(app.dialogs()).toEqual([]);
  });

  test("处理完之后再来的照常打开", async () => {
    const { app } = await openWeb();
    await requestDownload(app, "one");
    await cancel(app, "one.zip");
    await requestDownload(app, "two");
    await shows(app, "two.zip");
  });
});

describe("离开浏览器之后才到的下载", () => {
  async function leaveThenReceive(...ids: string[]): Promise<Shell> {
    const shell = await openWeb();
    const { app, fake } = shell;
    await app.back();
    await app.waitFor(WEB, { state: "gone" });
    for (const id of ids) fake.emit("browser.captured", { tabId: "left", request: webCapture(id) });
    await shell.until(`${ids.length} 个网页下载等你确认`);
    expect(app.shows(PANEL)).toBe(false);
    return shell;
  }

  test("先提示，按「查看」才打开新建下载", async () => {
    const { app, fake, says } = await leaveThenReceive("late");
    await app.press("role:button[查看]");
    await shows(app, "late.zip");
    await app.press(START);
    await app.waitUntil(() => fake.argsOf("capture.done").length === 1);
    expect(fake.argsOf("capture.done")).toEqual([{ id: "late", result: "created" }]);
    expect(says("等你确认")).toBe(false);
  });

  test("没理会的留着，回到浏览器时逐个打开", async () => {
    const { app, says } = await leaveThenReceive("one", "two");
    await app.clock!.runFor(10_000);
    expect(says("等你确认")).toBe(false);
    await app.press("role:button[打开网页]");
    await cancel(app, "one.zip");
    await shows(app, "two.zip");
  });
});

describe("一次发起很多个", () => {
  const ids = ["a1", "a2", "a3", "a4", "a5"];

  test("看过第一个后可以全部跳过，每个都告诉外壳", async () => {
    const { app, fake } = await openWeb();
    await requestAll(app, ids);
    await cancel(app, "a1.zip");
    // 默认按「取消」。
    await app.waitUntil(() => fake.argsOf("capture.done").length === ids.length);
    expect(app.dialogs()).toHaveLength(1);
    expect(app.dialogs()[0]).toMatchObject({ title: "还有 4 个下载，继续吗？" });
    expect(app.dialogs()[0]?.message).toContain("video.example.com");
    expect(fake.argsOf<{ result: string }>("capture.done").every(({ result }) => result === "dismissed")).toBe(true);
    expect(app.shows(PANEL)).toBe(false);
  });

  test("选了逐个确认就不再问；网页还在不停发起时才再问", async () => {
    const { app } = await openWeb();
    app.onDialog(() => "逐个确认");
    await requestAll(app, ids);
    await cancel(app, "a1.zip");
    await cancel(app, "a2.zip");
    await shows(app, "a3.zip");
    expect(app.dialogs()).toHaveLength(1);
    await requestAll(app, ["b1", "b2", "b3"]);
    await cancel(app, "a3.zip");
    await shows(app, "a4.zip");
    expect(app.dialogs()).toHaveLength(2);
  });
});

describe("只有网页里才有的文件", () => {
  const file = { links: [], file: { name: "报表.pdf", size: 2048, inAppFolder: false } };

  test("写明名字、大小与存在哪里；确认后由外壳保存，不打开新建下载", async () => {
    const { app, fake, until } = await openWeb();
    app.onDialog(() => "下载");
    await requestDownload(app, "page-file", file);
    await until("已开始下载");
    expect(app.dialogs()[0]?.message).toContain("报表.pdf");
    expect(app.dialogs()[0]?.message).toContain("2");
    expect(app.dialogs()[0]?.message).toContain("这部手机");
    expect(app.dialogs()[0]?.message).not.toContain("卸载");
    expect(fake.argsOf("browser.saveFile")).toEqual([{ id: "page-file" }]);
    expect(fake.argsOf("browser.discardFile")).toEqual([]);
    expect(app.shows(PANEL)).toBe(false);
  });

  test("会存进应用目录时提醒卸载会一起删除", async () => {
    const { app } = await openWeb();
    await requestDownload(app, "page-file", { ...file, file: { ...file.file, inAppFolder: true } });
    await app.waitUntil(() => app.dialogs().length === 1);
    expect(app.dialogs()[0]?.message).toContain("卸载");
  });

  test("取消后外壳丢掉它，后面的下载接着处理", async () => {
    const { app, fake } = await openWeb();
    await requestDownload(app, "page-file", file);
    await requestDownload(app, "one");
    await shows(app, "one.zip");
    expect(fake.argsOf("browser.saveFile")).toEqual([]);
    expect(fake.argsOf("browser.discardFile")).toEqual([{ id: "page-file" }]);
  });
});

describe("没能取到的文件", () => {
  const message = "这个文件只存在于网页里，FluxDown 取不到。";
  const refused = { links: [], failure: { code: "unsupported", message: "blob: url", text: message } };

  test("直接写原因，用系统浏览器打开原网页；不出现新建下载", async () => {
    const { app, fake } = await openWeb();
    app.onDialog(() => "用系统浏览器打开");
    await requestDownload(app, "blob", refused);
    await app.waitUntil(() => fake.argsOf("system.openUrl").length > 0);
    expect(app.dialogs()[0]?.message).toBe(message);
    expect(fake.argsOf("system.openUrl")).toEqual([{ url: PAGE }]);
    expect(app.shows(PANEL)).toBe(false);
  });

  test("取消后留在网页，后面的下载接着处理", async () => {
    const { app, fake } = await openWeb();
    await requestDownload(app, "blob", refused);
    await requestDownload(app, "one");
    await shows(app, "one.zip");
    expect(fake.argsOf("system.openUrl")).toEqual([]);
    expect(fake.argsOf("capture.done")).toEqual([{ id: "blob", result: "dismissed" }]);
  });

  test("外壳没写原因时按错误码说明，给开发者看的原文不出现", async () => {
    const { app } = await openWeb();
    await requestDownload(app, "blob", { links: [], failure: { code: "unsupported", message: "blob: url" } });
    await app.waitUntil(() => app.dialogs().length === 1);
    expect(app.dialogs()[0]?.message).toMatch(/\S/);
    expect(app.dialogs()[0]?.message).not.toContain("blob: url");
  });

  test("不知道是哪个网页时只提示原因", async () => {
    const { app, until } = await openWeb();
    await requestDownload(app, "blob", { ...refused, referer: null });
    await until(message);
    expect(app.dialogs()).toEqual([]);
  });
});
