// 配对与设备测试的公共部分：能应答 `agent.link.*`、`agent.remote.*` 的本机引擎。
import type { PrefValues, SavedHost } from "../../../bridge";
import { createFakeHost, type FakeHost } from "../../../bridge/fake/host";
import type { FakeCore } from "../../../bridge/fake/core";
import type {
  AgentSnapshot,
  CloudDevice,
  LinkDeviceInfo,
  LinkDeviceParams,
  LinkPairFinishParams,
  RemoteTaskDto,
} from "../../../shared/protocol";
import { openFixture, openUnqueued, type Shell } from "../../../shell/__tests__/harness";

export const PEER = "aa11bb22";

export const linked = (patch: Partial<LinkDeviceInfo> = {}): LinkDeviceInfo => ({
  fingerprint: PEER,
  name: "卧室电脑",
  platform: "windows",
  online: true,
  pairedAt: Math.floor(Date.now() / 1000),
  lastSeenAt: Math.floor(Date.now() / 1000),
  controllable: true,
  grantsControl: false,
  revoked: false,
  ...patch,
});

export const cloudDevice = (patch: Partial<CloudDevice> = {}): CloudDevice => ({
  id: "row-pc",
  deviceId: "pc",
  name: "办公室电脑",
  platform: "windows",
  createdAt: "2026-01-02T03:04:05Z",
  lastSeenAt: "2026-06-01T03:04:05Z",
  lastIp: null,
  appVersion: "0.9.0",
  isOnline: true,
  isCurrent: false,
  defaultSaveDir: "D:\\Downloads",
  ...patch,
});

export const remoteTask = (id: string, patch: Partial<RemoteTaskDto> = {}): RemoteTaskDto => ({
  id,
  fromDevice: "phone",
  toDevice: "pc",
  url: `https://files.example/${id}.iso`,
  saveDir: null,
  fileName: `${id}.iso`,
  status: "downloading",
  totalBytes: 1000,
  downloadedBytes: 400,
  speed: 100,
  progress: 0.4,
  error: null,
  createdAt: "2026-06-01T03:04:05Z",
  updatedAt: "2026-06-01T03:04:05Z",
  ...patch,
});

export interface Opened extends Shell {
  core: FakeCore;
}

export interface OpenOptions {
  prefs?: PrefValues;
  hosts?: SavedHost[];
  /** 启动时的当前主机，缺省为本机。 */
  currentId?: string;
  agent?: Partial<AgentSnapshot>;
  before?: (fake: FakeHost) => void;
  /** 相对于测试文件；别的域借用时给出。 */
  fixture?: string;
  /** 要在确认框开着时推送。 */
  pushWhileAsking?: boolean;
  /** 缺省与其他界面测试相同。 */
  platform?: "android" | "ios";
}

export const CONNECTED = { state: "connected" } as AgentSnapshot["cloudConnection"];

/** 名册变化经事件推回界面，与真实引擎一致。 */
export const setLinked = (core: FakeCore, devices: LinkDeviceInfo[]): void =>
  core.replace({ ...core.snapshot, linkedDevices: devices });

export async function openPairing(options: OpenOptions = {}): Promise<Opened> {
  const fake = createFakeHost({ params: { prefs: options.prefs ?? {} }, hosts: options.hosts ?? [], currentId: options.currentId });
  const core = fake.core();
  core.replace({ ...core.snapshot, linkedDevices: [], ...options.agent });
  const ok = { ok: true };
  core.respond("agent.link.discovery.set", () => ok);
  core.respond("agent.link.pairBegin", () => ({ token: "tok", sas: "482913", peerName: "卧室电脑", peerFingerprint: PEER }));
  core.respond("agent.link.pairFinish", (params) => {
    const { accept } = params as LinkPairFinishParams;
    if (!accept) return { paired: false };
    const device = linked();
    setLinked(core, [device]);
    return { paired: true, device };
  });
  core.respond("agent.link.controlCredential", () => ({ token: "fdl1.x.y" }));
  core.respond("agent.link.refresh", () => core.snapshot.linkedDevices);
  core.respond("agent.link.remove", (params) => {
    const { fingerprint } = params as LinkDeviceParams;
    setLinked(core, core.snapshot.linkedDevices.filter((device) => device.fingerprint !== fingerprint));
    return ok;
  });
  options.before?.(fake);

  // 时间由测试推进：`app.clock.runFor(ms)`。
  const openScreen = options.pushWhileAsking ? openUnqueued : openFixture;
  const shell = await openScreen(fake, options.fixture ?? "./fixtures/pairing.tsx", {
    height: 1600,
    clock: {},
    ...(options.platform && { platform: options.platform }),
  });
  return { ...shell, core };
}
