// 在局域网里查找其他设备。只在查找的界面看得见时工作，静置时不耗电：离开、关闭面板、切到后台都停。
// iOS 由外壳浏览；Android 由本机引擎浏览，外壳只持有组播锁。
import { batch, computed, effect, signal, untracked } from "nsh";
import { bridge, launch, LOCAL_HOST_ID, native, onHost } from "../../bridge";
import type { LinkDiscoveredPeer } from "../../shared/protocol";
import { appVisible } from "../../shell";
import { session, type TargetSession } from "../../store";
import { logFailure } from "../../store/log";

export interface FoundDevice {
  name: string;
  /** `主机:端口`，可以直接用来配对或连接。 */
  address: string;
  fingerprint: string | null;
  platform: string | null;
}

/** `denied`：没有局域网权限；`failed`：没能开始查找，可以重试。 */
export type DiscoveryState = "searching" | "denied" | "failed";

export interface Discovery {
  /** 按名称排序，不含本机。 */
  devices(): readonly FoundDevice[];
  state(): DiscoveryState;
  retry(): void;
}

const users = signal(0);
const attempt = signal(0);
const state = signal<DiscoveryState>("searching");
/** iOS 外壳找到的设备。 */
const browsed = signal<readonly FoundDevice[]>([]);
/** Android 上正在查找的那条会话；切换主机不影响它。 */
const engine = signal<TargetSession | null>(null);

/** 开始与停止依次执行：一个面板关闭、另一个紧接着打开时，迟到的停止不能停掉新的查找。 */
let queue = Promise.resolve();
function enqueue(step: () => Promise<void>): void {
  queue = queue.then(step);
}

async function stopped(step: () => Promise<unknown>): Promise<void> {
  try {
    await step();
  } catch (error) {
    logFailure(bridge, "lan.browse.stop", error);
  }
}

const denied = async (): Promise<boolean> =>
  (await native.permission.status({ name: "localNetwork" })).state === "denied";

function search(begin: () => Promise<void>, end: () => Promise<void>): () => void {
  let left = false;
  state.set("searching");
  enqueue(async () => {
    if (left) return;
    try {
      await begin();
    } catch (error) {
      logFailure(bridge, "lan.browse.start", error);
      if (!left) state.set("failed");
    }
  });
  return () => {
    left = true;
    enqueue(end);
  };
}

function searchByEngine(): () => void {
  return search(
    async () => {
      // Android 17 在这里先问局域网权限，作答后才返回。
      await native.lan.browse.start();
      if (await denied()) {
        state.set("denied");
        return;
      }
      const target = await session.openTarget(LOCAL_HOST_ID, { own: true });
      engine.set(target);
      await target.rpc.agent.link.discoverySet({ enabled: true });
    },
    async () => {
      const target = untracked(engine);
      engine.set(null);
      if (target !== null) {
        await stopped(() => target.rpc.agent.link.discoverySet({ enabled: false }));
        await target.close();
      }
      await stopped(() => native.lan.browse.stop());
    },
  );
}

function searchByShell(): () => void {
  const off = onHost("lan.found", ({ devices, error }) => {
    batch(() => {
      browsed.set(devices.map((device) => ({ ...device, platform: null })));
      if (error === null) state.set("searching");
    });
    if (error !== null) void denied().then((refused) => state.set(refused ? "denied" : "failed"));
  });
  const end = search(
    async () => {
      await native.lan.browse.start();
    },
    () => stopped(() => native.lan.browse.stop()),
  );
  return () => {
    off();
    browsed.set([]);
    end();
  };
}

effect(() => {
  attempt();
  if (users() === 0 || !appVisible()) return;
  return untracked(launch.platform === "ios" ? searchByShell : searchByEngine);
});

function fromPeer(peer: LinkDiscoveredPeer): FoundDevice {
  const host = peer.host.includes(":") && !peer.host.startsWith("[") ? `[${peer.host}]` : peer.host;
  return {
    name: peer.name,
    address: `${host}:${peer.port}`,
    fingerprint: peer.fingerprint ?? null,
    platform: peer.platform ?? null,
  };
}

const found = computed<readonly FoundDevice[]>(() => {
  const devices = engine()?.data.agentField("linkDiscovered")?.map(fromPeer) ?? browsed();
  return [...devices].sort((a, b) => a.name.localeCompare(b.name));
});

const discovery: Discovery = {
  devices: found,
  state,
  retry: () => attempt.update((count) => count + 1),
};

/** 组件体内调用。`active` 为假、应用不可见、组件卸载时停止；几处同时使用时共用一次查找。 */
export function useDiscovery(active: () => boolean): Discovery {
  effect(() => {
    if (!active()) return;
    untracked(() => users.update((count) => count + 1));
    return () => users.update((count) => count - 1);
  });
  return discovery;
}
