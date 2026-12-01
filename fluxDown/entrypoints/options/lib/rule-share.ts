/**
 * 本地规则 → FluxCloud 社区规则分享：请求构造、样例解析、同站伙伴规则、问题 / 错误文案。纯函数。
 * FluxCloud 会再跑完整检查；这里只拦注定失败的请求（每小时限 20 次分享，失败也计数）。
 */
import type { SniffShareFailure, SniffShareIssue, SniffShareRequest, SniffShareSample, SniffShareTest } from "@/background/protocol";
import { parseHostPattern } from "@/rules/glob";
import { scanUrls, urlPrivacy } from "@/rules/privacy";
import type { SniffRuleV1 } from "@/rules/schema";
import { PackRejectedError, validatePack } from "@/rules/validate";
import type { t as Translate } from "@/utils/i18n";
import zhCN, { type MessageKey } from "@/utils/locales/zh-CN";
import { type RuleTestCase, buildLocalPack } from "./local-rules";
import { issueText } from "./rule-issue";

/** FluxCloud 的分享上限（超出必被拒）。 */
export const SHARE_LIMITS = { rules: 10, samples: 20, tests: 50, title: 80, description: 1000, url: 2048 } as const;

/** 这些失败说明分享根本走不通（重试无用），对话框直接禁用提交。 */
export const BLOCKING_SHARE_CODES: Readonly<Record<string, true>> = { desktop_required: true, host_outdated: true };

function hostPatterns(value: unknown): string[] {
  return Array.isArray(value) ? value.filter((item): item is string => typeof item === "string") : [];
}

/** 规则限定的站点域名（match.host / pageHost，去掉 `=` 前缀）。 */
export function ruleSites(rule: SniffRuleV1): string[] {
  const sites: string[] = [];
  for (const pattern of [...hostPatterns(rule.match?.host), ...hostPatterns(rule.match?.pageHost)]) {
    const parsed = parseHostPattern(pattern);
    if (parsed) sites.push(parsed.domain);
  }
  return sites;
}

/** 与主规则同站（域名相同或互为子域）的其它本地规则：可以一起分享的伙伴规则。 */
export function companionCandidates(primary: SniffRuleV1, all: readonly SniffRuleV1[]): SniffRuleV1[] {
  const sites = ruleSites(primary);
  if (sites.length === 0) return [];
  return all.filter(
    (rule) =>
      rule.id !== primary.id &&
      ruleSites(rule).some((own) => sites.some((site) => own === site || own.endsWith(`.${site}`) || site.endsWith(`.${own}`))),
  );
}

function checkUrl(raw: string): "ok" | "invalid" | "credentials" {
  if (raw.length > SHARE_LIMITS.url) return "invalid";
  let url: URL;
  try {
    url = new URL(raw);
  } catch {
    return "invalid";
  }
  if (url.protocol !== "http:" && url.protocol !== "https:") return "invalid";
  return url.username || url.password ? "credentials" : "ok";
}

function urlIssue(kind: "invalid" | "credentials", url: string): SniffShareIssue {
  return kind === "invalid"
    ? { code: "sample_invalid", message: `样例地址无效（须为 http(s) 且不超过 ${SHARE_LIMITS.url} 字符）：${url}`, sample: url }
    : { code: "sample_credentials", message: `样例地址不得包含用户名或密码：${url}`, sample: url };
}

/** 样例地址里像真实凭据的查询参数（与云端检查器共用 rules/privacy.ts；账号密码已由 `checkUrl` 判定）。 */
function sensitiveSampleIssues(url: string): SniffShareIssue[] {
  return urlPrivacy(url).params.map((param) => ({
    code: "sample_sensitive_param",
    message: `样例地址里参数「${param}」像真实凭据，请换成 xxx 之类的占位值：${url}`,
    param,
    sample: url,
  }));
}

/** 显式测试的标识：与云端一致，取名字（去首尾空白、≤ 120 字符），没有名字用 `#序号`。 */
function testLabel(test: SniffShareTest, index: number): string {
  const name = test.name?.trim() ?? "";
  if (name === "") return `#${index + 1}`;
  return name.length > 120 ? `${name.slice(0, 120)}…` : name;
}

/** 测试的参数 / 期望 / 名字里带账号密码或像真实凭据的地址：云端必拒，本地先拦下。 */
function testPrivacyIssues(tests: readonly SniffShareTest[]): SniffShareIssue[] {
  const issues: SniffShareIssue[] = [];
  tests.forEach((test, index) => {
    const label = testLabel(test, index);
    let credentials = false;
    const params: string[] = [];
    const visit = (url: string) => {
      const privacy = urlPrivacy(url);
      credentials ||= privacy.credentials;
      for (const param of privacy.params) if (!params.includes(param)) params.push(param);
    };
    scanUrls(test.args, visit);
    scanUrls(test.expect, visit);
    scanUrls(test.name, visit);
    if (credentials) {
      issues.push({ code: "sample_credentials", message: `测试「${label}」里的地址不得包含用户名或密码`, test: label });
    }
    for (const param of params) {
      issues.push({
        code: "sample_sensitive_param",
        message: `测试「${label}」的地址里参数「${param}」像真实凭据，请换成 xxx 之类的占位值`,
        param,
        test: label,
      });
    }
  });
  return issues;
}

/**
 * 解析样例输入：一行一个地址，`!` 前缀 = 规则不应生效；空行忽略，重复行只留一条。
 * `pageUrl`（可空）作为所有样例的来源页面。
 */
export function parseSamples(text: string, pageUrl: string): { samples: SniffShareSample[]; issues: SniffShareIssue[] } {
  const samples: SniffShareSample[] = [];
  const issues: SniffShareIssue[] = [];
  const page = pageUrl.trim();
  if (page) {
    const kind = checkUrl(page);
    if (kind !== "ok") issues.push(urlIssue(kind, page));
    else issues.push(...sensitiveSampleIssues(page));
  }
  const seen: Record<string, true> = {};
  for (const raw of text.split(/\r?\n/)) {
    const line = raw.trim();
    if (!line) continue;
    const none = line.startsWith("!");
    const url = none ? line.slice(1).trim() : line;
    const kind = checkUrl(url);
    if (kind !== "ok") {
      issues.push(urlIssue(kind, url));
      continue;
    }
    const key = `${none ? "!" : ""}${url}`;
    if (Object.hasOwn(seen, key)) continue;
    seen[key] = true;
    const leaks = sensitiveSampleIssues(url);
    if (leaks.length > 0) {
      issues.push(...leaks);
      continue;
    }
    samples.push({ url, ...(page ? { pageUrl: page } : {}), expect: none ? "none" : "effect" });
  }
  if (samples.length > SHARE_LIMITS.samples) {
    issues.push({ code: "samples_count", message: `样例最多 ${SHARE_LIMITS.samples} 条` });
  }
  return { samples, issues };
}

/**
 * 测试台用例 → 显式测试。结果由「不在本次分享里的本地规则」决定的用例剔除（云端没有那条规则，注定失败）；
 * 内置 / 官方 / 社区规则决定的保留（云端同样有）。相同的用例只留一条。
 */
export function casesForShare(
  cases: readonly RuleTestCase[],
  ruleIds: ReadonlySet<string>,
): { tests: SniffShareTest[]; skipped: number } {
  const tests: SniffShareTest[] = [];
  const seen: Record<string, true> = {};
  let skipped = 0;
  for (const { name, call, args, expect, decidedBy } of cases) {
    if (decidedBy?.tier === "local" && !ruleIds.has(decidedBy.id)) {
      skipped++;
      continue;
    }
    const key = JSON.stringify([call, args, expect]);
    if (Object.hasOwn(seen, key)) continue;
    seen[key] = true;
    tests.push({ name, call, args, expect });
  }
  return { tests, skipped };
}

/**
 * 样例输入框的预填。response 阶段规则：测试台用例里由所选规则决定的 → 应当生效的样例，
 * 未命中任何规则的 → `!` 样例；其它规则（内置 / 官方 / 未入选的本地规则）决定的用例不是这些规则的效果，不预填。
 * 其它阶段（页面 / DOM 等）规则作用在页面上：没有用例时用测试台的页面地址起头。
 */
export function prefillSamples(cases: readonly RuleTestCase[], rules: readonly SniffRuleV1[], page: string | undefined): string {
  const lines: string[] = [];
  if (rules.some((rule) => rule.stage === "response")) {
    const ids = new Set(rules.map((rule) => rule.id));
    for (const { args, expect, decidedBy } of cases) {
      const url = args[0].url;
      const line = expect.decision === "none" ? `!${url}` : decidedBy && ids.has(decidedBy.id) ? url : null;
      if (line !== null && !lines.includes(line)) lines.push(line);
    }
  }
  if (lines.length === 0 && page && checkUrl(page) === "ok" && rules.some((rule) => rule.stage !== "response")) lines.push(page);
  return lines.slice(0, SHARE_LIMITS.samples).join("\n");
}

/** 按社区层预检规则（与云端检查器同一套校验）；问题带上对应的本地规则 id。 */
function precheckRules(rules: readonly SniffRuleV1[]): SniffShareIssue[] {
  const localIdOf: Record<string, string> = {};
  const candidates: SniffRuleV1[] = rules.map(({ enabled: _enabled, ...rest }, index) => {
    const id = `community.r${index}`;
    localIdOf[id] = rest.id;
    return { ...rest, id, tier: "community", version: 1 };
  });
  try {
    const { rejected } = validatePack({ ...buildLocalPack(candidates, 0), packId: "community" }, "community");
    return rejected.map((r) => ({
      code: r.code,
      message: r.reason,
      ...(r.param === undefined ? {} : { param: r.param }),
      ...(Object.hasOwn(localIdOf, r.id) ? { localRuleId: localIdOf[r.id] } : {}),
    }));
  } catch (e) {
    if (e instanceof PackRejectedError) return [{ code: e.code, message: e.message }];
    throw e;
  }
}

export interface ShareDraft {
  /** 首条为主规则。 */
  rules: readonly SniffRuleV1[];
  title: string;
  description: string;
  /** 一行一个地址，`!` 前缀 = 不应生效。 */
  samplesText: string;
  pageUrl: string;
  cases: readonly RuleTestCase[];
}

export type ShareBuild = { ok: true; request: SniffShareRequest } | { ok: false; issues: SniffShareIssue[] };

/** 标题：控制字符与连续空白折成单个空格，去首尾空白（服务端要求 trim 后 1–80 字符、无控制字符）。 */
export function normalizeTitle(raw: string): string {
  return raw.replace(/[\p{Cc}\s]+/gu, " ").trim();
}

export function titleValid(raw: string): boolean {
  const length = [...normalizeTitle(raw)].length;
  return length >= 1 && length <= SHARE_LIMITS.title;
}

/** 草稿 → `sniff_rule_share` 请求；本地能判定必败的问题直接返回，不发请求。 */
export function buildShareRequest(draft: ShareDraft): ShareBuild {
  const issues: SniffShareIssue[] = [];
  if (draft.rules.length < 1 || draft.rules.length > SHARE_LIMITS.rules) {
    issues.push({ code: "rules_count", message: `规则数须在 1–${SHARE_LIMITS.rules} 之间` });
  }
  issues.push(...precheckRules(draft.rules));
  const { samples, issues: sampleIssues } = parseSamples(draft.samplesText, draft.pageUrl);
  issues.push(...sampleIssues);
  const { tests } = casesForShare(draft.cases, new Set(draft.rules.map((rule) => rule.id)));
  if (tests.length > SHARE_LIMITS.tests) {
    issues.push({ code: "tests_count", message: `显式测试最多 ${SHARE_LIMITS.tests} 条` });
  }
  issues.push(...testPrivacyIssues(tests));
  if (!samples.some((sample) => sample.expect === "effect") && tests.length === 0) {
    issues.push({ code: "tests_required", message: "至少提供一条应当生效的样例或一个测试" });
  }
  if (issues.length > 0) return { ok: false, issues };
  const title = normalizeTitle(draft.title);
  const description = draft.description.trim();
  return {
    ok: true,
    request: {
      title,
      ...(description ? { description } : {}),
      rules: [...draft.rules],
      ...(samples.length > 0 ? { samples } : {}),
      ...(tests.length > 0 ? { tests } : {}),
    },
  };
}

/**
 * 检查问题的本地化文案：检查器自己的代码走 `rules.share.check.<code>`，规则校验代码复用 `rules.validate.<code>`，
 * 都没有时回退到服务端给的中文原文。
 */
export function shareIssueText(t: typeof Translate, issue: SniffShareIssue): string {
  const key = `rules.share.check.${issue.code}`;
  if (key in zhCN) {
    return t(key as MessageKey, { param: issue.param ?? "" });
  }
  return issueText(t, { code: issue.code, param: issue.param, detail: issue.message });
}

/** 分享 / 列表 / 撤回失败的本地化文案（未知代码回退到桌面端给的原因）。 */
export function shareFailureText(t: typeof Translate, failure: Pick<SniffShareFailure, "code" | "message">): string {
  const key = `rules.share.error.${failure.code}`;
  if (key in zhCN) return t(key as MessageKey, { message: failure.message });
  return t("rules.share.error.unknown", { message: failure.message || failure.code });
}
