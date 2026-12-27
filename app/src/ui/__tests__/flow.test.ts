import { describe, expect, test } from "nsh/test";
import { type FlowPart, type FlowSegment, flowFrame, flowStep, wholeFrame } from "../flow";
import { frameOf } from "../flowMotion";

const MB = 1024 * 1024;

/** `count` 个等长分段，每段已下载 `done(index)`（0-1）。 */
function split(total: number, count: number, done: (index: number) => number): FlowSegment[] {
  const size = total / count;
  return Array.from({ length: count }, (_, index) => ({
    startByte: index * size,
    endByte: (index + 1) * size - 1,
    downloadedBytes: Math.round(size * done(index)),
    active: done(index) < 1,
  }));
}

const covered = (parts: readonly FlowPart[]) => parts.reduce((sum, part) => sum + part.head - part.start, 0);

describe("flowFrame", () => {
  test("放得下时逐段画，末字节包含在内，动态拆分的分段按位置排好", () => {
    const frame = flowFrame(
      [
        { startByte: 50, endByte: 99, downloadedBytes: 50, active: true },
        { startByte: 0, endByte: 49, downloadedBytes: 25, active: true },
      ],
      100,
      10,
    );
    expect(frame).toEqual({
      kind: "segments",
      parts: [
        { start: 0, end: 0.5, head: 0.25, active: true },
        { start: 0.5, end: 1, head: 1, active: false },
      ],
    });
  });

  test("几百个分段合并成小格后，覆盖总量仍等于真实下载量", () => {
    const segments = split(640 * MB, 512, (index) => (index % 7) / 6);
    const { kind, parts } = flowFrame(segments, 640 * MB, 120);
    expect(kind).toBe("cells");
    expect(parts).toHaveLength(120);
    const real = segments.reduce((sum, segment) => sum + segment.downloadedBytes, 0) / (640 * MB);
    expect(covered(parts)).toBeCloseTo(real, 9);
  });

  test("合并后不把进度摊到没下载的位置，也不漏标正在传输的位置", () => {
    // 前一半全部完成，后一半只有第 300 段在下。
    const segments = split(400 * MB, 400, (index) => (index < 200 ? 1 : 0)).map((segment, index) => ({
      ...segment,
      active: index === 300,
    }));
    const { parts } = flowFrame(segments, 400 * MB, 100);
    expect(parts.slice(0, 50).every((part) => part.end - part.head < 1e-9)).toBe(true);
    expect(parts.slice(50).every((part) => part.head === part.start)).toBe(true);
    expect(parts.findIndex((part) => part.active)).toBe(75);
    expect(parts.filter((part) => part.active)).toHaveLength(1);
  });

  test("越界和多报的字节被夹住", () => {
    const { parts } = flowFrame([{ startByte: 0, endByte: 199, downloadedBytes: 500, active: true }], 100, 10);
    expect(parts).toEqual([{ start: 0, end: 1, head: 1, active: false }]);
  });
});

describe("frameOf", () => {
  const segments = split(100, 4, () => 0.5);
  const track = { totalBytes: 100, segments, value: 0.5, accessibilityLabel: "" };

  test("完成时每段走满；暂停时不标活跃", () => {
    expect(covered(frameOf({ ...track, state: "done" }, 100).parts)).toBeCloseTo(1, 9);
    expect(frameOf({ ...track, state: "paused" }, 100).parts.some((part) => part.active)).toBe(false);
    expect(frameOf({ ...track, state: "running" }, 100).parts.every((part) => part.active)).toBe(true);
  });

  test("没有分段信息时画一整条", () => {
    expect(frameOf({ ...track, segments: [], state: "running" }, 100)).toEqual(wholeFrame(0.5));
  });
});

describe("flowStep", () => {
  const first = flowStep({ kind: "whole", moves: [] }, 1, flowFrame(split(100, 2, () => 0.2), 100, 10));

  test("首次出现直接就位，不从 0 长出来", () => {
    expect(first.moves.map(({ part, from }) => from === part.head)).toEqual([true, true]);
  });

  test("从已经画到的位置继续，上一段没走完也不跳", () => {
    const second = flowStep(first, 1, flowFrame(split(100, 2, () => 0.6), 100, 10));
    expect(second.moves[0].from).toBeCloseTo(0.1, 9);
    expect(second.moves[0].part.head).toBeCloseTo(0.3, 9);
    const third = flowStep(second, 0.5, flowFrame(split(100, 2, () => 1), 100, 10));
    expect(third.moves[0].from).toBeCloseTo(0.2, 9);
  });

  test("采样小幅回落时停住，不倒退；重新下载时直接回到起点", () => {
    const back = flowStep(first, 1, flowFrame(split(100, 2, () => 0.19), 100, 10));
    expect(back.moves[0].from).toBeCloseTo(0.1, 9);
    expect(back.moves[0].part.head).toBeCloseTo(0.1, 9);
    const again = flowStep(first, 1, flowFrame(split(100, 2, () => 0), 100, 10));
    expect(again.moves.map(({ part, from }) => [part.head, from])).toEqual([
      [0, 0],
      [0.5, 0.5],
    ]);
  });

  test("分段信息消失时整条从已覆盖的总量接着走", () => {
    const whole = flowStep(first, 1, wholeFrame(1));
    expect(whole.moves[0].from).toBeCloseTo(0.2, 9);
    expect(whole.moves[0].part.head).toBe(1);
  });
});
