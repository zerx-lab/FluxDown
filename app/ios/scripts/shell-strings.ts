#!/usr/bin/env bun
// 从界面词典裁出外壳自己要显示的文字（系统通知、续跑任务、提示框），放进应用包。
//
//   bun app/ios/scripts/shell-strings.ts --flavor full|store --out <目录>
//
// 输入：app/assets/i18n/<语言>.json（app/scripts/sync-i18n.ts 的产物，缺的键已补英文）；
//       ShellTexts.swift 的 TextKey，行尾标 `// full` 的键只进完整版。
// 输出：<目录>/<语言>.json，由 ShellTexts 读取。

import { mkdir, readdir, rm } from "node:fs/promises";
import { basename, join, resolve } from "node:path";
import { parseArgs } from "node:util";

const IOS = resolve(import.meta.dir, "..");
const TABLES = resolve(IOS, "../assets/i18n");
const KEYS = join(IOS, "ShellKit/Sources/ShellKit/ShellTexts.swift");
/** 系统的应用语言设置只列出这两处都声明过的语言。 */
const DECLARATIONS = [join(IOS, "Config/Info.plist"), join(IOS, "FluxDown.xcodeproj/project.pbxproj")];
const APPLE_TAGS: Record<string, string> = { zh: "zh-Hans", "zh-TW": "zh-Hant" };
/** 商店版不得出现的内容（根 AGENTS.md §4）。 */
const P2P = /torrent|magnet|ed2k|emule|\bBT\b|\bP2P\b|种子|磁力|电驴/i;

async function textKeys(flavor: string): Promise<string[]> {
  const source = await Bun.file(KEYS).text();
  const body = source.match(/enum TextKey\b[^{]*\{([\s\S]*?)\n\}/)?.[1];
  const keys = [...(body ?? "").matchAll(/^ {4}case (\w+)( \/\/ full)?$/gm)];
  if (keys.length === 0) throw new Error(`${KEYS} 里没有读到 TextKey`);
  return keys.filter(([, , full]) => flavor === "full" || !full).map(([, key]) => key!);
}

async function checkDeclared(files: readonly string[]): Promise<void> {
  for (const path of DECLARATIONS) {
    const text = await Bun.file(path).text();
    const list = text.match(/CFBundleLocalizations<\/key>\s*<array>([\s\S]*?)<\/array>|knownRegions = \(([\s\S]*?)\);/);
    const declared = new Set((list?.[1] ?? list?.[2] ?? "").match(/[A-Za-z]+(?:-[A-Za-z]+)*(?=<\/string>|"?,)/g));
    const missing = files
      .map((file) => basename(file, ".json"))
      .map((tag) => APPLE_TAGS[tag] ?? tag)
      .filter((tag) => !declared.has(tag));
    if (missing.length > 0) throw new Error(`${path} 没有声明语言：${missing.join("、")}`);
  }
}

async function build(flavor: string, out: string): Promise<void> {
  const keys = await textKeys(flavor);
  const files = (await readdir(TABLES)).filter((name) => name.endsWith(".json"));
  if (!files.includes("en.json")) throw new Error("没有界面词典，先运行 bun app/scripts/sync-i18n.ts");
  await checkDeclared(files);

  await rm(out, { recursive: true, force: true });
  await mkdir(out, { recursive: true });
  for (const file of files) {
    const table = (await Bun.file(join(TABLES, file)).json()) as Record<string, string>;
    const missing = keys.filter((key) => !table[key]);
    if (missing.length > 0) throw new Error(`${file} 缺少外壳词条：${missing.join("、")}`);
    const banned = flavor === "store" ? keys.filter((key) => P2P.test(table[key]!)) : [];
    if (banned.length > 0) throw new Error(`商店版不得含 P2P 文案，请给这些键标 // full：${banned.join("、")}`);
    await Bun.write(join(out, file), JSON.stringify(Object.fromEntries(keys.map((key) => [key, table[key]]))));
  }
}

const { values } = parseArgs({ options: { flavor: { type: "string" }, out: { type: "string" } } });
if ((values.flavor !== "full" && values.flavor !== "store") || !values.out) {
  console.error("用法：bun app/ios/scripts/shell-strings.ts --flavor full|store --out <目录>");
  process.exit(2);
}
await build(values.flavor, resolve(values.out));
