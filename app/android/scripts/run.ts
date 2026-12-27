#!/usr/bin/env bun
// 把 NSH 移动端（真实核心与外壳）装到一台 Android 设备并打开，由 `task app:android` 调用。
//
//   DEVICE=<序列号或虚拟机名> bun app/android/scripts/run.ts [Gradle 参数…]
//
// 没给 DEVICE 时用连着的那一台；一台都没有就启动虚拟机，取系统版本最高的，版本相同按名字取第一个。
// 虚拟机在任务结束后继续运行，下次直接用。

import { spawn } from "node:child_process";
import { existsSync, openSync, readdirSync, readFileSync } from "node:fs";
import { homedir, tmpdir } from "node:os";
import { join, resolve } from "node:path";

const SDK = process.env.ANDROID_HOME || fail("没有设置 ANDROID_HOME");
const ADB = join(SDK, "platform-tools/adb");
const AVD_DIR = process.env.ANDROID_AVD_HOME || join(homedir(), ".android/avd");
const BOOT_TIMEOUT_MS = 180_000;
const POLL_MS = 500;

interface Device {
  serial: string;
  /** 虚拟机名，真机没有。 */
  avd: string | undefined;
}

function fail(message: string): never {
  console.error(message);
  process.exit(1);
}

/** 直接问虚拟机进程它的名字，已经关掉的为空；真机没有名字，为 undefined。 */
async function avdName(serial: string): Promise<string | undefined> {
  if (!serial.startsWith("emulator-")) return undefined;
  const reply = await Bun.$`${ADB} -s ${serial} emu avd name`.quiet().nothrow().text();
  return reply.split(/\r?\n/, 1)[0];
}

async function connected(): Promise<Device[]> {
  const listed = await Bun.$`${ADB} devices`.quiet().text();
  const serials = Array.from(listed.matchAll(/^(\S+)\t/gm), (match) => match[1]!);
  const devices = await Promise.all(serials.map(async (serial) => ({ serial, avd: await avdName(serial) })));
  // 虚拟机关掉后 adb 还会把它多列一会儿。
  return devices.filter(({ avd }) => avd !== "");
}

/** 本机的虚拟机名，系统版本高的在前。 */
function installedAvds(): string[] {
  if (!existsSync(AVD_DIR)) return [];
  return readdirSync(AVD_DIR)
    .filter((file) => file.endsWith(".ini"))
    .map((file) => ({
      name: file.slice(0, -".ini".length),
      api: Number(/^target=android-(\d+)/m.exec(readFileSync(join(AVD_DIR, file), "utf8"))?.[1] ?? 0),
    }))
    .sort((a, b) => b.api - a.api || a.name.localeCompare(b.name))
    .map(({ name }) => name);
}

/** 启动虚拟机，adb 认出它就返回序列号，此时系统可能还没启动完。 */
async function start(avd: string): Promise<string> {
  const log = join(tmpdir(), `fluxdown-emulator-${avd}.log`);
  const output = openSync(log, "w");
  console.log(`启动虚拟机 ${avd}，日志：${log}`);
  // 单独的进程组：任务结束或按 Ctrl-C 都不会把它关掉。
  const emulator = spawn(join(SDK, "emulator/emulator"), ["-avd", avd, "-no-boot-anim"], {
    detached: true,
    stdio: ["ignore", output, output],
  });
  emulator.unref();

  const deadline = Date.now() + BOOT_TIMEOUT_MS;
  while (Date.now() < deadline) {
    const device = (await connected()).find((candidate) => candidate.avd === avd);
    if (device) return device.serial;
    if (emulator.exitCode !== null) break;
    await Bun.sleep(POLL_MS);
  }
  return fail(`虚拟机 ${avd} 没有启动起来：\n${readFileSync(log, "utf8").trimEnd().split("\n").slice(-8).join("\n")}`);
}

async function choose(wanted: string | undefined): Promise<string> {
  const devices = await connected();
  const listed = devices.map(({ serial, avd }) => (avd ? `${serial}（${avd}）` : serial)).join("、");
  const avds = installedAvds();
  if (wanted) {
    const device = devices.find(({ serial, avd }) => serial === wanted || avd === wanted);
    if (device) return device.serial;
    if (avds.includes(wanted)) return start(wanted);
    return fail(`没有叫 ${wanted} 的设备或虚拟机。\n连着的设备：${listed || "无"}\n虚拟机：${avds.join("、") || "无"}`);
  }
  if (devices.length > 1) return fail(`连着多台设备，用 DEVICE=<序列号或虚拟机名> 指定一台：${listed}`);
  if (devices[0]) return devices[0].serial;
  return avds[0] ? start(avds[0]) : fail("没有连着的设备，也没有虚拟机。在 Android Studio 的 Device Manager 里建一台");
}

const getprop = async (serial: string, name: string): Promise<string> =>
  (await Bun.$`${ADB} -s ${serial} shell getprop ${name}`.quiet().nothrow().text()).trim();

async function waitUntilBooted(serial: string): Promise<void> {
  const deadline = Date.now() + BOOT_TIMEOUT_MS;
  while ((await getprop(serial, "sys.boot_completed")) !== "1") {
    if ((await avdName(serial)) === "") fail(`${serial} 已经关掉，重新运行会再启动一台`);
    if (Date.now() > deadline) {
      const { stdout, stderr } = await Bun.$`${ADB} -s ${serial} get-state`.quiet().nothrow();
      fail(`${serial} 等了 ${BOOT_TIMEOUT_MS / 1000} 秒还没就绪：${`${stdout}${stderr}`.trim()}`);
    }
    await Bun.sleep(POLL_MS);
  }
}

/** 在工程目录执行，输出直接显示；失败时以同样的退出码结束。连着多台时只动 `serial` 这台。 */
async function run(serial: string, ...command: string[]): Promise<void> {
  const code = await Bun.spawn(command, {
    cwd: resolve(import.meta.dir, ".."),
    // Gradle 与 adb 都认这个变量。
    env: { ...process.env, ANDROID_SERIAL: serial },
    stdio: ["inherit", "inherit", "inherit"],
  }).exited;
  if (code !== 0) process.exit(code);
}

const serial = await choose(process.env.DEVICE || process.env.ANDROID_SERIAL);
await waitUntilBooted(serial);
console.log(`装到 ${serial}`);
const abi = await getprop(serial, "ro.product.cpu.abi");
await run(serial, "./gradlew", ":app:installDebug", `-Pfluxdown.abis=${abi}`, ...process.argv.slice(2));
await run(serial, ADB, "shell", "am", "start", "-n", "com.fluxdown.app/.MainActivity");
