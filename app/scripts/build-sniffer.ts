#!/usr/bin/env bun
// 打 Android 内置浏览器注入的两个脚本：嗅探脚本（扩展的钩子与规则）与插件页面脚本的运行时。
// 外壳把产物包进函数里再注入，所以产物只能是能放进函数体的语句。
//
//   bun app/scripts/build-sniffer.ts --out <sniffer.js> [--page-script <page-script.js>]

import { mkdir } from "node:fs/promises";
import { dirname, join, resolve } from "node:path";
import { parseArgs } from "node:util";

const EXTENSION = resolve(import.meta.dir, "../../fluxDown");

async function bundle(entry: string): Promise<string> {
  const result = await Bun.build({
    entrypoints: [join(import.meta.dir, "sniffer", entry)],
    target: "browser",
    format: "iife",
    minify: true,
    plugins: [
      {
        // 扩展的 `@/` 别名写在 WXT 生成的 tsconfig 里，没装扩展依赖时不存在。
        name: "extension-alias",
        setup(build) {
          build.onResolve({ filter: /^@\// }, ({ path }) => ({
            path: Bun.resolveSync(`./${path.slice(2)}`, EXTENSION),
          }));
        },
      },
    ],
  });
  const [output] = result.outputs;
  if (!result.success || result.outputs.length !== 1 || !output) {
    throw new Error(`网页脚本构建失败：\n${result.logs.join("\n")}`);
  }
  return output.text();
}

export const buildSniffer = (): Promise<string> => bundle("main.ts");
export const buildPageScript = (): Promise<string> => bundle("page-script.ts");

async function write(path: string, script: string): Promise<void> {
  const out = resolve(path);
  await mkdir(dirname(out), { recursive: true });
  await Bun.write(out, script);
  console.log(`网页脚本：${out}（${(Buffer.byteLength(script) / 1024).toFixed(0)} KB）`);
}

if (import.meta.main) {
  const { values } = parseArgs({ options: { out: { type: "string" }, "page-script": { type: "string" } } });
  if (!values.out) {
    console.error("用法：bun app/scripts/build-sniffer.ts --out <文件> [--page-script <文件>]");
    process.exit(2);
  }
  await write(values.out, await buildSniffer());
  if (values["page-script"]) await write(values["page-script"], await buildPageScript());
}
