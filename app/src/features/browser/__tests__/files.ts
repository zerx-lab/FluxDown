// 测试里的文件：代替手机上只有浏览器能读写的目录，浏览历史存在那里。
import type { OpenOptions } from "nsh/test";

type Operation = "exists" | "readFile" | "writeFile" | "rename" | "unlink";

/** 数据目录里的位置。测试自己没有数据目录，被测的应用有一个临时的，所以完整路径两边不同。 */
export const inDataDir = (path: string): string => path.slice(path.lastIndexOf("/browser/") + 1);

export class MemoryFiles {
  /** 现有的文件与内容，按数据目录里的位置。 */
  readonly contents: Map<string, string>;
  /** 每次写入的内容，按先后。 */
  readonly written: string[] = [];
  /** 界面做过的全部操作，按先后；失败的也算。 */
  readonly calls: Operation[] = [];
  private failing: Operation | null = null;

  constructor(contents: Readonly<Record<string, string>> = {}) {
    this.contents = new Map(Object.entries(contents).map(([path, text]) => [inDataDir(path), text]));
  }

  /** 下一次这个操作失败。 */
  failNext(operation: Operation): void {
    this.failing = operation;
  }

  /** 交给 `open` 的替身。 */
  readonly modules: NonNullable<OpenOptions["modules"]> = {
    "fs/promises": {
      exists: (path: string) => {
        this.called("exists");
        return this.contents.has(inDataDir(path));
      },
      readFile: (path: string) => {
        this.called("readFile");
        return this.read(path);
      },
      writeFile: (path: string, text: string) => {
        this.called("writeFile");
        this.written.push(text);
        this.contents.set(inDataDir(path), text);
      },
      rename: (from: string, to: string) => {
        this.called("rename");
        this.contents.set(inDataDir(to), this.read(from));
        this.contents.delete(inDataDir(from));
      },
      unlink: (path: string) => {
        this.called("unlink");
        this.read(path);
        this.contents.delete(inDataDir(path));
      },
    },
  };

  private called(operation: Operation): void {
    this.calls.push(operation);
    if (this.failing !== operation) return;
    this.failing = null;
    throw new Error(`${operation} failed`);
  }

  private read(path: string): string {
    const text = this.contents.get(inDataDir(path));
    if (text === undefined) throw new Error(`no such file: ${path}`);
    return text;
  }
}
