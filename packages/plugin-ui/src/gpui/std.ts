// 浏览器里做不到的标准模块：进程、TCP、文件。错误文字与 gpui-shell 未授权时一致。
// 其余标准模块（buffer / path / url / crypto / zlib / console / websocket）由 NSH 同名模块提供；
// `os` 也是，仅 `homedir` 例外：源码里它无需授权、常在 render 中调用，浏览器没有主目录，返回 "~"。

import { arch, EOL, platform } from "os";

const web = "(not available in the web view)";

const fsError = (access: "read" | "write") =>
  new Error(`filesystem ${access} is not granted; declare capabilities.fs.${access} in the manifest ${web}`);
const reading = () => Promise.reject(fsError("read"));
const writing = () => Promise.reject(fsError("write"));

export const fsPromises = {
  readFile: reading,
  readdir: reading,
  exists: reading,
  stat: reading,
  lstat: reading,
  readlink: reading,
  writeFile: writing,
  unlink: writing,
  rmdir: writing,
  mkdir: writing,
  rename: writing,
};

const execError = (command: unknown) =>
  new Error(`running \`${String(command)}\` is not granted; add it to capabilities.fs.execute in the manifest ${web}`);

const processModule = {
  run: (command: string) => Promise.reject(execError(command)),
  spawn(command: string): never {
    throw execError(command);
  },
  exit(): never {
    throw new Error(`process.exit is not granted ${web}`);
  },
  nextTick(callback: (...args: unknown[]) => void, ...args: unknown[]): void {
    queueMicrotask(() => callback(...args));
  },
  platform: "web",
  arch: "wasm32",
  env: Object.freeze({}) as Readonly<Record<string, string | undefined>>,
  dataDir: undefined,
};
export const processExports = { ...processModule, default: processModule };

const net = {
  connect: (host: string, port: number) =>
    Promise.reject(new Error(`network access to ${host}:${port} is not granted; raw TCP is ${web.slice(1, -1)}`)),
};
export const netExports = { ...net, default: net };

export const fsExports = { ...fsPromises, default: fsPromises };

const os = { platform, arch, EOL, homedir: () => "~" };
export const osExports = { ...os, default: os };
