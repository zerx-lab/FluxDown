// 测试里的文件：代替手机上只有浏览器能读写的目录，浏览历史存在那里。
import type { OpenOptions } from "nsh/test";

type Operation = "exists" | "readFile" | "writeFile" | "rename" | "unlink";

export class MemoryFiles {
  /** 现有的文件与内容。 */
  readonly contents: Map<string, string>;
  /** 每次写入的内容，按先后。 */
  readonly written: string[] = [];
  /** 界面做过的全部操作，按先后；失败的也算。 */
  readonly calls: Operation[] = [];
  private failing: Operation | null = null;

  constructor(contents: Readonly<Record<string, string>> = {}) {
    this.contents = new Map(Object.entries(contents));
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
        return this.contents.has(path);
      },
      readFile: (path: string) => {
        this.called("readFile");
        return this.read(path);
      },
      writeFile: (path: string, text: string) => {
        this.called("writeFile");
        this.written.push(text);
        this.contents.set(path, text);
      },
      rename: (from: string, to: string) => {
        this.called("rename");
        this.contents.set(to, this.read(from));
        this.contents.delete(from);
      },
      unlink: (path: string) => {
        this.called("unlink");
        this.read(path);
        this.contents.delete(path);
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
    const text = this.contents.get(path);
    if (text === undefined) throw new Error(`no such file: ${path}`);
    return text;
  }
}
