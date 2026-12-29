// 主机设置测试的公共部分：同步键的写入像真实 agent 一样落到下载配置里。
import { BridgeError, type DirectoryCheck } from "../../../../bridge";
import { createFakeHost, type FakeHost } from "../../../../bridge/fake/host";
import type { JsonValue, PreferencesPatchParams } from "../../../../shared/protocol";
import { DAEMON_SYNC_KEYS, type ProxyRule } from "../../../../shared/settings";
import { openFixture, pressScrolling, type ScreenOptions, type Shell } from "../../../../shell/__tests__/harness";

export interface HostOptions {
  page: string;
  hostId?: string;
  config?: Record<string, string>;
  preferences?: Record<string, JsonValue>;
  /** 手机目录的检查结果；给错误则检查失败。 */
  directory?: DirectoryCheck | BridgeError;
  screen?: ScreenOptions;
  /** 主机的协议版本；默认与应用相同。 */
  protocolVersion?: number;
}

const KEY_OF = new Map(Object.entries(DAEMON_SYNC_KEYS).map(([key, name]) => [name as string, key]));

/** 主机把同步键的写入落到下载配置里，与真实 agent 一致。 */
export function setConfig(fake: FakeHost, hostId: string, values: Record<string, string>): void {
  const core = fake.core(hostId);
  const { config } = core.snapshot.daemon;
  core.daemon({ type: "configChanged", data: { revision: config.revision + 1, values: { ...config.values, ...values } } });
}

export function setPreferences(fake: FakeHost, hostId: string, values: Record<string, JsonValue>): number {
  const core = fake.core(hostId);
  const { preferences } = core.snapshot;
  const revision = preferences.revision + 1;
  core.push({ type: "preferencesChanged", data: { revision, values: { ...preferences.values, ...values } } });
  return revision;
}

/** 打开假主机上的一页设置。 */
export async function openHost({ page, hostId = "local", config, preferences, directory, screen, protocolVersion }: HostOptions) {
  const fake = createFakeHost({ currentId: hostId });
  const core = fake.core(hostId);
  core.respond("agent.preferences.patch", (params) => {
    const own: Record<string, JsonValue> = {};
    const daemon: Record<string, string> = {};
    for (const [name, value] of Object.entries((params as PreferencesPatchParams).values)) {
      const key = KEY_OF.get(name);
      if (key === undefined) own[name] = value as JsonValue;
      else daemon[key] = String(value);
    }
    if (Object.keys(daemon).length > 0) setConfig(fake, hostId, daemon);
    return { ok: true, revision: setPreferences(fake, hostId, own) };
  });
  if (protocolVersion !== undefined) core.hello.protocolVersion = protocolVersion;
  if (config) setConfig(fake, hostId, config);
  if (preferences) setPreferences(fake, hostId, preferences);
  if (directory instanceof BridgeError) fake.fail("files.checkDirectory", directory, Number.POSITIVE_INFINITY);
  else if (directory) fake.handlers["files.checkDirectory"] = () => Promise.resolve(directory);
  const shell = await openFixture(fake, "./fixtures/host.tsx", { height: 4000, ...screen });
  await pressScrolling(shell.app, `打开 ${page}`);
  return {
    ...shell,
    config: () => core.snapshot.daemon.config.values,
    preferences: () => core.snapshot.preferences.values,
  };
}

/** 清空后重新输入并按回车。 */
export async function retype({ app }: Pick<Shell, "app">, selector: string, text: string): Promise<void> {
  await app.waitFor(selector);
  await app.clear(selector);
  if (text !== "") await app.type(selector, text);
  await app.submit(selector);
}

export const rule = (patch: Partial<ProxyRule> & { id: string }): ProxyRule => ({
  enabled: true,
  name: "",
  match: "domain",
  pattern: `${patch.id}.example`,
  action: "direct",
  proxy: "",
  ...patch,
});
