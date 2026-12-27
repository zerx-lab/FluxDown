import { type App, describe, expect, test } from "nsh/test";
import type { FakeHost } from "../../../bridge/fake/host";
import { commands, enter, FILES, HOME, navigate, NEXT, openFiles, shownUrl, twoTabs, WEB } from "./harness";

describe("返回", () => {
  test("网页能后退时先后退，不能时回到下载页", async () => {
    const { app } = await enter("打开网页");
    await app.waitFor(WEB);
    expect(app.nativeProps(WEB)?.props).toMatchObject({ url: FILES, active: true, incognito: false });
    await navigate(app, { url: NEXT, canGoBack: true });
    await app.back();
    expect(commands(app)).toEqual(["back"]);
    await navigate(app);
    await app.back();
    await app.waitFor(WEB, { state: "gone" });
    expect(app.shows(HOME)).toBe(true);
  });

  test("依次关闭面板、退出全屏、结束查找、后退、关闭网页打开的标签页，最后离开", async () => {
    const { app } = await twoTabs();
    await navigate(app, { url: NEXT, title: "第二页", canGoBack: true });

    await app.press("id:browser-tabs");
    await app.waitFor("id:tabs-sheet");
    await app.back();
    await app.waitFor("id:tabs-sheet", { state: "gone" });
    expect(commands(app)).toEqual([]);

    await app.press("id:browser-more");
    await app.press("role:menuitem[页内查找]");
    await app.waitFor("id:find-text");
    await app.nativeEvent(WEB, "fullscreen", { on: true });
    await app.back();
    expect(commands(app)).toEqual(["exitFullscreen"]);
    await app.nativeEvent(WEB, "fullscreen", { on: false });

    await app.back();
    await app.waitFor("id:find-text", { state: "gone" });
    expect(commands(app)).toEqual(["exitFullscreen", "clearFind"]);

    await app.back();
    expect(commands(app)).toEqual(["exitFullscreen", "clearFind", "back"]);
    await navigate(app, { url: NEXT, title: "第二页" });

    await app.back();
    await app.waitUntil(() => shownUrl(app) === FILES);
    await app.back();
    await app.waitFor(WEB, { state: "gone" });
    expect(app.shows(HOME)).toBe(true);
  });

  test("输入页打开时先回到网页", async () => {
    const { app } = await openFiles();
    await navigate(app, { canGoBack: true });
    await app.press("id:browser-pill");
    await app.waitFor("id:browser-address-input");
    await app.back();
    await app.waitFor("id:browser-address-input", { state: "gone" });
    expect(commands(app)).toEqual([]);
    expect(app.shows(WEB)).toBe(true);
  });
});

describe("地址栏与进度", () => {
  const LOADING = "role:progressbar[正在载入网页]";

  test("网页还没有任何结果时就显示进度，有结果后消失", async () => {
    const { app } = await enter("打开网页");
    await app.waitFor(WEB);
    expect(app.shows(LOADING)).toBe(true);
    await navigate(app);
    await app.waitFor(LOADING, { state: "gone" });
  });

  test("空白页不来自任何网站，不写「连接安全」", async () => {
    const { app } = await openFiles();
    const pill = () => app.accessibility("id:browser-pill")?.label;
    expect(pill()).toContain("连接安全");
    await navigate(app, { url: "about:blank", title: "" });
    expect(pill()).toBe("地址栏：about:blank");
  });
});

describe("打不开的网页", () => {
  test("显示外壳写好的说明；给开发者看的原文不出现，展开详情也没有", async () => {
    const { app, until, says } = await enter("打开网页");
    await app.waitFor(WEB);
    const text = "系统 WebView 未安装或已停用。";
    await app.nativeEvent(WEB, "error", { code: "other", message: "webview is disabled", text, url: FILES });
    await until(text);
    await app.press("id:web-problem >> role:button[详情]");
    await until(FILES);
    expect(says("webview is disabled")).toBe(false);
  });

  test("网页停止只影响这个标签页，重新加载后恢复", async () => {
    const { app, until } = await twoTabs();
    await app.nativeEvent(WEB, "error", { code: "crashed", message: "", url: NEXT });
    await until("网页已停止");
    await until("下载不受影响");

    await app.press("id:browser-tabs");
    await app.press("id:tabs-sheet >> text:发布页");
    await app.waitUntil(() => shownUrl(app) === FILES);
    expect(app.shows("id:web-problem")).toBe(false);

    await app.waitFor("id:tabs-sheet", { state: "gone" });
    await app.press("id:browser-tabs");
    await app.press("id:tabs-sheet >> text:第二页");
    await until("网页已停止");
    await app.waitFor("id:tabs-sheet", { state: "gone" });
    await app.press("id:web-problem >> role:button[重新加载]");
    expect(commands(app)).toEqual(["reload"]);
    await navigate(app, { url: NEXT, title: "第二页", loading: true, progress: 10 });
    await app.waitFor("id:web-problem", { state: "gone" });
  });

  test("证书有问题时主动作是返回，「仅本次继续」收在详情里", async () => {
    const { app, until } = await enter("打开网页");
    await app.waitFor(WEB);
    await app.nativeEvent(WEB, "error", { code: "certificate", message: "expired", url: FILES });
    await until("与 example.com 的连接不安全");
    await until("证书已过期");
    expect(app.shows("id:web-proceed")).toBe(false);
    await app.press("id:web-problem >> role:button[详情]");
    await app.press("id:web-proceed");
    expect(commands(app)).toEqual(["proceedCertificate"]);
    await app.press("id:web-problem >> role:button[返回]");
    await app.waitFor("id:web-problem", { state: "gone" });
    expect(app.shows(HOME)).toBe(true);
  });
});

describe("无痕", () => {
  /** 存进本机偏好的全部内容。 */
  const stored = (fake: FakeHost): string => JSON.stringify(fake.argsOf("prefs.set"));

  /** 新建标签页，从输入页打开网址。 */
  async function browse(app: App, url: string): Promise<void> {
    await app.press("id:browser-start-address");
    await app.type("id:browser-address-input", url);
    await app.submit("id:browser-address-input");
    await app.waitUntil(() => shownUrl(app) === url);
    await navigate(app, { url, title: "看过的网页" });
  }

  test("无痕标签页不进历史，也不存下来；普通标签页会", async () => {
    const { app, fake, files } = await enter("打开浏览器");
    await browse(app, "https://normal.example.com/a");
    await app.press("id:browser-tabs");
    await app.press("id:tabs-new-incognito");
    await app.waitFor("id:tabs-sheet", { state: "gone" });
    await browse(app, "https://hidden.example.com/b");
    expect(app.nativeProps(WEB)?.props).toMatchObject({ incognito: true });
    // 等合并写入落盘。
    const everything = () => `${stored(fake)}\n${files.written.join("\n")}`;
    await app.waitUntil(() => [stored(fake), files.written.join()].every((text) => text.includes("normal.example.com")), {
      timeout: 10_000,
    });
    await app.wait(3000);
    expect(everything()).not.toContain("hidden.example.com");
  });
});
