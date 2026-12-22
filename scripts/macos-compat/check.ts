import { execFileSync } from "node:child_process";
import { basename, join } from "node:path";
import { gunzipSync } from "node:zlib";
import { accepts } from "./policy";
import { architecture, targets, type Arch, type Index } from "./targets";

export function packed(version: string): number {
  const [major, minor, patch = 0] = version.split(".").map(Number);
  if (!/^\d+\.\d+(?:\.\d+)?$/.test(version) || !major || major > 65535 || minor > 255 || patch > 255) {
    throw Error(`Malformed Mach-O version: ${version}`);
  }
  return major * 65536 + minor * 256 + patch;
}

export async function baseline(arch: Arch): Promise<Index> {
  const target = targets[arch];
  const db: Index = JSON.parse(gunzipSync(await Bun.file(target.file).bytes()).toString());
  if (db.arch !== arch || db.hash !== target.sha256) throw Error(`Wrong ${arch} SDK baseline`);
  return db;
}

// Resolve by install name, never by global symbol membership. Only follow declared re-exports.
function provides(db: Index, name: string, symbol: string, seen: Set<string>): boolean {
  const entry = db.libraries[name];
  if (!entry || seen.has(name)) return false;
  seen.add(name);
  const [links, symbols] = entry;
  let lo = 0, hi = symbols.length;
  while (lo < hi) {
    const mid = (lo + hi) >>> 1;
    if (symbols[mid] === symbol) return true;
    if (symbols[mid] < symbol) lo = mid + 1;
    else hi = mid;
  }
  return links.some(link => provides(db, link, symbol, seen));
}

// dyld_info prints the install name in -linked_dylibs but the short name in -imports.
function addProvider(names: Map<string, string>, path: string) {
  const leaf = basename(path);
  for (const alias of [leaf, leaf.replace(/(?:\.[A-Z0-9]+)*\.dylib$/, "")]) {
    if (names.has(alias) && names.get(alias) !== path) throw Error(`Ambiguous dylib ${alias}`);
    names.set(alias, path);
  }
}

export function inspect(report: string, db: Index) {
  const lines = report.trim().split(/\r?\n/).map(s => s.trim()).filter(Boolean);
  const floor = targets[db.arch].floor;
  const version = lines[3]?.match(/^macOS\s+(\S+)\s+\S+$/)?.[1];
  const start = lines.indexOf("-imports:");
  if (!lines[0]?.endsWith(` [${db.arch}]:`) || lines[1] !== "-platform:" ||
      !/^platform\s+minOS\s+sdk$/.test(lines[2]) || !version || lines[4] !== "-linked_dylibs:" ||
      !/^attributes\s+load path$/.test(lines[5]) || start <= 6 || start === lines.length - 1) {
    throw Error(`Missing or unexpected dyld_info data for ${db.arch}`);
  }
  const names = new Map<string, string>();
  const needs = [];
  for (const line of lines.slice(6, start)) {
    const row = line.match(/^(?:(weak-link)\s+)?(\/\S+)$/);
    if (!row) throw Error(`Unexpected load command: ${line}`);
    const [, weak, path] = row;
    addProvider(names, path);
    needs.push({ weak: !!weak, available: Object.hasOwn(db.libraries, path), label: path });
  }
  const seen = new Set<string>();
  for (const line of lines.slice(start + 1)) {
    // minOS 12+ links with chained fixups; dyld_info then prefixes each import with its ordinal.
    const row = line.match(/^(?:0x[0-9A-Fa-f]+\s+)?(\S+)\s+(?:(\[weak-import\])\s+)?\(from ([^()]+)\)$/);
    if (!row) throw Error(`Unexpected import: ${line}`);
    const [, symbol, weak, owner] = row;
    const path = names.get(owner);
    if (!path) throw Error(`Unknown provider for ${line}`);
    seen.clear();
    needs.push({ weak: !!weak, available: provides(db, path, symbol, seen), label: `${owner}: ${symbol}` });
  }
  if (!accepts(packed(version), packed(floor), needs)) {
    const missing = needs.filter(n => !n.weak && !n.available).map(n => n.label);
    throw Error(`minOS=${version}, required macOS ${floor}, unavailable strong imports: ${missing.join(", ")}`);
  }
  return `${db.arch} minOS=${version}, ${names.size} library names, ${lines.length - start - 1} imports`;
}

function tool(...args: string[]) {
  return execFileSync("xcrun", args, { encoding: "utf8", maxBuffer: 8 * 1024 * 1024 }).trim();
}

export async function audit(app: string, archs: Arch[]) {
  if (!archs.length || new Set(archs).size !== archs.length) throw Error("Expected distinct macOS architectures");
  const databases = await Promise.all(archs.map(baseline));
  const helper = "Helpers/FluxDownAgent.app/Contents/MacOS";
  const expected = [...archs].sort().join(" ");
  const errors = [];
  for (const bin of ["fluxdown-desktop", "fluxdown-agent", "fluxdownd", "fluxdown_nmh"]) {
    const path = join(app, "Contents", bin === "fluxdown-desktop" ? "MacOS" : helper, bin);
    const actual = tool("lipo", "-archs", path).split(/\s+/).sort().join(" ");
    if (actual !== expected) throw Error(`${bin} expected [${expected}], got [${actual}]`);
    for (const db of databases) {
      const report = tool("dyld_info", "-arch", db.arch, "-platform", "-linked_dylibs", "-imports", path);
      try {
        console.log(`${bin}: ${inspect(report, db)}`);
      } catch (error) {
        errors.push(`${bin} (${db.arch}): ${error}`);
      }
    }
  }
  if (errors.length) throw Error(errors.join("\n"));
}

if (import.meta.main) await audit(process.argv[2], process.argv.slice(3).map(architecture));
