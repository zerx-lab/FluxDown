#!/usr/bin/env bun
// 把扩展的嗅探钩子（fluxDown/page/hooks.ts）与规则快照打成一个脚本，供 Android 内置浏览器注入。
//
//   bun app/scripts/build-sniffer.ts --out <文件>

import { mkdir } from "node:fs/promises";
import { dirname, join, resolve } from "node:path";
import { parseArgs } from "node:util";

const ENTRY = join(import.meta.dir, "sniffer/main.ts");
const EXTENSION = resolve(import.meta.dir, "../../fluxDown");

export async function buildSniffer(): Promise<string> {
  const result = await Bun.build({
    entrypoints: [ENTRY],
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

if (import.meta.main) {
  const { values } = parseArgs({ options: { out: { type: "string" } } });
  if (!values.out) {
    console.error("用法：bun app/scripts/build-sniffer.ts --out <文件>");
    process.exit(2);
  }
  const out = resolve(values.out);
  const script = await buildSniffer();
  await mkdir(dirname(out), { recursive: true });
  await Bun.write(out, script);
  console.log(`网页脚本：${out}（${(script.length / 1024).toFixed(0)} KB）`);
}
