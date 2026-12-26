// 拖动排序的计算（纯函数）。行首尾相接，`heights` 是当前顺序下每行的高度。

/** 从 `from` 移到 `to` 时，这一行要走的距离。 */
export function slotOffset(heights: readonly number[], from: number, to: number): number {
  let offset = 0;
  for (let index = from + 1; index <= to; index += 1) offset += heights[index];
  for (let index = to; index < from; index += 1) offset -= heights[index];
  return offset;
}

/** 拖动了 `distance` 时离得最近的位置。 */
export function slotAt(heights: readonly number[], from: number, distance: number): number {
  const step = distance < 0 ? -1 : 1;
  let nearest = from;
  let gap = Math.abs(distance);
  for (let to = from + step; to >= 0 && to < heights.length; to += step) {
    const next = Math.abs(distance - slotOffset(heights, from, to));
    if (next >= gap) break;
    nearest = to;
    gap = next;
  }
  return nearest;
}

/** 拖动中，其余各行让出的距离。 */
export function shiftOf(index: number, from: number, to: number, height: number): number {
  if (index > from && index <= to) return -height;
  if (index < from && index >= to) return height;
  return 0;
}

export function moved<T>(items: readonly T[], from: number, to: number): T[] {
  const next = [...items];
  next.splice(to, 0, ...next.splice(from, 1));
  return next;
}
