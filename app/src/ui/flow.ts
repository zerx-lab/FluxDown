// 流线的数据（纯函数）：把协议里的分段换算成画得出的小段，并接上一次画到的位置。
// 分段太多时按宽度合并成等宽小格，格内按真实字节数算覆盖率；从不把总进度均摊到各段。

/** 与协议 `TaskSegmentDto`、`SegmentDetailDto` 同形，原样传入。 */
export interface FlowSegment {
  startByte: number;
  /** 末字节，包含在内。 */
  endByte: number;
  downloadedBytes: number;
  /** null 或缺省 = 不知道是否在传输。 */
  active?: boolean | null;
}

/** 画出的一小段；位置都是占总长的 0-1。 */
export interface FlowPart {
  start: number;
  end: number;
  /** 已完成部分的右缘。 */
  head: number;
  /** 有连接正在往后写。 */
  active: boolean;
}

/** 一次采样的画面。`segments` 逐段，`cells` 是合并后的小格，`whole` 没有分段信息。 */
export interface FlowFrame {
  kind: "segments" | "cells" | "whole";
  parts: readonly FlowPart[];
}

export function wholeFrame(value: number): FlowFrame {
  return { kind: "whole", parts: [{ start: 0, end: 1, head: Math.min(1, Math.max(0, value)), active: false }] };
}

export function flowFrame(segments: readonly FlowSegment[], totalBytes: number, maxParts: number): FlowFrame {
  const parts: FlowPart[] = [];
  for (const segment of segments) {
    const start = Math.max(0, segment.startByte);
    const end = Math.min(segment.endByte + 1, totalBytes);
    if (end <= start) continue;
    const head = Math.min(end, start + Math.max(0, segment.downloadedBytes));
    parts.push({ start: start / totalBytes, end: end / totalBytes, head: head / totalBytes, active: segment.active === true && head < end });
  }
  const limit = Math.max(1, Math.floor(maxParts));
  if (parts.length > limit) return { kind: "cells", parts: merge(parts, limit) };
  // 动态拆分出的分段按序号追加，位置不一定递增。
  return { kind: "segments", parts: parts.sort((a, b) => a.start - b.start) };
}

function merge(parts: readonly FlowPart[], count: number): FlowPart[] {
  const size = 1 / count;
  const left = (index: number) => index * size;
  const indexOf = (at: number) => Math.min(count - 1, Math.max(0, Math.floor(at / size)));
  const done = new Float64Array(count);
  const active = new Uint8Array(count);
  for (const part of parts) {
    for (let index = indexOf(part.start); index < count && left(index) < part.head; index += 1) {
      done[index] += Math.max(0, Math.min(part.head, left(index) + size) - Math.max(part.start, left(index)));
    }
    if (!part.active) continue;
    for (let index = indexOf(part.head); index < count && left(index) < part.end; index += 1) active[index] = 1;
  }
  return Array.from({ length: count }, (_, index) => ({
    start: left(index),
    end: left(index) + size,
    head: left(index) + Math.min(size, done[index]),
    active: active[index] === 1,
  }));
}

/** 一小段在两次采样之间的移动；`from` 等于 `part.head` 就是不动。 */
export interface FlowMove {
  part: FlowPart;
  from: number;
}

export interface FlowStep {
  kind: FlowFrame["kind"];
  moves: readonly FlowMove[];
}

/** 整体回落超过这个比例视为重新下载，直接跳到新位置。 */
const RESTART = 0.02;

/**
 * 接上一次画到的位置；`reached` 是上一段动画走完的比例。
 * 同一段（起点相同）从已画到的位置继续，小幅回落停在原处不倒退；对不上的段直接就位。
 */
export function flowStep(previous: FlowStep, reached: number, next: FlowFrame): FlowStep {
  const drawn = new Map<number, number>();
  let covered = 0;
  for (const { part, from } of previous.moves) {
    const at = from + (part.head - from) * reached;
    drawn.set(part.start, at);
    covered += at - part.start;
  }
  const origin = (part: FlowPart): number => {
    if (previous.moves.length === 0) return part.head;
    // 分段信息消失（如刚完成）时，整条从已覆盖的总量接着走。
    if (next.kind === "whole") return covered;
    if (next.kind !== previous.kind) return part.head;
    return Math.min(drawn.get(part.start) ?? part.head, part.end);
  };
  const origins = next.parts.map(origin);
  const change = next.parts.reduce((sum, part, index) => sum + part.head - origins[index], 0);
  const restarted = change < -RESTART;
  return {
    kind: next.kind,
    moves: next.parts.map((part, index) => {
      const from = restarted ? part.head : origins[index];
      return from > part.head ? { part: { ...part, head: from }, from } : { part, from };
    }),
  };
}
