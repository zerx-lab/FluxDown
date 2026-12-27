// 到主机一次往返要多久。只在页面显示、连着的时候量，静置时不耗电。
import { effect, signal, untracked } from "nsh";
import type { HostLink } from "./link";

const EVERY_MS = 5_000;

/** 组件体内调用。毫秒；没连着、还没量到时为 null。 */
export function useLatency(link: HostLink, active: () => boolean): () => number | null {
  const latency = signal<number | null>(null);
  effect(() => {
    if (!active() || link.data()?.readonly() !== false) return;
    const rpc = untracked(() => link.rpc());
    if (rpc === null) return;
    let left = false;
    let timer: ReturnType<typeof setTimeout> | undefined;
    const measure = async () => {
      const started = performance.now();
      const answered = await rpc.system.ping().then(
        () => true,
        () => false,
      );
      if (left) return;
      latency.set(answered ? Math.max(1, Math.round(performance.now() - started)) : null);
      timer = setTimeout(() => void measure(), EVERY_MS);
    };
    void measure();
    return () => {
      left = true;
      clearTimeout(timer);
      latency.set(null);
    };
  });
  return latency;
}
