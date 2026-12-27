// 实况轮询：页面显示且主机在线时才请求，上一次结束后再等一轮，请求不会重叠。
import type { Accessor } from "nsh";
import { batch, effect, signal, untracked } from "nsh";
import { BridgeError } from "../../../bridge";
import { toRpcError } from "../../../bridge/error";
import { usePageActive } from "../../../shell";
import { session } from "../../../store";

export interface Poll<T> {
  /** 最近一次成功的结果；第一次响应之前为 null。 */
  data: Accessor<T | null>;
  /** 最近一次失败的原因；成功后清除，`data` 保留上次的值。 */
  error: Accessor<unknown>;
  /** 最近一次成功的时刻，Unix 秒；相对时间以它为准。 */
  at: Accessor<number>;
  refresh: () => void;
  /** 先显示改动再写入。写入期间的轮询结果作废；失败时恢复原值并拒绝。断线时不改也不发，直接拒绝。 */
  mutate: (apply: (data: T) => T, write: () => Promise<unknown>) => Promise<void>;
}

/** 在组件体内调用。`taskId` 变化时清空旧任务的数据。`same` 判为相同的答复不更新 `data`。 */
export function usePoll<T>(
  taskId: () => string,
  load: (taskId: string) => Promise<T>,
  everyMs: number,
  same?: (left: T, right: T) => boolean,
): Poll<T> {
  const data = signal<T | null>(null);
  const error = signal<unknown>(null);
  const at = signal(Math.floor(Date.now() / 1000));
  const kicks = signal(0);
  const active = usePageActive();
  let shown = untracked(taskId);
  let epoch = 0;
  let writing = 0;

  effect(() => {
    const id = taskId();
    kicks();
    if (id !== shown) {
      shown = id;
      epoch += 1;
      batch(() => {
        data.set(null);
        error.set(null);
      });
    }
    if (!active() || session.readonly()) return;
    let alive = true;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const run = async () => {
      const started = epoch;
      try {
        const next = await load(id);
        if (alive && started === epoch && writing === 0) {
          const last = data();
          const unchanged = last !== null && same?.(last, next) === true;
          batch(() => {
            if (!unchanged) data.set(next);
            error.set(null);
            at.set(Math.floor(Date.now() / 1000));
          });
        }
      } catch (reason) {
        if (alive) error.set(reason);
      }
      if (alive) timer = setTimeout(() => void run(), everyMs);
    };
    untracked(() => void run());
    return () => {
      alive = false;
      clearTimeout(timer);
    };
  });

  const refresh = () => kicks.set(untracked(kicks) + 1);
  return {
    data,
    error,
    at,
    refresh,
    async mutate(apply, write) {
      const id = shown;
      const before = untracked(data);
      if (before === null) return;
      if (untracked(() => session.readonly())) {
        throw toRpcError(new BridgeError("unavailable", "host is not connected", { retryable: true, dispatchNotDelivered: true }), "poll.mutate");
      }
      epoch += 1;
      writing += 1;
      data.set(apply(before));
      try {
        await write();
      } catch (reason) {
        if (id === shown) data.set(before);
        throw reason;
      } finally {
        writing -= 1;
        epoch += 1;
        refresh();
      }
    },
  };
}
