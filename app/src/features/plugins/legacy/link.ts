// 旧桌面脚本在手机上的链接器：原生 NSH 只能载入一个 JS 源文件，不能 `import` 包内文件也不能 eval，
// 所以把包内 ES 模块改写成函数模块，拼成一段接在 gpui 运行时（`packages/plugin-ui/gpui.tsx`）之前的代码。
// 结果只做一件事：把模块表放到 `globalThis.__fluxdownPackage`，求值与 `import()` 由运行时完成。

import { cyclicModule, locateModule, missingModule, unsupportedModule } from "../../../shared/pluginScript";
import { parseModule, type Edit } from "./parse";

/** 改写后的模块拿到的上下文。 */
export interface ModuleContext {
  meta: { url: string };
  import(specifier: unknown): Promise<object>;
  /** 本模块导出的绑定：读取时取当前值。 */
  export(bindings: [exported: string, get: () => unknown][]): void;
  /** `export { a as b } from`。 */
  from(source: object, names: [exported: string, imported: string][]): void;
  /** `export * from`。 */
  star(source: object): void;
  /** 具名导入的名字必须存在。 */
  need(source: object, names: string[]): void;
}

export type LinkedModule =
  /** `deps` 依次对应 `run` 的后续参数：包内路径，或宿主模块名。 */
  | { deps: string[]; run: (module: ModuleContext, ...deps: object[]) => Promise<void> }
  | { json: string }
  /** 链接不了的模块，载入到它时抛出。 */
  | { error: string };

export interface LinkedPackage {
  entry: string;
  /** 用到的 NSH 标准模块。 */
  std: [name: string, namespace: object][];
  modules: [path: string, module: LinkedModule][];
}

/** gpui 兼容层提供的模块（`packages/plugin-ui/src/gpui/modules.ts`）。 */
const GPUI = ["gpui-kit", "gpui", "gpui-base", "gpui-component", "gpui-shell", "gpui-fps", "fluxdown", "process", "net", "fs/promises", "os"];
/** 其余同网页端，用 NSH 的同名标准模块，用到哪个才导入哪个。 */
const STANDARD = ["buffer", "console", "crypto", "path", "url", "websocket", "zlib"];

/** 宿主模块名（与 NSH 一致：`node:x` 即 `x`）；不是宿主模块返回 null。 */
function hostModule(specifier: string): string | null {
  const name = specifier.replace(/^node:/, "");
  return GPUI.includes(name) || STANDARD.includes(name) ? name : null;
}

type Has = (path: string) => boolean;

/** 依赖的落点：包内路径或宿主模块名。 */
function locate(base: string, specifier: string, has: Has): string {
  const target = locateModule(base, specifier, has, (name) => hostModule(name) !== null) ?? hostModule(specifier);
  if (target === null) throw new Error(unsupportedModule(specifier));
  return target;
}

const member = (object: string, name: string) =>
  /^[A-Za-z_$][\w$]*$/.test(name) ? `${object}.${name}` : `${object}[${JSON.stringify(name)}]`;

function transform(path: string, code: string, has: Has): { deps: string[]; run: string; dynamic: (string | null)[] } {
  const parsed = parseModule(code, path);
  const deps: string[] = [];
  const reexports: string[] = [];
  const stars: string[] = [];
  const bindings: string[] = [];
  /** 包内模块的绑定会变，引用处改为读来源；宿主模块的不变，直接取值。 */
  const live = new Map<string, string>();
  const exports = [...parsed.exports];
  for (const entry of parsed.entries) {
    const target = locate(path, entry.specifier, has);
    let index = deps.indexOf(target);
    if (index < 0) index = deps.push(target) - 1;
    const source = `__fdI${index}`;
    if (entry.kind === "from") reexports.push(`__fdm.from(${source},${JSON.stringify(entry.names)});`);
    else if (entry.kind === "star") {
      if (entry.as === null) stars.push(`__fdm.star(${source});`);
      else exports.push([entry.as, source]);
    } else {
      const named = entry.bindings.filter((binding) => binding.name !== "*").map((binding) => binding.name);
      if (has(target) && named.length > 0) bindings.push(`__fdm.need(${source},${JSON.stringify(named)});`);
      for (const { local, name } of entry.bindings) {
        if (name === "*") bindings.push(`const ${local}=${source};`);
        else if (has(target)) live.set(local, member(source, name));
        else bindings.push(`const ${local}=${member(source, name)};`);
      }
    }
  }

  const edits: Edit[] = [...parsed.edits];
  for (const { name, start, end, shorthand, call } of parsed.references) {
    const access = live.get(name);
    if (access === undefined) continue;
    if (shorthand) edits.push({ start, end, text: `${name}:${access}` });
    else if (call === null) edits.push({ start, end, text: access });
    // 直接调用时不能把来源对象当 `this` 传进去。
    else edits.push({ start, end, text: `${access}.call` }, { start: call, end: call + 1, text: "(void 0," });
  }
  edits.sort((a, b) => a.start - b.start || a.end - b.end);
  let body = "";
  let copied = 0;
  for (const edit of edits) {
    body += code.slice(copied, edit.start) + edit.text;
    copied = edit.end;
  }
  body += code.slice(copied);

  const getters = exports.map(([exported, local]) => `[${JSON.stringify(exported)},()=>${live.get(local) ?? local}]`);
  const params = ["__fdm", ...deps.map((_, index) => `__fdI${index}`)].join(",");
  const header = [`__fdm.export([${getters.join(",")}]);`, ...reexports, ...stars, ...bindings].join("\n");
  return { deps, run: `async function(${params}){\n${header}\n${body}\n}`, dynamic: parsed.dynamic };
}

type Built = { deps: string[]; code: string } | { error: string };

/**
 * `files` 是插件包里的文本文件（相对包根的路径），`entry` 是视图脚本。
 * 缺模块、循环依赖、解析不了时抛错，文字与网页端相同；只能经 `import()` 到达的模块，运行到时才报。
 */
export function linkLegacy(files: readonly { path: string; text: string }[], entry: string): string {
  const sources = new Map<string, string>();
  for (const { path, text } of files) if (/\.(m?js|json)$/.test(path)) sources.set(path, text);
  const has: Has = (path) => sources.has(path);
  const built = new Map<string, Built>();
  const std = new Set<string>();
  const queue = [entry];
  let everything = false;
  const reach = (target: string) => {
    if (has(target)) queue.push(target);
    else if (STANDARD.includes(target)) std.add(target);
  };

  function build(path: string): Built {
    const text = sources.get(path);
    if (text === undefined) return { error: missingModule(path) };
    const code = text.replace(/^\uFEFF/, "").replace(/^#!.*/, "");
    try {
      if (path.endsWith(".json")) {
        JSON.parse(code);
        return { deps: [], code: `{json:${JSON.stringify(code)}}` };
      }
      const { deps, run, dynamic } = transform(path, code, has);
      deps.forEach(reach);
      for (const specifier of dynamic) {
        if (specifier === null) {
          // 说明符运行时才知道：整个包都要备着。
          if (!everything) {
            everything = true;
            queue.push(...sources.keys());
            for (const name of STANDARD) std.add(name);
          }
          continue;
        }
        try {
          reach(locate(path, specifier, has));
        } catch {
          // 运行到这个 `import()` 时由运行时按同样的文字报错。
        }
      }
      return { deps, code: `{deps:${JSON.stringify(deps)},run:${run}}` };
    } catch (error) {
      return { error: error instanceof Error ? error.message : String(error) };
    }
  }

  // `queue` 在遍历中增长。
  for (const path of queue) if (!built.has(path)) built.set(path, build(path));

  // 入口的静态依赖现在就查，视图打开前就能说明原因。
  const checked = new Set<string>();
  const check = (path: string, linking: string[]) => {
    if (checked.has(path)) return;
    if (linking.includes(path)) throw new Error(cyclicModule(linking, path));
    const module = built.get(path)!;
    if ("error" in module) throw new Error(module.error);
    linking.push(path);
    for (const dep of module.deps) if (has(dep)) check(dep, linking);
    linking.pop();
    checked.add(path);
  };
  check(entry, []);

  const names = [...std];
  const imports = names.map((name, index) => `import * as __fdStd${index} from ${JSON.stringify(name)};\n`).join("");
  const namespaces = names.map((name, index) => `[${JSON.stringify(name)},__fdStd${index}]`).join(",");
  const modules = [...built]
    .map(([path, module]) => `[${JSON.stringify(path)},${"error" in module ? `{error:${JSON.stringify(module.error)}}` : module.code}]`)
    .join(",\n");
  return `${imports}globalThis.__fluxdownPackage={entry:${JSON.stringify(entry)},std:[${namespaces}],modules:[\n${modules}\n]};`;
}
