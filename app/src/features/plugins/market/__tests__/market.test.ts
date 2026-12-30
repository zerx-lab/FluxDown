// 插件市场与外部组件：授权确认只在有新增权限时出现、安装不重发、结果属于发起时的主机、装不了的不给按钮。
import { describe, expect, test } from "nsh/test";
import { BridgeError } from "../../../../bridge";
import type { FakeCore } from "../../../../bridge/fake/core";
import { createFakeHost, type FakeHost } from "../../../../bridge/fake/host";
import type { ComponentStatus, MarketEntryDto, PluginDto } from "../../../../shared/protocol";
import { openFixture, type ScreenOptions } from "../../../../shell/__tests__/harness";

const ID = "a@video";

const entry = (patch: Partial<MarketEntryDto> = {}): MarketEntryDto => ({
  pluginId: ID,
  version: "1.1.0",
  sequence: 2,
  contentHash: "",
  minAppVersion: "",
  name: "视频解析",
  description: "解析视频页面里的直链",
  author: "甲",
  homepage: "",
  mirrors: [],
  publishTime: "2026-12-01T00:00:00Z",
  yanked: "none",
  tags: [],
  permissions: ["tasks"],
  networkHosts: ["a.example"],
  ...patch,
});

const installed = {
  identity: ID,
  name: "视频解析",
  version: "1.0.0",
  permissions: ["tasks"],
  networkHosts: ["a.example"],
  consentPending: [],
  consentPendingHosts: [],
  source: "market",
  devMode: false,
  enabled: true,
  resolverUrlConflicts: [],
  contributions: { views: [], commands: [], pageScripts: [], sniffRules: false, archiveRules: false },
} as unknown as PluginDto;

interface Options {
  page: "pluginMarket" | "pluginComponents";
  hostId?: string;
  market?: MarketEntryDto[];
  plugins?: PluginDto[];
  component?: ComponentStatus;
  before?: (fake: FakeHost) => void;
  screen?: ScreenOptions;
}

function prepare(core: FakeCore, { market = [entry()], plugins = [], component }: Options): void {
  core.hello.capabilities.push("daemon.plugins", "daemon.components");
  core.respond("daemon.plugin.marketList", () => market);
  core.respond("daemon.plugin.list", () => core.snapshot.daemon.plugins);
  core.respond("daemon.plugin.marketInstall", () => ({ identity: ID, missingComponents: [] }));
  core.respond("daemon.plugin.siteDefaults", () => []);
  core.respond("daemon.component.listVersions", () => ({ versions: ["7.1", "7.0"], latestStable: "7.1" }));
  core.respond("daemon.component.install", () => ({ ok: true }));
  core.respond("agent.pluginFavorite.list", () => ({ counts: {}, mine: [] }));
  core.respond("agent.privatePlugin.list", () => ({ signedIn: false, entries: [] }));
  core.daemon({ type: "pluginsChanged", data: plugins });
  if (component) {
    core.daemon({
      type: "componentsChanged",
      data: [
        { component: "ffmpeg", status: component },
        { component: "ytdlp", status: component },
      ],
    });
  }
}

async function openMarket(options: Options) {
  const { page, hostId = "nas", before, screen } = options;
  const fake = createFakeHost({ currentId: hostId });
  prepare(fake.core(hostId), options);
  before?.(fake);
  const shell = await openFixture(fake, "./fixtures/market.tsx", { height: 4000, ...screen });
  await shell.app.press(`打开 ${page}`);
  return { ...shell, core: fake.core(hostId), installs: () => fake.argsOf("daemon.plugin.marketInstall") };
}

describe("授权确认", () => {
  test("更新没有新增权限时直接装，不弹确认", async () => {
    const { app, installs } = await openMarket({ page: "pluginMarket", plugins: [installed] });
    await app.press(`id:market-action-${ID}`);
    await app.waitUntil(() => installs().length === 1);
    expect(installs()[0]).toEqual({ pluginId: ID, version: "1.1.0" });
    expect(app.shows("id:market-sheet")).toBe(false);
  });

  test("有新增时只列新增的权限与网站，同意后才装", async () => {
    const { app, installs } = await openMarket({
      page: "pluginMarket",
      plugins: [installed],
      market: [entry({ permissions: ["tasks", "auth"], networkHosts: ["a.example", "b.example"] })],
    });
    await app.press(`id:market-action-${ID}`);
    await app.waitFor("id:market-consent");
    expect(app.shows("id:plugin-permission-auth")).toBe(true);
    expect(app.shows("id:plugin-permission-tasks")).toBe(false);
    expect(app.shows("b.example")).toBe(true);
    expect(app.shows("a.example")).toBe(false);
    expect(installs()).toEqual([]);
    await app.press("id:market-confirm");
    await app.waitUntil(() => installs().length === 1);
  });

  for (const matches of [[], ["https://a.example/*"]]) {
    test(`装好才知道要在 ${matches.length} 个网站运行脚本时，${matches.length === 0 ? "直接" : "不代为"}授权`, async () => {
      const pending = {
        ...installed,
        consentPending: ["tasks"],
        consentPendingHosts: ["a.example"],
        contributions: { ...installed.contributions, pageScripts: matches.length === 0 ? [] : [{ id: "page", matches }] },
      } as unknown as PluginDto;
      const { app, fake } = await openMarket({
        page: "pluginMarket",
        before: (host) => {
          host.core("nas").respond("daemon.plugin.list", () => [pending]);
          host.core("nas").respond("daemon.plugin.consent", () => null);
        },
      });
      await app.press(`id:market-action-${ID}`);
      await app.press("id:market-primary");
      await app.waitUntil(() => fake.argsOf("daemon.plugin.siteDefaults").length > 0);
      expect(fake.argsOf("daemon.plugin.consent")).toHaveLength(matches.length === 0 ? 1 : 0);
    });
  }
});

describe("安装", () => {
  test("装的途中重复点按只发一次", async () => {
    let release = () => {};
    const { app, installs } = await openMarket({
      page: "pluginMarket",
      before: (fake) => {
        release = fake.hold("daemon.plugin.marketInstall");
      },
    });
    await app.press(`id:market-action-${ID}`);
    await app.press("id:market-primary");
    await app.press("id:market-primary").catch(() => {});
    await app.waitFor("安装中…");
    release();
    await app.waitUntil(() => installs().length >= 1);
    await app.waitFor("id:market-sheet", { state: "gone" });
    expect(installs()).toHaveLength(1);
  });

  test("装的途中换主机，结果不写到新主机的页面", async () => {
    let release = () => {};
    const { app, fake, installs, says } = await openMarket({
      page: "pluginMarket",
      plugins: [installed],
      before: (host) => {
        release = host.hold("daemon.plugin.marketInstall");
        // 样例里「工作站」默认连不上。
        host.heal("session.open:desk");
        prepare(host.core("desk"), { page: "pluginMarket" });
        host.core("nas").respond("daemon.plugin.marketInstall", () => {
          throw new BridgeError("ioError", "disk full");
        });
      },
    });
    await app.press(`id:market-action-${ID}`);
    await app.back();
    await app.press("换到工作站");
    await app.waitUntil(() => fake.sessions("desk") > 0);
    await app.press("打开 pluginMarket");
    await app.waitFor("插件安装在工作站上");
    release();
    // 提示写明是哪一台失败的；新主机的那一项照旧可装，没有失败原因。
    await app.waitUntil(() => says("书房 NAS · 视频解析"));
    expect(installs()).toHaveLength(1);
    expect(app.shows(`id:market-action-${ID}`)).toBe(true);
    expect(app.texts().filter((text) => text.includes("更新失败") && !text.includes("书房 NAS"))).toEqual([]);
  });

  test("版本门槛不满足时写明需要的版本，不能装", async () => {
    const { app, installs, says } = await openMarket({ page: "pluginMarket", market: [entry({ minAppVersion: "9.0.0" })] });
    await app.waitFor(`id:market-${ID}`);
    expect(says("需要升级 FluxDown 到 9.0.0")).toBe(true);
    expect(app.shows(`id:market-action-${ID}`)).toBe(false);
    await app.press(`id:market-${ID}`);
    await app.waitFor("id:market-blocked");
    expect(app.shows("id:market-primary")).toBe(false);
    await app.press("id:market-blocked").catch(() => {});
    expect(installs()).toEqual([]);
  });
});

const status = (patch: Partial<ComponentStatus>): ComponentStatus => ({
  source: "none",
  path: "",
  version: "",
  managedVersion: "",
  systemPath: "",
  managedSupported: true,
  ...patch,
});

describe("外部组件", () => {
  test("主机说装不了时写明原因，没有安装按钮", async () => {
    const { app, says } = await openMarket({
      page: "pluginComponents",
      hostId: "local",
      component: status({ managedSupported: false }),
    });
    await app.waitFor("id:component-unsupported-ffmpeg");
    expect(says("这台手机的系统不允许运行它")).toBe(true);
    expect(app.shows("id:component-install-ffmpeg")).toBe(false);
    expect(app.shows("id:component-install-ytdlp")).toBe(false);
  });

  test("能装时按主机推送的进度显示，结束后收起", async () => {
    let release = () => {};
    const { app, fake, core, says } = await openMarket({
      page: "pluginComponents",
      component: status({}),
      before: (host) => {
        release = host.hold("daemon.component.install");
      },
    });
    await app.waitFor("v7.1");
    await app.press("id:component-install-ffmpeg");
    core.daemon({
      type: "engine",
      data: { type: "componentProgress", component: "ffmpeg", downloadedBytes: 1048576, totalBytes: 4194304 },
    });
    await app.waitUntil(() => says("1.0\u00a0MB / 4.0\u00a0MB"));
    release();
    await app.waitFor("id:component-progress-ffmpeg", { state: "gone" });
    expect(fake.argsOf("daemon.component.install")).toEqual([{ component: "ffmpeg", version: "7.1" }]);
  });
});