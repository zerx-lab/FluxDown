import { describe, expect, test } from "nsh/test";
import { cellGrid, MAX_CELLS, segmentCells } from "../segmentCells";

const segment = (index: number, size: number, downloadedBytes: number, active = false) => ({
  index,
  startByte: 0,
  endByte: size - 1,
  downloadedBytes,
  active,
});

describe("连接图的格子", () => {
  test("每段一格；多写的字节不超过整格，空的一段算完成", () => {
    const cells = segmentCells([segment(0, 100, 25, true), segment(1, 100, 140), segment(2, 0, 0)], true);
    expect(cells).toEqual([
      { share: 0.25, active: true },
      { share: 1, active: false },
      { share: 1, active: false },
    ]);
  });

  test("停下后没有活跃的格子", () => {
    expect(segmentCells([segment(0, 100, 25, true)], false)).toEqual([{ share: 0.25, active: false }]);
  });

  test("太多时相邻几段并成一格，按字节算比例", () => {
    const many = Array.from({ length: MAX_CELLS * 2 }, (_, index) => segment(index, index % 2 === 0 ? 300 : 100, index % 2 === 0 ? 300 : 0));
    const cells = segmentCells(many, true);
    expect(cells).toHaveLength(MAX_CELLS);
    expect(cells.every(({ share }) => share === 0.75)).toBe(true);
  });

  test("不论多少段、栏有多窄，都放得下", () => {
    for (const width of [0, 256, 326, 720]) {
      for (const count of [1, 8, 16, 17, 64, 65, MAX_CELLS]) {
        const { columns, rows, gap, height } = cellGrid(count, width);
        expect(columns >= 1 && columns * rows >= count).toBe(true);
        if (width > 0) expect((width - gap * (columns - 1)) / columns).toBeGreaterThan(5);
        if (width >= 256) expect(rows * (height + gap)).toBeLessThanOrEqual(90);
      }
    }
  });
});
