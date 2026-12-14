import { expect, test } from "bun:test";
import { approved, compare, protectedPath } from "./guard";
import { sourceRanges, uncovered } from "./coverage";

test("a simultaneous target and theorem removal cannot erase the obligation silently", () => {
  const config = (name: string) => `[scenario.engine]\ninclude=["engine::${name}"]`;
  const before = (p: string) => p === "hax.toml" ? config("file") : "";
  const review = compare(["hax.toml", "proofs/engine/Engine/Spec/Storage.lean"], before, () => config("new"));
  expect(review).toContain("撤销提取 engine::file");
  expect(review).toContain("proofs/engine/Engine/Spec/Storage.lean");
  expect(protectedPath("proofs/engine/Engine/Verification/Storage.lean")).toBeFalse();
  for (const p of ["proofs/engine/Engine/Invariants/Ramp.lean", "proofs/Audit.lean", "scripts/formal/main.ts",
    "proofs/foundation/Foundation/ScalarOrd.lean", ".github/workflows/formal-baseline.yml"]) expect(protectedPath(p)).toBeTrue();
});

test("unchanged headings cannot hide reversed consent or a deleted decision", () => {
  const doc = (s: string) => `## 决定细则\n### BT\n${s}\n## 其他\n`;
  const diff = (after: string) => compare([".omp/knowledge/README.md"], () => doc("关闭"), () => after);
  expect(diff(doc("开启"))).toContain("决定细则");
  expect(diff("## 决定细则\n## 其他\n")).toContain("决定细则");
  expect(diff(doc("关闭") + "变化")).toEqual([]);
});

test("approval binds to the revision and reviewer and can be revoked", () => {
  const review = {user: {login: "maintainer"}, author_association: "OWNER", state: "APPROVED",
    commit_id: "abc"};
  expect(approved([review], "abc", "dev")).toBeTrue();
  expect(approved([review], "def", "dev")).toBeFalse();
  expect(approved([review], "abc", "maintainer")).toBeFalse();
  for (const delta of [{state: "CHANGES_REQUESTED"}, {author_association: "NONE"}, {state: "DISMISSED"}]) {
    expect(approved([review, {...review, ...delta}], "abc", "dev")).toBeFalse();
  }
});

test("extraction does not cover changed callers, neighboring functions or deleted logic", () => {
  const text = "/-- [p::event::f]:\n    Source: 'src/event.rs', lines 9:0-12:1 -/";
  const ranges = sourceRanges(text, ["p.event.f"]);
  expect(() => sourceRanges(text, ["p.other.f"])).toThrow("缺少源码坐标");
  const patch = `diff --git a/src/event.rs b/src/event.rs
--- a/src/event.rs
+++ b/src/event.rs
@@ -9 +9 @@
-old
+new
@@ -12,0 +12,2 @@
+}
+fn bypass() {}
@@ -20 +21 @@
-f()
+true
@@ -26 +26,0 @@
-check();`;
  expect(uncovered(patch, ranges)).toEqual(["src/event.rs:13", "src/event.rs:21", "src/event.rs:26 删除逻辑"]);
});
