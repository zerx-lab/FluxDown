import { readFileSync } from "node:fs";
import { git, requireApproval, revision } from "./guard";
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

export function coverage(plan: Scenario[], base: string) {
  const spans = plan.flatMap(({dir, mod, targets}) => sourceRanges(
    readFileSync(`${dir}/${mod}/Extraction/Funs.lean`, "utf8"), targets));
  const paths = ["native/engine/src", "native/protocol/src"];
  const diff = git("-c", "core.quotePath=false", "diff", "--no-ext-diff", "--no-renames", "--unified=0",
    revision(base), "--", ...paths.map(p => `:(glob)${p}/**/*.rs`));
  const newFiles = git("ls-files", "--others", "--exclude-standard", "-z", "--", ...paths)
    .split("\0").filter(p => p.endsWith(".rs"));
  const gaps = [...uncovered(diff, spans), ...newFiles];
  console.log(`核心变更未覆盖位置 ${gaps.length}`, gaps.slice(0, 30));
  if (gaps.length) requireApproval([`未覆盖的核心变更 ${gaps.length} 处，需说明测试或模型依据`, ...gaps.slice(0, 30)],
    process.env.PR_HEAD_SHA || revision("HEAD"));
}
