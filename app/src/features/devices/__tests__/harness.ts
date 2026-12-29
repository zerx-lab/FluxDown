// 设备域测试的公共部分：真实壳层与真实 store；每台主机的引擎都能应答延迟、互联与更新。
import type { Dialog, LayoutTreeNode } from "nsh/test";
import { LOCAL_HOST_ID, type PrefValues } from "../../../bridge";
import type { FakeCore } from "../../../bridge/fake/core";
import { createFakeHost, type FakeHost, type FakeHostOverrides, SAMPLE_HOSTS } from "../../../bridge/fake/host";
import type { AgentSnapshot, UpdateStatusDto } from "../../../shared/protocol";
import { openFixture, type ScreenOptions, type Shell } from "../../../shell/__tests__/harness";

export const KEY = "s3cret-key";
const MIB = 1024 * 1024;

export interface OpenOptions extends FakeHostOverrides {
  open?: ScreenOptions;
  prefs?: PrefValues;
  before?: (fake: FakeHost) => void;
}

/** 时间由测试推进：`app.clock.runFor(ms)`。 */
export async function openDevices({ open, prefs, before, ...overrides }: OpenOptions = {}): Promise<Shell> {
  const fake = createFakeHost({ ...overrides, params: { ...overrides.params, ...(prefs === undefined ? {} : { prefs }) } });
  for (const id of [LOCAL_HOST_ID, ...(overrides.hosts ?? SAMPLE_HOSTS).map((host) => host.id)]) {
    const core = fake.core(id);
    core.respond("system.ping", () => ({ ok: true }));
    core.respond("agent.link.discovery.set", () => ({ ok: true }));
    core.respond("agent.link.refresh", () => core.snapshot.linkedDevices);
    core.respond("agent.device.list", () => core.snapshot.cloudDevices);
  }
  before?.(fake);
  return openFixture(fake, "./fixtures/devices.tsx", { height: 1800, clock: {}, ...open });
}

export const setAgent = (core: FakeCore, patch: Partial<AgentSnapshot>): void => core.replace({ ...core.snapshot, ...patch });

export function setUpdate(core: FakeCore, patch: Partial<UpdateStatusDto>): UpdateStatusDto {
  const data = { ...core.snapshot.update, ...patch };
  core.push({ type: "updateChanged", data });
  return data;
}

/** 这台主机检查得到 v0.10.0，可以下载、安装与取消。 */
export function updatable(core: FakeCore, found: Partial<UpdateStatusDto> = {}): void {
  core.respond("agent.update.check", () =>
    setUpdate(core, {
      phase: "available",
      hasUpdate: true,
      latestVersion: "0.10.0",
      assetSize: 80 * MIB,
      checkedAtMs: Date.now(),
      ...found,
    }),
  );
  core.respond("agent.update.install", () => setUpdate(core, { phase: "downloading", installPending: true }));
  core.respond("agent.update.cancel", () => setUpdate(core, { phase: "available", installPending: false, downloadedBytes: 0 }));
}

/** 主机重启后重新连上，此时运行的是 `version`。 */
export function restarted(core: FakeCore, version: string): void {
  Object.assign(core.hello, { serviceVersion: version, instanceId: `${core.hello.instanceId}-again` });
  setAgent(core, {
    update: {
      ...core.snapshot.update,
      phase: "idle",
      currentVersion: version,
      hasUpdate: false,
      installPending: false,
      downloadedBytes: 0,
    },
  });
}

/** 这台主机被打开过几次会话。 */
export const opens = (fake: FakeHost, hostId: string): number =>
  fake.argsOf<{ hostId: string }>("session.open").filter((args) => args.hostId === hostId).length;

/** 确认框一出现就按 `button`，返回出现过的确认框。 */
export function answer({ app }: Shell, button: string): Dialog[] {
  const dialogs: Dialog[] = [];
  app.onDialog((dialog) => {
    dialogs.push(dialog);
    return button;
  });
  return dialogs;
}

/** 左右超出窗口的内容；画过右缘再由容器裁齐的发丝线除外。 */
export function overflowing({ app }: Shell, width: number): string[] {
  const found: string[] = [];
  const walk = (nodes: readonly LayoutTreeNode[], path: string) => {
    for (const node of nodes) {
      if (node.hidden) continue;
      const here = `${path}/${node.testID ?? node.type}`;
      const { x, width: size, height } = node.frame;
      if (size > 0 && height > 1 && (x < -0.5 || x + size > width + 0.5)) found.push(`${here} ${x}+${size}`);
      else walk(node.children, here);
    }
  };
  walk(app.layoutTree(), "");
  return found;
}
