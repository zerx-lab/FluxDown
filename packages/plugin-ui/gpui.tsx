// gpui-shell 兼容层入口，两种宿主两种载入插件脚本的办法：
// 网页宿主链接插件的散装 ES 模块时从 `globalThis.__fluxdownModules` 取导出，再经 `globalThis.__fluxdownLoadEntry`
// 交回插件的根模块；手机上插件模块先改写成函数模块（`app/src/features/plugins/legacy/link.ts`）接在本文件的
// 构建结果之前，模块表放在 `globalThis.__fluxdownPackage`，求值与 `import()` 在这里完成。
import { mount } from "nsh";
import { cyclicModule, locateModule, missingModule, moduleURLOf, unsupportedModule } from "../../web/src/pages/plugins/nsh/scan";
import type { LinkedPackage, ModuleContext } from "../../app/src/features/plugins/legacy/link";
import { App } from "./src/gpui/App";
import { namespaces } from "./src/gpui/modules";
import { processExports } from "./src/gpui/std";
import { gpuiWindow, localStorage, sessionStorage } from "./src/gpui/window";

interface Globals {
  window?: object;
  __fluxdownModules?: Record<string, Record<string, unknown>>;
  __fluxdownLoadEntry?: () => Promise<{ default?: unknown }>;
  __fluxdownPackage?: LinkedPackage;
  __fluxdownAssetBase?: string;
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

type Namespace = Record<string, unknown>;

/** 导出是取值器（活绑定）；`configurable` 供 `export *` 撞名时删掉。 */
function binding(exports: Namespace, name: string, get: () => unknown): void {
  Object.defineProperty(exports, name, { get, enumerable: true, configurable: true });
}

/** 手机端模块表的求值器：返回载入入口模块的函数。 */
function linkedEntry({ entry, std, modules }: LinkedPackage): () => Promise<Namespace> {
  const records = new Map(modules);
  const standard = new Map(std);
  const has = (path: string) => records.has(path);
  const hosts = new Map<string, Namespace>();
  const loaded = new Map<string, Promise<Namespace>>();
  const checked = new Set<string>();

  /** 宿主模块也包成取值器，`export *` 与再导出能认出是同一个绑定。 */
  const host = (specifier: string): Namespace | undefined => {
    const name = specifier.replace(/^node:/, "");
    let wrapped = hosts.get(name);
    if (wrapped) return wrapped;
    const values = Object.hasOwn(namespaces, name) ? namespaces[name] : (standard.get(name) as Namespace | undefined);
    if (!values) return undefined;
    wrapped = Object.create(null) as Namespace;
    for (const key of Object.keys(values)) binding(wrapped, key, () => values[key]);
    hosts.set(name, wrapped);
    return wrapped;
  };

  /** 求值前先查整张静态依赖图：缺模块、循环依赖时什么都不执行。 */
  const check = (path: string, linking: string[]): void => {
    if (checked.has(path)) return;
    if (linking.includes(path)) throw new Error(cyclicModule(linking, path));
    const record = records.get(path);
    if (!record) throw new Error(missingModule(path));
    if ("error" in record) throw new Error(record.error);
    if ("deps" in record) {
      linking.push(path);
      for (const dep of record.deps) {
        if (has(dep)) check(dep, linking);
        else if (!host(dep)) throw new Error(unsupportedModule(dep));
      }
      linking.pop();
    }
    checked.add(path);
  };

  const context = (path: string, exports: Namespace): ModuleContext => {
    const explicit = new Set<string>();
    const ambiguous = new Set<string>();
    const getter = (source: object, name: string): (() => unknown) => {
      const get = Object.getOwnPropertyDescriptor(source, name)?.get;
      if (!get) throw new SyntaxError(`模块没有导出 ${name}（来自 ${path}）`);
      return get as () => unknown;
    };
    const own = (name: string, get: () => unknown) => {
      binding(exports, name, get);
      explicit.add(name);
    };
    return {
      meta: { url: moduleURLOf(path) },
      import: async (specifier) => {
        const name = String(specifier);
        const target = locateModule(path, name, has, (candidate) => host(candidate) !== undefined);
        if (target === null || !has(target)) {
          const namespace = host(name);
          if (!namespace) throw new Error(unsupportedModule(name));
          return namespace;
        }
        check(target, []);
        return load(target);
      },
      export: (bindings) => {
        for (const [name, get] of bindings) own(name, get);
      },
      from: (source, names) => {
        for (const [name, imported] of names) own(name, getter(source, imported));
      },
      star: (source) => {
        for (const name of Object.keys(source)) {
          if (name === "default" || explicit.has(name) || ambiguous.has(name)) continue;
          const get = getter(source, name);
          const existing = Object.getOwnPropertyDescriptor(exports, name);
          if (!existing) binding(exports, name, get);
          else if (existing.get !== get) {
            // 两个 `export *` 给出同名的不同绑定：按 ESM 谁都不导出。
            delete exports[name];
            ambiguous.add(name);
          }
        }
      },
      need: (source, names) => {
        for (const name of names) getter(source, name);
      },
    };
  };

  const evaluate = async (path: string): Promise<Namespace> => {
    const record = records.get(path)!;
    const exports = Object.create(null) as Namespace;
    if ("json" in record) {
      const value: unknown = JSON.parse(record.json);
      binding(exports, "default", () => value);
    } else if ("run" in record) {
      const deps: object[] = [];
      for (const dep of record.deps) deps.push(has(dep) ? await load(dep) : host(dep)!);
      await record.run(context(path, exports), ...deps);
    }
    return exports;
  };
  const load = (path: string): Promise<Namespace> => {
    let pending = loaded.get(path);
    if (!pending) loaded.set(path, (pending = evaluate(path)));
    return pending;
  };

  return async () => {
    check(entry, []);
    return load(entry);
  };
}

installGlobals();
globals.__fluxdownModules = namespaces;

/** 挂载一个脚本根视图；`modules` 追加或覆盖模块导出。返回卸载函数。 */
export function boot(modules: Record<string, Record<string, unknown>>, ViewClass: unknown): () => void {
  Object.assign(namespaces, modules);
  return mount(() => <App load={async () => ViewClass} />);
}

const linked = globals.__fluxdownPackage;
if (linked) {
  // 手机上包内资源放在入口旁的 `assets/` 下。
  globals.__fluxdownAssetBase = "asset:/";
  globals.__fluxdownLoadEntry = linkedEntry(linked);
}
const loadEntry = globals.__fluxdownLoadEntry;
if (loadEntry) mount(() => <App load={async () => (await loadEntry()).default} />);
