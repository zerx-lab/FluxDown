import { expect, test } from "bun:test";
import { execFileSync } from "node:child_process";
import { mkdtempSync, mkdirSync, rmSync, copyFileSync, unlinkSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { audit, baseline, inspect, packed } from "./check";
import { ingest } from "./generate";
import { targets, type Arch } from "./targets";

test.skipIf(process.platform === "win32")("Intel fallback preserves contents, offsets and write errors", () => {
  const work = mkdtempSync(join(tmpdir(), "positioned-"));
  try {
    const bin = join(work, "positioned");
    execFileSync("rustc", ["--edition=2021", "--test", join(import.meta.dir, "positioned.rs"), "-o", bin]);
    execFileSync(bin);
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
}, 30000);

const io = "/System/Library/Frameworks/IOKit.framework/Versions/A/IOKit";
const sys = "/usr/lib/libSystem.B.dylib";
const uti = "/System/Library/Frameworks/UniformTypeIdentifiers.framework/Versions/A/UniformTypeIdentifiers";
const capture = "/System/Library/Frameworks/ScreenCaptureKit.framework/Versions/A/ScreenCaptureKit";
function report(arch: Arch, imports: string, extra = "", version: string = targets[arch].floor) {
  return `binary [${arch}]:
    -platform:
      platform minOS sdk
      macOS ${version} 15.0
    -linked_dylibs:
      attributes load path
      ${sys}
      ${io}
      ${extra}
    -imports:
      ${imports}`;
}

for (const arch of ["arm64", "x86_64"] as const) {
  test(`${arch}: missing globals, re-exports, framework availability and version ceilings`, async () => {
    const db = await baseline(arch);
    const good = "_malloc (from libSystem)\n_IOServiceGetMatchingServices (from IOKit)";
    expect(inspect(report(arch, good), db)).toContain("2 imports");
    // IOCircularDataQueue postdates the 12.0 floor; _malloc is not an IOKit export.
    for (const symbol of ["_IOCircularDataQueueDestroy", "_IOCircularDataQueueEnqueue", "_malloc"]) {
      expect(() => inspect(report(arch, `${symbol} (from IOKit)`), db)).toThrow(symbol);
      expect(inspect(report(arch, `${symbol} [weak-import] (from IOKit)`), db)).toContain("1 imports");
    }
    expect(() => inspect(report(arch, good, capture), db)).toThrow(capture);
    expect(inspect(report(arch, good, `weak-link ${capture}`), db)).toContain("2 imports");
    expect(inspect(report(arch, good, uti), db)).toContain("2 imports");
    const raised = "12.0.1";
    expect(() => inspect(report(arch, good, "", raised), db)).toThrow(raised);
    for (const invalid of ["", report(arch, ""), report(arch, "_malloc (from Other)"), report(arch, "_unknown"),
      report(arch, good, "unexpected"), report(arch, good).replace("macOS", "iOS")]) {
      expect(() => inspect(invalid, db)).toThrow();
    }
  });
}

test("version components and provider resolution cannot spill across boundaries", () => {
  expect(packed("65535.255.255")).toBe(0xffffffff);
  for (const v of ["11", "-1.0", "11.256", "10.15.256", "65536.0", "0.0", "12.0junk"]) expect(() => packed(v)).toThrow();
  const db = { arch: "arm64" as const, hash: "", libraries: { [sys]: [[io], []], [io]: [[sys], ["_ok"]] } };
  expect(inspect(report("arm64", "_ok (from libSystem)"), db)).toContain("1 imports");
  expect(() => inspect(report("arm64", "_missing (from libSystem)"), db)).toThrow("_missing");
});

test("TAPI keeps architecture, platform, ObjC class pairs, and nested umbrella exports distinct", () => {
  const libs = new Map();
  ingest(`--- !tapi-tbd-v3
archs: [ x86_64 ]
platform: zippered
install-name: /Old
exports:
  - archs: [ x86_64 ]
    re-exports: [ /Other ]
    objc-classes: [ NSPanel ]
  - archs: [ i386 ]
    symbols: [ _intel32 ]
`, "x86_64", libs);
  expect(libs.get("/Old")).toEqual({ links: new Set(["/Other"]), symbols: new Set(["_OBJC_CLASS_$_NSPanel", "_OBJC_METACLASS_$_NSPanel"]) });
  ingest(`--- !tapi-tbd
targets: [ arm64-macos ]
install-name: /New
reexported-libraries:
  - targets: [ arm64-macos ]
    libraries: [ /Other ]
reexports:
  - targets: [ arm64-macos ]
    weak-symbols: [ _yes ]
  - targets: [ arm64-maccatalyst ]
    symbols: [ _no ]
`, "arm64", libs);
  expect(libs.get("/New")).toEqual({ links: new Set(["/Other"]), symbols: new Set(["_yes"]) });
});

test.skipIf(process.platform !== "darwin")("JIT wrappers only require imports available at each floor", async () => {
  const work = mkdtempSync(join(tmpdir(), "jit-availability-"));
  try {
    for (const arch of ["x86_64", "arm64"] as const) {
      const bin = join(work, arch);
      // rustc links with -nodefaultlibs, so compiler-rt helpers such as
      // ___isPlatformVersionAtLeast (from __builtin_available) are unavailable.
      execFileSync("xcrun", ["clang", "-arch", arch, `-mmacosx-version-min=${targets[arch].floor}`,
        "-nodefaultlibs", "-lSystem", "-Werror=unguarded-availability-new", "-x", "c", "-",
        "third_party/quickjs-jit-runtime/src/platform/macos_availability.c", "-o", bin], {
        input: "extern int qjs_macos_write_supported(void); int main(void) {return qjs_macos_write_supported();}",
      });
      const result = execFileSync("xcrun", ["dyld_info", "-arch", arch, "-platform", "-linked_dylibs", "-imports", bin], { encoding: "utf8" });
      // Every JIT symbol (11.0 / 11.4) predates the 12.0 floor, so strong imports must pass.
      expect(result).toContain("_pthread_jit_write_with_callback_np");
      expect(inspect(result, await baseline(arch))).toContain(targets[arch].floor);
    }
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
}, 15000);

// Link real Mach-O images. No executable is launched.
test.skipIf(process.platform !== "darwin")("universal app rejects a strong new import in any helper, wrong slices and tool errors", async () => {
  const app = mkdtempSync(join(tmpdir(), "FluxDown test "));
  try {
    const helper = join(app, "Contents/Helpers/FluxDownAgent.app/Contents/MacOS");
    const desktop = join(app, "Contents/MacOS");
    for (const dir of [helper, desktop]) mkdirSync(dir, { recursive: true });
    const bins = [join(desktop, "fluxdown-desktop"), ...["fluxdown-agent", "fluxdownd", "fluxdown_nmh"].map(n => join(helper, n))];
    const archs: Arch[] = ["arm64", "x86_64"];
    // Model a future export of an existing framework without depending on
    // which post-baseline symbols happen to ship in the runner's SDK.
    const stub = join(app, "IOKit.tbd");
    const platforms = archs.map(arch => `${arch}-macos`).join(", ");
    writeFileSync(stub, `--- !tapi-tbd
tbd-version: 4
targets: [ ${platforms} ]
install-name: '${io}'
exports:
  - targets: [ ${platforms} ]
    symbols: [ _FluxDownFutureIOKitValue ]
...
`);
    for (const weak of [true, false]) {
      const out = join(app, weak ? "weak" : "strong");
      for (const arch of archs) {
        execFileSync("xcrun", ["clang", "-arch", arch, `-mmacosx-version-min=${targets[arch].floor}`,
          ...(weak ? ["-Xlinker", "-weak_library", "-Xlinker", stub] : [stub]), "-x", "c", "-", "-o", `${out}.${arch}`], {
          input: `extern const unsigned FluxDownFutureIOKitValue ${weak ? "__attribute__((weak_import))" : ""};
            int main(void) { return ${weak ? "&FluxDownFutureIOKitValue ? FluxDownFutureIOKitValue : 0" : "FluxDownFutureIOKitValue"}; }`,
        });
      }
      execFileSync("xcrun", ["lipo", "-create", ...archs.map(a => `${out}.${a}`), "-output", out]);
    }
    for (const path of bins) copyFileSync(join(app, "weak"), path);
    await audit(app, archs);
    await expect(audit(app, [])).rejects.toThrow("distinct");
    await expect(audit(app, ["arm64"])).rejects.toThrow("expected");
    copyFileSync(join(app, "strong"), bins[3]);
    await expect(audit(app, archs)).rejects.toThrow(/fluxdown_nmh .*_FluxDownFutureIOKitValue/);
    unlinkSync(bins[0]);
    await expect(audit(app, archs)).rejects.toThrow(/lipo/);
  } finally {
    rmSync(app, { recursive: true, force: true });
  }
}, 30000);
