// 网页触发的下载：与别处是同一个新建下载面板，带上文件名、来源与登录状态；结束后停在原来的网页。
import { describe, expect, test } from "nsh/test";
import { createFakeHost, sampleCapture } from "../../../bridge/fake/host";
import { type DaemonCreateTasksParams, type LinkProbeResult, METHOD } from "../../../shared/protocol";
import { openFixture, type Shell } from "../../../shell/__tests__/harness";
import { commands, FILES, navigate, shownUrl, WEB } from "./harness";

const FILE = "https://objects.example.com/release/9f31?token=abc";

/** 打开网页，点里面的附件；请求由外壳发来。 */
async function clickAttachment(fake = createFakeHost()): Promise<Shell> {
  const shell = await openFixture(fake, "./fixtures/entries.tsx", { height: 1600 });
  const { app } = shell;
  await app.waitFor("role:button[打开网页]");
  await app.press("role:button[打开网页]");
  await app.waitFor(WEB);
  await navigate(app);
  const request = sampleCapture({
    id: "web-1",
    source: "browser",
    links: [{ url: FILE, fileName: "app-release.apk", size: null }],
    referer: FILES,
    cookies: "session=1",
  });
  await app.nativeEvent(WEB, "download", request);
  await app.waitFor("id:new-task-sheet");
  return shell;
}

/** 还是原来的网页，没有重新载入。 */
function expectSamePage({ app }: Shell): void {
  expect(app.shows(WEB)).toBe(true);
  expect(shownUrl(app)).toBe(FILES);
  expect(commands(app)).toEqual([]);
}

describe("网页触发下载", () => {
  test("面板已填好文件名与大小；任务带上来源与登录状态，开始后停在原来的网页", async () => {
    const shell = await clickAttachment();
    const { app, fake, until } = shell;
    await until("240.0\u00a0MB");
    expect(app.texts("id:new-link").join()).toContain("app-release.apk");
    await app.press("id:new-start-button");
    await app.waitFor("id:new-task-sheet", { state: "gone" });
    const requests = fake.argsOf<DaemonCreateTasksParams>(METHOD.DAEMON_TASK_CREATE_MANY);
    expect(requests.length).toBe(1);
    expect(requests[0]).toMatchObject({
      common: { referrer: FILES, cookies: "session=1" },
      items: [{ url: FILE, fileName: "app-release.apk" }],
    });
    await app.waitUntil(() => fake.argsOf("capture.done").length > 0);
    expect(fake.argsOf("capture.done")).toEqual([{ id: "web-1", result: "created" }]);
    expectSamePage(shell);
  });

  test("要登录的文件：主机查询时带不上 Cookie，得到登录页，不能因此说它是网页", async () => {
    const fake = createFakeHost();
    fake.core().respond(METHOD.DAEMON_LINK_PROBE, (): LinkProbeResult => {
      return { verdict: "notResource", finalUrl: "https://example.com/login", fileName: "login.html", mime: "text/html", totalBytes: 2048 };
    });
    const { app, until, says } = await clickAttachment(fake);
    await until("暂时无法预先获取文件信息，不影响开始下载。");
    expect(says("这是网页，不是文件")).toBe(false);
    expect(app.texts("id:new-link").join()).toContain("app-release.apk");
    expect(app.enabled("id:new-start-button")).toBe(true);
  });

  test("不下载、直接返回：只收起面板，停在原来的网页", async () => {
    const shell = await clickAttachment();
    const { app, fake } = shell;
    await app.back();
    await app.waitFor("id:new-task-sheet", { state: "gone" });
    await app.waitUntil(() => fake.argsOf("capture.done").length > 0);
    expect(fake.argsOf("capture.done")).toEqual([{ id: "web-1", result: "dismissed" }]);
    expect(fake.argsOf(METHOD.DAEMON_TASK_CREATE_MANY)).toEqual([]);
    expectSamePage(shell);
  });
});
