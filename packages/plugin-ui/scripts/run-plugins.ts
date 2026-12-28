// 按手机上的办法运行随包运行时：真实插件脚本经 `linkLegacy` 改写、接在 gpui 运行时之前成一个 JS 源文件，
// 作为 NSH 应用入口跑 `nsh test`，脚本源码不改；可移植视图渲染器单独起一次。用法：`bun scripts/run-plugins.ts`。
import { existsSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join } from "node:path";
import { linkLegacy } from "../../../app/src/features/plugins/legacy/link";
import { buildRuntime, RUNTIMES, type Runtime } from "./build-runtime";
import { EXPECTED, FIXTURE } from "./link-cases";

const demo = join(import.meta.dir, "../../plugin-sdk/examples/feature-demo");
const musicdl = join(homedir(), "Library/Application Support/fluxdown/plugins/musicdl@musicdl");

interface Case {
  name: string;
  /** 插件包目录，或直接给出包内文件。 */
  source: string | Record<string, string>;
  entry: string;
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
    name: "每种导入导出写法",
    source: FIXTURE,
    entry: "ui/home.js",
    handlers: {},
    steps: `
  await app.waitFor('text:def="default expression"');
  const results = Object.fromEntries(app.texts().map((line) => line.split(/=(.*)/s)).map(([name, value]) => [name, JSON.parse(value!)]));
  expect(results).toEqual(${JSON.stringify(EXPECTED)});`,
  },
  {
    name: "feature-demo window",
    source: demo,
    entry: "ui/window.js",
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
  await app.waitFor('text:stats：{"total":7}');
  expect(app.host!.calls().some((c) => c.name === "fluxdown.invoke" && (c.data as { name: string }).name === "stats")).toBe(true);`,
  },
  {
    name: "feature-demo panel",
    source: demo,
    entry: "ui/panel.js",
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
    source: musicdl,
    entry: "ui/home.js",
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

const work = mkdtempSync(join(tmpdir(), "gpui-plugin-"));
for (const name of RUNTIMES) await buildRuntime("nsh", name, join(work, name));
const bundleOf = (name: Runtime) => readFileSync(join(work, name, "bundle.js"), "utf8");
let failed = 0;

/** 把 `code` 当作 NSH 应用入口跑一个用例。 */
async function run(name: string, code: string, params: object, handlers: Record<string, unknown>, steps: string): Promise<void> {
  const dir = mkdtempSync(join(work, "case-"));
  await Bun.write(join(dir, "app.js"), code);
  writeFileSync(
    join(dir, "nsh.json"),
    JSON.stringify({ name: "plugin runtime", id: "com.fluxdown.plugin-runtime-test", entry: "app.js", capabilities: { host: ["fluxdown.*", "portable.*"] } }),
  );
  const shared = { identity: "t@t", view: "main", taskId: null, locale: "zh-CN", theme: { revision: 1, dark: false, tokens: {} }, closable: false, routes: [], privileged: false };
  const answers = Object.entries(handlers)
    .map(([call, value]) => `${JSON.stringify(call)}: ${typeof value === "string" ? value : JSON.stringify(value)}`)
    .join(", ");
  writeFileSync(
    join(dir, "App.test.tsx"),
    `import { expect, open, test } from "nsh/test";

test(${JSON.stringify(name)}, async () => {
  const app = await open("./app.js", {
    width: 900,
    height: 800,
    host: { params: ${JSON.stringify({ ...shared, ...params })}, handlers: { ${answers} } },
  });${steps}
});
`,
  );
  if (Bun.spawnSync(["nsh", "test"], { cwd: dir, stdout: "inherit", stderr: "inherit" }).exitCode !== 0) {
    failed++;
    console.error(`保留现场：${dir}`);
  }
}

await run(
  "可移植视图渲染器",
  bundleOf("portable"),
  {
    mode: "portable",
    portable: {
      revision: 1,
      tree: { id: "root", k: "stack", p: {}, c: [{ id: "go", k: "button", p: { text: "开始" } }] },
      banner: null,
      fileSizeUnits: "legacy",
    },
  },
  { "portable.event": null },
  `
  await app.press("开始");
  expect(app.host!.calls().map((c) => c.name)).toContain("portable.event");`,
);

const gpui = bundleOf("gpui");
for (const entry of CASES) {
  const { source } = entry;
  const files = typeof source === "string"
    ? [...new Bun.Glob("**/*.{js,mjs,json}").scanSync({ cwd: source })].map((path) => ({ path, text: readFileSync(join(source, path), "utf8") }))
    : Object.entries(source).map(([path, text]) => ({ path, text }));
  await run(
    entry.name,
    `${linkLegacy(files, entry.entry)}\n${gpui}`,
    { mode: "gpui" },
    { "fluxdown.toast": null, "fluxdown.copy": null, "fluxdown.openUrl": null, ...entry.handlers },
    entry.steps,
  );
}
if (!failed) rmSync(work, { recursive: true, force: true });
process.exit(failed ? 1 : 0);
