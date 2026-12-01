#!/usr/bin/env bun
// 与 FluxCloud（嗅探规则的发布与审核端）同步。
//
// 用法：
//   bun scripts/sniff-rules/sync-cloud.ts checker --cloud <FluxCloud 仓库根> [--check]
//     把检查器（cloud-checker.ts + 扩展的 schema / validate / engine / glob / url）打包为经典脚本
//     <FluxCloud>/server/crates/server/assets/sniff-rules/checker.js，由 FluxCloud 内嵌的 QuickJS 执行。
//     改了 scripts/sniff-rules/cloud-checker.ts 或 fluxDown/rules/ 下的校验 / 求值源码后必须重跑。
//   bun scripts/sniff-rules/sync-cloud.ts seed [--from <url|文件>] [--check]
//     取 FluxCloud 已发布的官方规则包（默认 https://cloud.fluxdown.com/api/v1/sniff-rules/official，
//     响应体就是载荷 JSON，信任来自 HTTPS，不验签），校验格式后写成
//     fluxDown/rules/official.json（随扩展的官方包快照）。
//
// --check：只比对，不一致时退出码 1。
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, relative, resolve } from "node:path";

const DEFAULT_OFFICIAL_URL = "https://cloud.fluxdown.com/api/v1/sniff-rules/official";
const BUILD_PLACEHOLDER = "@@FLUX_CHECKER_BUILD@@";
const fluxDownRoot = resolve(import.meta.dir, "../..");

function arg(name: string): string | undefined {
  const i = process.argv.indexOf(name);
  return i >= 0 ? process.argv[i + 1] : undefined;
}

function fail(message: string): never {
  console.error(message);
  process.exit(1);
}

// ===== checker =====

/** 打包检查器；构建哈希 = 全部输入源文件（路径 + 内容）的 sha256 前 16 位。 */
export async function checkerText(): Promise<string> {
  const built = await Bun.build({
    entrypoints: [join(import.meta.dir, "cloud-checker.ts")],
    root: fluxDownRoot,
    target: "browser",
    format: "iife",
    minify: false,
    define: { __CHECKER_BUILD__: JSON.stringify(BUILD_PLACEHOLDER) },
    metafile: true,
  } as Parameters<typeof Bun.build>[0]);
  if (!built.success) {
    for (const log of built.logs) console.error(log);
    process.exit(1);
  }
  const inputs = Object.keys((built as unknown as { metafile: { inputs: Record<string, unknown> } }).metafile.inputs)
    .map((path) => resolve(fluxDownRoot, path))
    .sort();
  const hash = createHash("sha256");
  for (const path of inputs) {
    hash.update(`${relative(fluxDownRoot, path).replaceAll("\\", "/")}\0`);
    hash.update(readFileSync(path));
    hash.update("\0");
  }
  const build = hash.digest("hex").slice(0, 16);
  const body = (await built.outputs[0].text()).replaceAll(BUILD_PLACEHOLDER, build);
  if (body.includes(BUILD_PLACEHOLDER)) fail("构建哈希占位符未被替换");
  const header =
    "// 由 FluxDown scripts/sniff-rules/sync-cloud.ts 生成，勿手改。\n" +
    `// 源：scripts/sniff-rules/cloud-checker.ts 与 fluxDown/rules/{schema,validate,engine,glob,url,regex-safety}.ts、builtin.json、official.json；build=${build}\n`;
  return header + body;
}

// ===== seed =====

/** 校验载荷确为官方规则包并返回；FluxCloud 经 HTTPS 直接下发载荷 JSON，不带签名。 */
export function parseOfficial(text: string): unknown {
  let doc: { format?: unknown; packId?: unknown };
  try {
    doc = JSON.parse(text) as { format?: unknown; packId?: unknown };
  } catch (error) {
    return fail(`官方规则包不是合法 JSON：${error instanceof Error ? error.message : String(error)}`);
  }
  if (doc === null || typeof doc !== "object" || doc.format !== "fluxdown-sniff-pack" || doc.packId !== "official") {
    fail("响应不是官方规则包");
  }
  return doc;
}

async function seedText(): Promise<string> {
  const from = arg("--from") ?? DEFAULT_OFFICIAL_URL;
  let text: string;
  if (/^https?:\/\//.test(from)) {
    const response = await fetch(from, { headers: { accept: "application/json" } });
    if (!response.ok) fail(`获取 ${from} 失败：HTTP ${response.status}`);
    text = await response.text();
  } else {
    if (!existsSync(from)) fail(`找不到文件 ${from}`);
    text = readFileSync(from, "utf8");
  }
  return `${JSON.stringify(parseOfficial(text), null, 2)}\n`;
}

// ===== 写入 / 比对 =====

function sync(target: string, text: string, check: boolean): void {
  const current = existsSync(target) ? readFileSync(target, "utf8") : null;
  if (check) {
    if (current !== text) fail(`${target} 已过期：去掉 --check 重新运行`);
    console.log(`${target} 已是最新`);
  } else if (current === text) {
    console.log(`${target} 无变化`);
  } else {
    mkdirSync(dirname(target), { recursive: true });
    writeFileSync(target, text);
    console.log(`已写入 ${target}`);
  }
}

if (import.meta.main) {
  const mode = process.argv[2];
  const check = process.argv.includes("--check");
  if (mode === "checker") {
    const cloud = arg("--cloud");
    if (!cloud) fail("用法: sync-cloud.ts checker --cloud <FluxCloud 仓库根> [--check]");
    const target = join(resolve(cloud), "server/crates/server/assets/sniff-rules/checker.js");
    sync(target, await checkerText(), check);
  } else if (mode === "seed") {
    sync(join(fluxDownRoot, "fluxDown", "rules", "official.json"), await seedText(), check);
  } else {
    console.error("用法: sync-cloud.ts checker --cloud <FluxCloud 仓库根> [--check] | seed [--from <url|文件>] [--check]");
    process.exit(2);
  }
}
