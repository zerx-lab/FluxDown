// `cx`，对应 gpui-shell 的 context_object：调用期 cx 过期即报错，异步 cx 跨 `await` 有效。
import { host } from "nsh";
import { readClipboard, writeClipboard } from "./clipboard";
import { FocusHandle, isEntity, type Entity } from "./handles";
import { bindKeys, propagation } from "./keymap";
import { allowsNotify, currentCall, isLive, phase, report, run, type Phase } from "./scope";
import { theme, type Theme } from "./theme";
import { refuseInRender, View, ViewEntity, type ViewClass } from "./view";

export interface Task {
  cancel(): void;
  is_done(): boolean;
}

interface TaskState {
  cancelled: boolean;
  done: boolean;
  owner: ViewEntity | null;
}

const alive = (task: TaskState) => !task.cancelled && !task.owner?.released;

function ownerOf(options: TaskOptions | undefined, fallback: ViewEntity | null): ViewEntity | null {
  if (options?.owner === null) return null;
  if (options?.owner === undefined) return fallback;
  const found = ViewEntity.of(options.owner);
  if (!found) throw new TypeError("opts.owner must be a View instance or null");
  return found;
}

const handle = (task: TaskState, stop: () => void): Task => ({
  cancel() {
    task.cancelled = true;
    task.done = true;
    stop();
  },
  is_done: () => task.done || !alive(task),
});

function delay(ms: unknown, api: string): number {
  if (typeof ms !== "number" || !Number.isFinite(ms) || ms < 0) throw new TypeError(`${api} expects a finite, non-negative number of milliseconds`);
  return ms;
}

function spawn(view: ViewEntity | null, body: (cx: Context) => unknown): Task {
  if (typeof body !== "function") throw new TypeError("cx.spawn(fn) expects a function");
  const task: TaskState = { cancelled: false, done: false, owner: view };
  const settle = () => {
    task.done = true;
  };
  const failed = (error: unknown) => {
    settle();
    report("cx.spawn", error);
  };
  try {
    // 与源码一致：主体在调用处同步跑到第一个 `await`，阶段沿用当前调用；归属视图已释放只拦续体。
    // 任务里的 `cx.sleep` 随任务取消：gpui 丢弃被取消的 future，这里让它永不兑现。
    const started = run(phase(), () => body(makeContext(view, null, task)));
    if (started instanceof Promise) started.then(settle, failed);
    else settle();
  } catch (error) {
    failed(error);
  }
  return handle(task, () => {});
}

function timer(repeat: boolean, view: ViewEntity | null, ms: unknown, handler: (cx: Context) => unknown): Task {
  const api = repeat ? "cx.timer.every(ms, fn)" : "cx.timer.after(ms, fn)";
  const period = delay(ms, api);
  if (repeat && period === 0) throw new TypeError(`${api} expects a positive number of milliseconds`);
  if (typeof handler !== "function") throw new TypeError(`${api} expects a function`);
  const task: TaskState = { cancelled: false, done: false, owner: view };
  const fire = () => {
    if (!alive(task)) return stop();
    if (!repeat) task.done = true;
    try {
      Promise.resolve(run("task", () => handler(makeContext(view, null, task)))).catch((error: unknown) => report(api, error));
    } catch (error) {
      report(api, error);
    }
  };
  const id = repeat ? setInterval(fire, period) : setTimeout(fire, period);
  const stop = () => (repeat ? clearInterval(id) : clearTimeout(id));
  return handle(task, stop);
}

export function sleep(ms: unknown = 0): Promise<void> {
  const period = delay(ms, "cx.sleep(ms)");
  return new Promise((resolve) => setTimeout(resolve, period));
}

export interface TaskOptions {
  owner?: View | null;
}

export interface Context {
  notify(target?: Entity): void;
  bind_keys(bindings: unknown): number;
  stop_propagation(): void;
  propagate(): void;
  phase(): Phase;
  theme(): Theme;
  open_url(url: unknown): void;
  open_path(path: unknown): void;
  read_from_clipboard(): string | undefined;
  write_to_clipboard(value: unknown): void;
  focus_handle(): FocusHandle;
  "new"(Class: ViewClass, props?: Record<string, unknown>): Entity;
  spawn(body: (cx: Context) => unknown, options?: TaskOptions): Task;
  sleep(ms?: number): Promise<void>;
  readonly timer: {
    after(ms: number, handler: (cx: Context) => unknown, options?: TaskOptions): Task;
    every(ms: number, handler: (cx: Context) => unknown, options?: TaskOptions): Task;
  };
}

/** `call` 为 `null` 是异步 cx。 */
export function makeContext(view: ViewEntity | null, call: number | null, task?: TaskState): Context {
  const check = () => {
    if (call !== null && !isLive(call))
      throw new TypeError("cx is no longer valid: it was captured during an earlier call and used later. Use cx.spawn or take cx from the callback arguments instead.");
  };
  return {
    notify(target?: Entity): void {
      if (!allowsNotify())
        throw new TypeError(
          `${target === undefined ? "cx.notify()" : "cx.notify(entity)"} is not allowed during the \`${phase()}\` phase; request a re-render from an event handler instead`,
        );
      check();
      if (task && !alive(task)) return;
      if (target !== undefined && !isEntity(target)) throw new TypeError("cx.notify(entity) expects an entity from cx.new(Class, props)");
      if (target?.gone) throw new TypeError("cx.notify(entity) expects a live Entity from the current application");
      ((target as ViewEntity | undefined) ?? view)?.invalidate();
    },
    bind_keys(bindings: unknown): number {
      check();
      return bindKeys(bindings);
    },
    stop_propagation(): void {
      check();
      propagation.stopped = true;
    },
    propagate(): void {
      check();
      propagation.stopped = false;
    },
    phase() {
      check();
      return phase();
    },
    theme() {
      check();
      return theme();
    },
    open_url(url: unknown): void {
      check();
      host.post("fluxdown.openUrl", { url: String(url) });
    },
    open_path(_path: unknown): void {
      check();
      throw new TypeError("cx.open_path(path) is not available in the web view: a browser cannot open a local path");
    },
    read_from_clipboard(): string | undefined {
      check();
      return readClipboard();
    },
    write_to_clipboard(value: unknown): void {
      check();
      writeClipboard(String(value));
    },
    focus_handle(): FocusHandle {
      check();
      return new FocusHandle();
    },
    new(Class: ViewClass, props?: Record<string, unknown>): Entity {
      check();
      if (typeof Class !== "function" || !(Class.prototype instanceof View)) throw new TypeError("cx.new(Class, props) expects a View subclass");
      refuseInRender("cx.new(Class, props)", "create");
      return ViewEntity.create(Class, props);
    },
    spawn(body: (cx: Context) => unknown, options?: TaskOptions): Task {
      check();
      return spawn(ownerOf(options, view), body);
    },
    sleep(ms?: number): Promise<void> {
      check();
      // 被取消的任务停在这里，不再继续。
      return sleep(ms).then(() => (task && !alive(task) ? new Promise<void>(() => {}) : undefined));
    },
    timer: {
      after(ms: number, handler: (cx: Context) => unknown, options?: TaskOptions): Task {
        check();
        return timer(false, ownerOf(options, view), ms, handler);
      },
      every(ms: number, handler: (cx: Context) => unknown, options?: TaskOptions): Task {
        check();
        return timer(true, ownerOf(options, view), ms, handler);
      },
    },
  };
}

/** 当前调用期的 cx。 */
export const callContext = (view: ViewEntity | null): Context => makeContext(view, currentCall());
