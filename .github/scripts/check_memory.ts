// bun .github/scripts/check_memory.ts — 只校验仓库内可判定的结构，不执行规则、hook 或文档中的命令。
import { existsSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { Glob, TOML, YAML } from "bun";

const root = resolve(import.meta.dir, "../..");
const files = (pattern: string) => [...new Glob(pattern).scanSync({ cwd: root, dot: true })]
  .map(path => path.replaceAll("\\", "/"));
const docs = new Map<string, string>();
for (const path of ["AGENTS.md", ...files(".omp/**/*.md"), ...files(".cursor/**/*.{md,mdc}"),
  ".omp/config.yml", ".cursor/hooks.json", ".omp/hooks/pre/guard.ts", ".cursor/hooks/omp-guard.mjs",
  ".omp/hooks/lib/check_bash.mjs"]) {
  docs.set(path, readFileSync(resolve(root, path), "utf8").replaceAll("\r\n", "\n"));
}

function read(path: string): string {
  const text = docs.get(path);
  if (!text?.trim()) throw Error(`${path} 缺失或为空`);
  return text;
}

function check(ok: unknown, message: string): asserts ok {
  if (!ok) throw Error(message);
}

function captures(text: string, pattern: RegExp) {
  return Array.from(text.matchAll(pattern), match => match[1].trim());
}

function same(label: string, expected: string[], actual: string[]) {
  const want = new Set(expected), found = new Set(actual);
  check(want.size === expected.length && found.size === actual.length, `${label} 有重复项`);
  const missing = expected.filter(key => !found.has(key));
  const stale = actual.filter(key => !want.has(key));
  check(!missing.length && !stale.length, `${label} 缺少 [${missing}]，多余 [${stale}]`);
}

function section(text: string, heading: string) {
  const prefix = `\n## ${heading}\n`;
  const start = text.indexOf(prefix);
  check(start >= 0 && text.lastIndexOf(prefix) === start, `章节「${heading}」缺失或重复`);
  return text.slice(start + prefix.length).split(/^## /m, 1)[0];
}

// 只传整数给 Lean。两侧共用同一编号表，顺序不影响主题身份。
const pairs: number[][][] = [];
function paired(label: string, index: string[], entries: string[]) {
  same(label, index, entries);
  const ids = new Map(index.map((key, i) => [key, i]));
  pairs.push([index.map(key => ids.get(key)!), entries.map(key => ids.get(key)!)]);
}

export type Scenario = { name: string; dir: string; mod: string; targets: string[]; specs: string[] };
export function proofPlan(): Scenario[] {
  const load = (path: string) => readFileSync(resolve(root, path), "utf8");
  const config = TOML.parse(load("hax.toml")) as {
    scenario: Record<string, { backend: string; package: string; include: string[]; "output-dir": string }>;
    versions: { lean: string };
  };
  const names = Object.keys(config.scenario);
  const packages = files("{native,crates,scripts}/*/Cargo.toml");
  check(names.length, "hax.toml 缺少验证场景");
  paired("hax 场景与证明目录", ["foundation", ...names],
    files("proofs/*/lakefile.toml").map(path => path.split("/")[1]));
  check(load("proofs/foundation/lean-toolchain").trim() === config.versions.lean, "Foundation 工具链不一致");
  const rows = [];
  const registered = new Set<string>();
  for (const [name, scenario] of Object.entries(config.scenario)) {
    check(/^[a-z][a-z0-9-]*$/.test(name) && scenario.backend === "lean", `${name} 不是 Lean 场景`);
    const dir = `proofs/${name}`;
    const pkg = packages.find(path => {
      const meta = TOML.parse(load(path)).package;
      return meta && typeof meta === "object" && "name" in meta && meta.name === scenario.package;
    });
    check(pkg && resolve(root, pkg, "..", scenario["output-dir"]) === resolve(root, dir),
      `${name} 提取目录必须指向 ${dir}，不能使用旧提取物`);
    const mod = TOML.parse(load(`${dir}/lakefile.toml`)).name;
    check(typeof mod === "string" && /^[A-Z][A-Za-z0-9]*$/.test(mod), `${dir} 模块名无效`);
    check(load(`${dir}/lean-toolchain`).trim() === config.versions.lean, `${dir} Lean 版本与 hax.toml 不一致`);
    check(Array.isArray(scenario.include) && scenario.include.length, `${name} 缺少显式提取目标`);
    check(new Set(scenario.include).size === scenario.include.length, `${name} 重复提取目标`);
    const targets = scenario.include.map(target => {
      check(typeof target === "string" && /^[a-zA-Z_]\w*(?:::[a-zA-Z_]\w*)+$/.test(target)
        && target.split("::")[0] === scenario.package, `${name} 需要包内完整函数路径：${target}`);
      check(!registered.has(target), `跨场景重复提取 ${target}`);
      registered.add(target);
      return target.replaceAll("::", ".");
    });
    check(files(`${dir}/${mod}/Verification/**/*.lean`).length, `${name} 缺少证明文件`);
    const specs = files(`${dir}/${mod}/Spec/**/*.lean`).sort().map(path => {
      const module = path.slice(dir.length + 1, -5).replaceAll("/", ".");
      check(/^[A-Za-z][A-Za-z0-9.]*$/.test(module), `非法规格模块 ${path}`);
      return module;
    });
    check(specs.length, `${name} 缺少独立规格`);
    rows.push({ name, dir, mod, targets, specs });
  }
  return rows;
}

function checkKnowledge(core: string) {
  const index = read(".omp/knowledge/README.md");
  const names = files(".omp/knowledge/*.md").map(path => path.slice(".omp/knowledge/".length));
  paired("AGENTS.md 附录索引", names, captures(core, /\|`\.omp\/knowledge\/([\w-]+\.md)`\|/g));
  paired("README.md 附录索引", names, captures(section(index, "附录索引"), /^\| `([\w-]+\.md)`/gm));
  const sticky = read(".omp/RULES.md");
  check(Buffer.byteLength(sticky) <= 3072, ".omp/RULES.md 超过 3 KiB，请将细则下沉至附录");
  const keys = section(sticky, "决定").split("\n").filter(line => line.trim()).map(line => {
    const match = /^- \*\*(.+?)\*\* \S/.exec(line);
    check(match?.[1].trim(), `常驻决定缺少主题或摘要：${line}`);
    return match[1].trim();
  });
  const details = section(index, "决定细则").split(/^### /m).slice(1).map(block => {
    const [key, ...lines] = block.split("\n");
    check(key.trim() && lines.join("\n").replace(/^---$/gm, "").trim(), `决定「${key}」缺少细则`);
    return key.trim();
  });
  check(keys.length, "常驻决定为空");
  paired("常驻决定与细则", keys, details);
  return { decisions: keys.length, appendices: names.length };
}

type Header = { description: string; name?: string; globs?: string | string[]; alwaysApply?: boolean; scope?: string };
function parse(path: string) {
  const match = /^---\n([\s\S]*?)\n---\n([\s\S]*)$/.exec(read(path));
  check(match && match[2].trim(), `${path} 缺少 frontmatter 或正文`);
  const meta = YAML.parse(match[1]) as Header;
  check(typeof meta?.description === "string" && meta.description.trim(), `${path} 缺少 description`);
  return { meta, body: match[2] };
}

function expand(pattern: string): string[] {
  const group = /\{([^{}]+)\}/.exec(pattern);
  if (!group) return [pattern];
  return group[1].split(",").flatMap(value => expand(pattern.replace(group[0], value)));
}

function checkAdapters(core: string) {
  const sticky = ".cursor/rules/sticky-redlines.mdc";
  const expected = [sticky];
  const rules = files(".omp/rules/*.md");
  const mirrors = rules.map(path => path.split("/").pop()!.slice(0, -3)).filter(name => name.startsWith("mirror-"));
  same("AGENTS.md §5", mirrors, captures(core, /`rule:\/\/(mirror-[\w-]+)`/g));
  for (const src of [...rules, ...files(".omp/skills/*/SKILL.md"), ...files(".omp/{commands,agents}/*.md")]) {
    const dst = src.replace(/^\.omp\//, ".cursor/").replace(/\/agents\/(.+)\.md$/, "/skills/$1/SKILL.md")
      .replace(/\/rules\/(.+)\.md$/, "/rules/$1.mdc");
    expected.push(dst);
    const { meta } = parse(src);
    const { meta: adapter, body } = parse(dst);
    check(body.includes(`(${src})`) || body.includes(`(mdc:${src})`), `${dst} 未链接 ${src}`);
    check(adapter.description.trim() === meta.description.trim(), `${dst} description 与 ${src} 不一致`);
    if (dst.endsWith("/SKILL.md")) {
      check(meta.name === dst.split("/")[2] && adapter.name === meta.name, `${dst} 与 ${src} 的 name 或目录不符`);
    }
    if (!dst.endsWith(".mdc")) continue;
    const patterns = [meta.globs ?? []].flat().flatMap(expand);
    check(patterns.length || meta.scope === "tool:bash", `${src} 缺少路径范围`);
    check(adapter.alwaysApply === !patterns.length, `${dst} alwaysApply 错误`);
    const globs = typeof adapter.globs === "string" ? adapter.globs.split(",") : adapter.globs ?? [];
    same(`${dst} globs`, patterns, globs.map(glob => glob.trim()));
    for (const pattern of patterns) {
      const target = pattern.replace(/^\*\*\//, "");
      if (!/[*?[]/.test(target)) check(existsSync(resolve(root, target)), `${src} 指向已失效路径 ${target}`);
    }
  }
  same("Cursor 适配器", expected, [...files(".cursor/rules/*.mdc"), ...files(".cursor/skills/*/SKILL.md"), ...files(".cursor/commands/*.md")]);
  const { meta, body } = parse(sticky);
  check(meta.alwaysApply && body.includes("(mdc:.omp/RULES.md)") && body.includes("(mdc:.omp/knowledge/README.md)"), `${sticky} 常驻入口失效`);
  const config = YAML.parse(read(".omp/config.yml")) as { ttsr: { enabled: boolean }; workspace: { additionalDirectories: string[] } };
  check(config.ttsr.enabled === true, "omp 路径规则未启用");
  same("跨仓根目录", config.workspace.additionalDirectories, captures(body, /^- `([^`]+)`$/gm));
  return { rules: rules.length, adapters: expected.length };
}

function checkReferences() {
  for (const [path] of docs) {
    const text = read(path);
    for (const id of captures(text, /rule:\/\/([\w-]+)/g)) {
      check(docs.has(`.omp/rules/${id}.md`), `${path} 引用了不存在的规则 ${id}`);
    }
    for (const target of captures(text, /((?:\.omp|\.cursor)\/[\w./-]+\.(?:mdc?|ts|mjs|yml|json))\b/g)) {
      check(docs.has(target) || existsSync(resolve(root, target)), `${path} 引用了不存在的 ${target}`);
    }
  }
  read(".omp/WATCHDOG.md");
  read(".omp/commands/verify.md");
  read(".omp/rules/agent-docs-maintenance.md");
  const hooks = JSON.parse(read(".cursor/hooks.json")).hooks.beforeShellExecution;
  check(hooks.some((h: { command: string; failClosed: boolean }) => h.command === "node .cursor/hooks/omp-guard.mjs" && h.failClosed === true), "Cursor 命令守卫未注册或未设 failClosed");
  for (const path of [".omp/hooks/pre/guard.ts", ".cursor/hooks/omp-guard.mjs"]) {
    const imports = captures(read(path), /from ["']([^"']+check_bash\.mjs)["']/g);
    check(imports.some(src => resolve(root, path, "..", src) === resolve(root, ".omp/hooks/lib/check_bash.mjs")), `${path} 未引用共享命令守卫`);
  }
}

export function memory() {
  const core = read("AGENTS.md");
  const summary = { ...checkKnowledge(core), ...checkAdapters(core) };
  checkReferences();
  const plan = proofPlan();
  const lean = `theorem answer : ${pairs.map(([a, b]) =>
    `Aligned ${JSON.stringify(a)} ${JSON.stringify(b)}`).join(" ∧ ")} := by
  repeat' first | apply aligned_of_check | apply And.intro | decide`;
  return { plan, summary, lean };
}

if (import.meta.main) {
  const { plan, summary, lean } = memory();
  switch (process.argv[2]) {
    case undefined: console.log("Project memory OK", { ...summary, scenarios: plan.length }); break;
    case "--plan": console.log(plan.map(row => `${row.name} ${row.mod} ${row.targets.join(" ")}`).join("\n")); break;
    case "--lean": console.log(lean); break;
    default: throw Error("usage: bun .github/scripts/check_memory.ts [--plan|--lean]");
  }
}
