// 模型与 `shared/files` 的规则逐项比对，再检查 2 万个文件下的耗时。
import { describe, expect, test } from "nsh/test";
import type { BtSort } from "../../../../shared/files";
import { btCheckState, btSelectionStats, btTreeView, buildBtTree } from "../../../../shared/files";
import type { BtFileDto } from "../../../../shared/protocol";
import { BtPicker, HEAD_ROW } from "../picker";
import { type BtFilterState, NO_FILTER } from "../tree";

const SMALL: BtFileDto[] = [
  { index: 7, path: "剧集/第一季/E02.mkv", size: 300 },
  { index: 2, path: "剧集/第一季/E01.mkv", size: 500 },
  { index: 3, path: "剧集/第一季/E01.srt", size: 5 },
  { index: 9, path: "剧集/花絮/a.MKV", size: 200 },
  { index: 4, path: "剧集/README", size: 0 },
  { index: 5, path: "cover.jpg", size: 40 },
];

const rowsOf = (picker: BtPicker): string[] => picker.rows().filter((row) => row !== HEAD_ROW).map((row) => picker.name(row));
const at = (picker: BtPicker, name: string): number => picker.rows().findIndex((row) => row !== HEAD_ROW && picker.name(row) === name);

function big(count: number): BtFileDto[] {
  const extensions = ["mkv", "srt", "flac", "jpg"];
  return Array.from({ length: count }, (_, index) => ({
    index,
    path: `Root/Season ${index % 40}/Disc ${index % 5}/[Group] Show Name - ${index}.${extensions[index % 4]}`,
    size: index * 1000,
  }));
}

describe("与共用规则一致", () => {
  const sorts: BtSort[] = [
    { column: "name", direction: "original" },
    { column: "name", direction: "ascending" },
    { column: "name", direction: "descending" },
    { column: "size", direction: "ascending" },
    { column: "size", direction: "descending" },
  ];
  const filters: Partial<BtFilterState>[] = [{}, { query: " E01 " }, { category: "video" }, { extension: "mkv", query: "第一季" }, { minSize: 200 }];

  test("每种筛选与排序的行、大小、勾选状态", () => {
    const tree = buildBtTree(SMALL);
    const selected = new Set([2, 3, 5]);
    for (const patch of filters) {
      for (const sort of sorts) {
        const picker = new BtPicker(SMALL, [...selected]);
        picker.setFilter(patch);
        picker.setSort(sort);
        const minSize = patch.minSize ?? 0;
        const view = btTreeView(tree, patch, sort, new Set(), minSize > 0 ? (file) => file.size >= minSize : undefined);
        const expected = view.rows.map((row) => [
          row.name,
          row.depth,
          row.type === "dir" ? row.size : row.file.size,
          row.type === "dir" ? btCheckState(row.indices, selected) : selected.has(row.file.index),
        ]);
        const actual = picker.rows()
          .filter((row) => row !== HEAD_ROW)
          .map((row) => [picker.name(row), picker.depth(row), picker.sizeOf(row), picker.state(row) === "mixed" ? "indeterminate" : picker.state(row)]);
        expect(actual).toEqual(expected);
      }
    }
  });

  test("数量与总大小始终按全部已勾选的文件算，提交原始下标", () => {
    const picker = new BtPicker(SMALL, []);
    expect(picker.selectedCount()).toBe(6);
    picker.setFilter({ extension: "mkv" });
    picker.toggleScope();
    expect(picker.selectedIndices()).toEqual([3, 4, 5]);
    picker.setFilter(NO_FILTER);
    const stats = btSelectionStats(SMALL, new Set(picker.selectedIndices()));
    expect([picker.selectedCount(), picker.selectedSize()]).toEqual([stats.count, stats.size]);
    expect(picker.state(picker.rows()[at(picker, "第一季")]!)).toBe("mixed");
  });
});

describe("连选", () => {
  test("划过的行变成与起点相反的状态，划回去恢复原样", () => {
    const picker = new BtPicker(SMALL, [3]);
    picker.beginSweep(at(picker, "E02.mkv"));
    picker.sweepTo(at(picker, "a.MKV"));
    expect(picker.selectedIndices()).toEqual([2, 3, 7, 9]);
    picker.sweepTo(at(picker, "E02.mkv"));
    expect(picker.selectedIndices()).toEqual([3, 7]);
    picker.endSweep();
    expect(picker.sweepTo(0)).toBe(false);
  });

  test("收起的文件夹整个选中，展开的只算看得见的行", () => {
    const picker = new BtPicker(SMALL, [5]);
    picker.toggleCollapsed(picker.rows()[at(picker, "第一季")]!);
    picker.beginSweep(at(picker, "第一季"));
    picker.sweepTo(at(picker, "花絮"));
    expect(picker.selectedIndices()).toEqual([2, 3, 5, 7]);
  });
});

test("文件很多时只展开到第一处分叉", () => {
  const picker = new BtPicker(big(200), []);
  expect(rowsOf(picker).slice(0, 2)).toEqual(["Root", "Season 0"]);
  expect(rowsOf(picker).length).toBe(41);
});

test("2 万个文件：勾选与连选在一帧内，筛选不超过几帧", () => {
  const files = big(20_000);
  const timed = (name: string, limit: number, run: () => void) => {
    const start = performance.now();
    run();
    const spent = performance.now() - start;
    console.log(`${name}: ${spent.toFixed(1)} ms`);
    expect(spent).toBeLessThan(limit);
  };
  let picker!: BtPicker;
  timed("建树", 600, () => (picker = new BtPicker(files, [])));
  timed("全部展开", 200, () => picker.collapseAll(false));
  timed("切换一个文件", 8, () => picker.toggle(5));
  timed("连选 20 行", 16, () => {
    picker.beginSweep(10);
    for (let row = 11; row < 31; row += 1) picker.sweepTo(row);
    picker.endSweep();
  });
  timed("切换全部", 100, () => picker.toggleScope());
  timed("首次按名称筛选", 200, () => picker.setFilter({ query: "show" }));
  timed("再输入一个字", 100, () => picker.setFilter({ query: "123" }));
  timed("按大小排序", 400, () => {
    picker.setFilter(NO_FILTER);
    picker.setSort({ column: "size", direction: "descending" });
  });
  timed("按名称排序", 600, () => picker.setSort({ column: "name", direction: "ascending" }));
});
