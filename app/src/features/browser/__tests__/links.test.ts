// 本页链接：按类型与文字筛选，多选只下载勾上的，取不到与没有链接分开写。
import { describe, expect, test } from "nsh/test";
import { BridgeError, type BrowserPageLink } from "../../../bridge";
import { createFakeHost } from "../../../bridge/fake/host";
import { openFixture, type Shell } from "../../../shell/__tests__/harness";
import { describeLinks, MAX_PICKED, pickLinks } from "../links/model";
import { MemoryFiles } from "./files";
import { HOME, WEB } from "./harness";

const SHEET = "id:links-sheet";
const DOWNLOAD = "id:links-download";

const link = (url: string, text = "", tag = "a"): BrowserPageLink => ({ url, text, tag });

const FILM = "https://cdn.example.com/films/aurora.mp4";
const TRAILER = "https://cdn.example.com/films/trailer.mp4";
const GUIDE = "https://files.example.com/guide.pdf";
const COVER = "https://img.example.com/photo?id=1";
const LINKS = [link(FILM, "正片"), link(TRAILER, "预告"), link(GUIDE, "说明书"), link(COVER, "", "img")];

const downloads = ({ fake }: Shell) =>
  fake.argsOf<{ items: { url: string }[] }>("browser.download").map(({ items }) => items.map(({ url }) => url));

type Answer = () => Promise<{ links: BrowserPageLink[] }>;

/** 进入一个网页并打开「本页链接」；`answer` 是网页每次的回答。 */
async function openWithLinks(links: BrowserPageLink[], answer: Answer = () => Promise.resolve({ links })): Promise<Shell> {
  const fake = createFakeHost();
  fake.handlers["browser.links"] = answer;
  const web = await openFixture(fake, "./fixtures/browser.tsx", { modules: new MemoryFiles().modules });
  await web.app.waitFor(HOME);
  await web.app.press("role:button[打开网页]");
  await web.app.waitFor(WEB);
  await web.app.press("id:browser-more");
  await web.app.press("role:menuitem[本页链接]");
  await web.app.waitFor(SHEET);
  return web;
}

describe("分类", () => {
  test("没有扩展名的按元素归类，种子与磁力链归「其他」", () => {
    const rows = describeLinks([
      link(COVER, "", "img"),
      link("https://play.example.com/stream?id=9", "", "video"),
      link("magnet:?xt=urn:btih:abc", "种子"),
      link("https://files.example.com/setup.exe"),
      link("https://files.example.com/%E6%8A%A5%E5%91%8A.pdf"),
    ]);
    expect(rows.map(({ kind }) => kind)).toEqual(["image", "video", "other", "program", "document"]);
    expect(rows[4]?.title).toBe("报告.pdf");
  });

  test("地址里的坏转义不抛错", () => {
    expect(describeLinks([link("https://files.example.com/a%E6%.zip")])[0]?.title).toBe("a%E6%.zip");
  });

  test("勾选到上限为止", () => {
    const urls = Array.from({ length: MAX_PICKED + 5 }, (_, index) => `https://files.example.com/${index}.zip`);
    const picked = pickLinks(new Set(), urls, true);
    expect(picked.size).toBe(MAX_PICKED);
    expect(picked.has(urls[MAX_PICKED]!)).toBe(false);
  });
});

describe("面板", () => {
  test("全选只勾筛出来的；改了筛选，之前勾的还在", async () => {
    const web = await openWithLinks(LINKS);
    const { app } = web;
    await app.waitFor("id:links-kind:video");
    await app.press("id:links-kind:video");
    await app.press("role:button[全选]");
    await app.press("id:links-kind:all");
    await app.type("id:links-search", "说明");
    await app.press(`id:link-pick:${GUIDE}`);
    await app.press(DOWNLOAD);
    await app.waitFor(SHEET, { state: "gone" });
    expect(downloads(web)).toEqual([[FILM, TRAILER, GUIDE]]);
  });

  test("筛不出东西与本页没有链接，说的不一样", async () => {
    const web = await openWithLinks(LINKS);
    await web.app.waitFor("id:links-search");
    await web.app.type("id:links-search", "不存在");
    await web.until("没有符合的链接");
    expect(web.says("本页没有链接")).toBe(false);

    const empty = await openWithLinks([]);
    await empty.until("本页没有链接");
    expect(empty.app.shows(DOWNLOAD)).toBe(false);
  });

  test("取不到时写原因，重试后列出", async () => {
    let asked = 0;
    const web = await openWithLinks(LINKS, () => {
      asked += 1;
      return asked === 1
        ? Promise.reject(new BridgeError("unavailable", "page gone", { retryable: true }))
        : Promise.resolve({ links: LINKS });
    });
    await web.until("读取不到本页链接");
    expect(web.says("本页没有链接")).toBe(false);
    await web.app.press("role:button[重试]");
    await web.app.waitFor(`id:link-pick:${FILM}`);
  });

  test("几千条链接也能打开，全选停在上限并说明", async () => {
    const many = Array.from({ length: 3000 }, (_, index) => link(`https://files.example.com/${index}.zip`));
    const web = await openWithLinks(many);
    await web.app.waitFor("role:button[全选]");
    await web.app.press("role:button[全选]");
    await web.until(`一次最多下载 ${MAX_PICKED} 条`);
    await web.app.press(DOWNLOAD);
    await web.app.waitFor(SHEET, { state: "gone" });
    expect(downloads(web)[0]?.length).toBe(MAX_PICKED);
  });
});
