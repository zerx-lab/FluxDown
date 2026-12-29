// 从 `plugin-sdk/types/desktop.d.ts` 推出接口全集（`src/gpui/surface.gen.json`），并与各处登记的
// 能力限制汇成支持表（`src/gpui/support.json`）。用法：`bun scripts/gen-surface.ts [--check]`。
// TypeScript 7 没有 JS 解析接口，声明文件又是机器生成的规整格式，这里按括号深度切分即可。
import { existsSync, readdirSync, readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import * as core from "../src/gpui/support";
import { UNMAPPED_STYLES } from "../src/gpui/styles.gen";

const root = join(import.meta.dir, "..");
const source = readFileSync(join(root, "../plugin-sdk/types/desktop.d.ts"), "utf8");

export type Kind = "function" | "const" | "class" | "interface" | "type";
export interface Entry {
  /** 同名的接口与常量并存时记常量（运行时值）。 */
  kind: Kind;
  /** 实例成员（interface / class）。 */
  members?: string[];
  /** 常量对象上的成员（`Button.new`、`Background.solid`）。 */
  statics?: string[];
}

/** 去掉注释，保留字符串与模板类型原样。 */
function strip(text: string): string {
  return text.replace(/(\/\*[\s\S]*?\*\/|\/\/[^\n]*)|("(?:[^"\\\n]|\\.)*"|'(?:[^'\\\n]|\\.)*'|`(?:[^`\\]|\\.)*`)/g, (_, comment, literal) =>
    comment ? " " : literal,
  );
}

/** 按深度为 0 的分隔符切分；`closeEnds` 命中时以配平的 `}` 结束一段。 */
function split(body: string, closeEnds: (head: string) => boolean): string[] {
  const out: string[] = [];
  let depth = 0;
  let start = 0;
  let quote = "";
  const push = (end: number) => {
    const part = body.slice(start, end).trim();
    if (part) out.push(part);
    start = end + 1;
  };
  for (let i = 0; i < body.length; i++) {
    const c = body[i]!;
    if (quote) {
      if (c === "\\") i++;
      else if (c === quote) quote = "";
    } else if (c === '"' || c === "'" || c === "`") quote = c;
    else if (c === "{" || c === "(" || c === "[") depth++;
    else if (c === "}" || c === ")" || c === "]") {
      depth--;
      if (depth === 0 && c === "}" && closeEnds(body.slice(start, i).trimStart())) push(i + 1), (start = i + 1);
    } else if (c === ";" && depth === 0) push(i);
  }
  push(body.length);
  return out;
}

/** 第一个深度 0 的 `{…}` 的内容。 */
function braces(statement: string): string | undefined {
  const open = statement.indexOf("{");
  return open < 0 ? undefined : statement.slice(open + 1, statement.lastIndexOf("}"));
}

function members(body: string): string[] {
  const names = new Set<string>();
  for (const member of split(body, () => false)) {
    if (/^(private |constructor\b|\[)/.test(member)) continue;
    const match = /^(?:(?:readonly|abstract|static|declare|get|set)\s+)*(?:"([^"]+)"|([A-Za-z_$][\w$]*)|(\())/.exec(member);
    if (match) names.add(match[1] ?? match[2] ?? "call");
  }
  return [...names].sort();
}

const BLOCK = /^(?:export\s+)?(?:declare\s+)?(?:default\s+)?(?:abstract\s+)?(?:interface|class|module)\b/;

function declarations(body: string): Record<string, Entry> {
  const out: Record<string, Entry> = {};
  for (const statement of split(body, (head) => BLOCK.test(head))) {
    const match = /^(export\s+)?(?:declare\s+)?(?:abstract\s+)?(function|const|class|interface|type|var)\s+([A-Za-z_$][\w$]*)/.exec(statement);
    if (!match || !match[1]) continue;
    const kind = (match[2] === "var" ? "const" : match[2]) as Kind;
    const name = match[3]!;
    const entry: Entry = (out[name] ??= { kind });
    if (kind !== "interface" && kind !== "type") entry.kind = kind;
    const field = kind === "const" ? "statics" : "members";
    const object = kind === "interface" || kind === "class" || (kind === "const" && /^[^:]*:\s*\{/.test(statement));
    const inner = object ? braces(statement) : undefined;
    if (inner !== undefined) entry[field] = [...new Set([...(entry[field] ?? []), ...members(inner)])].sort();
  }
  return out;
}

const clean = strip(source);
const surface: Record<string, Record<string, Entry>> = {};
for (const statement of split(clean, (head) => BLOCK.test(head))) {
  const match = /declare module "([^"]+)"\s*\{/.exec(statement);
  if (match) surface[match[1]!] = declarations(statement.slice(statement.indexOf("{", match.index) + 1, statement.lastIndexOf("}")));
}

interface Limit {
  level: "degraded" | "unsupported";
  reason: string;
}
const limits: Record<string, Limit> = {};
const register = (level: Limit["level"], entries: Record<string, string>) => {
  for (const [id, reason] of Object.entries(entries)) limits[id] = { level, reason };
};
register("degraded", core.limits);
register("unsupported", core.unsupported);
const families = join(root, "src/gpui/components");
// 排序：登记顺序决定 support.json 的键顺序，目录枚举顺序因文件系统而异。
for (const group of readdirSync(families, { withFileTypes: true }).sort((a, b) => (a.name < b.name ? -1 : 1))) {
  const file = join(families, group.name, "support.ts");
  // 动态导入：家族目录在运行时发现，个别组可以没有限制清单。
  if (group.isDirectory() && existsSync(file)) register("degraded", ((await import(file)) as { limits: Record<string, string> }).limits);
}
for (const [method, field] of Object.entries(UNMAPPED_STYLES))
  register("unsupported", { [`gpui-kit.NativeElement.${method}`]: `NSH 没有对应的样式字段 ${field}，调用后无效果` });

// 支持表：全集里的每一项（值导出及其成员）默认 `full`，登记了限制的按限制标注。
const support: Record<string, "full" | Limit> = {};
const used = new Set<string>();
const add = (id: string) => {
  const limit = limits[id];
  if (limit) used.add(id);
  support[id] = limit ?? "full";
};
for (const [module, entries] of Object.entries(surface))
  for (const [name, entry] of Object.entries(entries)) {
    if (entry.kind === "type") continue;
    add(`${module}.${name}`);
    for (const member of new Set([...(entry.statics ?? []), ...(entry.members ?? [])])) add(`${module}.${name}.${member}`);
  }
// 全局对象与更细的限制（事件、参数）不在模块声明里，原样并入。
for (const [id, limit] of Object.entries(limits)) if (!used.has(id)) support[id] = limit;

const outputs = {
  "src/gpui/surface.gen.json": `${JSON.stringify(surface)}\n`,
  "src/gpui/support.json": `${JSON.stringify(support, null, 1)}\n`,
};
let stale = false;
for (const [name, text] of Object.entries(outputs)) {
  const file = join(root, name);
  if (!process.argv.includes("--check")) writeFileSync(file, text);
  else if (!existsSync(file) || readFileSync(file, "utf8") !== text) {
    console.error(`${name} 已过期：运行 \`bun scripts/gen-surface.ts\``);
    stale = true;
  }
}
const limited = Object.values(support).filter((value) => value !== "full").length;
console.log(`modules ${Object.keys(surface).length}, entries ${Object.keys(support).length}, limited ${limited}`);
if (stale) process.exit(1);
