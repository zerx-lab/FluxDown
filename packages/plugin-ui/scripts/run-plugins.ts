// 源码不改地链接并运行真实插件脚本：为每个插件生成临时 NSH 应用，像网页宿主那样把兼容层模块名
// 链接到兼容层导出（只改临时副本里的 import 路径），再跑 `nsh test`。用法：`bun scripts/run-plugins.ts`。
// NSH 只打包应用目录内的文件，所以兼容层与脚本复制进临时目录。
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";

const root = join(import.meta.dir, "..");
const demo = join(root, "../plugin-sdk/examples/feature-demo/ui");
const musicdl = join(homedir(), "Library/Application Support/fluxdown/plugins/musicdl@musicdl/ui/home.js");
/** 兼容层提供的模块（与网页宿主的覆盖范围一致）；其余（path、buffer …）用 NSH 同名模块。 */
const PROVIDED = ["gpui-kit", "gpui", "gpui-base", "gpui-component", "gpui-shell", "gpui-fps", "fluxdown", "os", "fs/promises"];

interface Case {
  name: string;
  script: string;
  handlers: Record<string, unknown>;
  steps: string;
}

const SONGS = {
  ok: true,
  value: {
    source: "netease",
    page: 1,
    hasMore: false,
    songs: [{ id: "1", source: "netease", name: "测试歌曲", artist: "测试歌手", link: "https://music.163.com/#/song?id=1" }],
  },
};

const CASES: Case[] = [
  {
    name: "feature-demo window",
    script: join(demo, "window.js"),
    handlers: { "fluxdown.invoke": { total: 7 } },
    steps: `
  await app.waitFor("text:独立窗口：可使用 window.push_toast / open_dialog");
  await app.press("text:gpui-shell toast");
  await app.waitFor("text:来自独立窗口");
  await app.press("text:打开对话框");
  await app.waitFor("text:这是 gpui-shell 对话框，按 Esc 关闭");
  await app.keyboard.press("escape");
  await app.waitFor("text:这是 gpui-shell 对话框，按 Esc 关闭", { state: "gone" });
  await app.press("text:invoke stats");
  await app.waitFor('text:stats：{"total":7}');`,
  },
  {
    name: "feature-demo panel",
    script: join(demo, "panel.js"),
    handlers: { "fluxdown.invoke": { total: 3 } },
    steps: `
  await app.waitFor("text:点击按钮测试 fluxdown 模块");
  await app.press("text:invoke stats");
  expect(app.texts().join("\\n")).toContain('"total": 3');`,
  },
];

if (existsSync(musicdl)) {
  CASES.push({
    name: "musicdl home",
    script: musicdl,
    handlers: {
      "fluxdown.invoke": `(data) => data.name === "search" ? ${JSON.stringify(SONGS)} : { ok: true, value: { source: "netease" } }`,
    },
    steps: `
  await app.waitFor("text:全网音乐");
  await app.type("label:搜索歌曲", "测试");
  await app.press("text:搜索");
  await app.waitFor("text:测试歌曲");
  await app.waitFor("text:测试歌手");
  expect(app.host!.calls().some((c) => (c.data as { name: string }).name === "search")).toBe(true);`,
  });
} else console.log("跳过 musicdl：本机未安装");

/** 按脚本的 import 语句生成转发模块，并写出链接后的脚本副本。 */
function link(script: string, dir: string): void {
  const names = new Map<string, Set<string>>();
  const file = (module: string) => `shim-${module.replace("/", "-")}`;
  const source = readFileSync(script, "utf8").replace(
    /import\s*\{([^}]*)\}\s*from\s*["']([^"']+)["']/g,
    (statement, list: string, from: string) => {
      if (!PROVIDED.includes(from)) return statement;
      const set = names.get(from) ?? new Set<string>();
      names.set(from, set);
      for (const part of list.split(",")) {
        const name = part.trim().split(/\s+as\s+/)[0];
        if (name) set.add(name);
      }
      return `import {${list}} from "./${file(from)}"`;
    },
  );
  writeFileSync(join(dir, "plugin.js"), source);
  for (const [module, set] of names) {
    const lines = [...set].map((name) => `export const ${name}: any = provided(${JSON.stringify(name)});`);
    writeFileSync(
      join(dir, `${file(module)}.ts`),
      `import { namespaces } from "./src/gpui/modules";
function provided(name: string): any {
  const value = namespaces[${JSON.stringify(module)}]![name];
  if (value === undefined) throw new Error("module ${module} does not provide " + name);
  return value;
}
${lines.join("\n")}
`,
    );
  }
}

let failed = 0;
for (const entry of CASES) {
  const dir = mkdtempSync(join(tmpdir(), "gpui-plugin-"));
  // Bun 的 cpSync 在 ovnfs（NFS）挂载上返回 ENOTSUP。
  for (const name of ["src", "gpui.tsx"])
    if (Bun.spawnSync(["cp", "-R", join(root, name), join(dir, name)]).exitCode !== 0) throw new Error(`复制失败：${name}`);
  link(entry.script, dir);
  writeFileSync(
    join(dir, "nsh.json"),
    JSON.stringify({ name: "gpui plugin", id: "com.fluxdown.gpui-plugin-test", entry: "App.tsx", capabilities: { host: ["fluxdown.*"] } }),
  );
  writeFileSync(
    join(dir, "App.tsx"),
    `import { boot } from "./gpui";
import Plugin from "./plugin.js";
boot({}, Plugin);
`,
  );
  const handlers = Object.entries({ "fluxdown.toast": null, "fluxdown.copy": null, "fluxdown.openUrl": null, ...entry.handlers })
    .map(([name, value]) => `${JSON.stringify(name)}: ${typeof value === "string" ? value : JSON.stringify(value)}`)
    .join(", ");
  writeFileSync(
    join(dir, "App.test.tsx"),
    `import { expect, open, test } from "nsh/test";

test(${JSON.stringify(entry.name)}, async () => {
  const app = await open("./App.tsx", {
    width: 900,
    height: 800,
    host: {
      params: { mode: "gpui", identity: "t@t", view: "main", taskId: null, locale: "zh-CN", theme: { revision: 1, dark: false, tokens: {} }, closable: false, routes: [], privileged: false },
      handlers: { ${handlers} },
    },
  });${entry.steps}
});
`,
  );
  const run = Bun.spawnSync(["nsh", "test"], { cwd: dir, stdout: "inherit", stderr: "inherit" });
  if (run.exitCode === 0) rmSync(dir, { recursive: true, force: true });
  else {
    failed++;
    console.error(`保留现场：${dir}`);
  }
}
process.exit(failed ? 1 : 0);
