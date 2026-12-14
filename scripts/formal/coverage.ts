import { readFileSync } from "node:fs";
import { git, requireApproval, revision, targets } from "./guard";
import type { Scenario } from "../../.github/scripts/check_memory";

type Span = { path: string; start: number; end: number };

// hax 的行号指向重新提取的 Rust 源码。只认明确列出的目标，不把整个文件算成已验证。
export function sourceRanges(text: string, targets: string[]) {
  const remaining = new Set(targets);
  const spans: Span[] = [];
  for (const m of text.matchAll(/\/-- \[([\w:]+)\]:?\s+Source: '([^']+)', lines (\d+):\d+-(\d+):\d+/g)) {
    if (remaining.delete(m[1].replaceAll("::", "."))) spans.push({path: m[2], start: Number(m[3]), end: Number(m[4])});
  }
  if (remaining.size) throw Error(`提取结果缺少源码坐标: ${[...remaining]}`);
  return spans;
}

export function uncovered(patch: string, spans: Span[]) {
  const review = new Set<string>();
  let path = "", line = 0, removedCode = false, inserted = false;
  function finish() {
    if (removedCode && !inserted) review.add(`${path}:${line} 删除逻辑`);
    removedCode = inserted = false;
  }
  for (const row of patch.split("\n")) {
    if (row.startsWith("diff --git ")) { finish(); path = ""; continue; }
    if (!path && row.startsWith("--- a/")) path = row.slice(6);
    if (row.startsWith("+++ b/")) path = row.slice(6);
    const hunk = /^@@ -[\d,]+ \+(\d+)(?:,\d+)? @@/.exec(row);
    if (hunk) { finish(); line = Number(hunk[1]); continue; }
    if (row.startsWith("--- ") || row.startsWith("+++ ")) continue;
    const code = !/^\s*(?:\/\/.*)?$/.test(row.slice(1));
    if (row.startsWith("-") && code) removedCode = true;
    if (!row.startsWith("+")) continue;
    if (code) {
      inserted = true;
      if (!spans.some(s => s.path === path && s.start <= line && line <= s.end)) review.add(`${path}:${line}`);
    }
    line++;
  }
  finish();
  return [...review];
}

function changedRust(base: string, paths: string[], spans: Span[] = []) {
  const diff = git("-c", "core.quotePath=false", "diff", "--no-ext-diff", "--no-renames", "--unified=0",
    base, "--", ...paths);
  const newFiles = git("ls-files", "--others", "--exclude-standard", "-z", "--", ...paths)
    .split("\0").filter(Boolean);
  return [...uncovered(diff, spans), ...newFiles];
}

export function developmentCoverage(base: string) {
  const ref = revision(base);
  const paths = ["native", "crates"].map(root => `:(glob)${root}/*/src/**/*.rs`);
  const changed = changedRust(ref, paths);
  if (!changed.length) {
    console.log("开发检查：无生产 Rust 源码差异");
    return;
  }

  const before = new Set(targets(git("show", `${ref}:hax.toml`)));
  const current = new Set(targets(readFileSync("hax.toml", "utf8")));
  const added = [...current].filter(target => !before.has(target));
  const removed = [...before].filter(target => !current.has(target));
  console.error(`开发检查：${changed.length} 处 Rust 改动待核对验证依据`);
  for (const location of changed) console.error(`  ${location}`);
  for (const target of added) console.error(`  新登记提取目标 ${target}`);
  for (const target of removed) console.error(`  撤销提取目标 ${target}`);
  console.error("逐项核对生产函数与 Lean 规格，或记录运行时假设及对应回归测试。");
  process.exitCode = 1;
}

export function coverage(plan: Scenario[], base: string) {
  const spans = plan.flatMap(({dir, mod, targets}) => sourceRanges(
    readFileSync(`${dir}/${mod}/Extraction/Funs.lean`, "utf8"), targets));
  const paths = ["native/engine/src", "native/protocol/src"].map(p => `:(glob)${p}/**/*.rs`);
  const gaps = changedRust(revision(base), paths, spans);
  console.log(`核心变更未覆盖位置 ${gaps.length}`, gaps.slice(0, 30));
  if (gaps.length) requireApproval([`未覆盖的核心变更 ${gaps.length} 处，需说明测试或模型依据`, ...gaps.slice(0, 30)],
    process.env.PR_HEAD_SHA || revision("HEAD"));
}
