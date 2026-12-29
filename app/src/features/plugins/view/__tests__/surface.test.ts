import { type App, describe, expect, test } from "nsh/test";
import type { FakeCore } from "../../../../bridge/fake/core";
import { handleCall } from "../../../../shared/pluginView";
import { METHOD, type PluginDto, type PluginUiPackageDto, type ViewNode } from "../../../../shared/protocol";
import { settle, storeOn } from "../../../../store/__tests__/harness";
import { openScreen } from "../../../group/__tests__/harness";
import { reachable, surfaceBridge } from "../bridgeHost";

const VIEW = "id:plugin-view";

const plugin = (patch: Partial<PluginDto> = {}): PluginDto => ({
  identity: "a@x",
  name: "演示插件",
  version: "1.0.0",
  description: "",
  homepage: "",
  enabled: true,
  devMode: false,
  disabledReason: "None",
  settings: [],
  settingsValues: {},
  permissions: [],
  authSupported: false,
  subscriptionProviderIds: [],
  resolverUrls: [],
  loadStatus: "Loaded",
  loadError: "",
  contributions: {
    views: [{ id: "home", title: "主页", location: "activity", portable: false, nsh: { entry: "ui/main.js", networkHosts: [] } }],
    commands: [],
    sniffRules: false,
    archiveRules: false,
    pageScripts: [],
  },
  risk: "standard",
  consentPending: [],
  consentPendingHosts: [],
  networkHosts: [],
  packageRevision: 7,
  ...patch,
});

const portableView = (): PluginDto =>
  plugin({
    contributions: {
      ...plugin().contributions,
      views: [{ id: "home", title: "主页", location: "activity", portable: true }],
    },
  });

const PACKAGE: PluginUiPackageDto = {
  mode: "app",
  entry: "main.js",
  networkHosts: [],
  privileged: false,
  revision: 7,
  files: [{ path: "main.js", encoding: "utf8", data: "// entry" }],
};

const textTree = (text: string): ViewNode => ({ id: "root", k: "text", p: { text }, c: [] });

function install(core: FakeCore, installed: PluginDto): void {
  const { snapshot } = core;
  core.replace({ ...snapshot, daemon: { ...snapshot.daemon, plugins: [installed] } });
  core.respond(METHOD.DAEMON_PLUGIN_UI_PACKAGE, () => PACKAGE);
  core.respond(METHOD.DAEMON_PLUGIN_AUDIT_RECORD, () => ({ ok: true }));
}

async function openPlugin(installed: PluginDto = plugin(), before?: (core: FakeCore) => void) {
  const screen = await openScreen("./fixtures/surface.tsx", (core) => {
    install(core, installed);
    before?.(core);
  });
  await screen.app.press("role:button[打开插件页]");
  await screen.app.waitUntil(() => screen.app.shows(VIEW));
  return screen;
}

const props = (app: App): { app: string; params: string } => app.nativeProps(VIEW)!.props as { app: string; params: string };
const params = (app: App): { routes: string[]; theme: { revision: number; dark: boolean }; privileged: boolean } =>
  JSON.parse(props(app).params);
// 组件命令的参数在测试类型里是 unknown,按命令名对应 `PluginViewCommands` 的形状。
function commandArgs<T>(app: App, command: "send" | "reply"): T[] {
  return (app.nativeCommands(VIEW) ?? []).filter((entry) => entry.name === command).map((entry) => entry.args as T);
}
const sent = (app: App, name: string): unknown[] =>
  commandArgs<{ name: string; data: unknown }>(app, "send")
    .filter((args) => args.name === name)
    .map((args) => args.data);
const replies = (app: App) => commandArgs<{ id: string; value?: unknown; error?: string }>(app, "reply");

describe("权限与跳转", () => {
  test("没有 desktop 权限的插件调用 fluxdown.call 被拒，请求不发到主机", async () => {
    const { app, fake } = await openPlugin();
    await app.nativeEvent(VIEW, "call", { id: "1", name: "fluxdown.call", data: { method: METHOD.DAEMON_TASK_GET, params: {} } });
    await app.waitUntil(() => replies(app).length === 1);
    expect(replies(app)[0]).toMatchObject({ id: "1", error: "fluxdown.call: requires the desktop permission" });
    expect(fake.argsOf(METHOD.DAEMON_TASK_GET)).toEqual([]);
  });

  test("routes 只含手机上打得开的页；不在其中的 navigate 被忽略", async () => {
    const { app } = await openPlugin();
    expect(params(app).routes).toEqual(["downloads", "rss", "view:home"]);
    const navigate = (target: string) => app.nativeEvent(VIEW, "call", { id: "", name: "fluxdown.navigate", data: { target } });
    await navigate("webhooks");
    await navigate("view:other");
    await app.wait(50);
    expect(app.shows(VIEW)).toBe(true);
    await navigate("rss");
    await app.waitFor("订阅页");
  });
});

describe("可移植视图", () => {
  test("帧序号断档时重取快照，画面换成快照里的内容", async () => {
    const { app, core, fake } = await openPlugin(portableView(), (core) => {
      core.respond(METHOD.DAEMON_PLUGIN_VIEW_OPEN, () => ({ session: "s1", seq: 0, tree: textTree("一") }));
      core.respond(METHOD.DAEMON_PLUGIN_VIEW_SNAPSHOT, () => ({ seq: 5, tree: textTree("五") }));
      core.respond(METHOD.DAEMON_PLUGIN_VIEW_CLOSE, () => ({ ok: true }));
    });
    expect(props(app).app).toBe("portable");
    core.daemon({ type: "pluginViewFrame", data: { session: "s1", seq: 5, ops: [] } });
    await app.waitUntil(() => sent(app, "portable.frame").length === 1);
    expect(fake.argsOf(METHOD.DAEMON_PLUGIN_VIEW_SNAPSHOT)).toEqual([{ session: "s1" }]);
    expect(sent(app, "portable.frame")[0]).toMatchObject({ revision: 2, tree: textTree("五") });
  });
});

describe("生命周期", () => {
  test("主题切换发给界面的版本号递增", async () => {
    const { app } = await openPlugin();
    const first = params(app).theme;
    await app.setColorScheme("dark");
    await app.waitUntil(() => sent(app, "fluxdown.theme").length === 1);
    await app.setColorScheme("light");
    await app.waitUntil(() => sent(app, "fluxdown.theme").length === 2);
    const [dark, light] = sent(app, "fluxdown.theme") as { revision: number; dark: boolean }[];
    expect(first.dark).toBe(false);
    expect(dark!.dark).toBe(true);
    expect(dark!.revision).toBeGreaterThan(first.revision);
    expect(light!.revision).toBeGreaterThan(dark!.revision);
  });

  test("包落过盘后再打开不重复取包与写盘", async () => {
    const { app, fake } = await openPlugin();
    const key = props(app).app;
    await app.back();
    await app.waitFor("打开插件页");
    await app.press("role:button[打开插件页]");
    await app.waitUntil(() => app.shows(VIEW));
    expect(props(app).app).toBe(key);
    expect(fake.argsOf("plugins.stage").length).toBe(1);
    expect(fake.argsOf(METHOD.DAEMON_PLUGIN_UI_PACKAGE).length).toBe(1);
  });

  test("断线后保留画面并写明正在重连", async () => {
    const { app, core, until } = await openPlugin();
    core.disconnect();
    await until("正在重连");
    expect(app.shows(VIEW)).toBe(true);
  });

  test("插件停用后停掉界面并写明原因", async () => {
    const { app, core, until } = await openPlugin();
    core.daemon({ type: "pluginsChanged", data: [plugin({ enabled: false, disabledReason: "Manual" })] });
    await until("已禁用");
    expect(app.shows(VIEW)).toBe(false);
  });
});

test("换过主机后，旧界面的调用不发到新主机", async () => {
  const { session, fake } = storeOn();
  await session.start();
  const own = session.current();
  const bridge = surfaceBridge(
    {
      identity: "a@x",
      privileged: true,
      routes: [],
      rpc: own.rpc,
      blocked: () => (reachable(() => session.current(), own) ? null : "离线"),
    },
    { toast: () => {}, close: null, navigate: () => {}, openUrl: () => {}, copy: () => {} },
  );
  await session.switchTo("nas");
  await settle();
  const failed = await handleCall(bridge, "fluxdown.call", { method: METHOD.DAEMON_TASK_GET, params: {} }).catch(
    (error: Error) => error.message,
  );
  expect(failed).toBe("离线");
  expect(fake.argsOf(METHOD.DAEMON_TASK_GET)).toEqual([]);
});
