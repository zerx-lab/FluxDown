// 从 `desktop.d.ts` 取出本组每个导出声明的全部方法名，写进 `members.gen.ts`（NSH 测试读不到应用目录外的文件）。
// 用法：`bun tests/gpui/rich/gen-members.mjs`。
import { join } from "node:path";

const NAMES = [
  "BarChart", "LineChart", "AreaChart", "PieChart", "RadarChart", "Editor", "EditorState", "Diff", "DiffState",
  "Carousel", "CarouselState", "CarouselContent", "CarouselItem", "CarouselPrevious", "CarouselNext", "CarouselPagination",
  "CarouselPaginationItem", "Settings", "SettingPage", "SettingGroup", "SettingItem", "Questionnaire", "QuestionnaireItem",
  "QuestionnaireChoice", "QuestionnaireInput",
];

// 先去掉注释，花括号配对才可靠。
const source = (await Bun.file(join(import.meta.dir, "../../../../plugin-sdk/types/desktop.d.ts")).text()).replace(/\/\*[\s\S]*?\*\//g, "");

/** `open` 处的 `{` 到与之配对的 `}`。 */
function block(text, open) {
  let depth = 0;
  for (let i = open; i < text.length; i++) {
    if (text[i] === "{") depth++;
    else if (text[i] === "}" && --depth === 0) return text.slice(open + 1, i);
  }
  throw new Error("花括号不配对");
}

const start = source.indexOf('declare module "gpui-component" {');
const body = source.slice(start, source.indexOf("\n}\n", start));
const out = {};
for (const name of NAMES) {
  const declared = new RegExp(`\\n  export const ${name}\\b[^\\n]*`).exec(body);
  if (!declared) throw new Error(`没有导出 ${name}`);
  const element = /\): (\w+Element)\b/.exec(declared[0])?.[1] ?? `${name}Element`;
  const head = new RegExp(`\\n  export (?:type ${element} = [^\\n]*& (?=\\{)|interface (?:${element}|${name})\\b[^\\n{]*(?=\\{))`).exec(body);
  if (!head) throw new Error(`${name} 没有成员声明`);
  const members = [...block(body, head.index + head[0].length).matchAll(/(?:^ {4}|[{;] )(\w+)\(([^)]*)/gm)]
    .filter((found) => !found[2].includes("never"))
    .map((found) => found[1]);
  out[name] = [...new Set(members)];
}

await Bun.write(
  join(import.meta.dir, "members.gen.ts"),
  `// 由 gen-members.mjs 生成，勿手改。\nexport const MEMBERS: Record<string, string[]> = ${JSON.stringify(out, null, 2)};\n`,
);
console.log(JSON.stringify(out));
