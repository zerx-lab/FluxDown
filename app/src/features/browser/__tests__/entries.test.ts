// 其他页面进入内置浏览器的地方。没有内置浏览器的平台不出现入口，来源网页交给系统浏览器。
import { describe, expect, test } from "nsh/test";
import { createFakeHost } from "../../../bridge/fake/host";
import { type LinkProbeResult, METHOD } from "../../../shared/protocol";
import { openFixture, type ScreenOptions, type Shell } from "../../../shell/__tests__/harness";
import { change } from "../../task/__tests__/harness";
import { shownUrl, WEB } from "./harness";

const PAGE = "https://drive.example.com/file/d/7f3a/view";
const FEED_ITEM = "id:rss-item:item-0";

/** 主机把所有链接都认成网页；任务 `t-iso` 是从 `PAGE` 下载的。 */
async function openPages(platform: "android" | "ios", screen: ScreenOptions = {}): Promise<Shell> {
  const fake = createFakeHost({ params: { platform } });
  fake.core().respond(METHOD.DAEMON_LINK_PROBE, (): LinkProbeResult => {
    return { verdict: "notResource", finalUrl: PAGE, fileName: "", mime: "text/html", totalBytes: 2048 };
  });
  change(fake.core(), "t-iso", { referrer: PAGE });
  return openFixture(fake, "./fixtures/entries.tsx", { platform, height: 1600, ...screen });
}

/** 新建下载里填好 `PAGE`，等主机认出它是网页。 */
async function fillPage({ app, until }: Shell): Promise<void> {
  await app.press("role:button[新建下载]");
  await app.waitFor("id:new-input");
  await app.paste("id:new-input", { text: PAGE });
  await until("这是网页，不是文件");
}

async function openItem({ app }: Shell): Promise<void> {
  await app.press("role:tab[/^订阅/]");
  await app.waitFor(FEED_ITEM);
  await app.press(FEED_ITEM);
  await app.waitFor("id:rss-item-page");
}

describe("Android", () => {
  test("新建下载认出网页：说明它不是文件，点开后面板收起、网页在应用里打开，草稿里不再留它", async () => {
    const shell = await openPages("android");
    const { app } = shell;
    await fillPage(shell);
    await app.press("id:new-open-browser");
    await app.waitFor("id:new-task-sheet", { state: "gone" });
    await app.waitUntil(() => shownUrl(app) === PAGE);

    await app.back();
    await app.waitFor(WEB, { state: "gone" });
    await app.press("role:button[新建下载]");
    await app.waitFor("id:new-input");
    expect(app.value("id:new-input")).toBe("");
  });

  test("订阅条目的来源网页在应用里打开，条目面板不盖住它", async () => {
    const shell = await openPages("android");
    const { app, fake } = shell;
    await openItem(shell);
    await app.press("id:rss-item-page");
    await app.waitUntil(() => shownUrl(app) === "https://releases.example.org/26.04.1/");
    expect(app.shows("id:rss-item-page")).toBe(false);
    expect(fake.argsOf("system.openUrl")).toEqual([]);
  });

  for (const [device, width] of [["手机", 390], ["平板", 1024]] as const) {
    test(`${device}：任务的来源网页在应用里打开，返回后还在这个任务`, async () => {
      const { app } = await openPages("android", { width });
      await app.press("role:button[打开任务]");
      await app.waitFor("id:task-source-page");
      await app.press("role:button[打开来源页]");
      await app.waitUntil(() => shownUrl(app) === PAGE);
      await app.back();
      await app.waitFor(WEB, { state: "gone" });
      expect(app.shows("id:task-source-page")).toBe(true);
    });
  }
});

describe("iOS", () => {
  test("新建下载照样说明这是网页，但没有「在浏览器中打开」", async () => {
    const shell = await openPages("ios");
    await fillPage(shell);
    expect(shell.app.shows("id:new-open-browser")).toBe(false);
    expect(shell.app.enabled("id:new-start-button")).toBe(true);
  });

  test("来源网页交给系统浏览器", async () => {
    const shell = await openPages("ios");
    const { app, fake } = shell;
    await openItem(shell);
    await app.press("id:rss-item-page");
    await app.waitUntil(() => fake.argsOf("system.openUrl").length > 0);
    expect(fake.argsOf("system.openUrl")).toEqual([{ url: "https://releases.example.org/26.04.1/" }]);
  });
});
