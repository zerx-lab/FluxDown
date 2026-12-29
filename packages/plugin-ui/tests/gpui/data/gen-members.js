// 从 `plugin-sdk/types/desktop.d.ts` 取出 data 组每个导出的全部成员，写成 members.json 供覆盖测试使用。
// 用法：`bun tests/gpui/data/gen-members.js`。
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const source = readFileSync(join(import.meta.dir, "../../../../plugin-sdk/types/desktop.d.ts"), "utf8").replace(/\/\*[\s\S]*?\*\//g, "");

function moduleBody(name) {
  const start = source.indexOf(`declare module "${name}" {`);
  const end = source.indexOf("\ndeclare module ", start + 1);
  return source.slice(start, end < 0 ? undefined : end);
}

/** 从 `open`（一个 `{`）起取配平的内容。 */
function braces(text, open) {
  let depth = 0;
  for (let i = open; i < text.length; i++) {
    if (text[i] === "{") depth++;
    else if (text[i] === "}" && --depth === 0) return text.slice(open + 1, i);
  }
  throw new Error("unbalanced braces");
}

/** 深度 0 的成员名；返回类型为 `never` 的是运行时拒绝的方法。 */
function members(body) {
  const methods = new Set();
  const refused = new Set();
  let depth = 0;
  let part = "";
  const flush = () => {
    const match = /^\s*(?:readonly\s+)?([a-zA-Z_]\w*)\s*(?:<[^(]*)?[(?:]/.exec(part);
    if (match && !match[1].startsWith("__")) (/\):\s*never\s*$/.test(part.trim()) ? refused : methods).add(match[1]);
    part = "";
  };
  for (const c of body) {
    if ("{([".includes(c)) depth++;
    else if ("})]".includes(c)) depth--;
    if (depth === 0 && c === ";") flush();
    else part += c;
  }
  flush();
  return { methods: [...methods].sort(), refused: [...refused].sort() };
}

function declared(module, pattern) {
  const body = moduleBody(module);
  const match = pattern.exec(body);
  if (!match) throw new Error(`not found in ${module}: ${pattern}`);
  return members(braces(body, body.indexOf("{", match.index + match[0].length - 1)));
}

const element = (module, name) => declared(module, new RegExp(`export type ${name}Element = Omit<NativeElement,[^>]*> & \\{`));
const face = (module, name) => declared(module, new RegExp(`export interface ${name}\\b[^{]*\\{`));
const statics = (module, name) => declared(module, new RegExp(`export const ${name}: \\{`)).methods;

const COMPONENT = [
  "Table", "TableHeader", "TableBody", "TableFooter", "TableRow", "TableHead", "TableCell", "TableCaption", "DataTable", "Tree", "TreeItem",
  "Resizable", "ResizablePanel", "Scroll", "Scrollbar", "GridLayout", "GridItem", "GridDragHandle",
];

const out = {
  elements: Object.fromEntries(COMPONENT.map((name) => [name, element("gpui-component", name)])),
  componentStatics: Object.fromEntries(
    [...COMPONENT, "DataTableState", "ScrollbarHandle", "GridLayoutState"].map((name) => [name, statics("gpui-component", name)]),
  ),
  componentStates: Object.fromEntries(
    ["DataTableState", "ScrollbarHandle", "GridLayoutState"].map((name) => [name, face("gpui-component", name).methods]),
  ),
  baseStatics: Object.fromEntries(
    ["TableRow", "TableHead", "TableCell", "Scrollbar", "DockArea"].map((name) => [name, statics("gpui-base", name)]),
  ),
  baseExports: [
    "Table", "TableHeader", "TableBody", "TableRow", "TableHead", "TableCell", "TableCaption", "h_resizable", "v_resizable", "resizable_panel",
    "Scrollbar", "DockArea", "dock_area", "dock_content",
  ],
  dockArea: face("gpui-base", "DockArea").methods,
  dockElement: face("gpui-base", "DockAreaElement").methods,
};
writeFileSync(join(import.meta.dir, "members.json"), `${JSON.stringify(out, null, 1)}\n`);
console.log(JSON.stringify(out));
