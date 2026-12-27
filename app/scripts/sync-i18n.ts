#!/usr/bin/env bun
// 生成界面词典。首次检出、改动词条后运行；`nsh check` / `nsh test` / `nsh build` 都依赖它的产物。
//
//   bun app/scripts/sync-i18n.ts
//
// 输入：仓库 assets/i18n/<语言>.json（各端共用；加词条只写 en 与 zh，其余语言自动翻译）。
// 输出（gitignore）：app/assets/i18n/<语言>.json，app/src/i18n/tables.gen.ts。
//
// 某语言缺的键在这里补上英文（繁体中文先补简体），运行时只需载入当前语言的一份词典。

import { existsSync } from "node:fs";
import { mkdir, readdir, rm } from "node:fs/promises";
import { basename, join, resolve } from "node:path";

const APP = resolve(import.meta.dir, "..");
const SOURCE = resolve(APP, "../assets/i18n");
const OUTPUT = join(APP, "assets/i18n");
const GENERATED = join(APP, "src/i18n/tables.gen.ts");
/** NSH 没有这些语言的日期与数字数据，列进 nsh.json 只会得到警告；`fmt.date` 对它们改用数字日期。 */
const WITHOUT_LOCALE_DATA = ["uk"];

type Table = Record<string, string>;

async function jsonFiles(dir: string): Promise<string[]> {
  if (!existsSync(dir)) return [];
  return (await readdir(dir)).filter((name) => name.endsWith(".json")).sort();
}

/** 内容不变就不写，避免触发监听与并行构建互相覆盖。 */
async function writeIfChanged(path: string, text: string): Promise<void> {
  const file = Bun.file(path);
  if ((await file.exists()) && (await file.text()) === text) return;
  await Bun.write(path, text);
}

const rank = (tag: string): number => (tag === "en" ? 0 : tag === "zh" ? 1 : 2);

/** nsh.json 的 `locales` 决定打包哪些语言的日期与数字数据，漏列的语言会显示英文日期。 */
async function checkLocales(tags: readonly string[]): Promise<void> {
  const { locales = [] } = (await Bun.file(join(APP, "nsh.json")).json()) as { locales?: string[] };
  const missing = tags.filter((tag) => !locales.includes(tag) && !WITHOUT_LOCALE_DATA.includes(tag));
  if (missing.length > 0) throw new Error(`app/nsh.json 的 locales 缺少：${missing.join(", ")}`);
}

export async function syncI18n(): Promise<void> {
  const tables = new Map<string, Table>();
  for (const name of await jsonFiles(SOURCE)) {
    tables.set(basename(name, ".json"), (await Bun.file(join(SOURCE, name)).json()) as Table);
  }
  const english = tables.get("en");
  if (!english) throw new Error(`${SOURCE} 里没有 en.json`);

  await mkdir(OUTPUT, { recursive: true });
  const tags = [...tables.keys()].sort((a, b) => rank(a) - rank(b) || (a < b ? -1 : 1));
  await checkLocales(tags);
  for (const tag of tags) {
    const own = tables.get(tag) ?? {};
    const merged: Table = { ...english };
    for (const source of tag === "zh-TW" ? [tables.get("zh") ?? {}, own] : [own]) {
      for (const [key, text] of Object.entries(source)) if (text) merged[key] = text;
    }
    await writeIfChanged(join(OUTPUT, `${tag}.json`), JSON.stringify(merged));
  }
  for (const name of await jsonFiles(OUTPUT)) {
    if (!tables.has(basename(name, ".json"))) await rm(join(OUTPUT, name));
  }

  const identifier = (tag: string) => `url_${tag.replaceAll("-", "_")}`;
  const lines = [
    "// 由 scripts/sync-i18n.ts 生成，不要手改。",
    ...tags.map((tag) => `import ${identifier(tag)} from "../../assets/i18n/${tag}.json?url";`),
    "",
    "/** 词典、语言自称与资源地址；英文、简体中文在前。 */",
    "export const tables: readonly { tag: string; name: string; url: string }[] = [",
    ...tags.map((tag) => {
      const name = tables.get(tag)?.languageNativeName || tag;
      return `  { tag: ${JSON.stringify(tag)}, name: ${JSON.stringify(name)}, url: ${identifier(tag)} },`;
    }),
    "];",
    "",
    "export type MessageKey =",
    ...Object.keys(english)
      .sort()
      .map((key) => `  | ${JSON.stringify(key)}`),
    "  ;",
    "",
  ];
  await writeIfChanged(GENERATED, lines.join("\n"));
}

if (import.meta.main) await syncI18n();
