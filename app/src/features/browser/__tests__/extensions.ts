// 嗅探规则与插件页面脚本测试的公共部分：真实的浏览器页面，本机主机的应答与手机上的文件由测试给。
import type { App } from "nsh/test";
import { LOCAL_HOST_ID, type BrowserScript, type PrefValues } from "../../../bridge";
import { BridgeError } from "../../../bridge/error";
import type { FakeCore } from "../../../bridge/fake/core";
import { createFakeHost, type FakeHost } from "../../../bridge/fake/host";
import { openFixture, type Shell } from "../../../shell/__tests__/harness";
import { sha256Hex } from "../../../shared/files";
import { METHOD, type PluginDto, type PluginPageScriptSourceParams } from "../../../shared/protocol";
import { inDataDir, MemoryFiles } from "./files";

export const WEB = "id:web-page";
export const PAGE = "https://video.example.com/watch/1";

export const fileOf = (key: string): string => `browser/scripts-${sha256Hex(key)}.json`;
export const RULES_FILE = "browser/rules.json";
export const APPROVALS_KEY = "fluxdown_page_script_approvals";

export const approvals = (...identities: string[]): string =>
  JSON.stringify(
    Object.fromEntries(
      identities.map((identity) => [
        identity,
        { approved: true, approvedAt: 1, token: "t".repeat(64), pluginName: identity },
      ]),
    ),
  );

export const plugin = (identity: string, patch: Partial<PluginDto> = {}): PluginDto => ({
  identity,
  name: identity,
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
    views: [],
    commands: [],
    sniffRules: false,
    archiveRules: false,
    pageScripts: [{ id: "main", title: "按钮", matches: ["https://video.example.com/*"], world: "isolated" }],
  },
  risk: "standard",
  consentPending: [],
  consentPendingHosts: [],
  networkHosts: [],
  ...patch,
});

export const code = (identity: string): string => `console.log(${JSON.stringify(identity)});`;

export const entry = (identity: string, patch: Record<string, unknown> = {}) => ({
  identity,
  pluginName: identity,
  pluginVersion: "1.0.0",
  id: "main",
  title: "按钮",
  matches: ["https://video.example.com/*"],
  excludeMatches: [],
  runAt: "document_end",
  world: "isolated",
  allFrames: false,
  sha256: sha256Hex(code(identity)),
  bytes: code(identity).length,
  ...patch,
});

/** 本机主机上装着的插件与它们的页面脚本。 */
export function installPlugins(core: FakeCore, plugins: readonly PluginDto[]): void {
  core.replace({ ...core.snapshot, daemon: { ...core.snapshot.daemon, plugins: [...plugins] } });
  core.respond(METHOD.DAEMON_PLUGIN_LIST, () => core.snapshot.daemon.plugins);
  core.respond(METHOD.DAEMON_PLUGIN_PAGE_SCRIPTS, () => ({
    sequence: 1,
    epoch: "e",
    scripts: core.snapshot.daemon.plugins.filter((item) => item.enabled).map((item) => entry(item.identity)),
  }));
  core.respond(METHOD.DAEMON_PLUGIN_PAGE_SCRIPT_SOURCE, (params) => {
    // 假主机的应答收到的就是界面发出的参数。
    const { identity, id } = params as PluginPageScriptSourceParams;
    return { identity, id, sha256: sha256Hex(code(identity)), code: code(identity) };
  });
}

export const unavailable = (): never => {
  throw new BridgeError("unavailable", "down");
};

export interface BrowserOptions {
  files?: Record<string, string>;
  prefs?: PrefValues;
  plugins?: readonly PluginDto[];
  /** 本机主机的其余应答，在界面启动之前安排。 */
  before?: (core: FakeCore, fake: FakeHost) => void;
}

export interface BrowserRun extends Shell {
  files: MemoryFiles;
  core: FakeCore;
}

/** 从根页打开一张网页。返回时网页组件已经在。 */
export async function openBrowser({ files: seed, prefs, plugins = [], before }: BrowserOptions = {}): Promise<BrowserRun> {
  const fake = createFakeHost({ params: { prefs: { ...prefs } } });
  const core = fake.core(LOCAL_HOST_ID);
  installPlugins(core, plugins);
  core.respond(METHOD.AGENT_SNIFF_RULES_QUERY, unavailable);
  core.respond(METHOD.DAEMON_PLUGIN_SNIFF_RULES, unavailable);
  before?.(core, fake);
  const files = new MemoryFiles(seed);
  // 这份测试用界面连设置页一起登记了。
  const shell = await openFixture(fake, "../../library/__tests__/fixtures/library.tsx", { modules: files.modules, height: 1800 });
  await shell.app.press("role:button[打开网页]");
  await shell.app.waitFor(WEB);
  return { ...shell, files, core };
}

export const delivered = (fake: FakeHost): BrowserScript[] | undefined =>
  fake.argsOf<{ scripts: BrowserScript[] }>("browser.setScripts").at(-1)?.scripts;

export const identities = (fake: FakeHost): string[] => (delivered(fake) ?? []).map((script) => script.identity);

export const stored = (files: MemoryFiles, path: string): string | undefined => files.contents.get(inDataDir(path));

let calls = 0;

/** 插件脚本发来一次调用，返回界面给它的答复。 */
export async function call(
  app: App,
  identity: string,
  message: unknown,
  url = PAGE,
): Promise<{ ok: boolean; value?: unknown; error?: string }> {
  calls += 1;
  const id = `call-${calls}`;
  await app.nativeEvent(WEB, "scriptCall", {
    id,
    identity,
    url,
    message: typeof message === "string" ? message : JSON.stringify(message),
  });
  let reply: string | undefined;
  await app.waitUntil(() => {
    for (const { name, args } of app.nativeCommands(WEB) ?? []) {
      if (name !== "scriptReply" || typeof args !== "object" || args === null) continue;
      if ("id" in args && args.id === id && "reply" in args && typeof args.reply === "string") reply = args.reply;
    }
    return reply !== undefined;
  });
  return JSON.parse(reply!);
}

/** `fluxdown.*` 的一次调用；`token` 是脚本自报的，外壳的认定说了算。 */
export const bridgeMessage = (op: string, payload: Record<string, unknown> = {}) => ({
  v: 1,
  token: "whatever",
  op,
  ...payload,
});
