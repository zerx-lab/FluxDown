#!/usr/bin/env bun
// 构建界面包，供 Android（assets/nsh/）与 iOS（应用资源）载入。
//
//   bun app/scripts/build-ui.ts --flavor full|store --out <目录>
//
// 输出 bundle.nshc、app.json、capabilities.json、assets/。完整版另有 plugins/{portable,gpui}/：
// 插件界面的两个随包运行时（bundle.js、app.json、capabilities.json、assets/），外壳只认 JS 源码。
//
// full 与 store 用不同入口：BT / eD2K、插件与组件、套餐购买与内置浏览器的界面只由 App.tsx 引入，
// App.store.tsx 的模块图里没有它们。
// store 构建后核对三样，混入即失败：source map 里的源文件、界面代码里的标识、用到的词条（键名与文字）。
// App Store 版不得包含 P2P、插件与组件（见根 AGENTS.md §4），也不得有绕过应用内购买的入口。
// 词典与协议的方法名各端共用，里面有这些词条和名称不算混入。

import { existsSync } from "node:fs";
import { cp, mkdir, mkdtemp, rm } from "node:fs/promises";
import { homedir, tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { parseArgs } from "node:util";
import { buildRuntime, RUNTIMES } from "../../packages/plugin-ui/scripts/build-runtime";
import { NSH_VERSION } from "./fetch-sdk";
import { syncI18n } from "./sync-i18n";

const APP = resolve(import.meta.dir, "..");
const REPO = resolve(APP, "..");
const RUNTIME_CACHE = join(APP, ".nsh", "plugin-runtime");
/** 插件运行时的构建输入（相对仓库根）。 */
const RUNTIME_INPUTS = [
  "packages/plugin-ui/{gpui.tsx,portable.tsx,nsh.json,src/**,scripts/build-runtime.ts}",
  "app/src/features/plugins/legacy/{parse,cursor,expressions}.ts",
  "app/src/shared/pluginScript.ts",
  "web/src/pages/plugins/nsh/scan.ts",
];
const ENTRIES: Record<string, string> = { full: "App.tsx", store: "App.store.tsx" };
/** 商店版不能有的源文件，按路径片段。 */
const FULL_ONLY_SOURCES = [
  "src/features/p2p/",
  "src/features/plugins/",
  "src/features/account/purchase/",
  "sections/account/billing.ts",
  "src/features/browser/",
];
/** 只有完整版的界面使用的标识：动作与控件编号、协议调用、原生组件名。 */
const FULL_ONLY_TEXT = [
  "withoutPlugin",
  "rpc.daemon.plugin.",
  "rpc.daemon.component.",
  "purchase-buy",
  "fluxdown.browser",
  "fluxdown.plugin",
];
/** 只有完整版的界面使用的词条，按键名认：它们的文字单看往往很普通，如「节点来源」。 */
const FULL_ONLY_KEYS =
  /^(?:bt|ed2k|torrent|magnet|seed|seeding|plugin|component|app(?:Torrent|Magnet|Seed|Peer|Guard|Plugin|MaintenanceComponent|Purchase))(?![a-z])|(?:Bt|Ed2k|P2p|Kad)(?![a-z])/;
/** 商店版不能显示的说法：BT / eD2K 与它们的上传，插件与外部组件。 */
const FULL_ONLY_WORDS =
  /\bBT\b|BitTorrent|eD2K|P2P|磁力|magnet|种子|torrent|做种|seeding|seeder|吸血|leech|tracker|\bDHT\b|上传(?:限速|速度)|upload (?:limit|speed)|插件|plug-?in|外部组件|external component|ffmpeg|yt-dlp/i;
/** 按上面两条认得出、但可以留下的词条 → 原因。 */
const ALLOWED_MESSAGES: Readonly<Record<string, string>> = {
  mediaOutputContainerMkv: "说明 MKV 格式的条件，不是组件的入口",
  appHostSetMkvLocal: "说明这台手机为什么存不了 MKV，不是组件的入口",
  pluginViewClosed: "共用归约器里的协议事件名，与词条同名，界面不显示",
};
const PACKAGED = ["bundle.nshc", "app.json", "capabilities.json", "assets", "plugins"];

/** Xcode 与 Gradle 的构建环境里 PATH 往往不含用户目录。 */
function findNsh(): string {
  const found = Bun.which("nsh", { PATH: `${process.env.PATH ?? ""}:${homedir()}/.local/bin` });
  if (!found) throw new Error("找不到 nsh 命令，安装方法见 https://nsh.dev/docs/installation.md");
  return found;
}

/** 界面代码用到、键或文字又只属于完整版的词条。只认得直接写出的键，运行时拼出来的认不出。 */
async function fullOnlyMessages(code: string): Promise<string[]> {
  const dictionary = (language: string): Promise<Record<string, string>> =>
    Bun.file(join(APP, "assets/i18n", `${language}.json`)).json();
  const [zh, en] = await Promise.all([dictionary("zh"), dictionary("en")]);
  const written = new Set(Array.from(code.matchAll(/["'`](\w+)["'`]/g), (match) => match[1]));
  const used = Object.keys(zh).filter((key) => written.has(key));
  if (used.length === 0) throw new Error("界面代码里一个词条键都没认出来，商店版没有核对成");
  return used
    .filter((key) => !(key in ALLOWED_MESSAGES))
    .filter((key) => FULL_ONLY_KEYS.test(key) || FULL_ONLY_WORDS.test(`${zh[key]}\n${en[key]}`))
    .map((key) => `${key}：${zh[key]}`);
}

async function checkStore(staging: string): Promise<void> {
  const map = (await Bun.file(join(staging, "bundle.js.map")).json()) as { sources: string[] };
  const code = await Bun.file(join(staging, "bundle.js")).text();
  const leaked = [
    ...["plugins", "assets/plugins"].filter((dir) => existsSync(join(staging, dir))).map((dir) => `${dir}/`),
    ...map.sources.filter((source) => FULL_ONLY_SOURCES.some((part) => source.includes(part))),
    ...FULL_ONLY_TEXT.filter((text) => code.includes(text)),
    ...(await fullOnlyMessages(code)),
  ];
  if (leaked.length > 0) throw new Error(`商店版混入了只属于完整版的代码：\n  ${leaked.join("\n  ")}`);
}

/** 两个插件运行时的目录；输入没变时沿用上次的构建结果。 */
async function pluginRuntimes(nsh: string): Promise<string> {
  const inputs = RUNTIME_INPUTS.flatMap((pattern) => [...new Bun.Glob(pattern).scanSync({ cwd: REPO })]).sort();
  const hash = new Bun.CryptoHasher("sha256").update(NSH_VERSION);
  for (const path of inputs) hash.update(path).update(await Bun.file(join(REPO, path)).bytes());
  const stamp = hash.digest("hex");
  const stampFile = Bun.file(join(RUNTIME_CACHE, "stamp"));
  if (!(await stampFile.exists()) || (await stampFile.text()) !== stamp) {
    await rm(RUNTIME_CACHE, { recursive: true, force: true });
    for (const name of RUNTIMES) await buildRuntime(nsh, name, join(RUNTIME_CACHE, name));
    // 最后写：中途失败的结果不会被沿用。
    await Bun.write(stampFile, stamp);
  }
  for (const name of RUNTIMES) {
    const size = Bun.file(join(RUNTIME_CACHE, name, "bundle.js")).size;
    console.log(`插件运行时 ${name}：${(size / 1024).toFixed(1)} KB`);
  }
  return RUNTIME_CACHE;
}

async function build(flavor: string, entry: string, out: string): Promise<void> {
  const nsh = findNsh();
  const version = (await Bun.$`${nsh} --version`.text()).split(" ")[1];
  if (version !== NSH_VERSION) {
    throw new Error(`nsh 是 ${version}，嵌入 SDK 是 ${NSH_VERSION}：字节码不通用，请装同一版本`);
  }

  await syncI18n();
  const staging = await mkdtemp(join(tmpdir(), "fluxdown-ui-"));
  try {
    await Bun.$`${nsh} build --release --out ${staging} ${entry}`.cwd(APP);
    if (flavor === "store") await checkStore(staging);
    else {
      const runtimes = await pluginRuntimes(nsh);
      for (const name of RUNTIMES) await cp(join(runtimes, name), join(staging, "plugins", name), { recursive: true });
    }
    await mkdir(out, { recursive: true });
    for (const name of PACKAGED) {
      await rm(join(out, name), { recursive: true, force: true });
      if (existsSync(join(staging, name))) {
        await cp(join(staging, name), join(out, name), { recursive: true });
      }
    }
  } finally {
    await rm(staging, { recursive: true, force: true });
  }
  console.log(`界面包（${flavor}）：${out}`);
}

const { values } = parseArgs({ options: { flavor: { type: "string" }, out: { type: "string" } } });
const entry = ENTRIES[values.flavor ?? ""];
if (!values.flavor || !entry || !values.out) {
  console.error("用法：bun app/scripts/build-ui.ts --flavor full|store --out <目录>");
  process.exit(2);
}
await build(values.flavor, entry, resolve(values.out));
