import { describe, expect, test } from "bun:test";
import type { SniffRuleV1 } from "@/rules/schema";
import type { RuleTestCase } from "./local-rules";
import {
  buildShareRequest,
  casesForShare,
  companionCandidates,
  parseSamples,
  prefillSamples,
  ruleSites,
  shareFailureText,
  shareIssueText,
} from "./rule-share";

function localRule(id: string, host: string[], extra: Partial<SniffRuleV1> = {}): SniffRuleV1 {
  return {
    id: `local.${id}`,
    version: 1,
    tier: "local",
    title: id,
    enabled: true,
    stage: "response",
    match: { host, ext: ["mp4"] },
    action: { kind: "resource", type: "video" },
    ...extra,
  };
}

function testCase(url: string, expect: RuleTestCase["expect"], decidedBy?: RuleTestCase["decidedBy"]): RuleTestCase {
  return {
    name: url,
    call: "classifyResponse",
    args: [{ url, pageUrl: "https://example.com/", size: 1, attachment: false }],
    expect,
    ...(decidedBy ? { decidedBy } : {}),
  };
}

// 假翻译函数：回显 key 与参数，便于断言映射路径。
const fakeT = ((key: string, params?: Record<string, string>) => `${key}|${params?.param ?? ""}|${params?.message ?? ""}`) as Parameters<
  typeof shareIssueText
>[0];

describe("parseSamples", () => {
  test("`!` 前缀 = 不应生效，空行与重复行被忽略，来源页面带到每条样例", () => {
    const { samples, issues } = parseSamples(
      "https://a.com/1.mp4\n\n  !https://a.com/about  \nhttps://a.com/1.mp4\r\nhttps://a.com/2.mp4",
      "https://a.com/watch",
    );
    expect(issues).toEqual([]);
    expect(samples).toEqual([
      { url: "https://a.com/1.mp4", pageUrl: "https://a.com/watch", expect: "effect" },
      { url: "https://a.com/about", pageUrl: "https://a.com/watch", expect: "none" },
      { url: "https://a.com/2.mp4", pageUrl: "https://a.com/watch", expect: "effect" },
    ]);
  });

  test("非 http(s)、超长、带账号密码的地址逐条报问题，问题里带样例地址", () => {
    const long = `https://a.com/${"x".repeat(2100)}`;
    const { samples, issues } = parseSamples(`ftp://a.com/x\nhttps://u:p@a.com/x\n${long}\n!not a url`, "");
    expect(samples).toEqual([]);
    expect(issues.map((i) => i.code)).toEqual(["sample_invalid", "sample_credentials", "sample_invalid", "sample_invalid"]);
    expect(issues[1]?.sample).toBe("https://u:p@a.com/x");
  });

  test("来源页面不合法时报一次，且不影响样例解析", () => {
    const { samples, issues } = parseSamples("https://a.com/1.mp4", "javascript:alert(1)");
    expect(issues.map((i) => i.code)).toEqual(["sample_invalid"]);
    expect(samples).toHaveLength(1);
  });

  test("超过 20 条样例报 samples_count", () => {
    const text = Array.from({ length: 21 }, (_, i) => `https://a.com/${i}.mp4`).join("\n");
    expect(parseSamples(text, "").issues.map((i) => i.code)).toEqual(["samples_count"]);
  });

  test("样例 / 来源页面里像真实凭据的查询参数报 sample_sensitive_param，占位值放行", () => {
    const leaked = "https://a.com/1.mp4?token=9f8e7d6c5b4a39281716";
    const { samples, issues } = parseSamples(
      `${leaked}\n!https://a.com/2.mp4?sig=abc+def/ghi=jklmnop\nhttps://a.com/3.mp4?token=xxx\nhttps://a.com/4.mp4?monkey=abcdefghijklmnopqrstuvwxyz`,
      "https://a.com/watch?usersig=9f8e7d6c5b4a39281716",
    );
    expect(issues.map((i) => [i.code, i.param])).toEqual([
      ["sample_sensitive_param", "usersig"],
      ["sample_sensitive_param", "token"],
      ["sample_sensitive_param", "sig"],
    ]);
    expect(issues[1]?.sample).toBe(leaked);
    expect(samples.map((s) => s.url)).toEqual(["https://a.com/3.mp4?token=xxx", "https://a.com/4.mp4?monkey=abcdefghijklmnopqrstuvwxyz"]);
  });
});

describe("companionCandidates", () => {
  const primary = localRule("a", ["example.com"]);
  const sub = localRule("b", ["cdn.example.com"]);
  const parent = localRule("c", ["=example.com"]);
  const other = localRule("d", ["other.org"]);
  const noHost = localRule("e", [], { match: { ext: ["mp4"] } });

  test("同域名或互为子域的规则入选，主规则自己与无关站点不入选", () => {
    expect(companionCandidates(primary, [primary, sub, parent, other, noHost]).map((r) => r.id)).toEqual(["local.b", "local.c"]);
  });

  test("主规则没有站点范围时没有伙伴", () => {
    expect(companionCandidates(noHost, [primary, sub])).toEqual([]);
  });

  test("ruleSites 去掉 = 前缀并合并 pageHost", () => {
    expect(ruleSites(localRule("f", ["=a.com"], { match: { host: ["=a.com"], pageHost: ["b.org"] } }))).toEqual(["a.com", "b.org"]);
  });
});

describe("casesForShare", () => {
  const ids = new Set(["local.a"]);

  test("由不在本次分享里的本地规则决定的用例被剔除并计数；内置 / 官方 / 未命中 / 所选规则的保留", () => {
    const cases = [
      testCase("https://x/1", { decision: "resource", type: "video" }, { id: "local.a", tier: "local" }),
      testCase("https://x/2", { decision: "resource", type: "video" }, { id: "local.other", tier: "local" }),
      testCase("https://x/3", { decision: "ignore" }, { id: "builtin.x", tier: "builtin" }),
      testCase("https://x/4", { decision: "none" }),
    ];
    const { tests, skipped } = casesForShare(cases, ids);
    expect(tests.map((t) => t.args)).toEqual([cases[0]?.args, cases[2]?.args, cases[3]?.args]);
    expect(skipped).toBe(1);
  });

  test("发送给云端的测试不带 decidedBy，相同用例只留一条", () => {
    const one = testCase("https://x/1", { decision: "none" }, { id: "local.a", tier: "local" });
    const { tests } = casesForShare([one, { ...one, name: "again" }], ids);
    expect(tests).toHaveLength(1);
    expect(Object.keys(tests[0] ?? {}).sort()).toEqual(["args", "call", "expect", "name"]);
  });
});

describe("prefillSamples", () => {
  const rules = [localRule("a", ["example.com"])];

  test("response 规则：所选规则决定的 → 生效样例，未命中 → ! 样例，其它规则的不预填", () => {
    const cases = [
      testCase("https://x/1.mp4", { decision: "resource", type: "video" }, { id: "local.a", tier: "local" }),
      testCase("https://x/2.mp4", { decision: "resource", type: "video" }, { id: "builtin.y", tier: "builtin" }),
      testCase("https://x/about", { decision: "none" }),
    ];
    expect(prefillSamples(cases, rules, undefined)).toBe("https://x/1.mp4\n!https://x/about");
  });

  test("页面阶段规则没有用例时用测试台页面起头，response 规则不会", () => {
    const pageRule = localRule("p", ["example.com"], { stage: "page", action: { kind: "hooks", mode: "off" } });
    expect(prefillSamples([], [pageRule], "https://example.com/watch")).toBe("https://example.com/watch");
    expect(prefillSamples([], rules, "https://example.com/watch")).toBe("");
    expect(prefillSamples([], [pageRule], "chrome://settings")).toBe("");
  });
});

describe("buildShareRequest", () => {
  const rule = localRule("a", ["example.com"]);
  const base = { rules: [rule], title: "  Example\u0000 video ", description: "", samplesText: "https://example.com/1.mp4", pageUrl: "", cases: [] };

  test("构造 §4 请求：本地层规则原样带上，标题去控制字符与首尾空白，空字段不发送", () => {
    const built = buildShareRequest(base);
    expect(built).toEqual({
      ok: true,
      request: { title: "Example video", rules: [rule], samples: [{ url: "https://example.com/1.mp4", expect: "effect" }] },
    });
  });

  test("没有生效样例也没有测试 → tests_required；有显式测试即可", () => {
    const none = buildShareRequest({ ...base, samplesText: "!https://example.com/about" });
    expect(none.ok ? [] : none.issues.map((i) => i.code)).toEqual(["tests_required"]);
    const withTest = buildShareRequest({
      ...base,
      samplesText: "",
      cases: [testCase("https://example.com/1.mp4", { decision: "resource", type: "video" }, { id: "local.a", tier: "local" })],
    });
    expect(withTest.ok && withTest.request.tests?.length).toBe(1);
  });

  test("社区层预检不过的规则不发请求，问题指向对应的本地规则", () => {
    const unscoped = localRule("b", [], { match: { ext: ["mp4"] } });
    const built = buildShareRequest({ ...base, rules: [rule, unscoped] });
    expect(built.ok).toBe(false);
    if (built.ok) return;
    expect(built.issues).toEqual([expect.objectContaining({ code: "scope_required", localRuleId: "local.b" })]);
  });

  test("规则数超过 10 条报 rules_count", () => {
    const rules = Array.from({ length: 11 }, (_, i) => localRule(`r${i}`, ["example.com"]));
    const built = buildShareRequest({ ...base, rules });
    expect(built.ok ? [] : built.issues.map((i) => i.code)).toContain("rules_count");
  });

  test("样例带凭据参数：不发请求，问题带参数名", () => {
    const built = buildShareRequest({ ...base, samplesText: "https://example.com/1.mp4?access_token=AbCdEf0123456789xYz" });
    expect(built.ok).toBe(false);
    if (built.ok) return;
    expect(built.issues).toContainEqual(expect.objectContaining({ code: "sample_sensitive_param", param: "access_token" }));
  });

  test("测试台用例的地址 / 来源页面 / 名字里带账号密码或凭据参数：不发请求，问题带测试名", () => {
    const withCreds: RuleTestCase = { ...testCase("https://u:p@example.com/1.mp4", { decision: "none" }), name: "带账号" };
    const withToken = testCase("https://example.com/2.mp4?token=9f8e7d6c5b4a39281716", { decision: "none" });
    const withPage: RuleTestCase = {
      name: "",
      call: "classifyResponse",
      args: [{ url: "https://example.com/3.mp4", pageUrl: "https://example.com/watch?sign=a1b2c3d4e5f6a7b8c9d0", size: 1, attachment: false }],
      expect: { decision: "none" },
    };
    const byName: RuleTestCase = { ...testCase("https://example.com/4.mp4?token=xxx", { decision: "none" }), name: "https://example.com/4.mp4?auth=9f8e7d6c5b4a39281716" };
    const built = buildShareRequest({ ...base, cases: [withCreds, withToken, withPage, byName] });
    expect(built.ok).toBe(false);
    if (built.ok) return;
    expect(built.issues.map((i) => [i.code, i.test, i.param])).toEqual([
      ["sample_credentials", "带账号", undefined],
      ["sample_sensitive_param", withToken.name, "token"],
      ["sample_sensitive_param", "#3", "sign"],
      ["sample_sensitive_param", byName.name, "auth"],
    ]);
  });

  test("测试里只有占位值的地址不拦", () => {
    const ok = buildShareRequest({ ...base, cases: [testCase("https://example.com/1.mp4?token=<token>&key=abc", { decision: "none" })] });
    expect(ok.ok).toBe(true);
  });
});

describe("shareIssueText / shareFailureText", () => {
  test("检查器代码走 rules.share.check，规则校验代码复用 rules.validate，其余回退到原文", () => {
    expect(shareIssueText(fakeT, { code: "sample_no_effect", message: "原文" })).toBe("rules.share.check.sample_no_effect||");
    expect(shareIssueText(fakeT, { code: "duplicate_rule", param: "builtin.x", message: "原文" })).toBe("rules.share.check.duplicate_rule|builtin.x|");
    expect(shareIssueText(fakeT, { code: "unsafe_regex", param: "pathRegex", message: "原文" })).toBe("rules.validate.unsafe_regex|pathRegex|");
    expect(shareIssueText(fakeT, { code: "brand_new_code", message: "原文" })).toBe("原文");
  });

  test("失败代码映射到 rules.share.error，未知代码带上桌面端给的原因", () => {
    expect(shareFailureText(fakeT, { code: "rate_limited", message: "m" })).toBe("rules.share.error.rate_limited||m");
    expect(shareFailureText(fakeT, { code: "weird", message: "boom" })).toBe("rules.share.error.unknown||boom");
    expect(shareFailureText(fakeT, { code: "weird", message: "" })).toBe("rules.share.error.unknown||weird");
  });
});
