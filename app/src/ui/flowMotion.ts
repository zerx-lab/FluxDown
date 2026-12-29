// 流线的属性、颜色与推进。
import type { Accessor, AnimatedNode } from "nsh";
import { effect, lifecycle, reduceMotion, signal, untracked } from "nsh";
import { duration } from "../theme/tokens";
import { type FlowFrame, type FlowMove, type FlowSegment, type FlowStep, flowFrame, flowStep, wholeFrame } from "./flow";
import { createRelay } from "./relay";

/** `waiting` 含排队、准备、校验。 */
export type FlowState = "running" | "waiting" | "paused" | "failed" | "done";

export interface FlowTrackProps {
  /** 哪个任务；放在 `List` 的行里必须给出，行换成另一个任务时直接就位，不从前一个滑过来。 */
  id?: string;
  /** 已完成 0-1;null = 总大小未知。 */
  value: number | null;
  /** 总字节；与 `segments` 都给出时按分段画，否则画一整条。 */
  totalBytes?: number;
  /** 协议里的分段，原样传入；每次采样传新数组。 */
  segments?: readonly FlowSegment[];
  state: FlowState;
  /** `line` 行内细线（默认）；`bar` 高 14 的玻璃管，只用在详情页头部；`slim` 是它的矮版，用在分段下面的那条进度。 */
  variant?: "line" | "slim" | "bar";
  /** 读屏名称，如「<文件名> 的进度」；百分比自动读出。 */
  accessibilityLabel: string;
  testID?: string;
}

export const FLOW_COLORS: Record<FlowState, string> = {
  running: "text-primary",
  waiting: "text-primary/60",
  paused: "text-muted-foreground/70",
  failed: "text-destructive",
  done: "text-success",
};

/** 这次采样要画的小段；完成时每段都走满，没有在传输时不标活跃。 */
export function frameOf(track: FlowTrackProps, maxParts: number): FlowFrame {
  const done = track.state === "done";
  if (!track.segments || track.segments.length === 0 || !track.totalBytes) return wholeFrame(done ? 1 : (track.value ?? 0));
  if (track.state === "running") return flowFrame(track.segments, track.totalBytes, maxParts);
  const still = track.segments.map((segment) => ({
    ...segment,
    downloadedBytes: done ? segment.endByte + 1 - segment.startByte : segment.downloadedBytes,
    active: false,
  }));
  return flowFrame(still, track.totalBytes, maxParts);
}

/** 读屏的进度值；总大小未知时没有数值。 */
export function flowValue(track: FlowTrackProps): { min: number; max: number; now: number } | undefined {
  if (track.state === "done") return { min: 0, max: 100, now: 100 };
  return track.value === null ? undefined : { min: 0, max: 100, now: Math.round(Math.min(1, Math.max(0, track.value)) * 100) };
}

export interface FlowMotion {
  moves: () => readonly FlowMove[];
  /** 没有分段信息，画的是一整条。 */
  whole: () => boolean;
  /** 已完成部分的右缘；`toCanvas` 把 0-1 位置换算成画布坐标。移动中返回动画节点。 */
  headAt: (move: FlowMove, toCanvas: (at: number) => number) => number | AnimatedNode;
}

const FRESH: FlowStep = { kind: "whole", moves: [] };

/** 在两次采样之间匀速推进。界面代码每次采样只运行一次，其余由原生动画完成。 */
export function createFlowMotion(track: FlowTrackProps, frame: Accessor<FlowFrame>): FlowMotion {
  const step = signal<FlowStep>(FRESH);
  const relay = createRelay();
  let owner: string | undefined;
  let sample: unknown;
  let sampledAt = 0;
  let startedAt = 0;
  let period = 0;

  effect(() => {
    const next = frame();
    const incoming = track.segments ?? track.value;
    const running = track.state === "running";
    const id = track.id;
    untracked(() => {
      const now = performance.now();
      const elapsed = now - startedAt;
      const moved = flowStep(id === owner ? step() : FRESH, period === 0 ? 1 : Math.min(1, elapsed / period), next);
      owner = id;
      if (reduceMotion() || lifecycle() !== "active" || moved.moves.every(({ part, from }) => from === part.head)) period = 0;
      // 停下或完成：用短动画收尾。
      else if (!running) period = duration.base;
      // 采样间隔就是这一段的时长；只是宽度变了时走完剩下的时间。
      else if (incoming !== sample) period = Math.min(2000, Math.max(duration.base, now - sampledAt));
      else period = Math.max(0, period - elapsed);
      if (incoming !== sample) sampledAt = now;
      sample = incoming;
      startedAt = now;
      relay.next(period);
      step.set(period === 0 ? { kind: moved.kind, moves: moved.moves.map(({ part }) => ({ part, from: part.head })) } : moved);
    });
  });

  return {
    moves: () => step().moves,
    whole: () => step().kind === "whole",
    headAt: ({ part, from }, toCanvas) =>
      from === part.head ? toCanvas(part.head) : relay.between(toCanvas(from), toCanvas(part.head)),
  };
}
