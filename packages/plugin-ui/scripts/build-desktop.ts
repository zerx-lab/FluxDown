#!/usr/bin/env bun
// 构建桌面端内置的可移植视图渲染应用，写进 `crates/plugin_ui/assets/portable.js`。
//
//   bun packages/plugin-ui/scripts/build-desktop.ts            生成
//   bun packages/plugin-ui/scripts/build-desktop.ts --check    与已提交的产物不一致时退出码 1（CI）
//
// 产物入库：编译桌面端不需要 NSH 命令行。
import { mkdtemp, rm } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const ROOT = resolve(import.meta.dir, "..");
const TARGET = resolve(ROOT, "../../crates/plugin_ui/assets/portable.js");

const out = await mkdtemp(join(tmpdir(), "fluxdown-plugin-ui-"));
try {
  await Bun.$`nsh build --release --out ${out} portable.tsx`.cwd(ROOT).quiet();
  const bundle = await Bun.file(join(out, "bundle.js")).text();
  const code = bundle.replace(/\n\/\/# sourceMappingURL=.*\s*$/, "\n");
  if (code.includes("asset:/")) throw new Error("portable.tsx 引用了资源文件，桌面端没有资源目录可放");

  if (process.argv.includes("--check")) {
    const committed = Bun.file(TARGET);
    if (!(await committed.exists()) || (await committed.text()) !== code) {
      console.error(`${TARGET} 与源码不一致，请运行 bun packages/plugin-ui/scripts/build-desktop.ts 后一起提交`);
      process.exitCode = 1;
    }
  } else {
    await Bun.write(TARGET, code);
    console.log(`${TARGET} ${code.length} 字节`);
  }
} finally {
  await rm(out, { recursive: true, force: true });
}
