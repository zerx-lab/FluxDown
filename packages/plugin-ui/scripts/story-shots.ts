#!/usr/bin/env bun
// 用 gpui-shell 官方示例画廊（gpui-kit 仓库的 examples/js_story）检查兼容层：脚本不改，每个页面跑一遍并截图。
//
//   bun scripts/story-shots.ts <js_story 目录> [--out <目录>] [--dark] [--only a,b]
//       兼容层在浏览器里渲染；任一页面报错即退出码 1
//   bun scripts/story-shots.ts <js_story 目录> --native <目录> [--only a,b]
//       只生成单页入口 `<目录>/<页面 id>/main.js`，供 `gpui-shell` 原生运行后对比
import { cpus, tmpdir } from "node:os";
import { mkdtempSync, mkdirSync, readdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { dirname, join, relative, resolve } from "node:path";

const args = process.argv.slice(2);
const option = (name: string) => {
  const at = args.indexOf(name);
  return at < 0 ? undefined : args[at + 1];
};
const root = join(import.meta.dir, "..");
const story = resolve(args[0] ?? "");
const { catalogIds } = await ids();
const only = option("--only")?.split(",");
const pages = only ? catalogIds.filter((id) => only.includes(id)) : catalogIds;

/** 页面 id 来自画廊目录源码；模块依赖 gpui 不能在这里直接加载。 */
async function ids(): Promise<{ catalogIds: string[] }> {
  const files = ["catalog.js", ...readdirSync(join(story, "stories")).map((file) => `stories/${file}`)];
  const found = new Set<string>();
  for (const file of files)
    for (const match of readFileSync(join(story, file), "utf8").matchAll(/\bid:\s*"([a-z][a-z0-9-]*)",\s*\n\s*title:/g)) found.add(match[1]!);
  if (found.size === 0) throw new Error(`${story} 里没有找到画廊页面`);
  return { catalogIds: [...found].sort() };
}

function copy(from: string, to: string) {
  // Bun 的 cpSync 在 NFS 挂载上返回 ENOTSUP。
  if (Bun.spawnSync(["cp", "-R", from, to]).exitCode !== 0) throw new Error(`复制失败：${from}`);
}

/** 固定在某一页的画廊根视图。 */
const pinned = (gallery: string, page: string) => `import StoryGallery from "${gallery}";

export default class extends StoryGallery {
  init(props, cx) {
    super.init(props, cx);
    this.activeId = ${page};
    this.highlightedId = this.activeId;
  }
}
`;

const native = option("--native");
if (native) {
  for (const page of pages) {
    const dir = join(resolve(native), page);
    mkdirSync(dir, { recursive: true });
    copy(`${story}/.`, dir);
    writeFileSync(join(dir, "main.js"), pinned("./app.js", JSON.stringify(page)));
  }
  console.log(`${pages.length} 个入口 → ${resolve(native)}`);
  process.exit(0);
}

const out = resolve(option("--out") ?? join(tmpdir(), "plugin-ui-story"));
mkdirSync(out, { recursive: true });
const work = mkdtempSync(join(tmpdir(), "plugin-ui-story-"));
// `gpui.tsx` 按相对路径引用网页端的扫描器，临时目录里保持同样的层次。
const dir = join(work, "packages/plugin-ui");
const scan = "web/src/pages/plugins/nsh/scan.ts";
mkdirSync(dir, { recursive: true });
mkdirSync(dirname(join(work, scan)), { recursive: true });
copy(join(root, "../..", scan), join(work, scan));
copy(join(root, "src"), join(dir, "src"));
copy(join(root, "gpui.tsx"), join(dir, "gpui.tsx"));
copy(story, join(dir, "story"));

const names = new Map<string, Set<string>>();
for (const entry of new Bun.Glob("**/*.js").scanSync(join(dir, "story"))) {
  if (entry.startsWith("fixtures/")) continue;
  const path = join(dir, "story", entry);
  const code = readFileSync(path, "utf8").replace(
    /import\s*\{([^}]*)\}\s*from\s*["']([\w-]+(?:\/[\w-]+)?)["']/g,
    (_all, list: string, from: string) => {
      const set = names.get(from) ?? new Set<string>();
      names.set(from, set);
      for (const part of list.split(",")) {
        const name = part.trim().split(/\s+as\s+/)[0];
        if (name) set.add(name);
      }
      const shim = relative(dirname(path), join(dir, `shim-${from.replace("/", "-")}`));
      return `import {${list}} from "${shim}"`;
    },
  );
  writeFileSync(path, code);
}
for (const [module, set] of names)
  writeFileSync(
    join(dir, `shim-${module.replace("/", "-")}.ts`),
    `import { namespaces } from "./src/gpui/modules";
const module = namespaces[${JSON.stringify(module)}] as Record<string, never>;
const pick = (name: string) => {
  if (!(name in module)) throw new Error(${JSON.stringify(module)} + " does not export " + name);
  return module[name]!;
};
${[...set].map((name) => `export const ${name} = pick(${JSON.stringify(name)});`).join("\n")}
`,
  );
writeFileSync(join(dir, "view.js"), pinned("./story/app.js", "globalThis.__storyPage"));
// 相对路径的资源（`image("assets/…")`）要随应用打包：导入它们，再由导入地址反推资源基址。
const assets = [...new Bun.Glob("assets/**/*").scanSync(join(dir, "story"))];
writeFileSync(
  join(dir, "assets.ts"),
  assets.length === 0
    ? ""
    : `import first from ${JSON.stringify(`./story/${assets[0]}`)};
${assets.slice(1).map((file) => `import ${JSON.stringify(`./story/${file}`)};`).join("\n")}
Object.assign(globalThis, { __fluxdownAssetBase: first.url.slice(0, -${JSON.stringify(assets[0])}.length) });
`,
);
writeFileSync(
  join(dir, "nsh.json"),
  JSON.stringify({ name: "gpui story", id: "com.fluxdown.gpui-story", entry: "App.tsx", capabilities: { host: ["fluxdown.*"] } }),
);
writeFileSync(
  join(dir, "App.tsx"),
  `import { host } from "nsh";
import "./assets";
import { boot } from "./gpui";
import Story from "./view.js";
Object.assign(globalThis, { __storyPage: (host.params as { view: string }).view });
boot({}, Story);
`,
);
const workers = Math.max(1, Math.min(6, Math.floor(cpus().length / 2)));
for (let worker = 0; worker < workers; worker += 1) {
  const mine = pages.filter((_page, index) => index % workers === worker);
  if (mine.length === 0) continue;
  writeFileSync(
    join(dir, `Story${worker}.test.tsx`),
    `import { expect, open, test } from "nsh/test";
for (const page of ${JSON.stringify(mine)})
  test(page, async () => {
    const app = await open("./App.tsx", {
      width: 880,
      height: 720,
      host: {
        params: { mode: "gpui", identity: "t@t", view: page, taskId: null, locale: "en", theme: { revision: 1, dark: ${args.includes("--dark")}, tokens: {} }, closable: false, routes: [], privileged: false },
      },
    });
    // 脚本出错时界面只剩错误文字，画廊标题不会出现。
    expect(app.texts().includes("GPUI Component Story"), app.texts().join(" | ").slice(0, 400)).toBe(true);
    await app.screenshot(${JSON.stringify(out)} + "/" + page + ".png");
  });
`,
  );
}
const run = Bun.spawnSync(["nsh", "test", "--target", "web", "--headless", "-v"], { cwd: dir, stdout: "pipe", stderr: "pipe" });
const output = `${run.stdout}${run.stderr}`;
const errors = [...new Set(output.match(/gpui: [^\n]*/g) ?? [])];
if (errors.length) console.log(errors.join("\n"));
console.log(output.split("\n").filter((line) => /✗|tests?:/.test(line)).join("\n"));
console.log(`截图 → ${out}`);
if (run.exitCode === 0 && errors.length === 0) rmSync(work, { recursive: true, force: true });
else {
  writeFileSync(join(dir, "output.log"), output);
  console.error(`保留现场：${dir}`);
  process.exitCode = 1;
}
