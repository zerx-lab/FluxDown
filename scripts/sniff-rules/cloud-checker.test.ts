import { describe, expect, test } from "bun:test";
import type { SniffRuleV1 } from "../../fluxDown/rules/schema";
import {
  CHECKER_BUILD,
  TEST_CALLS,
  type Issue,
  type PackOutput,
  type ReviewOutput,
  call,
  info,
  matchesExpected,
  pack,
  review,
} from "./cloud-checker";

// ===== 构造器 =====

type RuleOver = Partial<SniffRuleV1> & { id?: string };

/** 社区规则:cdn.demo-site.com 上的 .xyz 文件是视频。 */
function communityRule(over: RuleOver = {}): SniffRuleV1 {
  return {
    id: "community.u1a2b3c4.demo",
    version: 1,
    tier: "community",
    title: "示例视频",
    stage: "response",
    match: { host: ["cdn.demo-site.com"], ext: ["xyz"] },
    action: { kind: "resource", type: "video" },
    ...over,
  } as SniffRuleV1;
}

function officialRule(over: RuleOver = {}): SniffRuleV1 {
  return communityRule({ id: "official.demo.video", tier: "official", ...over });
}

interface InputOver {
  mode?: "community" | "official";
  rules?: SniffRuleV1[];
  tests?: unknown[];
  samples?: unknown[];
  sets?: unknown[];
  revocations?: unknown[];
  pending?: unknown[];
  limits?: { maxPackBytes: number; maxRules: number };
}

function input(over: InputOver = {}): Record<string, unknown> {
  const mode = over.mode ?? "community";
  return {
    mode,
    candidate: {
      setId: "cand",
      rules: over.rules ?? [mode === "official" ? officialRule() : communityRule()],
      tests: over.tests ?? [],
      samples: over.samples ?? [],
    },
    existing: { sets: over.sets ?? [], revocations: over.revocations ?? [] },
    pending: over.pending ?? [],
    limits: over.limits ?? { maxPackBytes: 409_600, maxRules: 2000 },
  };
}

const EFFECT = { url: "https://cdn.demo-site.com/v/1.xyz", expect: "effect" };

function run(over: InputOver = {}): ReviewOutput {
  return review(input(over));
}

function codes(issues: Issue[]): string[] {
  return issues.map((i) => i.code);
}

function existingSet(setId: string, rules: SniffRuleV1[], extra: Record<string, unknown> = {}) {
  return { setId, tier: rules[0]?.tier ?? "community", title: `集合 ${setId}`, rules, tests: [], ...extra };
}

/** 完整通过的社区审核:带一个 effect 样例。 */
function okCommunity(over: InputOver = {}): ReviewOutput {
  return run({ samples: [EFFECT], ...over });
}

// ===== 通过路径与快照 =====

describe("review 通过路径", () => {
  test("合法社区规则 + effect 样例:ok,物化快照测试,站点归一", () => {
    const out = okCommunity();
    expect(out.errors).toEqual([]);
    expect(out.ok).toBe(true);
    expect(out.sites).toEqual(["cdn.demo-site.com"]);
    expect(out.tests).toHaveLength(1);
    const snap = out.tests[0];
    expect(snap.call).toBe("classifyResponse");
    expect(snap.expect).toMatchObject({
      decision: "resource",
      type: "video",
      rule: { id: "community.u1a2b3c4.demo", tier: "community" },
    });
    expect(TEST_CALLS.has(snap.call)).toBe(true);
  });

  test("快照不含规则 version,换 version 结果完全相同", () => {
    const a = okCommunity({ rules: [communityRule({ version: 1 })] });
    const b = okCommunity({ rules: [communityRule({ version: 7 })] });
    expect(JSON.stringify(a.tests)).not.toContain('"version"');
    expect(b.tests).toEqual(a.tests);
  });

  test("快照在 review 之后能原样通过显式测试比对(往返)", () => {
    const first = okCommunity();
    const second = run({ samples: [], tests: first.tests });
    expect(second.errors).toEqual([]);
  });

  test("只有显式测试也行(不要求样例)", () => {
    const out = run({
      tests: [
        {
          name: "xyz 是视频",
          call: "classifyResponse",
          args: [{ url: "https://cdn.demo-site.com/v/2.xyz", pageUrl: "", size: 0, attachment: false }],
          expect: { decision: "resource", type: "video" },
        },
      ],
    });
    expect(out.errors).toEqual([]);
    // 显式测试原样保留在最终测试里
    expect(out.tests[0].name).toBe("xyz 是视频");
  });

  test("sites:host / pageHost 归一、去 = 前缀、排序去重,exclude 不计入", () => {
    const rule = communityRule({
      match: { host: ["=www.b-site.com", "a-site.com"], pageHost: ["a-site.com", "c-site.com"], ext: ["xyz"] },
      exclude: [{ host: ["ignored-site.com"] }],
    });
    const out = run({
      rules: [rule],
      samples: [{ url: "https://a-site.com/v/1.xyz", expect: "effect" }],
    });
    expect(out.sites).toEqual(["a-site.com", "c-site.com", "www.b-site.com"]);
  });

  test("吊销生效:被硬吊销的已有规则不再算「已覆盖」", () => {
    // 同层同优先级按 id 排序,u0000000 先于候选
    const old = communityRule({ id: "community.u0000000.old" });
    const sets = [existingSet("old-set", [old])];
    // 已有规则把 .xyz 判成视频;候选想判成音频,但已有规则先命中 -> 看不出效果
    const audio = communityRule({ id: "community.u1a2b3c4.audio", action: { kind: "resource", type: "audio" } });
    const covered = okCommunity({ rules: [audio], sets });
    expect(codes(covered.errors)).toContain("sample_no_effect");
    const revoked = okCommunity({
      rules: [audio],
      sets,
      revocations: [{ ruleId: "community.u0000000.old", versions: "*", action: "hard", reason: "测试吊销" }],
    });
    expect(codes(revoked.errors)).not.toContain("sample_no_effect");
  });
});

// ===== validator 原码 =====

describe("validator 原码带出", () => {
  const cases: [string, RuleOver][] = [
    ["scope_required", { match: { ext: ["xyz"] } }],
    ["host_too_broad", { match: { host: ["com"], ext: ["xyz"] } }],
    ["unsafe_regex", { match: { host: ["cdn.demo-site.com"], pathRegex: "(a+)+$" } }],
    ["id_prefix_mismatch", { id: "local.u1a2b3c4.demo" }],
    ["stage_action_mismatch", { stage: "track" }],
    [
      "preempt_forbidden",
      {
        stage: "body",
        action: {
          kind: "extract",
          fields: { url: "url" },
          emit: { mode: "preempt", url: "${url}" },
        },
      },
    ],
    [
      "header_not_allowed",
      { stage: "request", action: { kind: "headers", set: { Cookie: "a=b" } } },
    ],
    [
      "global_strip_forbidden",
      { stage: "normalize", match: { ext: ["xyz"] }, action: { kind: "strip-params", params: ["t"] } },
    ],
  ];
  for (const [code, over] of cases) {
    test(code, () => {
      const out = run({ rules: [communityRule(over)], samples: [EFFECT] });
      expect(out.ok).toBe(false);
      const hit = out.errors.find((e) => e.code === code);
      // global_strip_forbidden 先被 scope_required 挡住,二者都是 validator 原码
      if (code === "global_strip_forbidden") expect(codes(out.errors)).toContain("scope_required");
      else expect(hit).toBeDefined();
      for (const e of out.errors) expect(e.message).toMatch(/[\u4e00-\u9fff]/);
    });
  }

  test("validator 错误带 ruleId;param 原样透传", () => {
    const out = run({
      rules: [communityRule({ match: { host: ["cdn.demo-site.com"], pathRegex: "(a+)+$" } })],
      samples: [EFFECT],
    });
    const e = out.errors.find((x) => x.code === "unsafe_regex");
    expect(e?.ruleId).toBe("community.u1a2b3c4.demo");
    expect(e?.param).toBe("pathRegex");
  });

  test("validator 失败时不再做动态检查(没有样例 / 测试噪声)", () => {
    const out = run({ rules: [communityRule({ match: { ext: ["xyz"] } })], samples: [EFFECT] });
    expect(codes(out.errors)).not.toContain("sample_no_effect");
  });

  test("selector_invalid:QuickJS 没有 DOM,检查器自己粗检括号配对", () => {
    const bad = communityRule({
      stage: "dom",
      action: { kind: "dom", selector: "video[src", attr: "src", emit: { mode: "resource", url: "${value}" } },
    });
    const out = run({ rules: [bad], samples: [EFFECT] });
    const e = out.errors.find((x) => x.code === "selector_invalid");
    expect(e?.ruleId).toBe(bad.id);
    const good = communityRule({
      stage: "dom",
      action: { kind: "dom", selector: "video[src^='https://']", attr: "src", emit: { mode: "resource", url: "${value}" } },
    });
    expect(codes(run({ rules: [good], samples: [EFFECT] }).errors)).not.toContain("selector_invalid");
  });

  test("id_duplicate:id 已被其他已上架规则集占用", () => {
    const sets = [existingSet("other", [communityRule({ title: "别的" })])];
    const out = okCommunity({ sets });
    const e = out.errors.find((x) => x.code === "id_duplicate");
    expect(e?.setId).toBe("other");
    expect(e?.ruleId).toBe("community.u1a2b3c4.demo");
  });
});

// ===== 数量 =====

describe("数量上限", () => {
  const many = (n: number, tier: "community" | "official") =>
    Array.from({ length: n }, (_, i) =>
      tier === "community"
        ? communityRule({ id: `community.u1a2b3c4.r${i}`, match: { host: [`s${i}.demo-site.com`], ext: ["xyz"] } })
        : officialRule({ id: `official.demo.r${i}`, match: { host: [`s${i}.demo-site.com`], ext: ["xyz"] } }),
    );

  test("rules_count:社区 0 条或 > 10 条", () => {
    expect(codes(run({ rules: [], samples: [EFFECT] }).errors)).toContain("rules_count");
    expect(codes(run({ rules: many(11, "community"), samples: [EFFECT] }).errors)).toContain("rules_count");
    expect(codes(run({ rules: many(10, "community"), samples: [EFFECT] }).errors)).not.toContain("rules_count");
  });

  test("official 不设 10 条上限,但至少 1 条", () => {
    const out = run({ mode: "official", rules: many(12, "official") });
    expect(codes(out.errors)).not.toContain("rules_count");
    expect(codes(run({ mode: "official", rules: [] }).errors)).toContain("rules_count");
  });

  test("tests_count:显式测试 > 50", () => {
    const t = { call: "isIgnored", args: ["https://cdn.demo-site.com/a.xyz", "", false], expect: false };
    expect(codes(okCommunity({ tests: Array.from({ length: 51 }, () => t) }).errors)).toContain("tests_count");
    expect(codes(okCommunity({ tests: Array.from({ length: 50 }, () => t) }).errors)).not.toContain("tests_count");
  });

  test("samples_count:样例 > 20", () => {
    const s = (i: number) => ({ url: `https://cdn.demo-site.com/v/${i}.xyz`, expect: "effect" });
    expect(codes(run({ samples: Array.from({ length: 21 }, (_, i) => s(i)) }).errors)).toContain("samples_count");
    expect(codes(run({ samples: Array.from({ length: 20 }, (_, i) => s(i)) }).errors)).not.toContain("samples_count");
  });

  test("pack_too_large / pack_too_many_rules:按候选替换自身后的该层包计算", () => {
    const sets = [existingSet("a", [communityRule({ id: "community.u9999999.a", match: { host: ["a-site.com"], ext: ["xyz"] } })])];
    const tooMany = okCommunity({ sets, limits: { maxPackBytes: 409_600, maxRules: 1 } });
    expect(codes(tooMany.errors)).toContain("pack_too_many_rules");
    const tooBig = okCommunity({ sets, limits: { maxPackBytes: 300, maxRules: 2000 } });
    expect(codes(tooBig.errors)).toContain("pack_too_large");
    const fine = okCommunity({ sets, limits: { maxPackBytes: 409_600, maxRules: 2 } });
    expect(codes(fine.errors)).not.toContain("pack_too_many_rules");
    expect(codes(fine.errors)).not.toContain("pack_too_large");
  });

  test("只统计同层:社区候选不受已有官方规则占体积影响", () => {
    const sets = [existingSet("off", [officialRule({ id: "official.demo.other", match: { host: ["o.demo-site.com"], ext: ["xyz"] } })])];
    const out = okCommunity({ sets, limits: { maxPackBytes: 409_600, maxRules: 1 } });
    expect(codes(out.errors)).not.toContain("pack_too_many_rules");
  });
});

// ===== 显式测试 =====

describe("显式测试", () => {
  const goodArgs = [{ url: "https://cdn.demo-site.com/v/2.xyz", pageUrl: "", size: 0, attachment: false }];

  test("test_invalid:call 不在白名单 / args 非数组 / 缺 expect", () => {
    const bad = [
      { name: "坏调用", call: "evalSomething", args: [], expect: 1 },
      { name: "坏参数", call: "classify", args: "https://x", expect: 1 },
      { name: "缺期望", call: "classify", args: ["https://x.com/a.mp4"] },
    ];
    const out = okCommunity({ tests: bad });
    const invalid = out.errors.filter((e) => e.code === "test_invalid");
    expect(invalid.map((e) => e.test)).toEqual(["坏调用", "坏参数", "缺期望"]);
    expect(invalid[0].param).toBe("call");
    expect(invalid[1].param).toBe("args");
    expect(invalid[2].param).toBe("expect");
  });

  test("test_failed:期望与实际不符,test 带名字,message 摘要 ≤ 300 字之内可读", () => {
    const out = okCommunity({
      tests: [{ name: "期望音频", call: "classifyResponse", args: goodArgs, expect: { decision: "resource", type: "audio" } }],
    });
    const e = out.errors.find((x) => x.code === "test_failed");
    expect(e?.test).toBe("期望音频");
    expect(e?.message).toContain("video");
    expect(e?.message.length).toBeLessThan(700);
  });

  test("test_failed 摘要对超长实际结果截断", () => {
    const long = { name: "长", call: "classifyResponse", args: goodArgs, expect: { decision: "x".repeat(2000) } };
    const e = okCommunity({ tests: [long] }).errors.find((x) => x.code === "test_failed");
    expect(e).toBeDefined();
    expect(e?.message.length).toBeLessThan(900);
  });

  test("无名测试用 #序号 作标识", () => {
    const out = okCommunity({ tests: [{ call: "classifyResponse", args: goodArgs, expect: { decision: "ignore" } }] });
    expect(out.errors.find((x) => x.code === "test_failed")?.test).toBe("#1");
  });

  test("options.sniffImages 选择引擎装配:requires 规则只在开启时生效", () => {
    const rule = communityRule({
      requires: "sniffImages",
      match: { host: ["img.demo-site.com"], ext: ["xyz"] },
      action: { kind: "resource", type: "image" },
    });
    const args = [{ url: "https://img.demo-site.com/a.xyz", pageUrl: "", size: 0, attachment: false }];
    const on = run({
      rules: [rule],
      tests: [{ name: "开", call: "classifyResponse", args, expect: { decision: "resource", type: "image" }, options: { sniffImages: true } }],
    });
    expect(on.errors).toEqual([]);
    const off = run({
      rules: [rule],
      tests: [{ name: "关", call: "classifyResponse", args, expect: { decision: "resource", type: "image" } }],
    });
    expect(codes(off.errors)).toContain("test_failed");
  });

  test("explicit test 带 sniffImages 选项时 effect 样例也物化 options", () => {
    const rule = communityRule({
      requires: "sniffImages",
      match: { host: ["img.demo-site.com"], ext: ["xyz"] },
      action: { kind: "resource", type: "image" },
    });
    const out = run({ rules: [rule], samples: [{ url: "https://img.demo-site.com/a.xyz", expect: "effect" }] });
    expect(out.errors).toEqual([]);
    expect(out.tests[0].options).toEqual({ sniffImages: true });
  });
});

describe("matchesExpected(同规则仓语义)", () => {
  test("对象只比期望里的键", () => {
    expect(matchesExpected({ a: 1, b: 2 }, { a: 1 })).toBe(true);
    expect(matchesExpected({ a: 1 }, { a: 1, b: 2 })).toBe(false);
  });
  test("数组逐项且等长", () => {
    expect(matchesExpected([1, { a: 1, b: 2 }], [1, { a: 1 }])).toBe(true);
    expect(matchesExpected([1, 2, 3], [1, 2])).toBe(false);
    expect(matchesExpected([1], [1, 2])).toBe(false);
  });
  test("其余按 Object.is", () => {
    expect(matchesExpected(NaN, NaN)).toBe(true);
    expect(matchesExpected(0, -0)).toBe(false);
    expect(matchesExpected("a", "a")).toBe(true);
    expect(matchesExpected(null, { a: 1 })).toBe(false);
    expect(matchesExpected({ a: 1 }, [1])).toBe(false);
  });
});

// ===== 样例 =====

describe("样例静态检查", () => {
  test("sample_invalid:非 http(s) / 超长 / pageUrl 非法 / expect 非法", () => {
    const out = run({
      samples: [
        { url: "ftp://cdn.demo-site.com/a.xyz", expect: "effect" },
        { url: `https://cdn.demo-site.com/${"a".repeat(2048)}.xyz`, expect: "effect" },
        { url: "https://cdn.demo-site.com/a.xyz", pageUrl: "not a url", expect: "effect" },
        { url: "https://cdn.demo-site.com/a.xyz", expect: "maybe" },
        EFFECT,
      ],
    });
    const invalid = out.errors.filter((e) => e.code === "sample_invalid");
    expect(invalid.map((e) => e.sample)).toEqual(["1", "2", "3", "4"]);
    expect(invalid.map((e) => e.param)).toEqual(["url", "url", "pageUrl", "expect"]);
  });

  test("合法样例不报 sample_invalid", () => {
    const out = run({
      samples: [{ url: "https://cdn.demo-site.com/v/1.xyz", pageUrl: "https://www.demo-site.com/watch?v=1", expect: "effect" }],
    });
    expect(codes(out.errors)).not.toContain("sample_invalid");
  });

  test("tests_required:既无 effect 样例也无显式测试", () => {
    expect(codes(run({}).errors)).toContain("tests_required");
    expect(codes(run({ samples: [{ url: "https://other-site.com/a.xyz", expect: "none" }] }).errors)).toContain("tests_required");
    expect(codes(run({ samples: [EFFECT] }).errors)).not.toContain("tests_required");
  });

  test("official 不要求样例 / 测试", () => {
    const out = run({ mode: "official" });
    expect(codes(out.errors)).not.toContain("tests_required");
    expect(out.ok).toBe(true);
  });
});

describe("隐私:样例与测试里的地址", () => {
  test("sample_credentials:url / pageUrl 带 userinfo", () => {
    const out = run({
      samples: [
        { url: "https://alice:hunter2@cdn.demo-site.com/v/1.xyz", expect: "effect" },
        { url: "https://cdn.demo-site.com/v/1.xyz", pageUrl: "https://bob@www.demo-site.com/", expect: "effect" },
      ],
    });
    const hits = out.errors.filter((e) => e.code === "sample_credentials");
    expect(hits.map((e) => [e.sample, e.param])).toEqual([
      ["1", "url"],
      ["2", "pageUrl"],
    ]);
  });

  test("sample_credentials:显式测试的参数 / 期望里带 userinfo", () => {
    const out = okCommunity({
      tests: [
        {
          name: "带账号",
          call: "classify",
          args: ["https://alice:pw@cdn.demo-site.com/v/1.xyz"],
          expect: { type: "video" },
        },
      ],
    });
    const e = out.errors.find((x) => x.code === "sample_credentials");
    expect(e?.test).toBe("带账号");
  });

  const sensitive: [string, string][] = [
    ["access_token", "https://cdn.demo-site.com/v/1.xyz?access_token=AbCdEf0123456789xYz"],
    ["token", "https://cdn.demo-site.com/v/1.xyz?token=9f8e7d6c5b4a39281716"],
    ["X-Amz-Signature", "https://cdn.demo-site.com/v/1.xyz?X-Amz-Signature=3c7b1d9e5a2f4c8b6d0e"],
    ["sign", "https://cdn.demo-site.com/v/1.xyz?sign=a1b2c3d4e5f6a7b8c9d0"],
    ["apiKey", "https://cdn.demo-site.com/v/1.xyz?apiKey=sk_live_51HabcdefghIJKL"],
    ["sessionid", "https://cdn.demo-site.com/v/1.xyz?sessionid=7f3a9c1e5b2d4a68"],
    ["auth", "https://cdn.demo-site.com/v/1.xyz?auth=eyJhbGciOiJIUzI1NiJ9.eyJzdWIiOiIxIn0.abc"],
    ["password", "https://cdn.demo-site.com/v/1.xyz#password=Tr0ub4dor3xhorse"],
    // 单词形态的「前缀 + 凭据词」与 CDN 防盗链参数名
    ["usersig", "https://cdn.demo-site.com/v/1.xyz?usersig=9f8e7d6c5b4a39281716"],
    ["upsig", "https://cdn.demo-site.com/v/1.xyz?upsig=3c7b1d9e5a2f4c8b6d0e"],
    ["hdnts", "https://cdn.demo-site.com/v/1.xyz?hdnts=st=1700000000~exp=1700003600~acl=/*~hmac=0a1b2c3d4e5f"],
    ["accesskey", "https://cdn.demo-site.com/v/1.xyz?accesskey=AKIAIOSFODNN7EXAMPL3"],
    // base64 令牌里的 `+` 不能被当成空格而漏判
    ["sig", "https://cdn.demo-site.com/v/1.xyz?sig=abc+def/ghi=jklmnop"],
    ["token", "https://cdn.demo-site.com/v/1.xyz?token=Zm9vYmFy%2BYmF6%2FcXV4%3D"],
  ];
  for (const [name, url] of sensitive) {
    test(`sample_sensitive_param 命中 ${name}`, () => {
      const out = run({ samples: [{ url, expect: "effect" }] });
      const e = out.errors.find((x) => x.code === "sample_sensitive_param");
      expect(e?.param).toBe(name);
      expect(e?.sample).toBe("1");
    });
  }

  test("sample_sensitive_param:测试参数里的地址同样检查,test 带名字", () => {
    const out = okCommunity({
      tests: [
        {
          name: "带令牌",
          call: "classify",
          args: ["https://cdn.demo-site.com/v/1.xyz?token=9f8e7d6c5b4a39281716"],
          expect: { type: "video" },
        },
      ],
    });
    const e = out.errors.find((x) => x.code === "sample_sensitive_param");
    expect(e?.test).toBe("带令牌");
    expect(e?.param).toBe("token");
  });

  test("测试名里的地址(测试台默认用地址当名字)同样检查", () => {
    const out = okCommunity({
      tests: [
        {
          name: "https://cdn.demo-site.com/v/1.xyz?token=9f8e7d6c5b4a39281716",
          call: "classify",
          args: ["https://cdn.demo-site.com/v/1.xyz?token=xxx"],
          expect: { type: "video" },
        },
      ],
    });
    expect(out.errors.find((x) => x.code === "sample_sensitive_param")?.param).toBe("token");
  });

  const harmless = [
    "https://cdn.demo-site.com/v/1.xyz?token=x",
    "https://cdn.demo-site.com/v/1.xyz?token=xxxxxxxxxxxxxxxxxxxx",
    "https://cdn.demo-site.com/v/1.xyz?token=<token>",
    "https://cdn.demo-site.com/v/1.xyz?token={token}",
    "https://cdn.demo-site.com/v/1.xyz?sign=123456",
    "https://cdn.demo-site.com/v/1.xyz?key=abc",
    "https://cdn.demo-site.com/v/1.xyz?keyword=abcdefghijklmnopqrstuvwxyz",
    "https://cdn.demo-site.com/v/1.xyz?monkey=abcdefghijklmnopqrstuvwxyz",
    "https://cdn.demo-site.com/v/1.xyz?turkey=abcdefghijklmnopqrstuvwxyz",
    "https://cdn.demo-site.com/v/1.xyz?design=abcdefghijklmnopqrstuvwxyz",
    "https://cdn.demo-site.com/v/1.xyz?token=%3CAbCdEfGhIjKlMn%3E",
    "https://cdn.demo-site.com/v/1.xyz?quality=1080p&t=1700000000",
  ];
  for (const url of harmless) {
    test(`放行:${url.slice(url.indexOf("?") + 1)}`, () => {
      const out = run({ samples: [{ url, expect: "effect" }] });
      expect(codes(out.errors)).not.toContain("sample_sensitive_param");
      expect(codes(out.errors)).not.toContain("sample_credentials");
    });
  }
});

// ===== 样例对行为的影响 =====

describe("effect / none 样例", () => {
  test("sample_no_effect:地址不在规则范围", () => {
    const out = run({ samples: [{ url: "https://elsewhere.example.net/v/1.xyz", expect: "effect" }] });
    const e = out.errors.find((x) => x.code === "sample_no_effect");
    expect(e?.sample).toBe("1");
  });

  test("sample_no_effect:已有规则已覆盖同样的行为,与 id 排序无关", () => {
    for (const id of ["community.u0000000.old", "community.u9999999.old"]) {
      const sets = [existingSet("old", [communityRule({ id })])];
      expect(codes(okCommunity({ sets }).errors)).toContain("sample_no_effect");
    }
    // 内置 ext 规则同样算已覆盖:候选只是在自己站点上重复声明 mp4 是视频
    const dup = communityRule({ match: { host: ["cdn.demo-site.com"], ext: ["mp4"] } });
    const builtin = run({ rules: [dup], samples: [{ url: "https://cdn.demo-site.com/v/1.mp4", expect: "effect" }] });
    expect(codes(builtin.errors)).toContain("sample_no_effect");
    // 改变判定结果(mp4 -> 音频)才算有效果
    const audio = communityRule({ match: { host: ["cdn.demo-site.com"], ext: ["mp4"] }, action: { kind: "resource", type: "audio" } });
    expect(run({ rules: [audio], samples: [{ url: "https://cdn.demo-site.com/v/1.mp4", expect: "effect" }] }).errors).toEqual([]);
  });

  test("sample_unexpected_effect:none 样例落在规则范围内", () => {
    const out = okCommunity({ samples: [EFFECT, { url: "https://cdn.demo-site.com/v/2.xyz", expect: "none" }] });
    const e = out.errors.find((x) => x.code === "sample_unexpected_effect");
    expect(e?.sample).toBe("2");
    expect(e?.message).toContain("classifyResponse");
  });

  test("none 样例被 exclude / 范围挡住时通过", () => {
    const rule = communityRule({ exclude: [{ url: ["*/preview/*"] }] });
    const out = run({
      rules: [rule],
      samples: [
        EFFECT,
        { url: "https://cdn.demo-site.com/preview/2.xyz", expect: "none" },
        { url: "https://other-site.com/v/3.xyz", expect: "none" },
      ],
    });
    expect(out.errors).toEqual([]);
  });

  test("rule_no_effect:第二条规则没被样例覆盖 -> community error / official warning", () => {
    const covered = communityRule();
    const idle = communityRule({
      id: "community.u1a2b3c4.idle",
      match: { host: ["idle-site.com"], ext: ["xyz"] },
    });
    const community = okCommunity({ rules: [covered, idle] });
    const e = community.errors.find((x) => x.code === "rule_no_effect");
    expect(e?.ruleId).toBe("community.u1a2b3c4.idle");
    expect(community.errors.filter((x) => x.code === "rule_no_effect")).toHaveLength(1);

    const offCovered = officialRule();
    const offIdle = officialRule({ id: "official.demo.idle", match: { host: ["idle-site.com"], ext: ["xyz"] } });
    const official = run({ mode: "official", rules: [offCovered, offIdle], samples: [EFFECT] });
    expect(codes(official.errors)).not.toContain("rule_no_effect");
    expect(official.warnings.find((x) => x.code === "rule_no_effect")?.ruleId).toBe("official.demo.idle");
    expect(official.ok).toBe(true);
  });

  describe("rule_no_effect 指出遮蔽者", () => {
    const action = { kind: "track", pattern: "media-(audio|video)-", group: 1, audio: ["audio"], fallback: "video", source: "filenameOrUrl" };
    const trackRule = (id: string, match: Record<string, unknown>) => officialRule({ id, stage: "track", match, action } as RuleOver);
    const byHost = trackRule("official.demo.track", { host: ["vod-cdn.com"] });
    const byPage = trackRule("official.demo.track-page", { pageHost: ["demo-site.com"] });
    const trackTest = (pageUrl: string) => ({
      call: "trackKind",
      args: [{ url: "https://v1.vod-cdn.com/x/media-audio-und/?a=1", mime: "video/mp4", pageUrl }],
      expect: "audio",
    });
    const ON_SITE = trackTest("https://www.demo-site.com/v/1");
    const noEffect = (out: ReviewOutput): Map<string, string> =>
      new Map(out.warnings.filter((x) => x.code === "rule_no_effect").map((x) => [x.ruleId ?? "", x.message]));

    test("两条规则重叠:互相指名,补上只有一条能命中的测试后它的警告消失", () => {
      const onSite = noEffect(run({ mode: "official", rules: [byHost, byPage], tests: [ON_SITE] }));
      expect([...onSite.keys()].sort()).toEqual(["official.demo.track", "official.demo.track-page"]);
      expect(onSite.get("official.demo.track")).toContain("，official.demo.track-page 同样命中");
      expect(onSite.get("official.demo.track-page")).toContain("，official.demo.track 同样命中");

      const offSite = noEffect(run({ mode: "official", rules: [byHost, byPage], tests: [ON_SITE, trackTest("https://other-site.com/p")] }));
      expect([...offSite.keys()]).toEqual(["official.demo.track-page"]);
    });

    test("三条规则同时命中:列出全部遮蔽者", () => {
      const bySub = trackRule("official.demo.track-sub", { host: ["v1.vod-cdn.com"] });
      const out = noEffect(run({ mode: "official", rules: [byHost, byPage, bySub], tests: [ON_SITE] }));
      expect(out.size).toBe(3);
      expect(out.get("official.demo.track")).toContain("，official.demo.track-page、official.demo.track-sub 同样命中");
    });

    test("出处不同但行为相同的 response 规则:两条都报,与 id 排序无关", () => {
      const byCdn = officialRule({ id: "official.demo.a", match: { host: ["cdn.demo-site.com"], ext: ["xyz"] } });
      const bySite = officialRule({ id: "official.demo.b", match: { pageHost: ["demo-site.com"], ext: ["xyz"] } });
      const sample = { url: "https://cdn.demo-site.com/v/1.xyz", pageUrl: "https://demo-site.com/p", expect: "effect" };
      const out = noEffect(run({ mode: "official", rules: [byCdn, bySite], samples: [sample] }));
      expect([...out.keys()].sort()).toEqual(["official.demo.a", "official.demo.b"]);
    });

    test("被已上架规则集遮蔽:写明规则集", () => {
      const old = trackRule("official.old.track", { host: ["vod-cdn.com"] });
      const out = noEffect(run({ mode: "official", rules: [byPage], tests: [ON_SITE], sets: [existingSet("old", [old])] }));
      expect(out.get("official.demo.track-page")).toContain("official.old.track（规则集「集合 old」）");
    });

    test("被内置规则遮蔽:写明内置", () => {
      const mp4 = officialRule({ match: { host: ["cdn.demo-site.com"], ext: ["mp4"] } });
      const classify = {
        call: "classifyResponse",
        args: [{ url: "https://cdn.demo-site.com/v/1.mp4", pageUrl: "", size: 0, attachment: false }],
        expect: { decision: "resource", type: "video" },
      };
      const out = noEffect(run({ mode: "official", rules: [mp4], tests: [classify] }));
      expect(out.get("official.demo.video")).toContain("builtin.ext.video（内置）");
    });

    test("规则没被任何样例 / 测试命中:提示补用例", () => {
      const idle = officialRule({ id: "official.demo.idle", match: { host: ["idle-site.com"], ext: ["xyz"] } });
      const out = noEffect(run({ mode: "official", rules: [officialRule(), idle], samples: [EFFECT] }));
      expect(out.get("official.demo.idle")).toContain("没有一处结果因这条规则而不同");
    });
  });

  test("多条规则都被样例 / 测试覆盖时不报冗余", () => {
    const a = communityRule();
    const b = communityRule({
      id: "community.u1a2b3c4.other",
      match: { host: ["idle-site.com"], ext: ["xyz"] },
    });
    const out = okCommunity({
      rules: [a, b],
      samples: [EFFECT, { url: "https://idle-site.com/v/1.xyz", expect: "effect" }],
    });
    expect(out.errors).toEqual([]);
  });
});

// ===== stage -> 引擎调用 =====

describe("stage -> 调用映射(effect 样例的快照)", () => {
  function snapshotCalls(rule: SniffRuleV1, sample: Record<string, unknown>): string[] {
    const out = run({ rules: [rule], samples: [{ expect: "effect", ...sample }] });
    expect(out.errors).toEqual([]);
    return out.tests.map((t) => t.call);
  }

  /**
   * 返回集合的调用(mirrorGroups / bodyWatchers / domRules / pageHints)只作 effect 证据、不物化快照:
   * 命中样例通过且没有快照;落在规则范围外的样例报 sample_no_effect(证明确实调用了对应查询)。
   */
  function collectionEffect(rule: SniffRuleV1, hit: string, miss: string | null) {
    const out = run({ rules: [rule], samples: [{ url: hit, expect: "effect" }] });
    expect(out.errors).toEqual([]);
    expect(out.tests).toEqual([]);
    if (miss !== null) {
      const off = run({ rules: [rule], samples: [{ url: miss, expect: "effect" }] });
      expect(codes(off.errors)).toContain("sample_no_effect");
    }
  }

  test("response -> classifyResponse", () => {
    expect(snapshotCalls(communityRule(), { url: "https://cdn.demo-site.com/v/1.xyz" })).toEqual(["classifyResponse"]);
  });

  test("response ignore -> classifyResponse", () => {
    const rule = communityRule({ match: { host: ["cdn.demo-site.com"], ext: ["mp4"] }, action: { kind: "ignore" } });
    expect(snapshotCalls(rule, { url: "https://cdn.demo-site.com/ad/1.mp4" })).toContain("classifyResponse");
  });

  test("response classifyOnly -> classify", () => {
    const rule = communityRule({ classifyOnly: true });
    expect(snapshotCalls(rule, { url: "https://cdn.demo-site.com/v/1.xyz" })).toContain("classify");
  });

  test("normalize strip-params -> dedupeKey", () => {
    const rule = communityRule({
      stage: "normalize",
      match: { host: ["cdn.demo-site.com"] },
      action: { kind: "strip-params", params: ["t"] },
    });
    expect(snapshotCalls(rule, { url: "https://cdn.demo-site.com/v/1.mp4?t=123&id=9" })).toEqual(["dedupeKey"]);
  });

  test("normalize filename -> fileExtension", () => {
    const rule = communityRule({
      stage: "normalize",
      match: { host: ["cdn.demo-site.com"] },
      action: { kind: "filename", extFromQuery: ["fmt"] },
    });
    expect(snapshotCalls(rule, { url: "https://cdn.demo-site.com/dl?fmt=mp4" })).toEqual(["fileExtension"]);
  });

  test("normalize mirror -> mirrorGroups(全局查询,不物化快照)", () => {
    const rule = communityRule({
      stage: "normalize",
      match: { host: ["a-cdn.demo-site.com", "b-cdn.demo-site.com"] },
      action: { kind: "mirror", hosts: ["a-cdn.demo-site.com", "b-cdn.demo-site.com"] },
    });
    collectionEffect(rule, "https://a-cdn.demo-site.com/v/1.mp4", null);
  });

  test("track -> trackKind", () => {
    const rule = communityRule({
      stage: "track",
      match: { host: ["cdn.demo-site.com"] },
      action: { kind: "track", source: "filenameOrUrl", pattern: "-(audio|video)-", group: 1, audio: ["audio"], fallback: "video" },
    });
    expect(snapshotCalls(rule, { url: "https://cdn.demo-site.com/media-audio-1.m4s" })).toContain("trackKind");
  });

  test("body extract -> bodyWatchers(只比较会观察该地址的 watcher,不物化快照)", () => {
    const rule = communityRule({
      stage: "body",
      match: { host: ["api.demo-site.com"], url: ["*/play/*"] },
      action: { kind: "extract", fields: { url: "data.url" }, emit: { mode: "resource", url: "${url}" } },
    });
    collectionEffect(rule, "https://api.demo-site.com/play/1", "https://api.demo-site.com/other/1");
  });

  test("dom -> domRules(不物化快照)", () => {
    const rule = communityRule({
      stage: "dom",
      match: { pageHost: ["www.demo-site.com"] },
      action: { kind: "dom", selector: "video.main", attr: "src", emit: { mode: "resource", url: "${value}" } },
    });
    collectionEffect(rule, "https://www.demo-site.com/watch/1", "https://elsewhere.example.net/watch/1");
  });

  test("page title / player -> pageHints(不物化快照)", () => {
    const title = communityRule({
      stage: "page",
      match: { pageHost: ["www.demo-site.com"] },
      action: { kind: "title", selector: "h1.title" },
    });
    collectionEffect(title, "https://www.demo-site.com/watch/1", "https://elsewhere.example.net/watch/1");
    const player = communityRule({
      id: "community.u1a2b3c4.player",
      stage: "page",
      match: { pageHost: ["www.demo-site.com"] },
      action: { kind: "player", selector: ".ad-player", float: "hide" },
    });
    collectionEffect(player, "https://www.demo-site.com/watch/1", "https://elsewhere.example.net/watch/1");
  });

  test("page hooks -> hooksOff", () => {
    const rule = communityRule({
      stage: "page",
      match: { pageHost: ["www.demo-site.com"] },
      action: { kind: "hooks", mode: "off" },
    });
    expect(snapshotCalls(rule, { url: "https://www.demo-site.com/watch/1" })).toEqual(["hooksOff"]);
  });

  test("request headers -> requestHeaders", () => {
    const rule = communityRule({
      stage: "request",
      match: { host: ["cdn.demo-site.com"] },
      action: { kind: "headers", set: { Referer: "https://www.demo-site.com/" } },
    });
    expect(snapshotCalls(rule, { url: "https://cdn.demo-site.com/v/1.mp4" })).toEqual(["requestHeaders"]);
  });

  test("页面级调用用样例 pageUrl;缺省取样例 url", () => {
    const rule = communityRule({
      stage: "page",
      match: { pageHost: ["www.demo-site.com"] },
      action: { kind: "hooks", mode: "off" },
    });
    const out = run({
      rules: [rule],
      samples: [{ url: "https://cdn.demo-site.com/v/1.mp4", pageUrl: "https://www.demo-site.com/watch/1", expect: "effect" }],
    });
    expect(out.errors).toEqual([]);
    expect(out.tests[0].args).toEqual(["https://www.demo-site.com/watch/1"]);
  });
});

describe("集合类调用:同站后来的规则不会让早先上架的回归测试失败", () => {
  const site = "www.demo-site.com";
  const cases: [string, SniffRuleV1, SniffRuleV1, string][] = [
    [
      "dom",
      communityRule({
        stage: "dom",
        match: { pageHost: [site] },
        action: { kind: "dom", selector: "video.main", attr: "src", emit: { mode: "resource", url: "${value}" } },
      }),
      communityRule({
        id: "community.u5d6e7f8.alt",
        stage: "dom",
        match: { pageHost: [site] },
        action: { kind: "dom", selector: "video.alt", attr: "data-src", emit: { mode: "resource", url: "${value}" } },
      }),
      `https://${site}/watch/1`,
    ],
    [
      "page title / player",
      communityRule({ stage: "page", match: { pageHost: [site] }, action: { kind: "title", selector: "h1.title" } }),
      communityRule({
        id: "community.u5d6e7f8.alt",
        stage: "page",
        match: { pageHost: [site] },
        action: { kind: "player", selector: ".ad-player", float: "hide" },
      }),
      `https://${site}/watch/1`,
    ],
    [
      "body",
      communityRule({
        stage: "body",
        match: { host: ["api.demo-site.com"], url: ["*/play/*"] },
        action: { kind: "extract", fields: { url: "data.url" }, emit: { mode: "resource", url: "${url}" } },
      }),
      communityRule({
        id: "community.u5d6e7f8.alt",
        stage: "body",
        match: { host: ["api.demo-site.com"], url: ["*/play/*"] },
        action: { kind: "extract", fields: { src: "data.src" }, emit: { mode: "resource", url: "${src}" } },
      }),
      "https://api.demo-site.com/play/1",
    ],
    [
      "mirror",
      communityRule({
        stage: "normalize",
        match: { host: ["a-cdn.demo-site.com", "b-cdn.demo-site.com"] },
        action: { kind: "mirror", hosts: ["a-cdn.demo-site.com", "b-cdn.demo-site.com"] },
      }),
      communityRule({
        id: "community.u5d6e7f8.alt",
        stage: "normalize",
        match: { host: ["b-cdn.demo-site.com", "c-cdn.demo-site.com"] },
        action: { kind: "mirror", hosts: ["b-cdn.demo-site.com", "c-cdn.demo-site.com"] },
      }),
      "https://a-cdn.demo-site.com/v/1.mp4",
    ],
  ];
  for (const [name, first, second, url] of cases) {
    test(`${name}:集 B 在同一站点再加一条,集 A 的已入库测试仍通过`, () => {
      const a = run({ rules: [first], samples: [{ url, expect: "effect" }] });
      expect(a.errors).toEqual([]);
      const setA = existingSet("set-a", [first], { tests: a.tests });
      const b = run({ rules: [second], samples: [{ url, expect: "effect" }], sets: [setA] });
      expect(codes(b.errors)).not.toContain("breaks_existing");
      expect(b.errors).toEqual([]);
    });
  }
});

describe("match.header 字面量正则", () => {
  const headerRule = (regex: string) =>
    communityRule({
      match: { host: ["cdn.demo-site.com"], header: [{ name: "Content-Type", regex }] },
      action: { kind: "resource", type: "video" },
    });
  const stream = { url: "https://cdn.demo-site.com/stream/1", expect: "effect" };

  test("纯字面量(含 ^ $ 锚点与转义标点)按声明补响应头,样例即可触发", () => {
    const table: [string, string][] = [
      ["^application/x-custom-video$", "application/x-custom-video"],
      ["application\\/x-custom-video", "application/x-custom-video"],
      ["^x-custom\\.video$", "x-custom.video"],
    ];
    for (const [regex, literal] of table) {
      const out = run({ rules: [headerRule(regex)], samples: [stream] });
      expect(out.errors).toEqual([]);
      const args = out.tests[0].args[0] as { headers?: Record<string, string> };
      expect(args.headers).toEqual({ "Content-Type": literal });
    }
  });

  test("快照带着响应头:入库后原样回放仍通过", () => {
    const first = run({ rules: [headerRule("^application/x-custom-video$")], samples: [stream] });
    const replay = run({ rules: [headerRule("^application/x-custom-video$")], tests: first.tests });
    expect(replay.errors).toEqual([]);
  });

  test("含元字符的正则无法构造探测输入:样例触发不了 -> sample_no_effect", () => {
    for (const regex of ["^video/.*$", "mp[34]", "a|b", "\\d+"]) {
      const out = run({ rules: [headerRule(regex)], samples: [stream] });
      expect(codes(out.errors)).toContain("sample_no_effect");
    }
  });
});

// ===== 重复 / 冲突 / 站点重叠 =====

describe("重复与冲突", () => {
  const sameRuleElsewhere = communityRule({
    id: "community.u9999999.same",
    title: "别人的标题",
    version: 5,
  });

  test("duplicate_rule:忽略 id / version / title / enabled 后完全相同 -> community error", () => {
    const sets = [existingSet("theirs", [sameRuleElsewhere])];
    const out = okCommunity({ sets });
    const e = out.errors.find((x) => x.code === "duplicate_rule");
    expect(e?.ruleId).toBe("community.u1a2b3c4.demo");
    expect(e?.param).toBe("community.u9999999.same");
    expect(e?.setId).toBe("theirs");
  });

  test("duplicate_rule:键顺序不同也算相同", () => {
    const reordered = {
      action: { type: "video", kind: "resource" },
      match: { ext: ["xyz"], host: ["cdn.demo-site.com"] },
      stage: "response",
      title: "x",
      tier: "community",
      version: 3,
      id: "community.u9999999.same",
    } as unknown as SniffRuleV1;
    const out = okCommunity({ sets: [existingSet("theirs", [reordered])] });
    expect(codes(out.errors)).toContain("duplicate_rule");
  });

  test("规则内容有差异(多一个 exclude)则不是 duplicate_rule", () => {
    const different = communityRule({ id: "community.u9999999.diff", exclude: [{ url: ["*/preview/*"] }] });
    const out = okCommunity({ sets: [existingSet("theirs", [different])] });
    expect(codes(out.errors)).not.toContain("duplicate_rule");
  });

  test("duplicate_rule 在 official 模式降级为 warning", () => {
    const off = officialRule();
    const sets = [existingSet("theirs", [officialRule({ id: "official.other.same", title: "别名" })])];
    const out = run({ mode: "official", rules: [off], sets });
    expect(codes(out.errors)).not.toContain("duplicate_rule");
    expect(out.warnings.find((x) => x.code === "duplicate_rule")?.param).toBe("official.other.same");
  });

  test("duplicate_pending:与其他待审修订语义相同 -> warning,不阻断", () => {
    const out = okCommunity({ pending: [{ setId: "pend", title: "待审", rules: [sameRuleElsewhere] }] });
    expect(out.ok).toBe(true);
    const w = out.warnings.find((x) => x.code === "duplicate_pending");
    expect(w?.setId).toBe("pend");
    expect(w?.param).toBe("community.u9999999.same");
  });

  test("site_overlap:与其他已上架 / 待审社区规则集共享站点 -> warning,setId 指向对方", () => {
    const other = communityRule({
      id: "community.u9999999.other",
      match: { host: ["cdn.demo-site.com"], ext: ["abc"] },
    });
    const sets = [existingSet("listed", [other])];
    const pending = [{ setId: "pend", title: "待审", rules: [communityRule({ id: "community.u8888888.p", match: { host: ["demo-site.com"], ext: ["def"] } })] }];
    const out = okCommunity({ sets, pending });
    expect(out.ok).toBe(true);
    const overlaps = out.warnings.filter((x) => x.code === "site_overlap");
    expect(overlaps.map((x) => x.setId).sort()).toEqual(["listed", "pend"]);
  });

  test("site_overlap 只看社区:已上架官方规则不触发", () => {
    const off = officialRule({ id: "official.demo.other", match: { host: ["www.demo-site.com"], ext: ["abc"] } });
    const out = okCommunity({ sets: [existingSet("off", [off])] });
    expect(codes(out.warnings)).not.toContain("site_overlap");
  });

  describe("breaks_existing / breaks_community", () => {
    const victim = communityRule({ id: "community.u9999999.victim" });
    const victimSet = existingSet("victim-set", [victim], {
      tests: [
        {
          name: "xyz 是视频",
          call: "classifyResponse",
          args: [{ url: "https://cdn.demo-site.com/v/1.xyz", pageUrl: "", size: 0, attachment: false }],
          expect: { decision: "resource", type: "video" },
        },
      ],
    });
    const aggressive = (over: RuleOver) =>
      communityRule({ priority: 50, action: { kind: "resource", type: "audio" }, ...over });

    test("社区候选压过已上架社区规则的测试 -> error", () => {
      const out = okCommunity({ rules: [aggressive({})], sets: [victimSet] });
      const e = out.errors.find((x) => x.code === "breaks_existing");
      expect(e?.setId).toBe("victim-set");
      expect(e?.test).toBe("xyz 是视频");
    });

    test("已有测试本来就不通过时不算候选打破的", () => {
      const rotten = existingSet("rotten", [victim], {
        tests: [{ name: "本来就挂", call: "classifyResponse", args: [{ url: "https://cdn.demo-site.com/v/1.xyz", pageUrl: "", size: 0, attachment: false }], expect: { decision: "ignore" } }],
      });
      const out = okCommunity({ rules: [aggressive({})], sets: [rotten] });
      expect(codes(out.errors)).not.toContain("breaks_existing");
    });

    test("official 候选打破社区集 -> warning breaks_community;打破官方集 -> error breaks_existing", () => {
      const off = officialRule({ priority: 50, action: { kind: "resource", type: "audio" } });
      const overCommunity = run({ mode: "official", rules: [off], sets: [victimSet] });
      expect(codes(overCommunity.errors)).not.toContain("breaks_existing");
      expect(overCommunity.warnings.find((x) => x.code === "breaks_community")?.setId).toBe("victim-set");

      const officialVictim = officialRule({ id: "official.demo.victim", priority: 0 });
      const officialSet = existingSet("off-victim", [officialVictim], {
        tests: [
          {
            name: "官方 xyz 是视频",
            call: "classifyResponse",
            args: [{ url: "https://cdn.demo-site.com/v/1.xyz", pageUrl: "", size: 0, attachment: false }],
            expect: { decision: "resource", type: "video" },
          },
        ],
      });
      const overOfficial = run({ mode: "official", rules: [off], sets: [officialSet] });
      expect(overOfficial.errors.find((x) => x.code === "breaks_existing")?.setId).toBe("off-victim");
    });
  });
});

// ===== official 模式降级汇总 =====

describe("official 模式", () => {
  test("官方规则可不限定 host(社区必须限定)", () => {
    const rule = officialRule({ match: { ext: ["xyz"] } });
    expect(run({ mode: "official", rules: [rule] }).errors).toEqual([]);
    expect(codes(run({ rules: [communityRule({ match: { ext: ["xyz"] } })], samples: [EFFECT] }).errors)).toContain("scope_required");
  });

  test("tier / id 前缀必须是 official", () => {
    const out = run({ mode: "official", rules: [communityRule()] });
    expect(codes(out.errors)).toContain("tier_mismatch");
  });

  test("官方规则的 validator 错误仍是 error", () => {
    const out = run({ mode: "official", rules: [officialRule({ match: { host: ["cdn.demo-site.com"], pathRegex: "(a+)+$" } })] });
    expect(out.ok).toBe(false);
    expect(codes(out.errors)).toContain("unsafe_regex");
  });

  test("sample_no_effect / sample_unexpected_effect / test_failed 在 official 下仍是 error", () => {
    const out = run({
      mode: "official",
      samples: [
        { url: "https://elsewhere.example.net/v/1.xyz", expect: "effect" },
        { url: "https://cdn.demo-site.com/v/2.xyz", expect: "none" },
      ],
      tests: [{ name: "错", call: "classifyResponse", args: [{ url: "https://cdn.demo-site.com/v/2.xyz", pageUrl: "", size: 0, attachment: false }], expect: { decision: "ignore" } }],
    });
    expect(codes(out.errors)).toEqual(expect.arrayContaining(["sample_no_effect", "sample_unexpected_effect", "test_failed"]));
  });
});

// ===== 输入防御 =====

describe("输入解析", () => {
  test("缺省的 existing / pending / limits 走默认", () => {
    const out = review({ mode: "community", candidate: { setId: "c", rules: [communityRule()], samples: [EFFECT] } });
    expect(out.ok).toBe(true);
  });

  test("mode / candidate 不合法时抛 TypeError(宿主转为 Script 错误)", () => {
    expect(() => review({ mode: "x", candidate: { rules: [] } })).toThrow(TypeError);
    expect(() => review({ mode: "community" })).toThrow(TypeError);
    expect(() => review({ mode: "community", candidate: { rules: "nope" } })).toThrow(TypeError);
    expect(() => review("{}")).toThrow(TypeError);
  });

  test("规则本身畸形(非对象 / 缺字段)只产生 validator 错误,不抛", () => {
    const out = review(input({ rules: [null as unknown as SniffRuleV1, { id: "community.u1a2b3c4.bad" } as unknown as SniffRuleV1], samples: [EFFECT] }));
    expect(out.ok).toBe(false);
    expect(out.errors.length).toBeGreaterThan(0);
  });
});

// ===== pack =====

describe("pack", () => {
  const rules = [
    communityRule({ id: "community.u1a2b3c4.zeta" }),
    communityRule({ id: "community.u1a2b3c4.alpha", match: { host: ["a-site.com"], ext: ["xyz"] } }),
  ];
  const meta = { sequence: 12, issuedAt: "2026-12-01T00:00:00Z", expiresAt: "2027-01-01T00:00:00Z" };

  test("字段顺序固定、紧凑 JSON、rules 按 id 排序", () => {
    const out = pack({ tier: "community", rules, meta }) as PackOutput;
    expect(out.ok).toBe(true);
    expect(out.errors).toEqual([]);
    expect(out.payload.startsWith('{"format":"fluxdown-sniff-pack","packId":"community","sequence":12,"engine":1,"issuedAt":"2026-12-01T00:00:00Z","expiresAt":"2027-01-01T00:00:00Z","rules":[')).toBe(true);
    expect(out.payload).not.toMatch(/\n|": /);
    const parsed = JSON.parse(out.payload);
    expect(Object.keys(parsed)).toEqual(["format", "packId", "sequence", "engine", "issuedAt", "expiresAt", "rules"]);
    expect(parsed.rules.map((r: SniffRuleV1) => r.id)).toEqual(["community.u1a2b3c4.alpha", "community.u1a2b3c4.zeta"]);
  });

  test("没有 expiresAt 时整个字段省略(官方包)", () => {
    const out = pack({
      tier: "official",
      rules: [officialRule()],
      meta: { sequence: 3, issuedAt: "2026-12-01T00:00:00Z" },
    });
    expect(out.ok).toBe(true);
    expect(Object.keys(JSON.parse(out.payload))).toEqual(["format", "packId", "sequence", "engine", "issuedAt", "rules"]);
    expect(out.payload).not.toContain("expiresAt");
  });

  test("validatePack 剔除任何一条 -> ok=false,payload 为空,errors 带原码与 ruleId", () => {
    const bad = communityRule({ id: "community.u1a2b3c4.bad", match: { ext: ["xyz"] } });
    const out = pack({ tier: "community", rules: [rules[0], bad], meta });
    expect(out.ok).toBe(false);
    expect(out.payload).toBe("");
    expect(out.errors.find((e) => e.code === "scope_required")?.ruleId).toBe("community.u1a2b3c4.bad");
  });

  test("tier 不符 / id 重复被拒", () => {
    expect(pack({ tier: "official", rules: [communityRule()], meta }).ok).toBe(false);
    const dup = pack({ tier: "community", rules: [communityRule(), communityRule()], meta });
    expect(dup.ok).toBe(false);
    expect(codes(dup.errors)).toContain("id_duplicate");
  });

  test("规则数超过 2000 -> 整包拒绝", () => {
    const many = Array.from({ length: 2001 }, (_, i) =>
      communityRule({ id: `community.u1a2b3c4.r${i}`, match: { host: [`s${i}.demo-site.com`], ext: ["xyz"] } }),
    );
    const out = pack({ tier: "community", rules: many, meta });
    expect(out.ok).toBe(false);
    expect(out.payload).toBe("");
    expect(out.errors).toHaveLength(1);
  });

  test("输入不合法时抛 TypeError", () => {
    expect(() => pack({ tier: "local", rules: [], meta })).toThrow(TypeError);
    expect(() => pack({ tier: "official", rules: "x", meta })).toThrow(TypeError);
    expect(() => pack({ tier: "official", rules: [] })).toThrow(TypeError);
  });
});

// ===== 入口 =====

describe("call 入口", () => {
  test("info:engine 与 build", () => {
    expect(info()).toEqual({ engine: 1, build: CHECKER_BUILD });
    expect(JSON.parse(call("info", "{}"))).toEqual({ engine: 1, build: CHECKER_BUILD });
  });

  test("review / pack 以 JSON 字符串进出", () => {
    const r = JSON.parse(call("review", JSON.stringify(input({ samples: [EFFECT] }))));
    expect(r.ok).toBe(true);
    const p = JSON.parse(
      call("pack", JSON.stringify({ tier: "community", rules: [communityRule()], meta: { sequence: 1, issuedAt: "2026-12-01T00:00:00Z" } })),
    );
    expect(p.ok).toBe(true);
    expect(typeof p.payload).toBe("string");
  });

  test("未知 op / 非法 JSON 抛出", () => {
    expect(() => call("nope", "{}")).toThrow();
    expect(() => call("review", "{")).toThrow();
  });

  test("FluxSniffChecker 全局已注册", () => {
    const api = (globalThis as unknown as { FluxSniffChecker?: { call: typeof call } }).FluxSniffChecker;
    expect(typeof api?.call).toBe("function");
  });
});

// ===== 性能 =====

describe("性能", () => {
  test("已有 ~2000 条规则时一次 review 远小于 2 s", () => {
    const sets = Array.from({ length: 199 }, (_, s) =>
      existingSet(
        `set-${s}`,
        Array.from({ length: 10 }, (_, n) =>
          communityRule({
            id: `community.u${String(s).padStart(7, "0")}.r${n}`,
            match: { host: [`s${s * 10 + n}.demo-site.com`], ext: ["xyz"] },
          }),
        ),
      ),
    );
    const started = performance.now();
    const out = okCommunity({
      sets,
      limits: { maxPackBytes: 4_000_000, maxRules: 2000 },
    });
    const elapsed = performance.now() - started;
    expect(out.errors).toEqual([]);
    expect(elapsed).toBeLessThan(2000);
  });
});
