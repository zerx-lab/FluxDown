// 已安装插件：待授权先授权、设置校验与主机拒绝、卸载清掉手机缓存、登录轮询随页面停、离线禁用。
import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../../bridge";
import { createFakeHost, type FakeHost } from "../../../../bridge/fake/host";
import type { PluginDto, SettingFieldDto } from "../../../../shared/protocol";
import { openFixture, type ScreenOptions } from "../../../../shell/__tests__/harness";

const ID = "a@video";

const field = (patch: Partial<SettingFieldDto>): SettingFieldDto =>
  ({
    key: "k",
    title: "项",
    description: "",
    type: "string",
    widget: "text",
    options: [],
    default: null,
    required: false,
    min: null,
    max: null,
    pattern: null,
    helperScript: null,
    helperLabel: null,
    ...patch,
  }) as SettingFieldDto;

const plugin = (patch: Partial<PluginDto> = {}): PluginDto =>
  ({
    identity: ID,
    name: "视频解析",
    version: "1.0.0",
    description: "解析视频页面里的直链",
    homepage: "",
    enabled: true,
    devMode: false,
    disabledReason: "None",
    settings: [],
    settingsValues: {},
    permissions: ["tasks"],
    authSupported: false,
    loadStatus: "Loaded",
    loadError: "",
    contributions: { views: [], commands: [], pageScripts: [], sniffRules: false, archiveRules: false },
    resolverUrlConflicts: [],
    risk: "elevated",
    consentPending: [],
    consentPendingHosts: [],
    networkHosts: ["a.example"],
    source: "",
    origin: "market",
    ...patch,
  }) as unknown as PluginDto;

const pageView = { id: "main", title: "面板", location: "activity" };

const actionOf = (params: unknown): string =>
  typeof params === "object" && params !== null && "action" in params ? String(params.action) : "";

interface Options {
  plugins?: PluginDto[];
  auth?: (action: string) => unknown;
  before?: (fake: FakeHost) => void;
  screen?: ScreenOptions;
}

async function openPlugins({ plugins = [plugin()], auth, before, screen }: Options = {}) {
  const fake = createFakeHost({ currentId: "nas" });
  const core = fake.core("nas");
  core.hello.capabilities.push("daemon.plugins");
  core.respond("daemon.plugin.list", () => core.snapshot.daemon.plugins);
  core.respond("daemon.plugin.siteDefaults", () => []);
  core.respond("daemon.plugin.marketList", () => []);
  core.respond("daemon.plugin.updateSettings", () => ({ ok: true }));
  core.respond("daemon.plugin.consent", () => ({ ok: true }));
  core.respond("daemon.plugin.uninstall", () => ({ ok: true }));
  core.respond("daemon.plugin.setEnabled", () => ({ ok: true }));
  core.respond("daemon.plugin.auth", (params) => auth?.(actionOf(params)) ?? { status: "", sessionId: "" });
  core.respond("agent.pluginFavorite.list", () => ({ counts: {}, mine: [] }));
  core.respond("agent.privatePlugin.list", () => ({ signedIn: false, entries: [] }));
  core.daemon({ type: "pluginsChanged", data: plugins });
  before?.(fake);
  const shell = await openFixture(fake, "./fixtures/manage.tsx", { height: 4000, ...screen });
  await shell.app.press("打开插件");
  return {
    ...shell,
    core,
    calls: (name: string) => fake.argsOf<Record<string, unknown>>(name),
    openPlugin: () => shell.app.press(`id:plugin-row-${ID}`),
  };
}

describe("状态与授权", () => {
  test("待授权的插件给授权而不是打开，授权提交它请求的全部能力", async () => {
    const { app, calls, openPlugin } = await openPlugins({
      plugins: [plugin({ consentPending: ["tasks"], contributions: { views: [pageView], commands: [], pageScripts: [], sniffRules: false, archiveRules: false } as never })],
    });
    await openPlugin();
    expect(app.shows("id:plugin-authorize")).toBe(true);
    expect(app.shows("id:plugin-open")).toBe(false);
    await app.press("id:plugin-authorize");
    await app.press("id:plugin-consent-grant");
    await app.waitUntil(() => calls("daemon.plugin.consent").length === 1);
    expect(calls("daemon.plugin.consent")[0]).toEqual({ identity: ID, permissions: ["tasks"], networkHosts: ["a.example"] });
  });

  test("刚装好时插件列表晚到：授权面板不会自己关掉，授权之后才关", async () => {
    const { app, core, calls } = await openPlugins({ plugins: [] });
    await app.host.send("test.consent", ID);
    await app.waitFor("id:plugin-consent-grant");
    expect(app.accessibility("id:plugin-consent-grant")?.disabled).toBe(true);
    core.daemon({ type: "pluginsChanged", data: [plugin({ consentPending: ["tasks"] })] });
    await app.waitUntil(() => app.accessibility("id:plugin-consent-grant")?.disabled !== true);
    await app.press("id:plugin-consent-grant");
    await app.waitUntil(() => calls("daemon.plugin.consent").length === 1);
    core.daemon({ type: "pluginsChanged", data: [plugin()] });
    await app.waitFor("id:plugin-consent-grant", { state: "gone" });
  });

  test("可用插件的页面视图给打开", async () => {
    const { app, openPlugin } = await openPlugins({
      plugins: [plugin({ contributions: { views: [pageView], commands: [], pageScripts: [], sniffRules: false, archiveRules: false } as never })],
    });
    await openPlugin();
    expect(app.shows("id:plugin-open")).toBe(true);
    expect(app.shows("id:plugin-authorize")).toBe(false);
  });
});

describe("没有界面的插件", () => {
  const command = { id: "refresh", title: "刷新", palette: true, taskMenu: false };
  const contributions = (views: unknown[]) =>
    ({ views, commands: [command], pageScripts: [], sniffRules: false, archiveRules: false }) as unknown as PluginDto["contributions"];

  test("命令列在插件页，点了就执行，失败时写明原因", async () => {
    const { app, calls, says, openPlugin } = await openPlugins({
      plugins: [plugin({ contributions: contributions([]) })],
      before: (fake) =>
        fake.core("nas").respond("daemon.plugin.command", () => {
          throw new BridgeError("invalidArgument", "invalid argument", {
            retryable: false,
            pluginDetail: { kind: "scriptError", message: "链接已过期" },
          });
        }),
    });
    await openPlugin();
    await app.press("id:plugin-command-refresh");
    await app.waitUntil(() => calls("daemon.plugin.command").length === 1);
    expect(calls("daemon.plugin.command")).toEqual([{ identity: ID, command: "refresh", taskIds: [] }]);
    await app.waitUntil(() => says("链接已过期"));
  });

  test("命令没回来之前再点不会执行第二次，成功后有提示", async () => {
    let release = () => {};
    const { app, calls, says, openPlugin } = await openPlugins({
      plugins: [plugin({ contributions: contributions([]) })],
      before: (fake) => {
        fake.core("nas").respond("daemon.plugin.command", () => ({ ok: true }));
        release = fake.hold("daemon.plugin.command");
      },
    });
    await openPlugin();
    await app.press("id:plugin-command-refresh");
    await app.waitUntil(() => calls("daemon.plugin.command").length === 1);
    await app.press("id:plugin-command-refresh").catch(() => {});
    release();
    await app.waitUntil(() => says("已执行「刷新」"));
    expect(calls("daemon.plugin.command")).toHaveLength(1);
  });

  test("有界面时不重复列出", async () => {
    const { app, openPlugin } = await openPlugins({ plugins: [plugin({ contributions: contributions([pageView]) })] });
    await openPlugin();
    await app.waitFor("id:plugin-open");
    expect(app.shows("id:plugin-command-refresh")).toBe(false);
  });

  test("清单读不出来时不显示空的版本号", async () => {
    const { app, openPlugin } = await openPlugins({ plugins: [plugin({ version: "", loadStatus: "Failed" })] });
    await openPlugin();
    await app.waitFor("id:plugin-summary");
    expect(app.texts()).not.toContain("v");
  });
});

describe("声明式设置", () => {
  const number = field({ key: "n", title: "并发", widget: "number", type: "number", min: 1, max: 8 });
  const toggle = field({ key: "t", title: "高清", widget: "toggle", type: "boolean" });

  test("超出范围的值不提交，原因写在该项下", async () => {
    const { app, calls, says, openPlugin } = await openPlugins({ plugins: [plugin({ settings: [number], settingsValues: { n: "4" } })] });
    await openPlugin();
    await app.clear("id:setting-n");
    await app.type("id:setting-n", "20");
    await app.submit("id:setting-n");
    await app.waitUntil(() => says("不能大于 8"));
    expect(calls("daemon.plugin.updateSettings")).toHaveLength(0);
  });

  test("主机拒绝时开关恢复原值并显示原因", async () => {
    const { app, fake, says, openPlugin } = await openPlugins({ plugins: [plugin({ settings: [toggle], settingsValues: { t: "false" } })] });
    fake.fail("daemon.plugin.updateSettings", new BridgeError("invalidArgument", "no", { field: "t" }));
    await openPlugin();
    await app.press("id:setting-t");
    await app.waitUntil(() => says("保存失败：这项内容没有被接受"));
    await app.waitUntil(() => app.accessibility("id:setting-t")?.checked === "false");
  });
});

describe("卸载", () => {
  test("确认框写明主机，卸载后清掉这台主机上该插件的缓存", async () => {
    const { app, calls, openPlugin } = await openPlugins();
    await openPlugin();
    const asked: string[] = [];
    app.onDialog((dialog) => {
      asked.push(`${dialog.title} ${dialog.message ?? ""}`);
      return "卸载";
    });
    await app.press("id:plugin-uninstall");
    await app.waitUntil(() => calls("plugins.forget").length === 1);
    expect(calls("daemon.plugin.uninstall")).toEqual([{ identity: ID }]);
    expect(calls("plugins.forget")).toEqual([{ scopes: [`nas/${ID}`] }]);
    expect(asked[0]).toContain("书房");
  });
});

describe("平台登录", () => {
  test("扫码期间自动轮询，离开页面后停止并取消会话", async () => {
    const pending = { status: "pending", sessionId: "s1", authRef: "", challenge: "https://a.example/qr", challengeType: "qrcode", message: null };
    const { app, calls, openPlugin } = await openPlugins({
      plugins: [plugin({ authSupported: true })],
      auth: (action) => (action === "status" ? { status: "", sessionId: "" } : pending),
      screen: { clock: {} },
    });
    const actions = (name: string) => calls("daemon.plugin.auth").filter((call) => call.action === name);
    await openPlugin();
    await app.press("id:plugin-login-begin");
    await app.wait(4500);
    expect(actions("poll").length).toBeGreaterThanOrEqual(2);
    await app.back();
    await app.wait(500);
    const polled = actions("poll").length;
    await app.wait(8000);
    expect(actions("poll").length).toBe(polled);
    expect(actions("cancel")).toHaveLength(1);
  });

  test("扫码期间一次查询失败不中断登录：接着查到成功；注销先确认", async () => {
    const pending = { status: "pending", sessionId: "s1", authRef: "", challenge: "https://a.example/qr", challengeType: "qrcode", message: null };
    let polls = 0;
    const { app, calls, says, openPlugin } = await openPlugins({
      plugins: [plugin({ authSupported: true })],
      auth: (action) => {
        if (action === "status") return { status: "", sessionId: "" };
        if (action !== "poll") return pending;
        polls += 1;
        if (polls === 1) throw new BridgeError("unavailable", "connection reset", { retryable: true });
        return { status: "success", sessionId: "", authRef: "r1", message: null };
      },
      screen: { clock: {} },
    });
    await openPlugin();
    await app.press("id:plugin-login-begin");
    await app.wait(2500);
    expect(says("没查到登录状态")).toBe(true);
    expect(app.shows("id:plugin-login-begin")).toBe(false);
    await app.wait(2500);
    await app.press("id:plugin-logout");
    await app.waitUntil(() => app.dialogs().length === 1);
    expect(app.dialogs()[0]?.title).toContain("视频解析");
    expect(calls("daemon.plugin.auth").filter((call) => call.action === "logout")).toEqual([]);
  });

  test("查询被插件拒绝：停止轮询，可以重新开始登录", async () => {
    const pending = { status: "pending", sessionId: "s1", authRef: "", challenge: "https://a.example/qr", challengeType: "qrcode", message: null };
    const { app, calls, says, openPlugin } = await openPlugins({
      plugins: [plugin({ authSupported: true })],
      auth: (action) => {
        if (action === "status") return { status: "", sessionId: "" };
        if (action !== "poll") return pending;
        throw new BridgeError("invalidArgument", "invalid argument", {
          retryable: false,
          pluginDetail: { kind: "scriptError", message: "会话已失效" },
        });
      },
      screen: { clock: {} },
    });
    const polls = () => calls("daemon.plugin.auth").filter((call) => call.action === "poll");
    await openPlugin();
    await app.press("id:plugin-login-begin");
    await app.wait(2500);
    expect(says("会话已失效")).toBe(true);
    expect(app.shows("id:plugin-login-begin")).toBe(true);
    await app.wait(8000);
    expect(polls()).toHaveLength(1);
  });

  test("等待扫码时站点锁住，查询与取消都发给开始登录时的站点；验证码仍可输入", async () => {
    const pending = { status: "pending", sessionId: "s1", authRef: "", challenge: "https://a.example/qr", challengeType: "qrcode", message: null };
    const { app, calls, openPlugin } = await openPlugins({
      plugins: [plugin({ authSupported: true })],
      auth: (action) => (action === "status" ? { status: "", sessionId: "" } : pending),
      screen: { clock: {} },
    });
    const sent = (name: string) => calls("daemon.plugin.auth").filter((call) => call.action === name);
    await openPlugin();
    await app.type("id:plugin-login-site", "https://a.example");
    await app.press("id:plugin-login-begin");
    await app.waitFor("id:plugin-login-input");
    await app.type("id:plugin-login-site", "/other").catch(() => {});
    await app.type("id:plugin-login-input", "1234");
    await app.wait(2500);
    expect(sent("poll").at(-1)).toMatchObject({ site: "https://a.example", input: "1234" });
    await app.back();
    await app.waitUntil(() => sent("cancel").length === 1);
    expect(sent("cancel")[0]).toMatchObject({ site: "https://a.example" });
  });
});

test("开始登录后没等到应答就离开，会话仍会取消", async () => {
  const pending = { status: "pending", sessionId: "s1", authRef: "", challenge: "https://a.example/qr", challengeType: "qrcode", message: null };
  let answer = () => {};
  const { app, calls, openPlugin } = await openPlugins({
    plugins: [plugin({ authSupported: true })],
    auth: (action) =>
      action === "begin" ? new Promise((resolve) => (answer = () => resolve(pending))) : { status: "", sessionId: "" },
  });
  const cancelled = () => calls("daemon.plugin.auth").filter((call) => call.action === "cancel");
  await openPlugin();
  await app.press("id:plugin-login-begin");
  await app.waitUntil(() => calls("daemon.plugin.auth").some((call) => call.action === "begin"));
  await app.back();
  await app.waitUntil(() => !app.shows("id:plugin-login-begin"));
  expect(cancelled()).toEqual([]);
  answer();
  await app.waitUntil(() => cancelled().length === 1);
  expect(cancelled()[0]).toMatchObject({ sessionId: "s1" });
});

describe("操作记录", () => {
  test("从插件页打开时只列这个插件的记录", async () => {
    const entry = { id: 1, atMs: 1_766_000_000_000, identity: ID, origin: "daemon", action: "net.request", target: "https://a.example", outcome: "denied", detail: "" };
    const { app, calls, says, openPlugin } = await openPlugins({
      before: (fake) => fake.core("nas").respond("daemon.plugin.audit.list", () => ({ entries: [entry] })),
    });
    await openPlugin();
    await app.press("id:plugin-activity");
    await app.waitUntil(() => says("net.request · denied"));
    expect(calls("daemon.plugin.audit.list")[0]).toEqual({ identity: ID, limit: 100 });
  });
});

describe("离线", () => {
  test("断线后授权、启停与卸载都不能按", async () => {
    const { app, core, openPlugin } = await openPlugins({ plugins: [plugin({ consentPending: ["tasks"] })] });
    await openPlugin();
    core.disconnect();
    await app.waitUntil(() => app.accessibility("id:plugin-uninstall")?.disabled === true);
    expect(app.accessibility("id:plugin-authorize")?.disabled).toBe(true);
  });
});
