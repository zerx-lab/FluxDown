// 从 `desktop.d.ts` 取出本组每个导出声明的全部方法名，写进 `members.gen.ts`（NSH 测试读不到应用目录外的文件）。
// 用法：`bun tests/gpui/display/gen-members.mjs`。
import { join } from "node:path";

const GROUPS = {
  "gpui-component": [
    "Attachment", "Bubble", "Marker", "Message", "MessageScroller", "MessageScrollerState", "ShimmerText", "Empty",
    "EmptyHeader", "EmptyMedia", "EmptyTitle", "EmptyDescription", "EmptyContent", "Badge", "Tag", "Link", "Kbd",
    "LiveRegion", "Alert", "InfoAlert", "SuccessAlert", "WarningAlert", "ErrorAlert", "Breadcrumb", "Clipboard",
    "GroupBox", "StatusBar", "TitleBar", "Toolbar", "Avatar", "Progress", "Icon", "Text", "Image", "DescriptionItem",
    "DescriptionList", "Notification",
  ],
  "gpui-base": ["Link", "TextView", "Progress", "ProgressTrack", "ProgressIndicator", "Avatar", "AvatarImage", "AvatarFallback"],
  "gpui-fps": [],
};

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

const out = {};
const functions = [];
for (const [module, names] of Object.entries(GROUPS)) {
  const start = source.indexOf(`declare module "${module}" {`);
  const body = source.slice(start, source.indexOf("\n}\n", start));
  if (module === "gpui-fps") {
    functions.push(...[...body.matchAll(/export function (\w+)\(/g)].map((found) => found[1]));
    continue;
  }
  out[module] = {};
  for (const name of names) {
    const declared = new RegExp(`\\n  export const ${name}\\b[^\\n]*`).exec(body);
    if (!declared) throw new Error(`${module} 没有导出 ${name}`);
    // 元素类型从构造器声明里取（`Alert` 系列共用 `AlertElement`）；状态接口与导出同名。
    const element = /\): (\w+Element)\b/.exec(declared[0])?.[1] ?? `${name}Element`;
    const head = new RegExp(`\\n  export (?:type ${element} = [^\\n]*& (?=\\{)|interface (?:${element}|${name})\\b[^\\n{]*(?=\\{))`).exec(body);
    const members = head
      ? [...block(body, head.index + head[0].length).matchAll(/(?:^ {4}|[{;] )(\w+)\(([^)]*)/gm)]
          .filter((found) => !found[2].includes("never"))
          .map((found) => found[1])
      : [];
    out[module][name] = [...new Set(members)];
  }
}

await Bun.write(
  join(import.meta.dir, "members.gen.ts"),
  `// 由 gen-members.mjs 生成，勿手改。\nexport const MEMBERS: Record<"gpui-component" | "gpui-base", Record<string, string[]>> = ${JSON.stringify(out, null, 2)};\nexport const FPS_FUNCTIONS = ${JSON.stringify(functions)};\n`,
);
console.log(JSON.stringify(out));
console.log(functions);
