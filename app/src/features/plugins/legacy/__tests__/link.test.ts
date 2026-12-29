// 链接时就能定下来的行为：报错文字（与网页端相同）、哪些文件进结果。
// 改写后模块的求值在引擎里核对：`bun packages/plugin-ui/scripts/run-plugins.ts`。

import { expect, test } from "nsh/test";
import { linkLegacy } from "../link";

const link = (files: Record<string, string>, entry = "main.js") =>
  linkLegacy(Object.entries(files).map(([path, text]) => ({ path, text })), entry);

test("静态依赖里的缺模块、循环与越界在链接时抛出", () => {
  expect(() => link({ "main.js": "import './a.js'", "a.js": "import './main.js'" }))
    .toThrow("不支持模块循环依赖：main.js → a.js → main.js");
  expect(() => link({ "main.js": "import './gone.js'" })).toThrow("找不到模块 ./gone.js（来自 main.js）");
  expect(() => link({ "main.js": "import fs from 'node:fs'" })).toThrow('插件引用了不支持的模块 "node:fs"');
  expect(() => link({ "ui/main.js": "export * from '../../secret'" }, "ui/main.js")).toThrow("模块路径越出插件包");
  expect(() => link({ "other.js": "" })).toThrow("插件包里没有模块 main.js");
  expect(() => link({ "main.js": "import './a.js'", "a.js": "const = 1" })).toThrow('a.js:1 解析不了 "="');
  expect(() => link({ "main.js": "import d from './d.json'", "d.json": "{" })).toThrow();
});

test("写到一半就结束的脚本报错，不会一直等下去", () => {
  for (const code of ["class A { x = 1", "import {a", "export {a", "import a from './b.json' with {", "const f = `${a"]) {
    expect(() => link({ "main.js": code })).toThrow();
  }
});

test("只带用得到的文件：说明符运行时才知道时带上整个包", () => {
  const files = { "main.js": "import('./lazy.js')", "lazy.js": "", "daemon.js": "import fs from 'fs'" };
  expect(link(files)).toContain('["lazy.js",');
  expect(link(files)).not.toContain('["daemon.js",');
  // 整个包都带上时，链接不了的模块只记下原因，运行到它才抛。
  expect(link({ ...files, "main.js": "const name = './lazy.js'; import(name)" }))
    .toContain('["daemon.js",{error:"插件引用了不支持的模块 \\"fs\\""}]');
});

test("标准模块只在用到时导入，兼容层模块由运行时提供", () => {
  const linked = link({ "main.js": "import { join } from 'node:path'\nimport { div } from 'gpui'" });
  expect(linked).toContain('import * as __fdStd0 from "path";');
  expect(linked).toContain('deps:["path","gpui"]');
  expect(link({ "main.js": "const text = `import x from 'path'`" })).not.toContain("import * as");
});
