import { describe, expect, type LayoutTreeNode, test } from "nsh/test";
import { MANUAL, numbered, openDownloads, openMenu, overflowing, type Screen, setTasks } from "./harness";

/** 手机横屏。前两种放不下两栏。 */
const LANDSCAPE = [
  [640, 360],
  [667, 375],
  [800, 360],
  [891, 411],
] as const;

const WINDOWS = [
  { name: "小屏", width: 320, height: 480, fontScale: 1 },
  { name: "小屏大字号", width: 320, height: 640, fontScale: 1.6 },
  { name: "手机大字号", width: 390, height: 844, fontScale: 1.6 },
  { name: "横屏单栏", width: 640, height: 360, fontScale: 1 },
  { name: "横屏单栏大字号", width: 667, height: 375, fontScale: 1.6 },
  { name: "横屏低高度", width: 700, height: 340, fontScale: 1 },
  { name: "横屏双栏大字号", width: 800, height: 360, fontScale: 1.6 },
  { name: "平板", width: 1024, height: 768, fontScale: 1 },
] as const;

describe("手机横屏：首屏完整显示两行任务，导航在左侧不挡内容（#1163）", () => {
  for (const [width, height] of LANDSCAPE) {
    test(`${width} × ${height}`, async () => {
      const { app } = await openDownloads({ open: { width, height } });
      const second = app.layout("id:transfer-t-stream")!;
      expect(second.y + second.height).toBeLessThanOrEqual(height);
      const rail = app.layout("id:side-rail")!;
      expect(rail).toMatchObject({ x: 0, height });
      expect(second.x).toBeGreaterThanOrEqual(rail.width);
      for (const name of ["role:button[新建下载]", "role:tab[下载]", "role:tab[设置]"]) {
        const box = app.layout(name)!;
        expect(box.y).toBeGreaterThanOrEqual(0);
        expect(box.y + box.height).toBeLessThanOrEqual(height);
      }
    });
  }
});

/** 列表视口里从上往下的第一个任务行。 */
function firstRow({ app }: Screen): { id: string; y: number } {
  const rows: { id: string; y: number; bottom: number }[] = [];
  const walk = (nodes: readonly LayoutTreeNode[]) => {
    for (const { testID, frame, hidden, children } of nodes) {
      if (hidden) continue;
      if (testID?.startsWith("row-")) rows.push({ id: testID, y: Math.round(frame.y), bottom: frame.y + frame.height });
      else walk(children);
    }
  };
  walk(app.layoutTree());
  const { y: top } = app.layout("id:history")!;
  const first = rows.sort((a, b) => a.y - b.y).find((row) => row.bottom > top);
  if (first === undefined) throw new Error("列表里没有任务行");
  return { id: first.id, y: first.y };
}

describe("旋转后停在原来的那一行", () => {
  // 长文件名在竖屏折成两行，横屏只占一行：两种排法的总高度差很多。
  const mixed = Array.from({ length: 400 }, (_, index) =>
    numbered(index, index % 3 === 0 ? { fileName: `很长的文件名在竖屏时折成两行而横屏时只占一行-${index}.bin` } : {}),
  );
  for (const [long, short] of LANDSCAPE) {
    test(`${short} × ${long} 与横屏往返`, async () => {
      const screen = await openDownloads({
        ...MANUAL,
        open: { ...MANUAL.open, width: short, height: long },
        before: (core) => setTasks(core, mixed),
      });
      const { app } = screen;
      await app.scroll("id:history", 12_000);
      const portrait = firstRow(screen);
      await app.setViewport(long, short);
      expect(firstRow(screen).id).toBe(portrait.id);
      // 横屏里没有滚动过，转回来分毫不差。
      await app.setViewport(short, long);
      expect(firstRow(screen)).toEqual(portrait);

      await app.setViewport(long, short);
      await app.scroll("id:history", 3000);
      const landscape = firstRow(screen);
      expect(landscape.id).not.toBe(portrait.id);
      await app.setViewport(short, long);
      expect(firstRow(screen).id).toBe(landscape.id);
    });
  }
});

describe("各种窗口都不裁切", () => {
  for (const { name, width, height, fontScale } of WINDOWS) {
    test(`${name}：${width} × ${height}，字号 ${fontScale}`, async () => {
      const screen = await openDownloads({ open: { width, height, fontScale } });
      const { app, core } = screen;
      core.advance(1000);
      await screen.until("MB/s");
      expect(overflowing(screen, width)).toEqual([]);
      for (const id of ["open-search", "open-more", "total-speed", "pause-all", "transfer-main-t-iso", "open-filters"]) {
        const box = app.layout(`id:${id}`);
        expect({ id, drawn: box !== null && box.width >= 40 && box.height >= 32 }).toEqual({ id, drawn: true });
      }
      // 首屏至少看得到第一个任务的名称与按钮。
      const first = app.layout("id:transfer-t-iso");
      expect(first!.y + 40).toBeLessThan(height);

      await openMenu(screen, "id:transfer-t-iso");
      await app.press("选择");
      await app.waitFor("id:picked-actions");
      expect(overflowing(screen, width)).toEqual([]);
      const bar = app.layout("id:picked-actions")!;
      expect(bar.y + bar.height).toBeLessThanOrEqual(height);
      await app.back();

      await app.press("id:open-filters");
      await app.waitFor("筛选与排序");
      expect(overflowing(screen, width)).toEqual([]);
    });
  }
});
