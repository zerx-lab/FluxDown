// gpui-shell 兼容层入口。网页宿主链接插件的散装 ES 模块时从 `globalThis.__fluxdownModules` 取导出，
// 再经 `globalThis.__fluxdownLoadEntry` 交回插件的根模块。
import { mount } from "nsh";
import { App } from "./src/gpui/App";
import { namespaces } from "./src/gpui/modules";
import { processExports } from "./src/gpui/std";
import { gpuiWindow, localStorage, sessionStorage } from "./src/gpui/window";

interface Globals {
  window?: object;
  __fluxdownModules?: Record<string, Record<string, unknown>>;
  __fluxdownLoadEntry?: () => Promise<{ default?: unknown }>;
}
const globals = globalThis as unknown as Globals;

function define(target: object, name: string, value: unknown): void {
  Object.defineProperty(target, name, { value, configurable: true, writable: true });
}

/** 脚本用的全局量。浏览器里的 `window` 不可替换，方法直接装在它上面。 */
function installGlobals(): void {
  const target = typeof globals.window === "object" ? globals.window : {};
  if (globals.window !== target) define(globalThis, "window", target);
  for (const [name, value] of Object.entries(gpuiWindow)) define(target, name, value);
  define(globalThis, "localStorage", localStorage);
  define(globalThis, "sessionStorage", sessionStorage);
  define(globalThis, "process", processExports.default);
}

installGlobals();
globals.__fluxdownModules = namespaces;

/** 挂载一个脚本根视图；`modules` 追加或覆盖模块导出。返回卸载函数。 */
export function boot(modules: Record<string, Record<string, unknown>>, ViewClass: unknown): () => void {
  Object.assign(namespaces, modules);
  return mount(() => <App load={async () => ViewClass} />);
}

const loadEntry = globals.__fluxdownLoadEntry;
if (loadEntry) mount(() => <App load={async () => (await loadEntry()).default} />);
