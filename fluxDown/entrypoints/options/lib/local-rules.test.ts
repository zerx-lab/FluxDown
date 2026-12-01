import { describe, expect, test } from "bun:test";
import type { SniffRuleV1 } from "@/rules/schema";
import { applyOverride, buildTestCase, planImport, pruneOverrides } from "./local-rules";

const rule: SniffRuleV1 = {
  id: "local.example-video",
  version: 4,
  tier: "local",
  title: "Example video",
  stage: "response",
  match: { host: ["example.com"], ext: ["xyz"] },
  action: { kind: "resource", type: "video" },
};

describe("buildTestCase", () => {
  const input = { url: "https://x/a.mp4", pageUrl: "https://x/", size: 10, attachment: false, mime: "", resourceType: "" };
  test("资源决定带类型，忽略 / 未命中只记决定", () => {
    const ref = { id: "r", version: 1, tier: "local" as const };
    expect(buildTestCase(input, { decision: "resource", type: "video", rule: ref }, "n").expect).toEqual({
      decision: "resource",
      type: "video",
    });
    expect(buildTestCase(input, { decision: "ignore", rule: ref }, "n").expect).toEqual({ decision: "ignore" });
    expect(buildTestCase(input, { decision: "none" }, "n").expect).toEqual({ decision: "none" });
  });

  test("空的 mime / resourceType 不写入 args", () => {
    expect(buildTestCase(input, { decision: "none" }, "n").args[0]).toEqual({
      url: "https://x/a.mp4",
      pageUrl: "https://x/",
      size: 10,
      attachment: false,
    });
  });

  test("记录实际决定结果的规则，未命中时没有", () => {
    const ref = { id: "local.a", version: 1, tier: "local" as const };
    expect(buildTestCase(input, { decision: "resource", type: "video", rule: ref }, "n").decidedBy).toEqual({ id: "local.a", tier: "local" });
    expect(buildTestCase(input, { decision: "ignore", rule: ref }, "n").decidedBy).toEqual({ id: "local.a", tier: "local" });
    expect(buildTestCase(input, { decision: "none" }, "n").decidedBy).toBeUndefined();
  });
});

describe("applyOverride", () => {
  test("与默认值一致时删除覆盖", () => {
    expect(applyOverride({ a: { enabled: false } }, "a", true, true)).toEqual({});
  });

  test("与默认值不同则写入", () => {
    expect(applyOverride({}, "a", false, true)).toEqual({ a: { enabled: false } });
  });

  test("默认关闭的规则被打开时写入", () => {
    expect(applyOverride({}, "a", true, false)).toEqual({ a: { enabled: true } });
  });

  test("保留撤回确认，即使开关与默认一致", () => {
    expect(applyOverride({ a: { enabled: true, ackRevocation: 3 } }, "a", true, true)).toEqual({
      a: { enabled: true, ackRevocation: 3 },
    });
  });

  test("不改动其它规则的覆盖", () => {
    expect(applyOverride({ b: { enabled: false } }, "a", false, true)).toEqual({ a: { enabled: false }, b: { enabled: false } });
  });
});

describe("pruneOverrides", () => {
  const overrides = { keep: { enabled: false }, gone: { enabled: true } };
  test("删除指向不存在规则的覆盖", () => {
    expect(pruneOverrides(overrides, new Set(["keep"]))).toEqual({ keep: { enabled: false } });
  });

  test("无孤儿时返回原对象（避免无谓写入）", () => {
    expect(pruneOverrides(overrides, new Set(["keep", "gone"]))).toBe(overrides);
  });
});

describe("planImport", () => {
  test("区分新增与覆盖", () => {
    const existing = [rule];
    const incoming = [rule, { ...rule, id: "local.other" }];
    expect(planImport(existing, incoming)).toEqual({ added: ["local.other"], replaced: ["local.example-video"] });
  });
});
