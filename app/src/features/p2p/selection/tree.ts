// 种子的文件与文件夹，按目录树的先序编号；筛选与排序的规则在这里，勾选在 `picker.ts`。
import type { BtCategory, BtDirectory, BtSort } from "../../../shared/files";
import { btCategory, btExtension, buildBtTree } from "../../../shared/files";
import type { BtFileDto } from "../../../shared/protocol";

export interface BtFilterState {
  query: string;
  category: BtCategory;
  /** 小写、不带点；空串为不限。 */
  extension: string;
  /** 字节；0 为不限。 */
  minSize: number;
}

export const NO_FILTER: BtFilterState = { query: "", category: "all", extension: "", minSize: 0 };

export interface Folder {
  name: string;
  parent: number;
  depth: number;
  /** 子树内文件的位置区间 `[start, end)`；直属文件从 `own` 开始。 */
  start: number;
  own: number;
  end: number;
  folders: number[];
}

export class BtTree {
  readonly files: BtFileDto[] = [];
  readonly folders: Folder[] = [];
  /** 每个文件所在的文件夹与大小。 */
  readonly parentOf: number[] = [];
  readonly sizes: number[] = [];
  readonly totalSize: number;
  /** 有这些大类与扩展名，按文件数从多到少。 */
  readonly categories: readonly { id: Exclude<BtCategory, "all">; count: number }[];
  readonly extensions: readonly { name: string; count: number }[];

  private readonly extensionOf: string[] = [];
  private readonly categoryOf = new Map<string, Exclude<BtCategory, "all">>();
  private lowerPaths: string[] | null = null;
  private readonly orders = new Map<string, number[]>();

  constructor(files: readonly BtFileDto[]) {
    this.addFolder(buildBtTree(files), -1, -1);
    this.totalSize = this.sizes.reduce((sum, size) => sum + size, 0);

    const counts = new Map<string, number>();
    for (const extension of this.extensionOf) counts.set(extension, (counts.get(extension) ?? 0) + 1);
    const categories = new Map<Exclude<BtCategory, "all">, number>();
    for (const [extension, count] of counts) {
      const category = btCategory(`x.${extension}`);
      this.categoryOf.set(extension, category);
      categories.set(category, (categories.get(category) ?? 0) + count);
    }
    this.categories = [...categories].map(([id, count]) => ({ id, count })).sort((a, b) => b.count - a.count);
    this.extensions = [...counts]
      .filter(([name]) => name !== "")
      .map(([name, count]) => ({ name, count }))
      .sort((a, b) => b.count - a.count || (a.name < b.name ? -1 : 1));
  }

  private addFolder(node: BtDirectory, parent: number, depth: number): number {
    const id = this.folders.length;
    const start = this.files.length;
    const folder: Folder = { name: node.name, parent, depth, start, own: start, end: start, folders: [] };
    this.folders.push(folder);
    for (const child of node.dirs.values()) folder.folders.push(this.addFolder(child, id, depth + 1));
    folder.own = this.files.length;
    for (const file of node.files) {
      this.files.push(file);
      this.parentOf.push(id);
      this.sizes.push(Math.max(0, file.size));
      this.extensionOf.push(btExtension(file.path));
    }
    folder.end = this.files.length;
    return id;
  }

  fileName(at: number): string {
    const { path } = this.files[at]!;
    return path.slice(path.lastIndexOf("/") + 1) || path;
  }

  /** 符合筛选的文件记为 1。 */
  match(filter: BtFilterState): Uint8Array {
    const { category, extension, minSize, ...rest } = filter;
    const query = rest.query.trim().toLowerCase();
    if (query !== "") this.lowerPaths ??= this.files.map((file) => file.path.toLowerCase());
    const matched = new Uint8Array(this.files.length);
    for (let at = 0; at < matched.length; at += 1) {
      const own = this.extensionOf[at]!;
      if (extension !== "" && own !== extension) continue;
      if (category !== "all" && this.categoryOf.get(own) !== category) continue;
      if (this.sizes[at]! < minSize) continue;
      if (query !== "" && !this.lowerPaths![at]!.includes(query)) continue;
      matched[at] = 1;
    }
    return matched;
  }

  /** 按大小排时用 `sizes`：文件夹里符合筛选的总大小。 */
  sortFolders(ids: readonly number[], column: BtSort["column"], sign: number, sizes: readonly number[]): number[] {
    if (column === "size") return [...ids].sort((a, b) => sign * (sizes[a]! - sizes[b]!));
    const names = new Map(ids.map((id) => [id, this.folders[id]!.name.toLowerCase()]));
    return [...ids].sort((a, b) => sign * compare(names.get(a)!, names.get(b)!));
  }

  /** 每个文件夹的直属文件在自己那一段里排好；每种排序只算一次。 */
  fileOrder(column: BtSort["column"], sign: number): number[] {
    const key = `${column}${sign}`;
    const known = this.orders.get(key);
    if (known !== undefined) return known;
    const names = column === "name" ? this.files.map((_, at) => this.fileName(at).toLowerCase()) : null;
    const by =
      names === null
        ? (a: number, b: number) => sign * (this.sizes[a]! - this.sizes[b]!)
        : (a: number, b: number) => sign * compare(names[a]!, names[b]!);
    const order = this.files.map((_, at) => at);
    for (const { own, end } of this.folders) {
      if (end - own < 2) continue;
      order.slice(own, end).sort(by).forEach((at, offset) => {
        order[own + offset] = at;
      });
    }
    this.orders.set(key, order);
    return order;
  }
}

const compare = (a: string, b: string): number => (a === b ? 0 : a < b ? -1 : 1);
