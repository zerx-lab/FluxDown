// 嗅探规则检查器：FluxCloud 审核「用户分享 / 官方规则」的唯一校验逻辑。
//
// 复用扩展的 schema / validate / engine / glob / url（零漂移，不重复实现校验与求值），
// 由 `bun scripts/sniff-rules/sync-cloud.ts checker --cloud <FluxCloud>` 打包成经典脚本，
// 内嵌到 FluxCloud 并在 QuickJS 中执行；同一份源码也直接给 bun 测试。
//
// 运行环境约束（QuickJS）：无 TextEncoder / Intl / 定时器；`URL` 与 `console` 由宿主注入；
// 顶层不得引用 window / document / browser / chrome。
//
// 契约：脚本执行后定义 `globalThis.FluxSniffChecker = { call(op, inputJson): string }`，
// op = info | review | pack，输入输出都是 JSON 字符串；内部异常直接抛出，由宿主转成错误。
import { BUILTIN_PACK, compileRules, type CompiledRules } from "../../fluxDown/rules/engine";
import { asciiLower, compileGlob, hostMatchesLower, parseHostPattern } from "../../fluxDown/rules/glob";
import {
  RULE_ENGINE_VERSION,
  type RevocationDoc,
  type RulePack,
  type RuleTier,
  type SniffRuleV1,
} from "../../fluxDown/rules/schema";
import { scanUrls, urlPrivacy } from "../../fluxDown/rules/privacy";
import { hostOf, pathOf } from "../../fluxDown/rules/url";
import { PackRejectedError, validatePack } from "../../fluxDown/rules/validate";

// ===== 常量 =====

/** 由打包脚本经 `define` 注入的构建哈希；直接用 bun 跑源码时为 "dev"。 */
declare const __CHECKER_BUILD__: string | undefined;
export const CHECKER_BUILD: string = typeof __CHECKER_BUILD__ === "string" ? __CHECKER_BUILD__ : "dev";

/** 规则测试可调用的引擎查询函数（与规则仓 scripts/lib.mjs 的 TEST_CALLS 一致）。 */
export const TEST_CALLS: ReadonlySet<string> = new Set([
  "classifyResponse",
  "classify",
  "isIgnored",
  "dedupeKey",
  "fileExtension",
  "trackKind",
  "bodyWatchers",
  "extractFromBody",
  "manifestsFromBody",
  "domRules",
  "pageHints",
  "hooksOff",
  "hooklessHosts",
  "requestHeaders",
  "mirrorGroups",
]);

/** 测试时引擎的时间：远离任何有效期边界，结果不随运行日期变化。 */
const TEST_NOW = Date.parse("2026-01-01T00:00:00Z");
const DAY_MS = 24 * 60 * 60 * 1000;
/** 社区包有效期（装配测试引擎用，只需 > TEST_NOW）。 */
const EXPIRY_MS = 30 * DAY_MS;

const MAX_COMMUNITY_RULES = 10;
const MAX_TESTS = 50;
const MAX_SAMPLES = 20;
const MAX_SAMPLE_URL_LEN = 2048;
const MAX_NAME_LEN = 120;
/** test_failed / breaks_existing 附带的实际结果摘要上限。 */
const SUMMARY_LEN = 300;
const DEFAULT_LIMITS = { maxPackBytes: 400 * 1024, maxRules: 2000 };

/** 各层包序列化体积估算用的元数据（只影响数字位数，与真实签发相差几十字节）。 */
const SIZE_META = {
  sequence: 9_999_999_999,
  issuedAt: "2026-01-01T00:00:00.000Z",
  expiresAt: "2026-01-31T00:00:00.000Z",
};

// ===== 类型 =====

export type Mode = "community" | "official";

export interface Sample {
  url: string;
  pageUrl?: string;
  expect: "effect" | "none";
}

export interface RuleTest {
  name?: string;
  call: string;
  args: unknown[];
  expect: unknown;
  options?: { sniffImages?: boolean };
}

export interface Issue {
  code: string;
  message: string;
  ruleId?: string;
  param?: string;
  test?: string;
  setId?: string;
  sample?: string;
}

interface RevocationEntry {
  ruleId: string;
  versions: "*" | { max: number };
  action: "soft" | "hard";
  reason: string;
  ref?: string;
}

interface ExistingSet {
  setId: string;
  tier: "official" | "community";
  title?: string;
  rules: SniffRuleV1[];
  tests: RuleTest[];
}

interface PendingSet {
  setId: string;
  title?: string;
  rules: SniffRuleV1[];
}

export interface ReviewInput {
  mode: Mode;
  candidate: { setId: string; rules: SniffRuleV1[]; tests: RuleTest[]; samples: Sample[] };
  existing: { sets: ExistingSet[]; revocations: RevocationEntry[] };
  pending: PendingSet[];
  limits: { maxPackBytes: number; maxRules: number };
}

export interface ReviewOutput {
  ok: boolean;
  errors: Issue[];
  warnings: Issue[];
  tests: RuleTest[];
  sites: string[];
}

export interface PackInput {
  tier: "official" | "community";
  rules: SniffRuleV1[];
  meta: { sequence: number; issuedAt: string; expiresAt?: string };
}

export interface PackOutput {
  ok: boolean;
  payload: string;
  errors: Issue[];
}

// ===== 通用小工具 =====

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function truncate(text: string, max: number): string {
  return text.length <= max ? text : `${text.slice(0, max)}…`;
}

/** JSON 序列化的安全版：undefined / 不可序列化值也返回字符串。 */
function show(value: unknown): string {
  try {
    return JSON.stringify(value) ?? "undefined";
  } catch {
    return String(value);
  }
}

function issue(code: string, message: string, extra: Omit<Issue, "code" | "message"> = {}): Issue {
  return { code, message, ...extra };
}

function idOf(rule: unknown): string {
  return isRecord(rule) && typeof rule.id === "string" ? rule.id : "";
}

function byId(a: unknown, b: unknown): number {
  const x = idOf(a);
  const y = idOf(b);
  return x < y ? -1 : x > y ? 1 : 0;
}

/** 两个已按 id 排序的数组归并（相等时 a 在前，与稳定排序一致）。 */
function mergeById(a: SniffRuleV1[], b: SniffRuleV1[]): SniffRuleV1[] {
  if (b.length === 0) return a;
  const out: SniffRuleV1[] = [];
  let i = 0;
  let j = 0;
  while (i < a.length && j < b.length) out.push(byId(a[i], b[j]) <= 0 ? a[i++] : b[j++]);
  while (i < a.length) out.push(a[i++]);
  while (j < b.length) out.push(b[j++]);
  return out;
}

/** UTF-8 字节数（QuickJS 没有 TextEncoder）。 */
function utf8Length(text: string): number {
  let n = 0;
  for (let i = 0; i < text.length; i++) {
    const c = text.charCodeAt(i);
    if (c < 0x80) n += 1;
    else if (c < 0x800) n += 2;
    else if (c >= 0xd800 && c <= 0xdbff && i + 1 < text.length) {
      n += 4;
      i++;
    } else n += 3;
  }
  return n;
}

/** 键排序的规范 JSON（比较规则语义用）。 */
function canonicalJson(value: unknown): string {
  if (Array.isArray(value)) return `[${value.map(canonicalJson).join(",")}]`;
  if (isRecord(value)) {
    const keys = Object.keys(value)
      .filter((k) => value[k] !== undefined)
      .sort();
    return `{${keys.map((k) => `${JSON.stringify(k)}:${canonicalJson(value[k])}`).join(",")}}`;
  }
  return JSON.stringify(value) ?? "null";
}

/** 比较语义下与 id / 版本 / 层级 / 标题 / 启用无关的规则指纹。 */
function ruleFingerprint(rule: SniffRuleV1): string {
  const rest: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(rule)) {
    if (k !== "id" && k !== "version" && k !== "tier" && k !== "title" && k !== "enabled") rest[k] = v;
  }
  return canonicalJson(rest);
}

/** 与 bun 的 toMatchObject 一致：对象只比较期望里出现的键，数组逐项且长度相同，其余 Object.is。 */
export function matchesExpected(actual: unknown, expected: unknown): boolean {
  if (Array.isArray(expected)) {
    return (
      Array.isArray(actual) &&
      actual.length === expected.length &&
      expected.every((item, i) => matchesExpected(actual[i], item))
    );
  }
  if (isRecord(expected)) {
    return isRecord(actual) && Object.keys(expected).every((key) => matchesExpected(actual[key], expected[key]));
  }
  return Object.is(actual, expected);
}

// ===== 规则包装配 =====

function makePack(
  tier: RuleTier,
  rules: SniffRuleV1[],
  meta: { sequence: number; issuedAt: string; expiresAt?: string },
): RulePack {
  const pack: Record<string, unknown> = {
    format: "fluxdown-sniff-pack",
    packId: tier,
    sequence: meta.sequence,
    engine: RULE_ENGINE_VERSION,
    issuedAt: meta.issuedAt,
  };
  if (meta.expiresAt !== undefined) pack.expiresAt = meta.expiresAt;
  pack.rules = rules;
  return pack as unknown as RulePack;
}

/** 用扩展同款 validatePack 逐条校验；任何一条被剔除都算失败。 */
function validateRules(tier: RuleTier, rules: SniffRuleV1[]): { issues: Issue[]; rejected: Set<unknown> } {
  const issues: Issue[] = [];
  const rejectedRules = new Set<unknown>();
  try {
    const { rejected } = validatePack(
      makePack(tier, rules, { sequence: 1, issuedAt: new Date(0).toISOString() }),
      tier,
    );
    for (const r of rejected) {
      rejectedRules.add(r.rule);
      issues.push(
        issue(r.code, r.reason, {
          ...(r.id === "" ? {} : { ruleId: r.id }),
          ...(r.param === undefined ? {} : { param: r.param }),
        }),
      );
    }
  } catch (e) {
    if (!(e instanceof PackRejectedError)) throw e;
    issues.push(issue(e.code, e.message));
  }
  return { issues, rejected: rejectedRules };
}

// ===== 站点 =====

const hostPatternMemo = new Map<string, string | null>();

function domainOfPattern(pattern: string): string | null {
  let domain = hostPatternMemo.get(pattern);
  if (domain === undefined) {
    domain = parseHostPattern(pattern)?.domain ?? null;
    hostPatternMemo.set(pattern, domain);
  }
  return domain;
}

/** 规则集的站点：match.host / pageHost（不含 exclude）归一后的域名，去 "=" 前缀，排序去重。 */
function sitesOf(rules: readonly SniffRuleV1[]): string[] {
  const sites = new Set<string>();
  for (const rule of rules) {
    const match: unknown = isRecord(rule) ? rule.match : undefined;
    if (!isRecord(match)) continue;
    for (const key of ["host", "pageHost"]) {
      const list = match[key];
      if (!Array.isArray(list)) continue;
      for (const pattern of list) {
        if (typeof pattern !== "string") continue;
        const domain = domainOfPattern(pattern);
        if (domain !== null) sites.add(domain);
      }
    }
  }
  return [...sites].sort();
}

/** 两个域名相同或互为子域（规则的 host 模式含子域）。返回较宽的那个。 */
function overlapDomain(a: string, b: string): string | null {
  if (a === b) return a;
  if (a.endsWith(`.${b}`)) return b;
  if (b.endsWith(`.${a}`)) return a;
  return null;
}

// ===== 选择器的语法粗检（QuickJS 没有 DOM，validatePack 的 selector 校验在这里不执行） =====

/** 括号 / 引号配对、非空、不以组合符开头或结尾。只拦明显写坏的选择器，不做完整 CSS 解析。 */
function selectorLooksValid(selector: string): boolean {
  const text = selector.trim();
  if (text === "" || /^[>+~,]/.test(text) || /[>+~,]$/.test(text)) return false;
  const stack: string[] = [];
  for (let i = 0; i < text.length; i++) {
    const c = text[i];
    if (c === "\\") {
      i++;
      continue;
    }
    if (c === '"' || c === "'") {
      let j = i + 1;
      while (j < text.length && text[j] !== c) j += text[j] === "\\" ? 2 : 1;
      if (j >= text.length) return false;
      i = j;
    } else if (c === "[" || c === "(") {
      stack.push(c === "[" ? "]" : ")");
    } else if (c === "]" || c === ")") {
      if (stack.pop() !== c) return false;
    }
  }
  return stack.length === 0;
}

function selectorOf(rule: SniffRuleV1): string | null {
  const action: unknown = isRecord(rule) ? rule.action : undefined;
  if (!isRecord(action)) return null;
  if (action.kind !== "dom" && action.kind !== "title" && action.kind !== "player") return null;
  return typeof action.selector === "string" ? action.selector : null;
}

// ===== 输入解析 =====

function arrayField(owner: Record<string, unknown>, key: string, where: string): unknown[] {
  const value = owner[key];
  if (value === undefined || value === null) return [];
  if (!Array.isArray(value)) throw new TypeError(`${where}.${key} 必须是数组`);
  return value;
}

function parseReviewInput(raw: unknown): ReviewInput {
  if (!isRecord(raw)) throw new TypeError("review 输入必须是对象");
  if (raw.mode !== "community" && raw.mode !== "official") throw new TypeError("mode 必须是 community 或 official");
  const candidate = raw.candidate;
  if (!isRecord(candidate)) throw new TypeError("candidate 必须是对象");
  if (!Array.isArray(candidate.rules)) throw new TypeError("candidate.rules 必须是数组");
  const existing = isRecord(raw.existing) ? raw.existing : {};
  const sets: ExistingSet[] = arrayField(existing, "sets", "existing").map((s, i) => {
    if (!isRecord(s)) throw new TypeError(`existing.sets[${i}] 必须是对象`);
    if (s.tier !== "official" && s.tier !== "community") throw new TypeError(`existing.sets[${i}].tier 非法`);
    return {
      setId: String(s.setId ?? ""),
      tier: s.tier,
      title: typeof s.title === "string" ? s.title : undefined,
      rules: arrayField(s, "rules", `existing.sets[${i}]`) as SniffRuleV1[],
      tests: arrayField(s, "tests", `existing.sets[${i}]`) as RuleTest[],
    };
  });
  const pending: PendingSet[] = arrayField(raw, "pending", "input").map((s, i) => {
    if (!isRecord(s)) throw new TypeError(`pending[${i}] 必须是对象`);
    return {
      setId: String(s.setId ?? ""),
      title: typeof s.title === "string" ? s.title : undefined,
      rules: arrayField(s, "rules", `pending[${i}]`) as SniffRuleV1[],
    };
  });
  const limits = isRecord(raw.limits) ? raw.limits : {};
  return {
    mode: raw.mode,
    candidate: {
      setId: String(candidate.setId ?? ""),
      rules: candidate.rules as SniffRuleV1[],
      tests: arrayField(candidate, "tests", "candidate") as RuleTest[],
      samples: arrayField(candidate, "samples", "candidate") as Sample[],
    },
    existing: { sets, revocations: arrayField(existing, "revocations", "existing") as RevocationEntry[] },
    pending,
    limits: {
      maxPackBytes: typeof limits.maxPackBytes === "number" ? limits.maxPackBytes : DEFAULT_LIMITS.maxPackBytes,
      maxRules: typeof limits.maxRules === "number" ? limits.maxRules : DEFAULT_LIMITS.maxRules,
    },
  };
}

// ===== 测试与样例的静态检查 =====

interface ValidTest {
  label: string;
  test: RuleTest;
  sniffImages: boolean;
}

function testLabel(test: unknown, index: number): string {
  if (isRecord(test) && typeof test.name === "string" && test.name.trim() !== "") {
    return truncate(test.name.trim(), MAX_NAME_LEN);
  }
  return `#${index + 1}`;
}

/** 显式测试的结构问题；合格返回 null。 */
function testProblem(test: unknown): { message: string; param?: string } | null {
  if (!isRecord(test)) return { message: "不是对象" };
  if (typeof test.call !== "string" || !TEST_CALLS.has(test.call)) {
    return { message: `call 非法：${show(test.call)}`, param: "call" };
  }
  if (!Array.isArray(test.args)) return { message: "args 必须是数组", param: "args" };
  if (!("expect" in test) || test.expect === undefined) return { message: "缺少 expect", param: "expect" };
  if (test.name !== undefined && typeof test.name !== "string") return { message: "name 必须是字符串", param: "name" };
  if (test.options !== undefined) {
    if (!isRecord(test.options)) return { message: "options 必须是对象", param: "options" };
    if (test.options.sniffImages !== undefined && typeof test.options.sniffImages !== "boolean") {
      return { message: "options.sniffImages 必须是布尔值", param: "options" };
    }
  }
  return null;
}

function sampleProblem(sample: unknown): { message: string; param?: string } | null {
  if (!isRecord(sample)) return { message: "不是对象" };
  if (sample.expect !== "effect" && sample.expect !== "none") {
    return { message: 'expect 必须是 "effect" 或 "none"', param: "expect" };
  }
  for (const key of ["url", "pageUrl"] as const) {
    const value = sample[key];
    if (value === undefined && key === "pageUrl") continue;
    if (typeof value !== "string" || value === "") return { message: `${key} 必须是非空字符串`, param: key };
    if (value.length > MAX_SAMPLE_URL_LEN) {
      return { message: `${key} 超过 ${MAX_SAMPLE_URL_LEN} 个字符`, param: key };
    }
    let parsed: URL;
    try {
      parsed = new URL(value);
    } catch {
      return { message: `${key} 不是合法地址`, param: key };
    }
    if (parsed.protocol !== "http:" && parsed.protocol !== "https:") {
      return { message: `${key} 必须是 http(s) 地址`, param: key };
    }
  }
  return null;
}

// ===== 引擎装配 =====

/** `only` = 只装这一条规则（不含内置包），`none` = 一条规则都不装：两者用来判断某条规则单独命中了哪些样例 / 测试。 */
type Variant =
  | { kind: "without" }
  | { kind: "with" }
  | { kind: "minus"; id: string }
  | { kind: "only"; rule: SniffRuleV1 }
  | { kind: "none" };

/**
 * 按「builtin + official + community 三层、communityEnabled、固定时间、吊销生效」装配引擎，
 * 并按 (变体, sniffImages) 缓存：变体 = 只有已有规则 / 已有 + 候选 / 已有 + 去掉某条的候选。
 * 同层规则按 id 排序，与签发包一致（同优先级时包内顺序决定先后）。
 */
class EngineFactory {
  private readonly cache = new Map<string, CompiledRules>();
  private readonly existing: Record<"official" | "community", SniffRuleV1[]>;
  private readonly revocations: RevocationDoc;

  constructor(
    private readonly mode: Mode,
    existingSets: ExistingSet[],
    revocations: RevocationEntry[],
    private readonly candidate: SniffRuleV1[],
  ) {
    this.existing = { official: [], community: [] };
    for (const set of existingSets) this.existing[set.tier].push(...set.rules);
    this.existing.official.sort(byId);
    this.existing.community.sort(byId);
    this.revocations = {
      format: "fluxdown-sniff-revocations",
      sequence: 1,
      issuedAt: new Date(0).toISOString(),
      expiresAt: new Date(TEST_NOW + EXPIRY_MS).toISOString(),
      entries: revocations,
    };
  }

  get(variant: Variant, sniffImages: boolean): CompiledRules {
    const key = `${variant.kind === "minus" ? `minus:${variant.id}` : variant.kind === "only" ? `only:${variant.rule.tier}:${variant.rule.id}` : variant.kind}|${sniffImages}`;
    let engine = this.cache.get(key);
    if (engine === undefined) {
      engine = this.compile(variant, sniffImages);
      this.cache.set(key, engine);
    }
    return engine;
  }

  private included(variant: { kind: "without" } | { kind: "with" } | { kind: "minus"; id: string }): SniffRuleV1[] {
    if (variant.kind === "without") return [];
    const rules = variant.kind === "with" ? this.candidate : this.candidate.filter((r) => r.id !== variant.id);
    return [...rules].sort(byId);
  }

  private compile(variant: Variant, sniffImages: boolean): CompiledRules {
    const meta = { sequence: 1, issuedAt: new Date(0).toISOString() };
    const packOf = (tier: RuleTier, rules: SniffRuleV1[]) =>
      makePack(tier, rules, tier === "community" ? { ...meta, expiresAt: new Date(TEST_NOW + EXPIRY_MS).toISOString() } : meta);
    let packs: { tier: RuleTier; pack: RulePack }[];
    if (variant.kind === "none") {
      packs = [];
    } else if (variant.kind === "only") {
      packs = [{ tier: variant.rule.tier, pack: packOf(variant.rule.tier, [variant.rule]) }];
    } else {
      const tiers = {
        official: this.existing.official,
        community: this.existing.community,
      };
      tiers[this.mode] = mergeById(tiers[this.mode], this.included(variant));
      packs = [
        { tier: "builtin", pack: BUILTIN_PACK },
        { tier: "official", pack: packOf("official", tiers.official) },
        { tier: "community", pack: packOf("community", tiers.community) },
      ];
    }
    return compileRules({
      packs,
      overrides: {},
      revocations: this.revocations,
      options: { sniffImages, communityEnabled: true, now: TEST_NOW },
    });
  }
}

type CallResult = { ok: true; value: unknown } | { ok: false; error: string };

function runCall(engine: CompiledRules, call: string, args: unknown[]): CallResult {
  try {
    const fn = (engine as unknown as Record<string, ((...a: unknown[]) => unknown) | undefined>)[call];
    if (typeof fn !== "function") return { ok: false, error: `引擎没有 ${call}` };
    return { ok: true, value: fn(...args) };
  } catch (e) {
    return { ok: false, error: e instanceof Error ? e.message : String(e) };
  }
}

function fingerprint(result: CallResult): string {
  return result.ok ? show(result.value) : `!${result.error}`;
}

function testPasses(result: CallResult, expected: unknown): boolean {
  if (!result.ok) return false;
  return expected !== null && typeof expected === "object"
    ? matchesExpected(result.value, expected)
    : Object.is(result.value, expected);
}

function describeResult(result: CallResult): string {
  return truncate(result.ok ? show(result.value) : `执行出错 ${result.error}`, SUMMARY_LEN);
}

// ===== 样例 → 引擎调用 =====

/**
 * 一次引擎查询。`global` = 与样例地址无关（只在 effect 样例里作为证据）。
 * `collection` = 输出是集合（`mirrorGroups` / `bodyWatchers` / `domRules` / `pageHints`）：只作「行为是否变化」的证据，
 * 不物化成快照测试——`matchesExpected` 要求数组等长，后来上架的同站规则多一项就会让这条回归测试失败，
 * 把合法分享误判成 breaks_existing。
 */
interface Probe {
  call: string;
  args: unknown[];
  sniffImages: boolean;
  global: boolean;
  collection: boolean;
  /** 比较前对输出做归约（只用于判断「行为是否变化」，快照仍存完整输出）。 */
  reduce?: (output: unknown) => unknown;
}

function mimeProbeOf(spec: string): string {
  return spec.endsWith("*") ? `${spec.slice(0, -1)}x` : spec;
}

/**
 * 把「纯字面量」正则（可带 ^ $ 锚点与转义的标点）还原成它匹配的文本；含元字符（含 `.` 与 `\d` 这类转义）返回 null。
 */
function literalOfRegex(source: string): string | null {
  let s = source;
  if (s.startsWith("^")) s = s.slice(1);
  if (s.endsWith("$") && !s.endsWith("\\$")) s = s.slice(0, -1);
  let out = "";
  for (let i = 0; i < s.length; i++) {
    const c = s[i];
    if (c === "\\") {
      const next = s[i + 1];
      if (next === undefined || /[A-Za-z0-9]/.test(next)) return null;
      out += next;
      i++;
    } else if (".*+?()[]{}|^$".includes(c)) {
      return null;
    } else {
      out += c;
    }
  }
  return out === "" ? null : out;
}

/** 规则的 header 谓词里正则是纯字面量的，按「名字 → 字面量」构造响应头。 */
function headersOf(rule: SniffRuleV1): Record<string, string> | undefined {
  const out: Record<string, string> = {};
  for (const h of rule.match.header ?? []) {
    if (!isRecord(h) || typeof h.name !== "string" || typeof h.regex !== "string") continue;
    const literal = literalOfRegex(h.regex);
    if (literal !== null) out[h.name] = literal;
  }
  return Object.keys(out).length > 0 ? out : undefined;
}

/**
 * 响应规则声明了 mime / resourceType / status / attachment / header（字面量正则）时，按声明构造探测输入，
 * 样例才能触发这类规则。
 */
function responseInputs(url: string, pageUrl: string, rules: SniffRuleV1[]): Record<string, unknown>[] {
  const make = (extra: Record<string, unknown>): Record<string, unknown> => ({
    url,
    pageUrl,
    ...(extra.resourceType === undefined ? {} : { resourceType: extra.resourceType }),
    ...(extra.mime === undefined ? {} : { mime: extra.mime }),
    size: 0,
    ...(extra.status === undefined ? {} : { status: extra.status }),
    ...(extra.headers === undefined ? {} : { headers: extra.headers }),
    attachment: extra.attachment ?? false,
  });
  const inputs = [make({})];
  for (const rule of rules) {
    const m = rule.match;
    const extra: Record<string, unknown> = {};
    if (m.mime?.length) extra.mime = mimeProbeOf(m.mime[0]);
    if (m.resourceType?.length) extra.resourceType = m.resourceType[0];
    if (m.status) extra.status = m.status[0];
    if (m.attachment !== undefined) extra.attachment = m.attachment;
    const headers = headersOf(rule);
    if (headers !== undefined) extra.headers = headers;
    if (Object.keys(extra).length > 0) inputs.push(make(extra));
  }
  return inputs;
}

/** body 阶段 watcher 是否会观察这个请求地址（引擎在页面侧按 host / url / pathRegex 过滤）。 */
function watcherApplies(
  watcher: { host?: string[]; url?: string[]; pathRegex?: string },
  url: string,
): boolean {
  if (watcher.host !== undefined) {
    const host = hostOf(url);
    const hit = watcher.host.some((p) => {
      const parsed = parseHostPattern(p);
      return parsed !== null && host !== "" && hostMatchesLower(host, parsed);
    });
    if (!hit) return false;
  }
  if (watcher.url !== undefined) {
    const lower = asciiLower(url);
    if (!watcher.url.some((g) => compileGlob(g)(lower))) return false;
  }
  if (watcher.pathRegex !== undefined) {
    try {
      return new RegExp(watcher.pathRegex, "i").test(pathOf(url));
    } catch {
      return false;
    }
  }
  return true;
}

/**
 * 样例 → 引擎调用的 stage 映射（签名见 engine.ts `CompiledRules`）：
 * - response：`classifyResponse(input)`（input 含 url / pageUrl，并按规则声明补 mime 等）；
 *   classifyOnly 的 resource 规则另走 `classify(url, mime?)`，classifyOnly 的 ignore 规则另走 `isIgnored`
 * - normalize：strip-params → `dedupeKey(url, pageUrl)`；filename → `fileExtension(url, pageUrl)`；
 *   mirror → `mirrorGroups()`（与地址无关）
 * - track：`trackKind({url, pageUrl, mime?})`
 * - body：`bodyWatchers(页面)`，只比较会观察该样例地址的 watcher
 * - dom：`domRules(页面)`；page：title / player → `pageHints(页面)`，hooks → `hooksOff(页面)`
 * - request：`requestHeaders(url, pageUrl)`
 * 页面级调用（body / dom / page）的页面地址 = 样例 pageUrl，缺省取样例 url；其余调用 pageUrl 缺省为空串。
 * 返回集合的调用（mirrorGroups / bodyWatchers / domRules / pageHints，见 {@link Probe.collection}）只作 effect 证据，
 * 不物化快照测试。
 */
function sampleProbes(sample: Sample, rules: SniffRuleV1[]): Probe[] {
  const { url } = sample;
  const pageUrl = sample.pageUrl ?? "";
  const page = sample.pageUrl ?? sample.url;
  const probes: Probe[] = [];
  const seen = new Set<string>();
  const add = (
    call: string,
    args: unknown[],
    extra: { sniffImages?: boolean; global?: boolean; collection?: boolean; reduce?: Probe["reduce"] } = {},
  ) => {
    const key = `${call}|${show(args)}|${extra.sniffImages === true}`;
    if (seen.has(key)) return;
    seen.add(key);
    probes.push({
      call,
      args,
      sniffImages: extra.sniffImages === true,
      global: extra.global === true,
      collection: extra.collection === true,
      reduce: extra.reduce,
    });
  };
  const ofKind = (...kinds: string[]) => rules.filter((r) => kinds.includes(r.action.kind));

  const response = rules.filter((r) => r.stage === "response");
  if (response.length > 0) {
    const sniffImages = response.some((r) => r.requires === "sniffImages");
    for (const input of responseInputs(url, pageUrl, response)) add("classifyResponse", [input], { sniffImages });
    for (const rule of response) {
      if (rule.classifyOnly !== true) continue;
      if (rule.action.kind === "resource") {
        add("classify", [url], { sniffImages });
        if (rule.match.mime?.length) add("classify", [url, mimeProbeOf(rule.match.mime[0])], { sniffImages });
      } else if (rule.action.kind === "ignore") {
        add("isIgnored", [url, pageUrl, false], { sniffImages });
      }
    }
  }
  if (ofKind("strip-params").length > 0) add("dedupeKey", [url, pageUrl]);
  if (ofKind("filename").length > 0) add("fileExtension", [url, pageUrl]);
  if (ofKind("mirror").length > 0) add("mirrorGroups", [], { global: true, collection: true });
  for (const rule of ofKind("track")) {
    add("trackKind", [{ url, pageUrl }]);
    if (rule.match.mime?.length) add("trackKind", [{ url, pageUrl, mime: mimeProbeOf(rule.match.mime[0]) }]);
  }
  if (ofKind("extract", "manifest").length > 0) {
    add("bodyWatchers", [page], {
      collection: true,
      reduce: (out) =>
        Array.isArray(out)
          ? out.filter((w) => isRecord(w) && watcherApplies(w as { host?: string[]; url?: string[]; pathRegex?: string }, url))
          : out,
    });
  }
  if (ofKind("dom").length > 0) add("domRules", [page], { collection: true });
  if (ofKind("title", "player").length > 0) add("pageHints", [page], { collection: true });
  if (ofKind("hooks").length > 0) add("hooksOff", [page]);
  if (ofKind("headers").length > 0) add("requestHeaders", [url, pageUrl]);
  return probes;
}

/** 探测输出(已按 reduce 归约)。 */
function probeResult(engine: CompiledRules, probe: Probe): CallResult {
  const result = runCall(engine, probe.call, probe.args);
  return result.ok && probe.reduce !== undefined ? { ok: true, value: probe.reduce(result.value) } : result;
}

/** 引擎输出里的规则引用(RuleRef = { id, version, tier })。 */
function isRuleRef(value: Record<string, unknown>): boolean {
  return typeof value.id === "string" && typeof value.tier === "string" && typeof value.version === "number";
}

/** 去掉输出里的规则出处(RuleRef 一律折叠),只留行为本身。 */
function withoutRefs(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(withoutRefs);
  if (!isRecord(value)) return value;
  if (isRuleRef(value)) return "<rule>";
  const out: Record<string, unknown> = {};
  for (const [k, v] of Object.entries(value)) out[k] = withoutRefs(v);
  return out;
}

/**
 * 只比行为、不比出处:候选重复声明现有规则已有的行为(同样的判定结果,仅规则 id 不同)不算「改变了行为」,
 * 否则 sample_no_effect 会随 id 排序偶然通过。
 */
function behaviorFingerprint(result: CallResult): string {
  return result.ok ? show(withoutRefs(result.value)) : `!${result.error}`;
}

/** 快照里不得出现规则 version（RuleRef = { id, version, tier }）。 */
function stripVersions(value: unknown): unknown {
  if (Array.isArray(value)) return value.map(stripVersions);
  if (!isRecord(value)) return value;
  const out: Record<string, unknown> = {};
  const ref = isRuleRef(value);
  for (const [k, v] of Object.entries(value)) {
    if (ref && k === "version") continue;
    out[k] = stripVersions(v);
  }
  return out;
}

function snapshotOf(value: unknown): unknown {
  return stripVersions(JSON.parse(JSON.stringify(value ?? null)));
}

// ===== review =====

export function review(rawInput: unknown): ReviewOutput {
  const input = parseReviewInput(rawInput);
  const { mode, candidate, existing, pending, limits } = input;
  const official = mode === "official";
  const errors: Issue[] = [];
  const warnings: Issue[] = [];
  /** official 模式下降级为 warning 的检查项。 */
  const downgradable = (i: Issue) => (official ? warnings : errors).push(i);

  const rules = candidate.rules;
  const sites = sitesOf(rules);

  // —— 数量 ——
  if (rules.length < 1 || (!official && rules.length > MAX_COMMUNITY_RULES)) {
    errors.push(
      issue(
        "rules_count",
        official ? "官方规则集至少包含 1 条规则" : `规则数必须在 1–${MAX_COMMUNITY_RULES} 条之间（当前 ${rules.length} 条）`,
      ),
    );
  }
  if (candidate.tests.length > MAX_TESTS) {
    errors.push(issue("tests_count", `显式测试最多 ${MAX_TESTS} 条（当前 ${candidate.tests.length} 条）`));
  }
  if (candidate.samples.length > MAX_SAMPLES) {
    errors.push(issue("samples_count", `样例最多 ${MAX_SAMPLES} 个（当前 ${candidate.samples.length} 个）`));
  }

  // —— 规则本身：validatePack 剔除任何一条即失败 ——
  const validated = validateRules(mode, rules);
  errors.push(...validated.issues);
  for (const rule of rules) {
    if (validated.rejected.has(rule)) continue;
    const selector = selectorOf(rule);
    if (selector !== null && !selectorLooksValid(selector)) {
      errors.push(issue("selector_invalid", "selector 非法", { ruleId: rule.id, param: "selector" }));
    }
  }
  const owner = new Map<string, string>();
  for (const set of existing.sets) for (const r of set.rules) owner.set(idOf(r), set.setId);
  for (const rule of rules) {
    const setId = owner.get(idOf(rule));
    if (setId !== undefined) {
      errors.push(issue("id_duplicate", "规则 id 已被已上架的规则集占用", { ruleId: rule.id, setId }));
    }
  }
  const rulesBlocked = errors.length > 0;

  // —— 显式测试 ——
  const validTests: ValidTest[] = [];
  candidate.tests.slice(0, MAX_TESTS).forEach((test, index) => {
    const label = testLabel(test, index);
    const problem = testProblem(test);
    if (problem !== null) {
      errors.push(issue("test_invalid", `测试 ${label}：${problem.message}`, { test: label, ...(problem.param === undefined ? {} : { param: problem.param }) }));
      return;
    }
    validTests.push({ label, test, sniffImages: test.options?.sniffImages === true });
    let credentials = false;
    const params: string[] = [];
    const visit = (u: string) => {
      const p = urlPrivacy(u);
      credentials ||= p.credentials;
      for (const name of p.params) if (!params.includes(name)) params.push(name);
    };
    scanUrls(test.args, visit);
    scanUrls(test.expect, visit);
    scanUrls(test.name, visit);
    if (credentials) {
      errors.push(issue("sample_credentials", `测试 ${label} 的参数里有带账号密码的地址，请去掉 user:pass@`, { test: label }));
    }
    for (const name of params) {
      errors.push(
        issue("sample_sensitive_param", `测试 ${label} 的地址里参数「${name}」像真实凭据，请换成占位值`, { test: label, param: name }),
      );
    }
  });

  // —— 样例 ——
  const validSamples: { index: number; sample: Sample }[] = [];
  candidate.samples.slice(0, MAX_SAMPLES).forEach((sample, index) => {
    const label = String(index + 1);
    const problem = sampleProblem(sample);
    if (problem !== null) {
      errors.push(issue("sample_invalid", `样例 ${label}：${problem.message}`, { sample: label, ...(problem.param === undefined ? {} : { param: problem.param }) }));
      return;
    }
    validSamples.push({ index, sample });
    for (const key of ["url", "pageUrl"] as const) {
      const value = sample[key];
      if (value === undefined) continue;
      const p = urlPrivacy(value);
      if (p.credentials) {
        errors.push(issue("sample_credentials", `样例 ${label} 的 ${key} 带账号密码，请去掉 user:pass@`, { sample: label, param: key }));
      }
      for (const name of p.params) {
        errors.push(
          issue("sample_sensitive_param", `样例 ${label} 的 ${key} 里参数「${name}」像真实凭据，请换成占位值`, { sample: label, param: name }),
        );
      }
    }
  });

  if (!official && candidate.tests.length === 0 && !candidate.samples.some((s) => isRecord(s) && s.expect === "effect")) {
    errors.push(issue("tests_required", "请至少提供一个「应当生效」的样例或一条显式测试，用来证明规则有效"));
  }

  // —— 与已有 / 待审的重复与站点重叠 ——
  const wanted = new Map<string, Set<string>>();
  for (const rule of rules) {
    if (!isRecord(rule) || !isRecord(rule.action)) continue;
    const kinds = wanted.get(String(rule.stage)) ?? new Set<string>();
    kinds.add(String(rule.action.kind));
    wanted.set(String(rule.stage), kinds);
  }
  const relevant = (r: SniffRuleV1): boolean =>
    isRecord(r) && isRecord(r.action) && (wanted.get(String(r.stage))?.has(String(r.action.kind)) ?? false);
  const candidatePrints = new Map<string, SniffRuleV1[]>();
  for (const rule of rules) {
    if (!isRecord(rule)) continue;
    const print = ruleFingerprint(rule);
    const list = candidatePrints.get(print);
    if (list === undefined) candidatePrints.set(print, [rule]);
    else list.push(rule);
  }
  const findDuplicates = (
    source: readonly SniffRuleV1[],
    setId: string,
    emit: (candidateRule: SniffRuleV1, other: SniffRuleV1, setId: string) => void,
  ) => {
    for (const other of source) {
      if (!relevant(other)) continue;
      for (const mine of candidatePrints.get(ruleFingerprint(other)) ?? []) emit(mine, other, setId);
    }
  };
  const duplicated = new Set<string>();
  const emitDuplicate = (mine: SniffRuleV1, other: SniffRuleV1, setId: string) => {
    if (duplicated.has(mine.id)) return;
    duplicated.add(mine.id);
    downgradable(
      issue("duplicate_rule", `规则与已有规则 ${other.id} 语义完全相同（忽略 id / 版本 / 标题后内容一致）`, {
        ruleId: mine.id,
        param: other.id,
        setId,
      }),
    );
  };
  findDuplicates(BUILTIN_PACK.rules, "builtin", emitDuplicate);
  for (const set of existing.sets) findDuplicates(set.rules, set.setId, emitDuplicate);
  for (const set of pending) {
    findDuplicates(set.rules, set.setId, (mine, other, setId) => {
      warnings.push(
        issue("duplicate_pending", `规则与另一份待审修订里的 ${other.id} 语义完全相同`, { ruleId: mine.id, param: other.id, setId }),
      );
    });
  }
  const others: { setId: string; rules: SniffRuleV1[] }[] = [
    ...existing.sets.filter((s) => s.tier === "community"),
    ...pending,
  ];
  for (const set of others) {
    let shared: string | null = null;
    for (const a of sites) {
      for (const b of sitesOf(set.rules)) shared ??= overlapDomain(a, b);
    }
    if (shared !== null) {
      warnings.push(issue("site_overlap", `与另一规则集共享站点 ${shared}，请确认不是重复分享`, { setId: set.setId, param: shared }));
    }
  }

  // —— 包体积 / 条数（候选替换自身旧版后的该层包） ——
  {
    const tierRules = mergeById(
      existing.sets
        .filter((s) => s.tier === mode)
        .flatMap((s) => s.rules)
        .sort(byId),
      [...rules].sort(byId),
    );
    const bytes = utf8Length(JSON.stringify(makePack(mode, tierRules, official ? { sequence: SIZE_META.sequence, issuedAt: SIZE_META.issuedAt } : SIZE_META)));
    if (bytes > limits.maxPackBytes) {
      errors.push(issue("pack_too_large", `加入后${official ? "官方" : "社区"}规则包约 ${Math.ceil(bytes / 1024)} KB，超过上限 ${Math.floor(limits.maxPackBytes / 1024)} KB`));
    }
    if (tierRules.length > limits.maxRules) {
      errors.push(issue("pack_too_many_rules", `加入后${official ? "官方" : "社区"}规则包共 ${tierRules.length} 条，超过上限 ${limits.maxRules} 条`));
    }
  }

  const snapshots: RuleTest[] = [];

  // —— 动态检查：规则本身合格才有意义 ——
  if (!rulesBlocked) {
    const engines = new EngineFactory(mode, existing.sets, existing.revocations, rules);
    const withEngine = (sniff: boolean) => engines.get({ kind: "with" }, sniff);
    const withoutEngine = (sniff: boolean) => engines.get({ kind: "without" }, sniff);

    // 显式测试：已有 + 候选
    const testResults = validTests.map((t) => {
      const result = runCall(withEngine(t.sniffImages), t.test.call, t.test.args);
      if (!testPasses(result, t.test.expect)) {
        errors.push(
          issue("test_failed", `测试「${t.label}」未通过：期望 ${truncate(show(t.test.expect), SUMMARY_LEN)}，实际 ${describeResult(result)}`, {
            test: t.label,
          }),
        );
      }
      return behaviorFingerprint(result);
    });

    // 样例：加入候选前后的行为对比
    const evidence: { probe: Probe; withPrint: string }[] = [];
    const snapshotKeys = new Set<string>();
    for (const { index, sample } of validSamples) {
      const label = String(index + 1);
      const probes = sampleProbes(sample, rules).filter((p) => sample.expect === "effect" || !p.global);
      const changed: Probe[] = [];
      for (const probe of probes) {
        const withResult = probeResult(withEngine(probe.sniffImages), probe);
        const withoutResult = probeResult(withoutEngine(probe.sniffImages), probe);
        if (sample.expect === "effect") evidence.push({ probe, withPrint: behaviorFingerprint(withResult) });
        if (behaviorFingerprint(withResult) !== behaviorFingerprint(withoutResult)) changed.push(probe);
      }
      if (sample.expect === "effect") {
        if (changed.length === 0) {
          errors.push(
            issue("sample_no_effect", `样例 ${label} 加入规则前后行为相同：现有规则已覆盖该地址，或规则没有写对（检查 match / exclude）`, { sample: label }),
          );
          continue;
        }
        for (const probe of changed) {
          if (probe.collection) continue;
          const key = `${probe.call}|${show(probe.args)}|${probe.sniffImages}`;
          if (snapshotKeys.has(key)) continue;
          snapshotKeys.add(key);
          const result = runCall(withEngine(probe.sniffImages), probe.call, probe.args);
          if (!result.ok) continue;
          snapshots.push({
            name: `样例 ${label} · ${probe.call}`,
            call: probe.call,
            args: probe.args,
            expect: snapshotOf(result.value),
            ...(probe.sniffImages ? { options: { sniffImages: true } } : {}),
          });
        }
      } else if (changed.length > 0) {
        errors.push(
          issue(
            "sample_unexpected_effect",
            `样例 ${label} 期望不受影响，但加入规则后 ${[...new Set(changed.map((p) => p.call))].join(" / ")} 的结果变了（检查 exclude / 站点范围）`,
            { sample: label },
          ),
        );
      }
    }

    // 已上架规则集的测试：加入候选后不得由过变挂
    for (const set of existing.sets) {
      for (const [i, test] of set.tests.entries()) {
        if (testProblem(test) !== null) continue;
        const sniff = test.options?.sniffImages === true;
        const after = runCall(withEngine(sniff), test.call, test.args);
        if (testPasses(after, test.expect)) continue;
        if (!testPasses(runCall(withoutEngine(sniff), test.call, test.args), test.expect)) continue;
        const name = testLabel(test, i);
        const title = set.title ?? set.setId;
        const message = `加入后规则集「${title}」的测试「${name}」不再通过：期望 ${truncate(show(test.expect), SUMMARY_LEN)}，实际 ${describeResult(after)}`;
        const brokenCommunity = official && set.tier === "community";
        (brokenCommunity ? warnings : errors).push(
          issue(brokenCommunity ? "breaks_community" : "breaks_existing", message, { setId: set.setId, test: name }),
        );
      }
    }

    // 冗余：去掉某条后，所有 effect 样例与显式测试的行为都不变（只比行为、不比出处，否则同样命中的两条规则里
    // 按 id 排在前面的那条会因为「出处变了」偶然通过）
    if (evidence.length + validTests.length > 0) {
      const behaviorOf = (variant: Variant): string[] => [
        ...evidence.map(({ probe }) => behaviorFingerprint(probeResult(engines.get(variant, probe.sniffImages), probe))),
        ...validTests.map((t) => behaviorFingerprint(runCall(engines.get(variant, t.sniffImages), t.test.call, t.test.args))),
      ];
      const baseline = show([...evidence.map((e) => e.withPrint), ...testResults]);
      // 同阶段、可能与候选重叠的全部规则：候选自身、已上架规则集、内置包；标签写明出处
      const pool: { rule: SniffRuleV1; label: string }[] = [
        ...rules.map((rule) => ({ rule, label: rule.id })),
        ...existing.sets.flatMap((set) => set.rules.map((rule) => ({ rule, label: `${rule.id}（规则集「${set.title ?? set.setId}」）` }))),
        ...BUILTIN_PACK.rules.map((rule) => ({ rule, label: `${rule.id}（内置）` })),
      ];
      let empty: string[] | undefined;
      const hitsCache = new Map<SniffRuleV1, boolean[]>();
      /** 单独装上这条规则时，哪些样例 / 测试的行为与一条规则都不装时不同。 */
      const hitsOf = (rule: SniffRuleV1): boolean[] => {
        let hits = hitsCache.get(rule);
        if (hits === undefined) {
          empty ??= behaviorOf({ kind: "none" });
          const base = empty;
          hits = behaviorOf({ kind: "only", rule }).map((print, i) => print !== base[i]);
          hitsCache.set(rule, hits);
        }
        return hits;
      };
      for (const rule of rules) {
        const variant: Variant = rules.length === 1 ? { kind: "without" } : { kind: "minus", id: rule.id };
        if (show(behaviorOf(variant)) !== baseline) continue;
        const mine = hitsOf(rule);
        let message: string;
        if (!mine.some(Boolean)) {
          message = "样例 / 测试里没有一处结果因这条规则而不同：请补一条它能命中的样例或测试，或删除这条规则";
        } else {
          // 遮蔽者：同阶段里单独装上也命中本规则所命中样例 / 测试的其它规则
          const covers = pool
            .filter(({ rule: other }) => other !== rule && other.stage === rule.stage)
            .filter(({ rule: other }) => hitsOf(other).some((hit, i) => hit && mine[i]))
            .map(({ label }) => label);
          message =
            covers.length > 0
              ? `去掉这条规则后行为不变：命中它的样例 / 测试，${covers.join("、")} 同样命中。若本规则用于其它场景，请补一条只有它能命中的样例或测试；否则删除`
              : "去掉这条规则后，所有样例与测试的结果都不变：规则冗余，或样例 / 测试没有覆盖到它";
        }
        downgradable(issue("rule_no_effect", message, { ruleId: rule.id }));
      }
    }
  }

  return {
    ok: errors.length === 0,
    errors,
    warnings,
    tests: [...candidate.tests.slice(0, MAX_TESTS), ...snapshots],
    sites,
  };
}

// ===== pack =====

export function pack(rawInput: unknown): PackOutput {
  if (!isRecord(rawInput)) throw new TypeError("pack 输入必须是对象");
  const { tier, rules, meta } = rawInput;
  if (tier !== "official" && tier !== "community") throw new TypeError("tier 必须是 official 或 community");
  if (!Array.isArray(rules)) throw new TypeError("rules 必须是数组");
  if (!isRecord(meta)) throw new TypeError("meta 必须是对象");
  const sorted = ([...rules] as SniffRuleV1[]).sort(byId);
  const payloadPack = makePack(tier, sorted, {
    sequence: meta.sequence as number,
    issuedAt: meta.issuedAt as string,
    ...(meta.expiresAt === undefined ? {} : { expiresAt: meta.expiresAt as string }),
  });
  const { issues } = (() => {
    try {
      const { rejected } = validatePack(payloadPack, tier);
      return {
        issues: rejected.map((r) =>
          issue(r.code, r.reason, {
            ...(r.id === "" ? {} : { ruleId: r.id }),
            ...(r.param === undefined ? {} : { param: r.param }),
          }),
        ),
      };
    } catch (e) {
      if (!(e instanceof PackRejectedError)) throw e;
      return { issues: [issue(e.code, e.message)] };
    }
  })();
  const ok = issues.length === 0;
  return { ok, payload: ok ? JSON.stringify(payloadPack) : "", errors: issues };
}

// ===== info / 入口 =====

export function info(): { engine: number; build: string } {
  return { engine: RULE_ENGINE_VERSION, build: CHECKER_BUILD };
}

export function call(op: string, inputJson: string): string {
  const input: unknown = JSON.parse(inputJson);
  switch (op) {
    case "info":
      return JSON.stringify(info());
    case "review":
      return JSON.stringify(review(input));
    case "pack":
      return JSON.stringify(pack(input));
    default:
      throw new Error(`未知 op：${op}`);
  }
}

(globalThis as unknown as { FluxSniffChecker: { call: typeof call } }).FluxSniffChecker = { call };
