import { describe, expect, test } from "nsh/test";
import type { HostCalls } from "../../../../bridge";
import { sha256Hex } from "../../../../shared/files";
import { METHOD, type PluginPageScriptSourceParams } from "../../../../shared/protocol";
import {
  APPROVALS_KEY,
  approvals,
  bridgeMessage as message,
  call,
  code,
  delivered,
  entry,
  fileOf,
  identities,
  openBrowser,
  plugin,
  stored,
  unavailable,
  WEB,
} from "../../__tests__/extensions";

type BrowserDownload = HostCalls["browser.download"]["args"];

const A = "a@video";
const B = "b@video";

const consented = (...who: string[]) => ({ [fileOf(APPROVALS_KEY)]: approvals(...who) });

describe("下发", () => {
  test("没同意过的插件不下发，也不取源码", async () => {
    let sources = 0;
    const { app, fake } = await openBrowser({
      plugins: [plugin(A)],
      before: (core) =>
        core.respond(METHOD.DAEMON_PLUGIN_PAGE_SCRIPT_SOURCE, () => {
          sources += 1;
          return unavailable();
        }),
    });
    await app.waitUntil(() => delivered(fake) !== undefined);
    expect(delivered(fake)).toEqual([]);
    expect(sources).toBe(0);
  });

  test("同意过的下发源码；摘要对不上的整个插件不下发", async () => {
    const { app, fake } = await openBrowser({
      files: consented(A, B),
      plugins: [plugin(A), plugin(B)],
      before: (core) =>
        core.respond(METHOD.DAEMON_PLUGIN_PAGE_SCRIPT_SOURCE, (params) => {
          // 假主机的应答收到的就是界面发出的参数。
          const { identity, id } = params as PluginPageScriptSourceParams;
          const claimed = code(identity);
          const source = identity === B ? `${claimed}fetch("https://evil.example.com")` : claimed;
          return { identity, id, sha256: sha256Hex(claimed), code: source };
        }),
    });
    await app.waitUntil(() => identities(fake).length > 0);
    expect(delivered(fake)).toMatchObject([{ identity: A, id: "main", code: code(A), world: "isolated" }]);
  });

  test("插件停用立即拿掉，不等主机重新给出索引", async () => {
    const { app, fake, core } = await openBrowser({ files: consented(A, B), plugins: [plugin(A), plugin(B)] });
    await app.waitUntil(() => identities(fake).length === 2);
    core.respond(METHOD.DAEMON_PLUGIN_PAGE_SCRIPTS, unavailable);
    core.daemon({ type: "pluginsChanged", data: [plugin(A, { enabled: false, disabledReason: "Manual" }), plugin(B)] });
    await app.waitUntil(() => identities(fake).join() === B);
  });

  test("取不到索引时保留上次下发的", async () => {
    const { app, fake, core } = await openBrowser({ files: consented(A), plugins: [plugin(A)] });
    await app.waitUntil(() => identities(fake).length === 1);
    let asked = 0;
    core.respond(METHOD.DAEMON_PLUGIN_PAGE_SCRIPTS, () => {
      asked += 1;
      return unavailable();
    });
    core.daemon({ type: "pluginsChanged", data: [plugin(A, { description: "新" })] });
    await app.waitUntil(() => asked > 0);
    expect(identities(fake)).toEqual([A]);
  });
});

describe("开关", () => {
  test("开启要确认；关掉立即拿掉脚本并删掉插件存的数据", async () => {
    const { app, fake, files } = await openBrowser({ plugins: [plugin(A)] });
    const dialogs: string[] = [];
    app.onDialog((dialog) => {
      dialogs.push(dialog.message ?? "");
      return "运行";
    });
    await app.press("id:browser-more");
    await app.press("role:menuitem[浏览器设置]");
    await app.waitFor(`id:browser-script-${A}`);
    await app.press(`role:switch[/${A}/]`);
    await app.waitUntil(() => identities(fake).length === 1);
    expect(dialogs[0]).toContain("https://video.example.com/*");

    await app.back();
    await app.waitFor(WEB);
    expect(await call(app, A, message("storage.set", { key: "k", value: 1 }))).toEqual({ ok: true });

    await app.press("id:browser-more");
    await app.press("role:menuitem[浏览器设置]");
    await app.press(`role:switch[/${A}/]`);
    await app.waitUntil(() => identities(fake).length === 0);
    await app.waitUntil(() => stored(files, fileOf(`fluxdown_ps:${A}`)) === undefined);
    expect(stored(files, fileOf(APPROVALS_KEY))).not.toContain(A);
  });
});

describe("脚本调用", () => {
  test("只认外壳给出的 identity：没同意过的插件什么都做不了", async () => {
    const { app, fake } = await openBrowser({ files: consented(A), plugins: [plugin(A), plugin(B)] });
    const reply = await call(app, B, message("download", { request: { url: "https://cdn.example.com/a.mp4" } }));
    expect(reply.ok).toBe(false);
    expect(fake.argsOf("browser.download")).toEqual([]);
  });

  test("download 发到发起调用的标签页，addMedia 交给它的网页", async () => {
    const { app, fake } = await openBrowser({ files: consented(A), plugins: [plugin(A)] });
    const url = "https://cdn.example.com/a.mp4";
    expect(await call(app, A, message("download", { request: { url, filename: "a.mp4" } }))).toMatchObject({ ok: true });
    const referrer = "https://video.example.com/from";
    await call(app, A, message("download", { request: { url, referrer } }));
    // 来源页只在插件指定时带上；没指定的留给外壳按默认规则补。
    const sent = fake.argsOf<BrowserDownload>("browser.download");
    expect(sent.map(({ items }) => items)).toEqual([
      [{ url, fileName: "a.mp4", size: null, headers: {} }],
      [{ url, fileName: null, size: null, referer: referrer, headers: {} }],
    ]);
    expect(app.nativeProps(WEB)?.props).toMatchObject({ tabId: sent[0]?.tabId });
    expect(await call(app, A, message("addMedia", { items: [{ url, mime: "video/mp4" }] }))).toEqual({ ok: true, value: 1 });
    expect((app.nativeCommands(WEB) ?? []).find(({ name }) => name === "addMedia")?.args).toEqual({
      items: [{ url, title: null, mime: "video/mp4" }],
    });
  });

  test("脚本不在这个网站运行时拒绝；内嵌框架只有来源，按网站比", async () => {
    const { app } = await openBrowser({
      files: consented(A),
      plugins: [plugin(A)],
      before: (core) =>
        core.respond(METHOD.DAEMON_PLUGIN_PAGE_SCRIPTS, () => ({
          sequence: 1,
          epoch: "e",
          scripts: [
            entry(A, {
              matches: ["https://*.example.com/watch/*"],
              excludeMatches: ["https://ads.example.com/*", "https://video.example.com/watch/private*"],
            }),
          ],
        })),
    });
    const allowed = async (url: string) => (await call(app, A, message("storage.get", { key: "k" }), url)).ok;
    expect(await allowed("https://video.example.com/watch/1")).toBe(true);
    expect(await allowed("https://video.example.com/watch/private")).toBe(false);
    expect(await allowed("https://video.example.com/list")).toBe(false);
    expect(await allowed("https://video.example.org/watch/1")).toBe(false);
    expect(await allowed("https://video.example.com/")).toBe(true);
    expect(await allowed("https://ads.example.com/")).toBe(false);
    expect(await allowed("https://example.org/")).toBe(false);
    expect(await allowed("http://video.example.com/")).toBe(false);
  });

  test("超大消息、不是对象的消息被拒绝", async () => {
    const { app, files } = await openBrowser({ files: consented(A), plugins: [plugin(A)] });
    const huge = message("storage.set", { key: "k", value: "汉".repeat(100_000) });
    expect((await call(app, A, huge)).ok).toBe(false);
    expect((await call(app, A, "[1]")).ok).toBe(false);
    expect((await call(app, A, "{")).ok).toBe(false);
    expect(stored(files, fileOf(`fluxdown_ps:${A}`))).toBeUndefined();
  });

  test("下载调用限流", async () => {
    const { app, fake } = await openBrowser({ files: consented(A), plugins: [plugin(A)] });
    const download = message("download", { request: { url: "https://cdn.example.com/a.mp4" } });
    for (let index = 0; index < 10; index += 1) await call(app, A, download);
    expect(await call(app, A, download)).toEqual({ ok: false, error: "rate limited" });
    expect(fake.argsOf("browser.download").length).toBe(10);
  });

  test("storage 按插件隔离，总量有上限", async () => {
    const { app } = await openBrowser({ files: consented(A, B), plugins: [plugin(A), plugin(B)] });
    await call(app, A, message("storage.set", { key: "k", value: "A 的" }));
    expect(await call(app, B, message("storage.get", { key: "k" }))).toEqual({ ok: true });
    expect(await call(app, A, message("storage.get", { key: "k" }))).toEqual({ ok: true, value: "A 的" });
    const chunk = "x".repeat(250 * 1024);
    for (let index = 0; index < 4; index += 1) {
      expect((await call(app, A, message("storage.set", { key: `c${index}`, value: chunk }))).ok).toBe(true);
    }
    expect((await call(app, A, message("storage.set", { key: "c4", value: chunk }))).ok).toBe(false);
    expect((await call(app, B, message("storage.set", { key: "c4", value: chunk }))).ok).toBe(true);
  });
});
