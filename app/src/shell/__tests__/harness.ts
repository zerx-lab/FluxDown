// 界面测试的公共部分：打开测试用界面、接上假外壳，并保证推送与界面操作的先后。
//
// `nsh/test` 的操作互相没有先后保证，没等完就发起下一步，后一步可能先执行：连发的推送会错位，
// 紧跟着的点按看不到刚推的数据；`waitFor` 还一直占着应用，期间的推送要等它结束才送得进去。
// 每个操作结束时还会去答当时开着的对话框，两边同时进行就会各答一次，后答的报 `no dialog to answer`；
// 那时它自己要做的已经做完，所以这里不当作失败。
// 所以推送在这里逐条送达，并与界面的操作轮流：操作等已发出的推送处理完才开始，推送等正在做的操作结束才送。
// 只有 `WAITS` 里的操作不挡推送，它们等的往往就是推送。各域的测试都从这里打开界面，不直接用 `open`。
// 确认框开着时按它的那一步还没结束，推送会一直等下去，这类测试改用 `openUnqueued`。
import { type App, type AppHost, type Clock, open, type OpenOptions } from "nsh/test";
import { createFakeHost, type FakeHost, type FakeHostOverrides } from "../../bridge/fake/host";

export interface Shell {
  app: App;
  fake: FakeHost;
  /** 界面上有一段文字含有它。 */
  says(text: string): boolean;
  /** 等到界面上出现这段文字。 */
  until(text: string): Promise<void>;
}

export interface ShellOptions extends FakeHostOverrides {
  open?: ScreenOptions;
  /** 界面启动之前先安排假外壳，例如让某台主机连不上。 */
  before?: (fake: FakeHost) => void;
}

export type ScreenOptions = Omit<OpenOptions, "host">;

/** 这台手机的选目录面板一打开就停在 `path`，不用逐级走过去；选定按 `id:folder-choose`。 */
export const folderSheetAt =
  (path: string) =>
  (fake: FakeHost): void => {
    fake.handlers["files.listDirectories"] = () => Promise.resolve({ path, parent: null, entries: [], access: "ok" });
  };

/** 确认框已由另一步答过：这一步自己要做的已经做完。 */
const answeredElsewhere = (error: unknown): boolean => String(error).includes("no dialog to answer");

/** 打开测试文件旁边的 `fixtures/shell.tsx`。 */
export function openShell({ open: options, before, ...overrides }: ShellOptions = {}): Promise<Shell> {
  const fake = createFakeHost(overrides);
  before?.(fake);
  return openFixture(fake, "./fixtures/shell.tsx", options);
}

/** `entry` 相对于测试文件，界面要经 `boot()` 启动。返回时壳层已经就绪。 */
export const openFixture = (fake: FakeHost, entry: string, options?: ScreenOptions): Promise<Shell> =>
  openScreen(fake, entry, options, true);

/**
 * 同 `openFixture`，但推送一发出就送，不与操作轮流。只用于确认框开着时换主机或收到推送的测试。
 * 每来一次推送，测试工具都会为开着的那个框再问一遍 `onDialog`。
 */
export const openUnqueued = (fake: FakeHost, entry: string, options?: ScreenOptions): Promise<Shell> =>
  openScreen(fake, entry, options, false);

async function openScreen(fake: FakeHost, entry: string, options: ScreenOptions | undefined, queued: boolean): Promise<Shell> {
  const opening = open(entry, {
    platform: "android",
    locale: "zh-CN",
    safeArea: { top: 24, right: 0, bottom: 24, left: 0 },
    ...options,
    host: { params: { ...fake.params }, handlers: fake.handlers },
  });
  // 不排队的原方法；要在换成排队的版本之前取出。
  const sending = opening.then(({ host }) => host.send.bind(host));
  let last: Promise<void> = Promise.resolve();
  const running = new Set<Promise<unknown>>();
  const push = async (name: string, data: unknown) => {
    const send = await sending;
    if (queued) await Promise.allSettled(running);
    await send(name, data).catch((error: unknown) => {
      // 测试结束时界面随之关闭，还在路上的推送没有去处。
      if (!answeredElsewhere(error) && !String(error).includes("the app is closed")) throw error;
    });
  };
  fake.onEmit((name, data) => {
    if (queued) last = last.then(() => push(name, data));
    else void push(name, data);
  });
  /** 处理推送时可能又引出推送，等到没有新的为止。 */
  const delivered = async () => {
    for (let seen: Promise<void> | null = null; seen !== last; ) {
      seen = last;
      await seen;
    }
  };

  const app = await opening;
  const turns: Turns = { delivered, running };
  runInOrder(app, APP_STEPS, turns);
  Object.defineProperty(app, "host", { value: runInOrder(app.host, HOST_STEPS, turns) });
  if (app.clock !== null) {
    Object.defineProperty(app, "clock", { value: runInOrder(app.clock, CLOCK_STEPS, turns) });
  }
  Object.defineProperty(app, "waitFor", { value: yieldingWaitFor(app) });

  await app.waitUntil(() => fake.argsOf("app.ready").length > 0);
  const says = (text: string) => app.texts().some((shown) => shown.includes(text));
  return { app, fake, says, until: (text) => app.waitUntil(() => says(text)) };
}

/** 按 `selector`；它被底栏挡住时先往下滚，和用户一样。 */
export async function pressScrolling(app: App, selector: string): Promise<void> {
  for (let tries = 0; tries < 10; tries += 1) {
    try {
      return await app.press(selector);
    } catch (error) {
      if (!String(error).includes("is covered")) throw error;
      await app.scroll(selector, 120);
    }
  }
  await app.press(selector);
}

/** `T` 里推动界面运行的操作；其余的都是同步读取。 */
type StepsOf<T> = { [K in keyof T as T[K] extends (...args: never[]) => Promise<unknown> ? K : never]: true };

// 写全才过得了类型检查：NSH 升级多出的操作会在这里报错，不会悄悄漏掉。
const APP_STEPS: StepsOf<App> = {
  press: true, longPress: true, rightClick: true, hover: true, touch: true, wheel: true,
  drag: true, dragAndHold: true, drop: true, dropFiles: true, scroll: true,
  type: true, compose: true, paste: true, clear: true, submit: true,
  back: true, forward: true, chooseMenuItem: true, closeMenu: true,
  wait: true, waitFor: true, waitUntil: true, screenshot: true,
  fake: true, nativeEvent: true, endAudio: true, failImages: true, failOpenUrls: true, openWithUrl: true,
  reopen: true, quitRequest: true, wake: true, setLifecycle: true, setNetworkState: true, setLocaleSettings: true,
  setViewport: true, setColorScheme: true, setReservedRegions: true, setKeyboardHeight: true,
};
const HOST_STEPS: StepsOf<AppHost> = { send: true };
const CLOCK_STEPS: StepsOf<Clock> = { runFor: true, fastForward: true };

/** 等待期间推送照常送达的操作。 */
const WAITS: ReadonlySet<string> = new Set(["wait", "waitFor", "waitUntil", "runFor", "fastForward"]);

interface Turns {
  /** 已发出的推送都处理完。 */
  delivered(): Promise<void>;
  /** 正在做、要挡住推送的操作。 */
  running: Set<Promise<unknown>>;
}

/** 每一步等已发出的推送处理完才开始，它自己引出的推送也处理完才算结束。 */
function runInOrder<T extends object>(target: T, steps: StepsOf<T>, { delivered, running }: Turns): T {
  for (const name of Object.keys(steps)) {
    const step: unknown = Reflect.get(target, name);
    if (typeof step !== "function") throw new Error(`nsh/test 没有 ${name}`);
    const value = async (...args: unknown[]): Promise<unknown> => {
      await delivered();
      const doing = Promise.resolve<unknown>(Reflect.apply(step, target, args)).catch((error: unknown) => {
        if (!answeredElsewhere(error)) throw error;
      });
      if (!WAITS.has(name)) running.add(doing);
      const result = await doing.finally(() => running.delete(doing));
      await delivered();
      return result;
    };
    Object.defineProperty(target, name, { value, configurable: true });
  }
  return target;
}

/** 每看一次就让出应用，等待期间的推送能送达。 */
function yieldingWaitFor(app: App): App["waitFor"] {
  return async (selector, options) => {
    const gone = options?.state === "gone";
    try {
      await app.waitUntil(() => app.shows(selector) !== gone, { timeout: options?.timeout });
    } catch (error) {
      throw new Error(`等 \`${selector}\` ${gone ? "消失" : "出现"}：${error instanceof Error ? error.message : String(error)}`);
    }
  };
}
