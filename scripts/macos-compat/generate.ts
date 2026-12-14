// Only the generator reads SDK files. Packaging reads the checked-in, architecture-specific export index.
import { execFileSync } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { gzipSync } from "node:zlib";
import { targets, type Arch, type Index } from "./targets";

type Group = {
  archs?: string[]; targets?: string[]; symbols?: string[]; libraries?: string[];
  "re-exports"?: string[]; "weak-symbols"?: string[]; "weak-def-symbols"?: string[];
  "thread-local-symbols"?: string[]; "objc-classes"?: string[]; "objc-ivars"?: string[];
  "objc-eh-types"?: string[];
};
type Stub = Group & {
  "install-name": string; platform?: string; exports?: Group[]; reexports?: Group[];
  "reexported-libraries"?: Group[];
};
type Library = { symbols: Set<string>; links: Set<string> };

// v3 uses archs + platform and embeds re-exports in exports. v4 separates macOS/Catalyst targets.
export function ingest(text: string, arch: Arch, libraries: Map<string, Library>) {
  const matches = (g: Group) => g.targets?.includes(`${arch}-macos`) ?? g.archs?.includes(arch);
  const docs = text.split(/^--- !tapi-tbd(?:-v3)?[ \t]*$/m);
  if (docs.shift()?.trim() || !docs.length) throw Error("Unknown TAPI stub format");
  for (const document of docs) {
    const stub = Bun.YAML.parse(document) as Stub;
    if (!matches(stub) || (stub.platform && !["macosx", "zippered"].includes(stub.platform))) continue;
    const name = stub["install-name"];
    if (!name?.startsWith("/")) throw Error(`Invalid install name ${name}`);
    const lib = libraries.get(name) ?? { symbols: new Set<string>(), links: new Set<string>() };
    libraries.set(name, lib);
    for (const g of [...stub.exports ?? [], ...stub.reexports ?? [], ...stub["reexported-libraries"] ?? []]) {
      if (!matches(g)) continue;
      for (const path of g.libraries ?? g["re-exports"] ?? []) lib.links.add(path);
      for (const field of ["symbols", "weak-symbols", "weak-def-symbols", "thread-local-symbols"] as const) {
        for (const symbol of g[field] ?? []) {
          // Linker directives are not runtime exports. Neither pinned SDK hides a symbol at its floor.
          if (symbol.startsWith(`$ld$hide$os${targets[arch].sdk}$`)) throw Error(`Unsupported hide: ${symbol}`);
          if (!symbol.startsWith("$ld$")) lib.symbols.add(symbol);
        }
      }
      for (const cls of g["objc-classes"] ?? []) {
        lib.symbols.add(`_OBJC_CLASS_$_${cls}`);
        lib.symbols.add(`_OBJC_METACLASS_$_${cls}`);
      }
      for (const ivar of g["objc-ivars"] ?? []) lib.symbols.add(`_OBJC_IVAR_$_${ivar}`);
      for (const eh of g["objc-eh-types"] ?? []) lib.symbols.add(`_OBJC_EHTYPE_$_${eh}`);
    }
  }
}

async function generate(arch: Arch, archive: string) {
  const target = targets[arch];
  const hash = new Bun.CryptoHasher("sha256").update(await Bun.file(archive).bytes()).digest("hex");
  if (hash !== target.sha256) throw Error(`Wrong SDK archive ${archive}: ${hash}`);
  const work = mkdtempSync(join(tmpdir(), "fluxdown-tapi-"));
  try {
    // bsdtar on macOS. Do not run SDK tools or install the SDK on the build host.
    execFileSync("tar", ["-xf", archive, "-C", work, "--include=*.tbd"]);
    const libraries = new Map<string, Library>();
    const root = join(work, `MacOSX${target.sdk}.sdk`);
    for (const path of new Bun.Glob("**/*.tbd").scanSync({ cwd: root, onlyFiles: true })) {
      if (!path.startsWith("System/Library/Frameworks/") && !path.startsWith("usr/lib/")) continue;
      if (path.startsWith("usr/lib/swift/")) continue;
      ingest(await Bun.file(join(root, path)).text(), arch, libraries);
    }
    // Keep system exports separate by install name. A missing re-export cannot grant any symbols.
    const index: Index = { arch, hash, libraries: {} };
    for (const name of [...libraries.keys()].sort()) {
      const lib = libraries.get(name)!;
      index.libraries[name] = [[...lib.links].sort(), [...lib.symbols].sort()];
    }
    const data = gzipSync(JSON.stringify(index), { level: 9 });
    await Bun.write(target.file, data);
    console.log(`${arch}: ${libraries.size} libraries, ${data.length} bytes`);
  } finally {
    rmSync(work, { recursive: true, force: true });
  }
}

if (import.meta.main) {
  const [, , catalina, bigSur] = process.argv;
  if (!catalina || !bigSur) throw Error("Pass MacOSX10.15.sdk.tar.xz and MacOSX11.0.sdk.tar.xz from https://github.com/phracker/MacOSX-SDKs/releases/tag/11.3");
  await generate("x86_64", catalina);
  await generate("arm64", bigSur);
}
