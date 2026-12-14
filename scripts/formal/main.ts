import { readFileSync } from "node:fs";
import { execFileSync } from "node:child_process";
import { memory, proofPlan, type Scenario } from "../../.github/scripts/check_memory";
import { mutations } from "./mutations";
import { auditExternals } from "./externals";
import { coverage, developmentCoverage, sourceRanges } from "./coverage";

const foundation = "proofs/foundation";
const haxVersion = "0.5.0";
const read = (file: string) => readFileSync(file, "utf8");
const audit = () => read("proofs/Audit.lean");
function run(cmd: string[], cwd = ".", input?: string) {
  execFileSync(cmd[0], cmd.slice(1), { cwd, input, stdio: [input === undefined ? "ignore" : "pipe", "inherit", "inherit"] });
}
function lean(dir: string, contents: string[], lake = false) {
  run([...(lake ? ["lake", "env"] : []), "lean", "-DwarningAsError=true", "--stdin"], dir, contents.join("\n") + "\n");
}
function verifyMemory() {
  const { lean: pairs } = memory();
  const checks = ["revise_spec", "answer", "Policy.credential_scope", "Policy.opt_out", "Policy.sample_requires_trust",
    "Policy.upload_gate", "Policy.silent_gate", "Policy.quota_only"];
  lean(foundation, [read("proofs/Memory.lean"), pairs, read("proofs/Policy.lean"), audit(),
    ...checks.map(name => `run_cmd auditTheorem \`${name}`)]);
}
function verify({ name, dir, mod, targets, specs }: Scenario, requested: string, mutate: boolean) {
  run(["cargo", "hax", "extract", "--locked", name]);
  auditExternals(dir, mod, targets[0].split(".")[0]);
  sourceRanges(read(`${dir}/${mod}/Extraction/Funs.lean`), targets);
  run(["lake", "build", mod, ...specs], dir);
  lean(dir, ["import Lean", `import ${mod}`, ...specs.map(s => `import ${s}`), audit(),
    `run_cmd auditScenario \`${mod} "${targets.join(" ")}" "${requested}"`,
    ...(mutate ? [mutations(mod)] : [])], true);
  console.log(`${name}: 契约验收${mutate ? "与变异检查" : ""}通过`);
}

const [mode, ...args] = process.argv.slice(2);
if ((mode === "rust" && ![0, 1, 3].includes(args.length))
    || (["coverage", "dev"].includes(mode) && args.length !== 1)
    || (!["rust", "coverage", "dev"].includes(mode) && args.length)) throw Error("参数不合法，运行 task --list");
switch (mode) {
  case "setup":
    if (!Bun.which("cargo-hax")) run(["cargo", "install", "--locked", "cargo-hax", "--version", `=${haxVersion}`]);
    run(["lake", "exe", "cache", "get"], foundation);
    break;
  case "core": case "math":
    lean(foundation, ["import Lean", readFileSync(0, "utf8"), audit(), "run_cmd auditTheorem `answer"], mode === "math");
    break;
  case "memory": verifyMemory(); break;
  case "dev": developmentCoverage(args[0]); break;
  case "rust": case "all": case "mutate": case "coverage": {
    if (mode === "all") verifyMemory();
    const version = execFileSync("cargo", ["hax", "--version"], { encoding: "utf8" });
    if (!version.split(/\r?\n/).includes(`version=${haxVersion}`)) throw Error(`需要 cargo-hax ${haxVersion}，当前 ${version}`);
    const [name, mod, requested = ""] = mode === "rust" ? args : [];
    const plan = proofPlan().filter(p => (!name || name === p.name) && (!mod || mod === p.mod));
    if (!plan.length || (args.length === 3 && !/^[A-Za-z_]\w*(?:\.\w+)*$/.test(requested))) throw Error("未知场景或定理");
    const failures = [];
    for (const row of plan) {
      try { verify(row, requested, mode === "all" || mode === "mutate"); }
      catch (error) { console.error(error); failures.push(row.name); }
    }
    if (failures.length) throw Error(`验证失败: ${failures.join(", ")}`);
    if (mode === "coverage") coverage(plan, args[0]);
    if (mode === "all" && process.env.FORMAL_BASE) coverage(plan, process.env.FORMAL_BASE);
    break;
  }
  default: throw Error("未知任务，运行 task --list");
}
