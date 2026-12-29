// 陈列页的样例数据：每秒推进一次的下载与速度，序列固定，截图可复现。
import { type Accessor, cleanup, computed, effect, signal, untracked } from "nsh";
import type { FlowSegment, ToastContent } from "../index";

const MB = 1024 * 1024;

/** 当前的短提示；由陈列页的外壳显示与计时。 */
export const toast = signal<ToastContent | null>(null);

let toasts = 0;

export function showToast(content: Omit<ToastContent, "id">): void {
  toasts += 1;
  toast.set({ ...content, id: toasts });
}

/** 每秒加一；由陈列页的计时器推动，「暂停样例」时停住。 */
export const tick = signal(0);
export const playing = signal(true);

export function startTicking(): void {
  const timer = setInterval(() => {
    if (playing()) tick.update((count) => count + 1);
  }, 1000);
  cleanup(() => clearInterval(timer));
}

export interface SampleDownload {
  totalBytes: number;
  segments: Accessor<readonly FlowSegment[]>;
  value: Accessor<number>;
  /** 最近一秒的速度（字节 / 秒）。 */
  speed: Accessor<number>;
}

/** 分成 `parts` 段、同时 `connections` 个连接的下载；走完后从头再来。 */
export function createDownload(totalBytes: number, parts: number, connections: number, startAt: number): SampleDownload {
  const size = Math.floor(totalBytes / parts);
  const fresh = (): FlowSegment[] =>
    Array.from({ length: parts }, (_, index) => ({
      startByte: index * size,
      endByte: index === parts - 1 ? totalBytes - 1 : (index + 1) * size - 1,
      downloadedBytes: 0,
      active: false,
    }));
  const advance = (segments: readonly FlowSegment[], seconds: number): FlowSegment[] => {
    let busy = 0;
    return segments.map((segment, index) => {
      const length = segment.endByte + 1 - segment.startByte;
      if (segment.downloadedBytes >= length || busy >= connections) return { ...segment, active: false };
      busy += 1;
      // 每个连接的快慢不同，才看得出各自推进。
      const rate = (totalBytes / connections) * (0.012 + ((index * 7) % 11) / 900);
      return { ...segment, active: true, downloadedBytes: Math.min(length, Math.round(segment.downloadedBytes + rate * seconds)) };
    });
  };
  const loaded = (segments: readonly FlowSegment[]) => segments.reduce((sum, segment) => sum + segment.downloadedBytes, 0);

  const speed = signal(0);
  const segments = signal<readonly FlowSegment[]>(advance(fresh(), startAt));
  effect(() => {
    if (tick() === 0) return;
    untracked(() => {
      const before = loaded(segments());
      const next = before >= totalBytes ? fresh() : advance(segments(), 1);
      speed.set(Math.max(0, loaded(next) - before));
      segments.set(next);
    });
  });
  return { totalBytes, segments, value: computed(() => loaded(segments()) / totalBytes), speed };
}

/** 最近 60 秒的速度，带一点起伏。 */
export function createSpeed(): Accessor<readonly number[]> {
  const at = (second: number) => (9 + 3 * Math.sin(second / 6) + 1.4 * Math.sin(second * 1.7) + (second % 23 === 0 ? -5 : 0)) * MB;
  return computed(() => Array.from({ length: 61 }, (_, index) => at(tick() + index)));
}

export function bytes(value: number): string {
  if (value >= 1024 * MB) return `${(value / 1024 / MB).toFixed(2)} GB`;
  return value >= MB ? `${(value / MB).toFixed(1)} MB` : `${Math.round(value / 1024)} KB`;
}

export const GB = 1024 * MB;
export { MB };
