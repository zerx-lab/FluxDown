// 对应 gpui-shell 的 scope.rs：当前调用处于哪个阶段、哪一次调用；嵌套视图操作排队到最外层调用返回后。
export type Phase = "render" | "event" | "task" | "layout";

// 没有同步帧时（`await` 之后的微任务）按任务处理：gpui-shell 的调度器也在任务帧里恢复协程。
let current: Phase = "task";
let nextCall = 0;
const live: number[] = [];

export const phase = (): Phase => current;
export const currentCall = (): number => live[live.length - 1] ?? 0;
export const isLive = (call: number): boolean => live.includes(call);
export const allowsNotify = (): boolean => current === "event" || current === "task";
/** 不在任何调用期里。 */
export const idle = (): boolean => live.length === 0;

/** `adopted` 是更早的一次调用：它的 `cx` 在本次调用内继续有效。 */
export function run<T>(next: Phase, body: () => T, adopted = 0): T {
  const previous = current;
  const depth = live.length;
  current = next;
  if (adopted) live.push(adopted);
  live.push(++nextCall);
  try {
    return body();
  } finally {
    live.length = depth;
    current = previous;
    // 只有事件与任务能入队；渲染可能在异步续体中途被同步触发，不能替它提前执行。
    if (depth === 0 && (next === "event" || next === "task")) settle();
  }
}

/** 排队的嵌套视图操作（gpui-shell 的 `pending_nested`）。 */
export interface Operation {
  apply(): void;
  /** 同批里靠前的操作失败，本操作被丢弃。 */
  drop?(): void;
}

const queue: Operation[] = [];
let flushing = false;

export function defer(operation: Operation): void {
  queue.push(operation);
  // 调用期内由最外层 `run` 收尾时执行；异步续体里没有调用期，排到本段同步代码之后。
  if (idle()) queueMicrotask(settle);
}

/** 按入队顺序执行，执行中再入队的排在队尾；某个操作抛错时丢弃余下的并返回该错误。执行中重入什么也不做。 */
export function flush(): Error | undefined {
  if (flushing) return undefined;
  flushing = true;
  try {
    for (let next = queue.shift(); next; next = queue.shift()) next.apply();
    return undefined;
  } catch (error) {
    for (const dropped of queue.splice(0)) dropped.drop?.();
    return error instanceof Error ? error : new Error(String(error));
  } finally {
    flushing = false;
  }
}

function settle(): void {
  if (queue.length === 0) return;
  const failed = flush();
  if (failed) report("a nested view operation", failed);
}

/** 脚本回调抛错只记录，不打断宿主与其余监听。 */
export function guard<T>(label: string, body: () => T): T | undefined {
  try {
    return body();
  } catch (error) {
    report(label, error);
    return undefined;
  }
}

export function report(label: string, error: unknown): void {
  console.error(`gpui: error in ${label}: ${error instanceof Error ? `${error.message}\n${error.stack ?? ""}` : String(error)}`);
}
