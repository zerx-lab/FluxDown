// GridLayout 的布局算法，对应 gpui-base `grid_layout/layout.rs`：夹取限制、向上（左）压实、移动与缩放时推开。

export type Compaction = "vertical" | "horizontal" | "none";

export interface Area {
  id: string;
  col: number;
  row: number;
  col_span: number;
  row_span: number;
  min_col: number;
  min_row: number;
  max_col: number | null;
  max_row: number | null;
  locked: boolean;
}

export interface Rules {
  cols: number;
  compaction: Compaction;
  prevent_collision: boolean;
}

const overlaps = (a: Area, b: Area) =>
  a.col < b.col + b.col_span && b.col < a.col + a.col_span && a.row < b.row + b.row_span && b.row < a.row + a.row_span;

const collision = (placed: readonly Area[], item: Area) => placed.find((other) => other !== item && overlaps(other, item));

const sorted = (items: readonly Area[], compaction: Compaction) =>
  [...items].sort(compaction === "horizontal" ? (a, b) => a.col - b.col || a.row - b.row : (a, b) => a.row - b.row || a.col - b.col);

const clamp = (value: number, min: number, max: number) => Math.min(Math.max(value, min), max);

export function clampSpan(item: Area, col_span: number, row_span: number, cols: number): [number, number] {
  const maxCol = Math.max(item.max_col ?? Infinity, 1);
  const maxRow = Math.max(item.max_row ?? Infinity, 1);
  return [
    clamp(clamp(col_span, Math.min(item.min_col, maxCol), maxCol), 1, cols),
    Math.max(clamp(row_span, Math.min(item.min_row, maxRow), maxRow), 1),
  ];
}

/** 把 `item` 朝压实方向浮到不能再动为止（`placed` 是已就位的项）。 */
function float(item: Area, placed: readonly Area[], compaction: "vertical" | "horizontal", cols: number): void {
  if (compaction === "vertical") {
    item.row = Math.min(item.row, placed.reduce((floor, other) => Math.max(floor, other.row + other.row_span), 0));
    for (;;) {
      while (item.row > 0) {
        item.row--;
        if (collision(placed, item)) {
          item.row++;
          break;
        }
      }
      const other = collision(placed, item);
      if (!other) return;
      item.row = other.row + other.row_span;
    }
  }
  for (;;) {
    while (item.col > 0) {
      item.col--;
      if (collision(placed, item)) {
        item.col++;
        break;
      }
    }
    if (item.col + item.col_span > cols) {
      item.col = 0;
      item.row++;
      continue;
    }
    const other = collision(placed, item);
    if (!other) return;
    item.col = other.col + other.col_span;
    if (item.col + item.col_span > cols) {
      item.col = 0;
      item.row++;
    }
  }
}

/** 压实，或（不压实时）只把重叠项往下推；`priority` 是用户正在移动、应保住位置的项。 */
function settle(items: Area[], rules: Rules, priority?: Area): void {
  const placed = items.filter((item) => item.locked);
  if (rules.compaction !== "none") {
    for (const item of sorted(items, rules.compaction)) {
      if (item.locked) continue;
      float(item, placed, rules.compaction, rules.cols);
      placed.push(item);
    }
    return;
  }
  if (priority && !priority.locked) placed.push(priority);
  for (const item of sorted(items, "none")) {
    if (placed.includes(item)) continue;
    for (let other = collision(placed, item); other; other = collision(placed, item)) item.row = other.row + other.row_span;
    placed.push(item);
  }
}

export function normalize(input: readonly Area[], rules: Rules): Area[] {
  const items = input.map((item) => ({ ...item }));
  for (const item of items) {
    [item.col_span, item.row_span] = clampSpan(item, item.col_span, item.row_span, rules.cols);
    item.col = Math.min(item.col, rules.cols - item.col_span);
  }
  const locked: Area[] = [];
  for (const item of sorted(items, rules.compaction)) {
    if (!item.locked) continue;
    for (let other = collision(locked, item); other; other = collision(locked, item)) item.row = other.row + other.row_span;
    locked.push(item);
  }
  settle(items, rules);
  return items;
}

/** 窄屏单纯展示用的重排：忽略锁定，按宽屏阅读顺序向上压实。 */
export function reflowed(items: readonly Area[], cols: number): Area[] {
  const ordered = [...items].sort((a, b) => a.row - b.row || a.col - b.col).map((item) => ({ ...item, locked: false }));
  return normalize(ordered, { cols, compaction: "vertical", prevent_collision: false });
}

/** 把 `moved` 压着的项递归推到它下方。 */
function push(items: Area[], moved: Area, seen: Set<Area>): void {
  seen.add(moved);
  for (const other of sorted(items, "vertical")) {
    if (seen.has(other) || other.locked || !overlaps(moved, other)) continue;
    other.row = moved.row + moved.row_span;
    push(items, other, seen);
  }
}

function apply(items: readonly Area[], id: string, rules: Rules, edit: (item: Area) => void): Area[] | null {
  const next = items.map((item) => ({ ...item }));
  const item = next.find((entry) => entry.id === id);
  if (!item || item.locked) return null;
  edit(item);
  const blocked = next.filter((other) => other !== item && overlaps(other, item));
  if (rules.prevent_collision && blocked.length) return null;
  // 锁定项是墙。
  if (blocked.some((other) => other.locked)) return null;
  push(next, item, new Set());
  settle(next, rules, item);
  return next;
}

/** 按手势开始时的布局计算移动结果；规则拒绝时返回 `null`。 */
export const moveItem = (items: readonly Area[], id: string, col: number, row: number, rules: Rules) =>
  apply(items, id, rules, (item) => {
    item.col = clamp(col, 0, rules.cols - item.col_span);
    item.row = Math.max(row, 0);
  });

export const resizeItem = (items: readonly Area[], id: string, col_span: number, row_span: number, rules: Rules) =>
  apply(items, id, rules, (item) => {
    [item.col_span, item.row_span] = clampSpan(item, col_span, row_span, rules.cols - item.col);
  });
