// 打包手机上随包的两个插件运行时：gpui 兼容层与可移植视图渲染器。
// `app/scripts/build-ui.ts` 与 `run-plugins.ts` 共用。原生外壳只认 JS 源码，不带字节码。
import { rm } from "node:fs/promises";
import { join } from "node:path";
import { parseModule } from "../../../app/src/features/plugins/legacy/parse";

export const RUNTIMES = ["portable", "gpui"] as const;
export type Runtime = (typeof RUNTIMES)[number];
const ROOT = join(import.meta.dir, "..");

/**
 * 把打包结果的模块级绑定收进函数。手机上插件脚本的改写结果接在 gpui 运行时之前、同属一个模块作用域，
 * 不收起来的话，脚本里没声明的名字（全局量）可能撞上压缩后的短名字。
 */
export function isolate(code: string): string {
  const { entries, edits, dynamic } = parseModule(code, "bundle.js");
  if (dynamic.length > 0 || code.includes("import.meta")) throw new Error("运行时里出现了 import() 或 import.meta");
  const imports: string[] = [];
  const bindings: string[] = [];
  for (const [index, entry] of entries.entries()) {
    if (entry.kind !== "import") throw new Error(`运行时里出现了再导出：${entry.specifier}`);
    const namespace = `__fdR${index}`;
    imports.push(`import*as ${namespace} from ${JSON.stringify(entry.specifier)};`);
    for (const { local, name } of entry.bindings) {
      bindings.push(`const ${local}=${name === "*" ? namespace : `${namespace}[${JSON.stringify(name)}]`};`);
    }
  }
  let body = "";
  let copied = 0;
  for (const edit of edits.sort((a, b) => a.start - b.start)) {
    body += code.slice(copied, edit.start) + edit.text;
    copied = edit.end;
  }
  body += code.slice(copied);
  const isolated = `${imports.join("")}\n(function(){\n${bindings.join("")}\n${body}\n})();\n`;
  // 函数体里不能有顶层 await；语法不对在构建时就失败。
  new Bun.Transpiler().scan(isolated);
  return isolated;
}

/** 产出 `bundle.js`、`app.json`、`capabilities.json` 与 `assets/`（有的话）。 */
export async function buildRuntime(nsh: string, name: Runtime, out: string): Promise<void> {
  await Bun.$`${nsh} build --release --out ${out} ${`${name}.tsx`}`.cwd(ROOT);
  await Promise.all(["bundle.nshc", "bundle.js.map"].map((file) => rm(join(out, file), { force: true })));
  if (name !== "gpui") return;
  const bundle = Bun.file(join(out, "bundle.js"));
  await Bun.write(bundle, isolate(await bundle.text()));
}
