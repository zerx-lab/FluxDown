// bun .github/scripts/check_memory.ts — 只校验仓库内可判定的结构，不执行规则、hook 或文档中的命令。
import { existsSync, readFileSync } from "node:fs";
import { resolve } from "node:path";
import { Glob, YAML } from "bun";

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

function checkKnowledge(core: string) {
  const index = read(".omp/knowledge/README.md");
  const names = files(".omp/knowledge/*.md").map(path => path.slice(".omp/knowledge/".length));
  same("AGENTS.md 附录索引", names, captures(core, /\|`\.omp\/knowledge\/([\w-]+\.md)`\|/g));
  same("README.md 附录索引", names, captures(section(index, "附录索引"), /^\| `([\w-]+\.md)`/gm));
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
  same("常驻决定与细则", keys, details);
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

const core = read("AGENTS.md");
const summary = { ...checkKnowledge(core), ...checkAdapters(core) };
checkReferences();
console.log("Project memory OK", summary);
