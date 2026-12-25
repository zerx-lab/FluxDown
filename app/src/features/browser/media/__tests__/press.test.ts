// 长按菜单：按落点给出动作，每个动作都真的执行。
import { describe, expect, test } from "nsh/test";
import { shownUrl, WEB } from "../../__tests__/harness";
import { discover, longPress, openWeb, PAGE, TITLE } from "./harness";
import { MB } from "./samples";

const MENU = "id:press-sheet";
const LINK = "https://example.org/articles/7?from=home";
const IMAGE = "https://img.example.org/cover.jpg";
const VIDEO = "https://cdn.example.com/v/8839201.mp4";

describe("链接", () => {
  test("在新标签页打开：切过去，返回时回到原网页", async () => {
    const { app } = await openWeb();
    await longPress(app, { link: LINK, text: "第七篇" });
    await app.waitFor(MENU);
    expect(app.texts("id:press-address")).toEqual([LINK]);
    await app.press("id:press-open");
    await app.waitUntil(() => shownUrl(app) === LINK);
    await app.waitFor(MENU, { state: "gone" });
    await app.back();
    await app.waitUntil(() => shownUrl(app) === PAGE);
  });

  test("在后台打开：留在原网页，提示里可以切换过去", async () => {
    const { app, until } = await openWeb();
    const before = shownUrl(app);
    await longPress(app, { link: LINK });
    await app.press("id:press-behind");
    await app.waitFor(MENU, { state: "gone" });
    await until("已在新标签页打开");
    expect(shownUrl(app)).toBe(before);
    await app.press("role:button[切换过去]");
    await app.waitUntil(() => shownUrl(app) === LINK);
  });

  test("下载、复制、分享", async () => {
    const { app, fake } = await openWeb();
    const choose = async (action: string) => {
      await longPress(app, { link: LINK, text: "第七篇" });
      await app.press(`id:press-${action}`);
      await app.waitFor(MENU, { state: "gone" });
    };
    await choose("download");
    expect(fake.argsOf<{ items: unknown }>("browser.download")[0]?.items).toEqual([{ url: LINK, fileName: null, size: null }]);
    await choose("copy");
    await choose("text");
    expect(fake.argsOf("clipboard.write")).toEqual([{ text: LINK }, { text: "第七篇" }]);
    await choose("share");
    expect(fake.argsOf("files.share")).toEqual([{ text: LINK }]);
  });

  test("不是网页的链接只能下载、复制与分享", async () => {
    const { app } = await openWeb();
    await longPress(app, { link: "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567" });
    await app.waitFor(MENU);
    expect(app.shows("id:press-open")).toBe(false);
    expect(app.shows("id:press-behind")).toBe(false);
    expect(app.shows("id:press-download")).toBe(true);
  });
});

describe("图片与音视频", () => {
  test("带链接的图片两样都有；下载的是图片", async () => {
    const { app, fake } = await openWeb();
    await longPress(app, { link: LINK, image: IMAGE });
    await app.waitFor(MENU);
    expect(app.shows("id:press-open")).toBe(true);
    await app.press("id:press-image-download");
    await app.waitUntil(() => fake.argsOf("browser.download").length === 1);
    expect(fake.argsOf<{ items: unknown }>("browser.download")[0]?.items).toEqual([{ url: IMAGE, fileName: null, size: null }]);
  });

  test("正在播放的视频：名称与资源列表一致", async () => {
    const { app, fake, says } = await openWeb();
    await discover(app, [{ url: VIDEO, name: "8839201.mp4", size: 90 * MB }]);
    await longPress(app, { media: VIDEO });
    await app.waitFor(MENU);
    expect(says(TITLE)).toBe(true);
    await app.press("id:press-media-download");
    await app.waitUntil(() => fake.argsOf("browser.download").length === 1);
    expect(fake.argsOf<{ items: unknown }>("browser.download")[0]?.items).toEqual([{ url: VIDEO, fileName: TITLE, size: 90 * MB }]);
  });

  test("受保护的只说明，不能下载", async () => {
    const { app, says } = await openWeb();
    await discover(app, [{ url: VIDEO, protected: true }]);
    await longPress(app, { media: VIDEO });
    await app.waitFor(MENU);
    expect(says("受保护，无法下载")).toBe(true);
    expect(app.shows("id:press-media-download")).toBe(false);
  });
});

test("320 宽、1.6 倍字号：很长的地址不挤掉动作", async () => {
  const { app } = await openWeb({ width: 320, height: 640, fontScale: 1.6 });
  await longPress(app, { link: `https://example.org/${"很长的路径/".repeat(60)}`, text: "长".repeat(200) });
  await app.waitFor(MENU);
  const box = app.layout("id:press-open");
  expect(box !== null && box.y + box.height <= 640 && box.width <= 320 && box.height >= 48).toBe(true);
  expect(app.shows(WEB)).toBe(true);
});
