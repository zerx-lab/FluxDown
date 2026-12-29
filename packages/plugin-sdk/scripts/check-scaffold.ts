// Creates a project with the built CLI, type-checks it and packs it, the way a plugin author would.
// Needs `bun run build` first and `nsh` on PATH.
import { existsSync, mkdirSync, mkdtempSync, rmSync, symlinkSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";

const sdk = resolve(import.meta.dir, "..");
const work = mkdtempSync(join(tmpdir(), "fluxdown-scaffold-"));
const project = join(work, "demo");
const cli = join(sdk, "dist/cli.js");

function run(cwd: string, ...command: string[]): void {
  const result = Bun.spawnSync(command, { cwd, stdout: "inherit", stderr: "inherit" });
  if (result.exitCode !== 0) throw new Error(`${command.join(" ")} exited with ${result.exitCode}`);
}

try {
  run(sdk, process.execPath, cli, "create", project, "--identity", "me@demo", "--name", 'Quote " and `tick`');
  mkdirSync(join(project, "node_modules"));
  symlinkSync(sdk, join(project, "node_modules/fluxdown-plugin-sdk"));
  run(project, process.execPath, join(sdk, "node_modules/typescript/bin/tsc"), "--noEmit");
  run(project, "nsh", "check", "src/ui");
  run(project, process.execPath, cli, "pack");
  for (const file of ["me@demo-0.1.0.fxplug", "dist/main.js", "dist/ui/dashboard/bundle.js"]) {
    if (!existsSync(join(project, file))) throw new Error(`missing ${file}`);
  }
} finally {
  rmSync(work, { recursive: true, force: true });
}
