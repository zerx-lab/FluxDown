// 打包宿主图标（`icons/*.svg`、`fluxdown/ui-icons/*.svg`），供脚本的 `svg(path)` / `image(path)` 使用。
// 用法：`bun scripts/gen-icons.ts [--check]`
import { readdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";

const root = join(import.meta.dir, "..");
// 取编译实际使用的那份 gpui-kit-assets（根 `[patch.crates-io]` 指向 git 分叉，不在 registry 里）。
const metadata = (await Bun.$`cargo metadata --format-version 1 --locked`.cwd(root).quiet().json()) as {
  packages: { name: string; manifest_path: string }[];
};
const assets = metadata.packages.find((pkg) => pkg.name === "gpui-kit-assets");
if (!assets) throw new Error("依赖图里没有 gpui-kit-assets");
const kit = join(dirname(assets.manifest_path), "assets/icons");

// 绝大多数图标共用同一个外层标签，只存内层以缩小体积。
const HEAD =
  '<svg xmlns="http://www.w3.org/2000/svg" width="24" height="24" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" stroke-linecap="round" stroke-linejoin="round">';

function collect(dir: string): Record<string, string> {
  const out: Record<string, string> = {};
  for (const file of readdirSync(dir).sort()) {
    if (!file.endsWith(".svg")) continue;
    const source = readFileSync(join(dir, file), "utf8")
      .replace(/<!--[\s\S]*?-->/g, "")
      .replace(/\sclass="[^"]*"/g, "")
      .replace(/>\s+</g, "><")
      .replace(/\s+/g, " ")
      .trim();
    const head = source.match(/^<svg[^>]*?>/)?.[0].replace(/ >$/, ">");
    out[file.slice(0, -4)] = head === HEAD ? source.slice(source.indexOf(">") + 1, -"</svg>".length).trim() : source;
  }
  return out;
}

const table = (name: string, icons: Record<string, string>) =>
  `export const ${name}: Readonly<Record<string, string>> = {\n${Object.entries(icons)
    .map(([key, svg]) => `  ${JSON.stringify(key)}: ${JSON.stringify(svg)},`)
    .join("\n")}\n};\n`;

const output = [
  "// 由 `bun scripts/gen-icons.ts` 生成，勿手改。以 `<svg` 开头的是完整文件，否则是标准外层标签里的内容。\n",
  `export const SVG_HEAD = ${JSON.stringify(HEAD)};\n`,
  table("KIT_ICONS", collect(kit)),
  table("FLUXDOWN_ICONS", collect(join(root, "../../crates/components/assets/icons"))),
].join("\n");

const target = join(root, "src/gpui/icons.gen.ts");
if (process.argv.includes("--check")) {
  if (readFileSync(target, "utf8") !== output) {
    console.error("src/gpui/icons.gen.ts 已过期：运行 `bun scripts/gen-icons.ts`");
    process.exit(1);
  }
} else {
  writeFileSync(target, output);
}
