// BT 文件选择的模型。2 万个文件也要在一帧内响应，所以不逐次复制选择、不重扫整个清单：
// 文件按目录树的先序编号，每个文件夹对应连续的一段；勾选数随改动沿父级增减。
// 筛选、排序、文件夹勾选的结果与 `shared/files` 的 `btTreeView`、`btCheckState` 一致（见测试）。
import type { Signal } from "nsh";
import { signal } from "nsh";
import type { BtSort } from "../../../shared/files";
import type { BtFileDto } from "../../../shared/protocol";
import { type BtFilterState, BtTree, NO_FILTER } from "./tree";

/** 列表第一行：名称与保存位置。其余行 ≥ 0 是文件位置，< 0 是文件夹（取负为编号）。 */
export const HEAD_ROW = Number.MIN_SAFE_INTEGER;

export const isFolder = (row: number): boolean => row < 0 && row !== HEAD_ROW;

export type CheckState = boolean | "mixed";

/** 文件多于这个数，打开时只展开到第一处分叉。 */
const COLLAPSE_ABOVE = 100;

interface Sweep {
  anchor: number;
  at: number;
  value: boolean;
  /** 划选开始前的勾选；划回去时恢复。 */
  before: Uint8Array;
}

export class BtPicker {
  readonly tree: BtTree;
  /** 当前要显示的行。 */
  readonly rows: Signal<readonly number[]> = signal<readonly number[]>([]);
  readonly filter: Signal<BtFilterState> = signal(NO_FILTER);
  readonly sort: Signal<BtSort> = signal<BtSort>({ column: "name", direction: "original" });

  private readonly collapsed: Uint8Array;
  private readonly picked: Uint8Array;
  /** 符合筛选的文件；没有筛选时为 null。 */
  private matched: Uint8Array | null = null;
  /** 每个文件夹里符合筛选的文件数、大小，以及其中已勾选的数量。 */
  private readonly matching: number[] = [];
  private readonly matchingSize: number[] = [];
  private readonly hits: number[] = [];
  private count = 0;
  private size = 0;
  private sweep: Sweep | null = null;
  /** 勾选变化的次数；读勾选的绑定靠它更新。 */
  private readonly revision = signal(0);

  /** `initial` 是文件下标；空数组为全部文件，与协议一致。 */
  constructor(files: readonly BtFileDto[], initial: readonly number[]) {
    this.tree = new BtTree(files);
    this.picked = new Uint8Array(this.tree.files.length);
    const wanted = initial.length > 0 ? new Set(initial) : null;
    this.tree.files.forEach((file, at) => {
      if (wanted !== null && !wanted.has(file.index)) return;
      this.picked[at] = 1;
      this.count += 1;
      this.size += this.tree.sizes[at]!;
    });

    this.collapsed = new Uint8Array(this.tree.folders.length);
    if (this.tree.files.length > COLLAPSE_ABOVE) {
      let open = this.tree.folders[0]!;
      this.collapsed.fill(1);
      while (open.folders.length === 1 && open.own === open.end) {
        this.collapsed[open.folders[0]!] = 0;
        open = this.tree.folders[open.folders[0]!]!;
      }
    }
    this.recount();
    this.layout();
  }

  // —— 读取 ——

  get hasFolders(): boolean {
    return this.tree.folders.length > 1;
  }

  selectedCount(): number {
    this.revision();
    return this.count;
  }

  selectedSize(): number {
    this.revision();
    return this.size;
  }

  /** 提交用的文件下标，升序。 */
  selectedIndices(): number[] {
    return this.tree.files.filter((_, at) => this.picked[at] === 1).map((file) => file.index).sort((a, b) => a - b);
  }

  filtering(): boolean {
    const { query, category, extension, minSize } = this.filter();
    return query.trim() !== "" || category !== "all" || extension !== "" || minSize > 0;
  }

  /** 全选框管的文件数：没有筛选时是全部，否则只算符合条件的。 */
  scopeCount(): number {
    this.rows();
    return this.matching[0]!;
  }

  scopeState(): CheckState {
    return this.folderState(0);
  }

  state(row: number): CheckState {
    if (row === HEAD_ROW) return false;
    if (row < 0) return this.folderState(-row);
    this.revision();
    return this.picked[row] === 1;
  }

  name(row: number): string {
    if (row === HEAD_ROW) return "";
    if (row < 0) return this.tree.folders[-row]!.name;
    return this.tree.fileName(row);
  }

  depth(row: number): number {
    if (row === HEAD_ROW) return 0;
    return row < 0 ? this.tree.folders[-row]!.depth : this.tree.folders[this.tree.parentOf[row]!]!.depth + 1;
  }

  /** 文件大小，或文件夹里符合筛选的总大小。 */
  sizeOf(row: number): number {
    this.rows();
    return row < 0 ? (this.matchingSize[-row] ?? 0) : (this.tree.sizes[row] ?? 0);
  }

  /** 文件夹里符合筛选的文件数。 */
  countOf(row: number): number {
    this.rows();
    return this.matching[-row] ?? 0;
  }

  /** 筛选时文件夹总是展开。 */
  isCollapsed(row: number): boolean {
    this.rows();
    return isFolder(row) && this.matched === null && this.collapsed[-row] === 1;
  }

  // —— 显示 ——

  setFilter(patch: Partial<BtFilterState>): void {
    this.filter.update((current) => ({ ...current, ...patch }));
    this.matched = this.filtering() ? this.tree.match(this.filter()) : null;
    this.recount();
    this.layout();
    this.revision.update((n) => n + 1);
  }

  setSort(sort: BtSort): void {
    this.sort.set(sort);
    this.layout();
  }

  toggleCollapsed(row: number): void {
    if (!isFolder(row)) return;
    this.collapsed[-row] = this.collapsed[-row] === 1 ? 0 : 1;
    this.layout();
  }

  collapseAll(collapsed: boolean): void {
    this.collapsed.fill(collapsed ? 1 : 0);
    this.layout();
  }

  /** 按当前筛选重算每个文件夹的数量；子文件夹的编号总比父级大，倒着累加。 */
  private recount(): void {
    const { matched, picked, matching, matchingSize, hits } = this;
    for (let id = this.tree.folders.length - 1; id >= 0; id -= 1) {
      const folder = this.tree.folders[id]!;
      let total = 0;
      let size = 0;
      let hit = 0;
      for (let at = folder.own; at < folder.end; at += 1) {
        if (matched !== null && matched[at] === 0) continue;
        total += 1;
        size += this.tree.sizes[at]!;
        hit += picked[at]!;
      }
      for (const child of folder.folders) {
        total += matching[child]!;
        size += matchingSize[child]!;
        hit += hits[child]!;
      }
      matching[id] = total;
      matchingSize[id] = size;
      hits[id] = hit;
    }
  }

  private layout(): void {
    this.sweep = null;
    const rows: number[] = this.matched === null ? [HEAD_ROW] : [];
    const { column, direction } = this.sort();
    const sign = direction === "original" ? 0 : direction === "ascending" ? 1 : -1;
    const order = sign === 0 ? null : this.tree.fileOrder(column, sign);
    const visit = (id: number): void => {
      const folder = this.tree.folders[id]!;
      const children = sign === 0 ? folder.folders : this.tree.sortFolders(folder.folders, column, sign, this.matchingSize);
      for (const child of children) {
        if (this.matching[child] === 0) continue;
        rows.push(-child);
        if (this.matched !== null || this.collapsed[child] === 0) visit(child);
      }
      for (let slot = folder.own; slot < folder.end; slot += 1) {
        const at = order === null ? slot : order[slot]!;
        if (this.matched === null || this.matched[at] === 1) rows.push(at);
      }
    };
    visit(0);
    this.rows.set(rows);
  }

  // —— 勾选 ——

  /** 切换一行；文件夹半选时先全选。只动符合筛选的文件。 */
  toggle(row: number): void {
    if (row === HEAD_ROW) return;
    this.setRow(row, this.state(row) !== true);
    this.changed();
  }

  /** 切换全选框管的全部文件。 */
  toggleScope(): void {
    this.setRange(0, this.tree.files.length, this.scopeState() !== true);
    this.changed();
  }

  /** 从第 `index` 行开始划选，划过的行都变成与它相反的状态。 */
  beginSweep(index: number): boolean {
    const row = this.rows()[index];
    if (row === undefined || row === HEAD_ROW) return false;
    this.sweep = { anchor: index, at: index, value: this.state(row) !== true, before: this.picked.slice() };
    this.sweepRow(index, true);
    this.changed();
    return true;
  }

  /** 划到第 `index` 行；退回的行恢复原样。返回是否经过了新的行。 */
  sweepTo(index: number): boolean {
    const { sweep } = this;
    if (sweep === null) return false;
    const next = Math.max(0, Math.min(this.rows().length - 1, index));
    if (next === sweep.at) return false;
    const [oldLow, oldHigh] = span(sweep.anchor, sweep.at);
    const [low, high] = span(sweep.anchor, next);
    for (let i = oldLow; i <= oldHigh; i += 1) if (i < low || i > high) this.sweepRow(i, false);
    for (let i = low; i <= high; i += 1) if (i < oldLow || i > oldHigh) this.sweepRow(i, true);
    sweep.at = next;
    this.changed();
    return true;
  }

  get sweeping(): boolean {
    return this.sweep !== null;
  }

  endSweep(): void {
    this.sweep = null;
  }

  private sweepRow(index: number, inside: boolean): void {
    const sweep = this.sweep!;
    const row = this.rows()[index]!;
    // 展开的文件夹由它下面看得见的行决定。
    if (row === HEAD_ROW || (row < 0 && !this.isCollapsed(row))) return;
    if (inside) {
      this.setRow(row, sweep.value);
      return;
    }
    const [start, end] = row < 0 ? [this.tree.folders[-row]!.start, this.tree.folders[-row]!.end] : [row, row + 1];
    for (let at = start; at < end; at += 1) this.set(at, sweep.before[at] === 1);
  }

  private setRow(row: number, value: boolean): void {
    if (row >= 0) this.set(row, value);
    else this.setRange(this.tree.folders[-row]!.start, this.tree.folders[-row]!.end, value);
  }

  private setRange(start: number, end: number, value: boolean): void {
    for (let at = start; at < end; at += 1) {
      if (this.matched === null || this.matched[at] === 1) this.set(at, value);
    }
  }

  private set(at: number, value: boolean): void {
    if ((this.picked[at] === 1) === value) return;
    const step = value ? 1 : -1;
    this.picked[at] = value ? 1 : 0;
    this.count += step;
    this.size += step * this.tree.sizes[at]!;
    if (this.matched !== null && this.matched[at] === 0) return;
    for (let id = this.tree.parentOf[at]!; id >= 0; id = this.tree.folders[id]!.parent) this.hits[id]! += step;
  }

  private folderState(id: number): CheckState {
    this.revision();
    const hit = this.hits[id]!;
    return hit === 0 ? false : hit === this.matching[id] ? true : "mixed";
  }

  private changed(): void {
    this.revision.update((n) => n + 1);
  }
}

const span = (a: number, b: number): [number, number] => (a < b ? [a, b] : [b, a]);
