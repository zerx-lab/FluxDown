// 历史列表的行与数据源。行只带标识，内容用 `downloads.view(key)`、`downloads.group(groupId)` 读。
import type { ReadonlyListSource } from "nsh";
import type { RowKey } from "../shared/downloads";

/** 分组标题。 */
export interface HistoryBucket {
  readonly type: "bucket";
  readonly key: string;
  readonly label: string;
  /** 组内任务数，任务组按成员计。 */
  readonly count: number;
  readonly collapsed: boolean;
}

export interface HistoryTask {
  readonly type: "task";
  readonly key: RowKey;
}

/** 任务组合成的一行。 */
export interface HistoryGroup {
  readonly type: "group";
  readonly key: string;
  readonly groupId: string;
  readonly name: string;
  /** 符合筛选的成员数。 */
  readonly count: number;
  /** 符合筛选的成员，按组内显示的顺序。 */
  orderedKeys(): readonly RowKey[];
}

export type HistoryRow = HistoryBucket | HistoryTask | HistoryGroup;

/** 列表的全部行，直接交给 `List` 的 `each`；行或顺序变化时换一个新的。 */
export interface HistoryList extends ReadonlyListSource<HistoryRow>, Iterable<HistoryRow> {
  /** 分组标题的下标，给 `stickyHeaderIndices`。 */
  readonly headers: number[];
}

/** 一个分组。交给 `listOf` 之后 `rows` 不再改动。 */
export interface HistorySection {
  /** 不分组时为 `null`。 */
  readonly header: HistoryBucket | null;
  /** 折叠时为空。 */
  readonly rows: readonly HistoryRow[];
}

const sectionsOf = new WeakMap<object, readonly HistorySection[]>();

export function listOf(sections: readonly HistorySection[]): HistoryList {
  /** 每个分组第一行的下标。 */
  const starts: number[] = [];
  const headers: number[] = [];
  let length = 0;
  for (const { header, rows } of sections) {
    starts.push(length);
    if (header !== null) headers.push(length);
    length += rows.length + (header === null ? 0 : 1);
  }

  const list: HistoryList = {
    length,
    headers,
    at(index) {
      let low = 0;
      let high = starts.length - 1;
      while (low < high) {
        const middle = (low + high + 1) >>> 1;
        if (starts[middle] <= index) low = middle;
        else high = middle - 1;
      }
      const { header, rows } = sections[low];
      const offset = index - starts[low];
      if (header === null) return rows[offset];
      return offset === 0 ? header : rows[offset - 1];
    },
    // 没有它，列表上方增删一行时，正在看的内容会跟着跳。
    spliceFrom(previous) {
      const before = sectionsOf.get(previous);
      if (before === undefined) return undefined;
      const from = sharedHead(before, sections);
      const tail = Math.min(sharedTail(before, sections), previous.length - from, length - from);
      return [from, previous.length - from - tail, length - from - tail];
    },
    *[Symbol.iterator]() {
      for (const { header, rows } of sections) {
        if (header !== null) yield header;
        yield* rows;
      }
    },
  };
  sectionsOf.set(list, sections);
  return list;
}

const sameRow = (left: HistoryRow, right: HistoryRow): boolean => left === right || left.key === right.key;

/** 开头有多少行相同。没有变化的分组沿用同一个数组，整段跳过。 */
function sharedHead(left: readonly HistorySection[], right: readonly HistorySection[]): number {
  let count = 0;
  for (let at = 0; at < left.length && at < right.length; at += 1) {
    const [a, b] = [left[at], right[at]];
    if (a.header?.key !== b.header?.key) return count;
    if (a.header !== null) count += 1;
    const length = Math.min(a.rows.length, b.rows.length);
    if (a.rows !== b.rows) {
      for (let row = 0; row < length; row += 1) if (!sameRow(a.rows[row], b.rows[row])) return count + row;
    }
    count += length;
    if (a.rows.length !== b.rows.length) return count;
  }
  return count;
}

/** 末尾有多少行相同。 */
function sharedTail(left: readonly HistorySection[], right: readonly HistorySection[]): number {
  let count = 0;
  for (let back = 1; back <= left.length && back <= right.length; back += 1) {
    const [a, b] = [left[left.length - back], right[right.length - back]];
    const length = Math.min(a.rows.length, b.rows.length);
    if (a.rows !== b.rows) {
      for (let row = 1; row <= length; row += 1) {
        if (!sameRow(a.rows[a.rows.length - row], b.rows[b.rows.length - row])) return count + row - 1;
      }
    }
    count += length;
    if (a.rows.length !== b.rows.length || a.header?.key !== b.header?.key) return count;
    if (a.header !== null) count += 1;
  }
  return count;
}
