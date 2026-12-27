// 文件表的索引：数据或勾选变化时整棵树只走一遍，各行直接查，不再各自扫一遍文件。
import { type PriorityLevel, priorityLevel } from "../../../shared/downloads";
import type { BtDirectory, BtTreeRow } from "../../../shared/files";
import type { BtFilesDto, BtTaskFileDto } from "../../../shared/protocol";

/** 一行（一个文件，或一个目录下的全部文件）的合计。 */
export interface RowStats {
  count: number;
  /** 其中勾选的个数。 */
  on: number;
  downloaded: number;
  /** 没有文件时为 null，不一致时为 `mixed`。 */
  level: PriorityLevel | "mixed" | null;
}

/** 按种子内下标存放；几万个文件时比 Map 省一大截。 */
export type FilesByIndex = readonly (BtTaskFileDto | undefined)[];

const EMPTY: RowStats = { count: 0, on: 0, downloaded: 0, level: null };

export function filesByIndex(files: readonly BtTaskFileDto[]): FilesByIndex {
  const result: (BtTaskFileDto | undefined)[] = [];
  for (const file of files) result[file.index] = file;
  return result;
}

/** 每个目录的合计，键是目录路径；要下载的算作勾选。`included` 是搜索匹配到的文件，null 表示全部。 */
export function indexDirectories(
  tree: BtDirectory,
  files: FilesByIndex,
  included: ReadonlySet<number> | null,
): ReadonlyMap<string, RowStats> {
  const result = new Map<string, RowStats>();
  // 相邻文件的优先级几乎总是一样，不必每个都换算。
  let raw = Number.NaN;
  let level: PriorityLevel = "normal";
  const visit = (node: BtDirectory): RowStats => {
    let count = 0;
    let on = 0;
    let downloaded = 0;
    let shared: RowStats["level"] = null;
    for (const child of node.dirs.values()) {
      const stats = visit(child);
      if (stats.count === 0) continue;
      count += stats.count;
      on += stats.on;
      downloaded += stats.downloaded;
      shared = shared === null || shared === stats.level ? stats.level : "mixed";
    }
    for (const { index } of node.files) {
      if (included !== null && !included.has(index)) continue;
      // 树只在路径或大小变化时重建，进度与优先级要取最新的。
      const file = files[index];
      if (file === undefined) continue;
      if (file.priority !== raw) {
        raw = file.priority;
        level = priorityLevel(raw);
      }
      count += 1;
      if (level !== "skip") on += 1;
      downloaded += file.downloaded;
      if (shared !== level) shared = shared === null ? level : "mixed";
    }
    const total = { count, on, downloaded, level: shared };
    result.set(node.path, total);
    return total;
  };
  visit(tree);
  return result;
}

export function statsOfRow(row: BtTreeRow, directories: ReadonlyMap<string, RowStats>, files: FilesByIndex): RowStats {
  if (row.type === "dir") return directories.get(row.path) ?? EMPTY;
  const file = files[row.file.index];
  if (file === undefined) return EMPTY;
  const level = priorityLevel(file.priority);
  return { count: 1, on: level === "skip" ? 0 : 1, downloaded: file.downloaded, level };
}

/** 批量选择里每个目录的勾选状态，键是目录路径。只随选择变化，与进度无关。 */
export function indexSelection(
  tree: BtDirectory,
  selected: ReadonlySet<number>,
  included: ReadonlySet<number> | null,
): ReadonlyMap<string, Pick<RowStats, "count" | "on">> {
  const result = new Map<string, Pick<RowStats, "count" | "on">>();
  const visit = (node: BtDirectory): Pick<RowStats, "count" | "on"> => {
    let count = 0;
    let on = 0;
    for (const child of node.dirs.values()) {
      const stats = visit(child);
      count += stats.count;
      on += stats.on;
    }
    for (const { index } of node.files) {
      if (included !== null && !included.has(index)) continue;
      count += 1;
      if (selected.has(index)) on += 1;
    }
    const total = { count, on };
    result.set(node.path, total);
    return total;
  };
  visit(tree);
  return result;
}

export const checkOf = ({ count, on }: Pick<RowStats, "count" | "on">): boolean | "mixed" =>
  on === 0 ? false : on === count ? true : "mixed";

/** 路径与大小都没变时，文件树不用重建。 */
export const sameShape = (left: readonly BtTaskFileDto[], right: readonly BtTaskFileDto[]): boolean =>
  left.length === right.length &&
  left.every((file, at) => {
    const other = right[at];
    return other !== undefined && other.index === file.index && other.size === file.size && other.path === file.path;
  });

/** 主机答复与上次完全一样时沿用上次的，界面不重算。 */
export const sameFiles = (left: BtFilesDto, right: BtFilesDto): boolean =>
  left.editable === right.editable &&
  left.files.length === right.files.length &&
  left.files.every((file, at) => {
    const other = right.files[at];
    return (
      other !== undefined &&
      other.downloaded === file.downloaded &&
      other.priority === file.priority &&
      other.index === file.index &&
      other.size === file.size &&
      other.path === file.path
    );
  });
