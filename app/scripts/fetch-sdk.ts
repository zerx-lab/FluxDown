#!/usr/bin/env bun
// 取得 NSH 嵌入 SDK，解到 app/.sdk/<平台>/（gitignore）。已就绪时不联网。
//
//   bun app/scripts/fetch-sdk.ts android        → .sdk/android/{nsh,nsh-dev}.aar
//   bun app/scripts/fetch-sdk.ts ios            → .sdk/ios/{NativeShell,NativeShellDev}.xcframework
//
// 升级 NSH：改这里的版本与哈希，同时改 .github/actions/setup-nsh 里命令行的哈希。

import { existsSync } from "node:fs";
import { mkdir, mkdtemp, rename, rm } from "node:fs/promises";
import { homedir } from "node:os";
import { join, resolve } from "node:path";

/** 界面字节码由 CLI 生成、由 SDK 执行，两者必须是同一版本（build-ui.ts 会核对）。 */
export const NSH_VERSION = "0.11.0";

const RELEASE = `https://github.com/longbridge/nsh/releases/download/v${NSH_VERSION}`;
const SDK_DIR = resolve(import.meta.dir, "../.sdk");
const CACHE_DIR = join(homedir(), ".cache/fluxdown-nsh");

interface Sdk {
  archive: string;
  sha256: string;
  entries: readonly string[];
}

const SDKS: Record<string, Sdk> = {
  android: {
    archive: "nsh-embed-android",
    sha256: "b241c14a66efad45cc1ae0eab13db18245f201ba8e853934e26f4dd0cce7820b",
    entries: ["nsh.aar", "nsh-dev.aar"],
  },
  ios: {
    archive: "nsh-embed-ios",
    sha256: "3f0803d82c8cc8b9d795c52a884b7a3de4a7d8b7dfe9e7292c8c60e2edc9ecf2",
    entries: ["NativeShell.xcframework", "NativeShellDev.xcframework"],
  },
};

async function sha256(path: string): Promise<string> {
  const hasher = new Bun.CryptoHasher("sha256");
  for await (const chunk of Bun.file(path).stream()) hasher.update(chunk);
  return hasher.digest("hex");
}

/** 缓存中哈希相符的压缩包；没有就下载。 */
async function cachedArchive(sdk: Sdk): Promise<string> {
  const path = join(CACHE_DIR, `${sdk.archive}.zip`);
  if (existsSync(path) && (await sha256(path)) === sdk.sha256) return path;

  const url = `${RELEASE}/${sdk.archive}.zip`;
  console.log(`下载 ${url}`);
  const response = await fetch(url);
  if (!response.ok) throw new Error(`下载失败：HTTP ${response.status} ${url}`);
  await mkdir(CACHE_DIR, { recursive: true });
  const partial = `${path}.${process.pid}.part`;
  try {
    await Bun.write(partial, response);
    const actual = await sha256(partial);
    if (actual !== sdk.sha256) throw new Error(`${sdk.archive}.zip 哈希不符：${actual}`);
    await rename(partial, path);
  } finally {
    await rm(partial, { force: true });
  }
  return path;
}

async function install(platform: string, sdk: Sdk): Promise<void> {
  const target = join(SDK_DIR, platform);
  const stamp = join(target, ".sha256");
  const ready =
    sdk.entries.every((entry) => existsSync(join(target, entry))) &&
    existsSync(stamp) &&
    (await Bun.file(stamp).text()) === sdk.sha256;
  if (ready) return;

  const archive = await cachedArchive(sdk);
  await mkdir(SDK_DIR, { recursive: true });
  const staging = await mkdtemp(join(SDK_DIR, `.${platform}-`));
  try {
    await Bun.$`unzip -q ${archive} -d ${staging}`;
    const unpacked = join(staging, sdk.archive);
    for (const entry of sdk.entries) {
      if (!existsSync(join(unpacked, entry))) throw new Error(`${sdk.archive}.zip 里没有 ${entry}`);
    }
    await Bun.write(join(unpacked, ".sha256"), sdk.sha256);
    await rm(target, { recursive: true, force: true });
    await rename(unpacked, target);
  } finally {
    await rm(staging, { recursive: true, force: true });
  }
  console.log(`NSH ${NSH_VERSION} SDK 已就绪：${target}`);
}

if (import.meta.main) {
  const platforms = process.argv.slice(2);
  const unknown = platforms.filter((platform) => !(platform in SDKS));
  if (platforms.length === 0 || unknown.length > 0) {
    console.error(`用法：bun app/scripts/fetch-sdk.ts <${Object.keys(SDKS).join("|")}>...`);
    process.exit(2);
  }
  for (const platform of platforms) await install(platform, SDKS[platform]!);
}
