import { execFileSync, spawnSync } from "node:child_process";
import { delimiter } from "node:path";

// 当前虚拟环境可能遮蔽满足 tomllib 要求的系统 Python。
const explicit = process.env.PYTHON;
const candidates = explicit ? [explicit] : new Set((process.env.PATH ?? "").split(delimiter)
  .filter(Boolean).map(path => Bun.which("python3", { PATH: path })).filter((p): p is string => !!p));
const python = [...candidates].find(bin => spawnSync(bin, ["-c", "import tomllib"], { stdio: "ignore" }).status === 0);
if (!python) throw Error("需要支持 tomllib 的 Python 3.11+，可通过 PYTHON 指定解释器");
execFileSync(python, [".github/scripts/check_ci_paths.py"], { stdio: "inherit" });
