// 连接图的格子（纯函数）：每段一格，太多时相邻几段并成一格；格子大小随数量收紧。
import type { FlowSegment } from "./flow";

export interface SegmentCell {
  /** 已完成 0-1。 */
  share: number;
  /** 有连接正在写。 */
  active: boolean;
}

/** 再多就看不清，也画得太高。 */
export const MAX_CELLS = 240;

/** `running` 为假时没有活跃的格子。 */
export function segmentCells(segments: readonly FlowSegment[], running: boolean, limit = MAX_CELLS): SegmentCell[] {
  const per = Math.max(1, Math.ceil(segments.length / limit));
  const cells: SegmentCell[] = [];
  for (let from = 0; from < segments.length; from += per) {
    let done = 0;
    let size = 0;
    let active = false;
    for (const segment of segments.slice(from, from + per)) {
      const length = Math.max(0, segment.endByte - segment.startByte + 1);
      size += length;
      done += Math.min(length, Math.max(0, segment.downloadedBytes));
      active ||= running && segment.active === true;
    }
    // 空的一段没有要下载的内容，算已完成。
    cells.push({ share: size > 0 ? done / size : 1, active });
  }
  return cells;
}

export interface CellGrid {
  columns: number;
  rows: number;
  /** 一格的高度。 */
  height: number;
  gap: number;
}

/** 少的时候一行高格子，多了换成几行小格子。 */
export function cellGrid(count: number, width: number): CellGrid {
  const [least, height, gap] = count <= 16 ? [10, 32, 4] : count <= 64 ? [10, 16, 3] : [6, 8, 2];
  const columns = Math.max(1, Math.min(count, Math.floor((width + gap) / (least + gap))));
  return { columns, rows: Math.ceil(count / columns), height, gap };
}
