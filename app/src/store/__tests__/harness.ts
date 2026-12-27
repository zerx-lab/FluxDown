// 测试用的装配：与应用同一套 store，接在内存外壳上。
import { effect } from "nsh";
import type { FakeHost, FakeHostOverrides } from "../../bridge";
import { createBridge, createFakeHost } from "../../bridge";
import type { Store } from "../create";
import { createStore } from "../create";
import type { DevicePrefs } from "../devicePrefs";
import { createDevicePrefs } from "../devicePrefs";

export interface TestStore extends Store {
  fake: FakeHost;
  prefs: DevicePrefs;
}

export function storeOn(overrides?: FakeHostOverrides): TestStore {
  const fake = createFakeHost(overrides);
  const bridge = createBridge(fake.port);
  const prefs = createDevicePrefs(bridge);
  return { ...createStore(bridge, prefs), fake, prefs };
}

/** 从现在起 `read` 更新过几次。 */
export function countUpdates(read: () => unknown): () => number {
  let runs = 0;
  effect(() => {
    read();
    runs += 1;
  });
  return () => runs - 1;
}

/** 让已经就绪的异步步骤全部走完；内存外壳不用计时器。 */
export async function settle(): Promise<void> {
  for (let turn = 0; turn < 100; turn += 1) await Promise.resolve();
}

export interface ManualClock {
  /** 时间前进 `ms`，途中到点的计时器依次执行。 */
  advance(ms: number): Promise<void>;
  /** 应用被挂起 `ms`：时间照走，计时器停着，到点的等下一次 `advance` 补上。 */
  suspend(ms: number): void;
}

/**
 * 在 `body` 期间由测试控制 `Date.now` 与 `setTimeout`。
 *
 * 只等微任务的测试从头到尾算一次 JS 调用，机器慢时会超过 2 秒上限被中断；
 * 所以每次 `advance` 都用真正的计时器让出一次。
 */
export async function withClock(body: (clock: ManualClock) => Promise<void>): Promise<void> {
  const { setTimeout, clearTimeout } = globalThis;
  const realNow = Date.now;
  const timers = new Map<number, { at: number; run: () => void }>();
  let now = realNow();
  let created = 0;
  Date.now = () => now;
  globalThis.setTimeout = ((run: () => void, ms = 0) => {
    created += 1;
    timers.set(created, { at: now + ms, run });
    return created;
  }) as typeof setTimeout;
  globalThis.clearTimeout = ((id?: number) => {
    if (id !== undefined) timers.delete(id);
  }) as typeof clearTimeout;
  const nextTurn = (): Promise<void> =>
    new Promise((resolve) => {
      setTimeout(resolve, 0);
    });
  try {
    await body({
      async advance(ms) {
        await nextTurn();
        const end = now + ms;
        for (;;) {
          await settle();
          const [next] = [...timers].filter(([, timer]) => timer.at <= end).sort(([, a], [, b]) => a.at - b.at);
          if (next === undefined) break;
          const [id, timer] = next;
          timers.delete(id);
          now = Math.max(now, timer.at);
          timer.run();
        }
        now = end;
      },
      suspend(ms) {
        now += ms;
      },
    });
  } finally {
    Date.now = realNow;
    globalThis.setTimeout = setTimeout;
    globalThis.clearTimeout = clearTimeout;
  }
}
