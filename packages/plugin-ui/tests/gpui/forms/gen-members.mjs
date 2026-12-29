// 从 `desktop.d.ts` 取出本组每个导出声明的全部方法名，写进 `members.gen.ts`（NSH 测试读不到应用目录外的文件）。
// 用法：`bun tests/gpui/forms/gen-members.mjs`。
import { join } from "node:path";

const GROUPS = {
  "gpui-component": [
    "Checkbox", "Switch", "Toggle", "Radio", "RadioGroup", "HorizontalRadioGroup", "Slider", "SliderState", "NumberInput",
    "OtpInput", "OtpState", "Textarea", "TextareaState", "InputGroupTextarea", "Rating", "Label", "Field", "Form", "VForm",
    "HForm", "ColorPicker", "ColorPickerState", "Calendar", "CalendarState", "DatePicker", "DatePickerState", "TimeField",
    "TimeFieldState",
  ],
  "gpui-base": [
    "Checkbox", "Switch", "Radio", "RadioGroup", "Toggle", "ToggleGroup", "NumberInput", "Textarea", "TextareaState",
    "SliderState", "Slider", "SliderTrack", "SliderIndicator", "SliderThumb", "OtpState", "OtpInput", "DatePicker",
    "CalendarState",
  ],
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
for (const [module, names] of Object.entries(GROUPS)) {
  const start = source.indexOf(`declare module "${module}" {`);
  const body = source.slice(start, source.indexOf("\n}\n", start));
  out[module] = {};
  for (const name of names) {
    if (!new RegExp(`\\n  export const ${name}\\b`).test(body)) throw new Error(`${module} 没有导出 ${name}`);
    // 元素类型别名带自身方法；状态接口（含 `XHandle`）带状态方法。元素返回 `NativeElement` 的只有构造器。
    const elementName = name === "RadioGroup" || name === "HorizontalRadioGroup" ? "RadioGroup" : ["VForm", "HForm"].includes(name) ? "Form" : name;
    // 元素类型别名的方法块在 `& {` 之后；状态接口的块就是接口体。
    const head = new RegExp(`\\n  export (?:type ${elementName}Element = [^\\n]*& (?=\\{)|interface ${name}(?:Handle)? (?=\\{))`).exec(body);
    const members = head
      ? [...block(body, head.index + head[0].length).matchAll(/(?:^ {4}|[{;] )(\w+)\(/gm)].map((found) => found[1])
      : [];
    out[module][name] = [...new Set(members)];
  }
}

await Bun.write(
  join(import.meta.dir, "members.gen.ts"),
  `// 由 gen-members.mjs 生成，勿手改。\nexport const MEMBERS: Record<"gpui-component" | "gpui-base", Record<string, string[]>> = ${JSON.stringify(out, null, 2)};\n`,
);
console.log(Object.values(out).flatMap((group) => Object.values(group)).flat().length, "members");
