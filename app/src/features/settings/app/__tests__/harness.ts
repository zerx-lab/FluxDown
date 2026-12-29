// 应用设置测试的公共部分：从真实的设置首页点进各页。
import type { LayoutTreeNode } from "nsh/test";
import type { AppUpdateStatus, LaunchParams, PrefValue } from "../../../../bridge";
import { createFakeHost, type FakeHost } from "../../../../bridge/fake/host";
import type { LinkDeviceInfo } from "../../../../shared/protocol";
import { openFixture, type ScreenOptions, type Shell } from "../../../../shell/__tests__/harness";

/** 高到整页都在屏幕里，不用滚动。 */
const TALL = 4000;

export interface SettingsOptions {
  /** 从设置首页点开的页，子页经过它的父页；不给时停在首页。 */
  page?: string;
  params?: Partial<LaunchParams>;
  hostId?: string;
  screen?: ScreenOptions;
  /** 界面启动之前先安排假外壳。 */
  before?: (fake: FakeHost) => void;
}

/** 子页的入口在这些页里。 */
export const PARENTS: Readonly<Record<string, readonly string[]>> = {
  language: ["general"],
  deviceRules: ["files"],
  export: ["files"],
  maintenance: ["doctor"],
  update: ["about"],
};

export async function openSettings({ page, params, hostId, screen, before }: SettingsOptions = {}): Promise<Shell> {
  const fake = createFakeHost({ params, currentId: hostId });
  before?.(fake);
  const { platform } = fake.params;
  const shell = await openFixture(fake, "./fixtures/settings.tsx", { platform, height: TALL, ...screen });
  await shell.app.press("role:tab[/^(设置|Settings)/]");
  for (const step of page === undefined ? [] : [...(PARENTS[page] ?? []), page]) await shell.app.press(`id:settings-${step}`);
  return shell;
}

export const IOS: Partial<LaunchParams> = { platform: "ios", osVersion: "26.1", apiLevel: null, deviceName: "iPhone" };

/** 这个名字的最近一次调用的参数。 */
export function last<T>({ fake }: Pick<Shell, "fake">, name: string): T | undefined {
  return fake.argsOf<T>(name).at(-1);
}

/** 写进本机偏好的最近一批值。 */
export const savedPrefs = (shell: Pick<Shell, "fake">): Record<string, PrefValue | null> =>
  last<{ values: Record<string, PrefValue | null> }>(shell, "prefs.set")?.values ?? {};

/** 去系统设置再回来。 */
export async function visitSystemSettings({ app, fake }: Shell, change?: () => void): Promise<void> {
  fake.emit("lifecycle", { visible: false });
  await app.wait(0);
  change?.();
  fake.emit("lifecycle", { visible: true });
  await app.wait(0);
}

/** 布局树里带这个 `testID` 的第一个节点。 */
export function nodeOf({ app }: Pick<Shell, "app">, testID: string): LayoutTreeNode | undefined {
  const find = (nodes: readonly LayoutTreeNode[]): LayoutTreeNode | undefined => {
    for (const node of nodes) {
      const found = node.testID === testID ? node : find(node.children);
      if (found !== undefined) return found;
    }
    return undefined;
  };
  return find(app.layoutTree());
}

export const linked = (fingerprint: string, name: string): LinkDeviceInfo => ({
  fingerprint,
  name,
  online: true,
  pairedAt: 0,
  lastSeenAt: 0,
  revoked: false,
});

/** 发现了 0.9.1 的更新状态。 */
export const available = (patch: Partial<AppUpdateStatus> = {}): AppUpdateStatus => ({
  phase: "available",
  currentVersion: "0.9.0",
  channel: "stable",
  latestVersion: "0.9.1",
  hasUpdate: true,
  manualReason: null,
  assetName: "FluxDown-0.9.1.apk",
  assetSize: 64 * 1024 * 1024,
  downloadedBytes: 0,
  installPending: false,
  downloadUrl: "",
  releasePageUrl: "https://example.com/releases/0.9.1",
  notes: [],
  failure: null,
  errorDetail: "",
  checkedAtMs: Date.now(),
  installerClosed: false,
  ...patch,
});
