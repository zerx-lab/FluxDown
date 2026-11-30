/**
 * 推介有奖 BFF 路由：`/api/account/referral/<path>` → FluxCloud `/api/v1/referral/*`（本人推介概况、推荐码增删查、返利记录）。
 * 挂在账户 BFF 下，复用会话 Cookie、刷新与 CSRF 闸；结账页的推荐码校验走 `/api/cloud/order-referral`，不在这里。
 *
 * - 分页固定 `pageSize = REFERRAL_PAGE_SIZE`，浏览器只能给 `page`；返利记录的买家搜索词经 `q` 传入，转发为 `search`。
 * - 新建推荐码：`code` 缺省 / 空白 = 由 FluxCloud 随机生成；否则按 `referralLink.ts` 同口径规范化并预检格式。
 */
import { proxyNoContent, failureResponse } from "@/lib/cloud-proxy";
import { isRecord, pick } from "@/lib/is-record";
import { isValidReferralCode, normalizeCode } from "@/components/pricing/referralLink";
import { intParam, jsonInit, mapped, ROW_ID_RE, validationError, type Body, type Route } from "./route-kit";
import { callAuthed } from "./session";
import { REFERRAL_PAGE_SIZE } from "./types";

const SUMMARY_KEYS = [
  "enabled", "description", "rewardEnabled", "contact", "invitedCount", "pendingRewardMinor", "paidRewardMinor",
  "totalRewardMinor",
] as const;
const RULE_KEYS = ["planCode", "planName", "priceMinor", "discountMinor", "rewardPercent"] as const;
const CODE_KEYS = ["id", "code", "paidOrderCount", "rewardMinor", "createdAt"] as const;
const RECORD_KEYS = [
  "id", "buyerLabel", "orderAmountMinor", "rewardMinor", "rewardPercent", "status", "createdAt", "paidAt", "referralCode",
] as const;

const MAX_PAGE = 10_000;
/** 买家搜索词上限（昵称 / 邮箱子串，邮箱最长 254）。 */
const MAX_SEARCH_CHARS = 254;

/** 列表元素逐个裁剪；任一元素不是对象 → null（上游形状不对）。 */
function pickAll(list: unknown[], keys: readonly string[]): Record<string, unknown>[] | null {
  const out = list.map((item) => pick(item, keys));
  return out.includes(null) ? null : (out as Record<string, unknown>[]);
}

function pageOf(body: unknown, keys: readonly string[]): Body | null {
  if (!isRecord(body) || typeof body.total !== "number" || !Array.isArray(body.items)) return null;
  const items = pickAll(body.items, keys);
  return items && { total: body.total, items };
}

function summaryOf(body: unknown): Body | null {
  const summary = pick(body, SUMMARY_KEYS);
  if (!summary || !isRecord(body) || !Array.isArray(body.rules)) return null;
  const rules = pickAll(body.rules, RULE_KEYS);
  return rules && { ...summary, rules };
}

function pageQuery(query: URLSearchParams): URLSearchParams {
  const page = Math.max(1, intParam(query, "page", 1, MAX_PAGE));
  return new URLSearchParams({ page: String(page), pageSize: String(REFERRAL_PAGE_SIZE) });
}

/** `code` 缺省 / 空白 → `{}`（随机生成）；规范化后合法 → `{ code }`；其余 → null。 */
function createPayload(body: Body): Body | null {
  const raw = body.code;
  if (raw === undefined) return {};
  if (typeof raw !== "string") return null;
  const code = normalizeCode(raw);
  if (code === "") return {};
  return isValidReferralCode(code) ? { code } : null;
}

export const REFERRAL_ROUTES: Route[] = [
  {
    method: "GET",
    path: /^referral\/summary$/,
    json: false,
    async handle(ctx) {
      return mapped(await callAuthed(ctx, "/api/v1/referral/summary", { method: "GET" }), summaryOf);
    },
  },
  {
    method: "GET",
    path: /^referral\/codes$/,
    json: false,
    async handle(ctx, _body, _params, query) {
      const res = await callAuthed(ctx, `/api/v1/referral/codes?${pageQuery(query)}`, { method: "GET" });
      return mapped(res, (body) => pageOf(body, CODE_KEYS));
    },
  },
  {
    method: "POST",
    path: /^referral\/codes$/,
    json: true,
    async handle(ctx, body) {
      const payload = createPayload(body);
      if (!payload) return validationError();
      const res = await callAuthed(ctx, "/api/v1/referral/codes", jsonInit("POST", payload));
      return mapped(res, (code) => pick(code, CODE_KEYS));
    },
  },
  {
    method: "DELETE",
    path: /^referral\/codes\/([^/]+)$/,
    json: false,
    async handle(ctx, _body, [id]) {
      if (!id || !ROW_ID_RE.test(id)) return validationError();
      const res = await callAuthed(ctx, `/api/v1/referral/codes/${encodeURIComponent(id)}`, { method: "DELETE" }, false);
      return res.ok ? proxyNoContent() : failureResponse(res);
    },
  },
  {
    method: "GET",
    path: /^referral\/records$/,
    json: false,
    async handle(ctx, _body, _params, query) {
      const params = pageQuery(query);
      const search = query.get("q")?.trim();
      if (search) {
        if ([...search].length > MAX_SEARCH_CHARS) return validationError();
        params.set("search", search);
      }
      const res = await callAuthed(ctx, `/api/v1/referral/records?${params}`, { method: "GET" });
      return mapped(res, (body) => pageOf(body, RECORD_KEYS));
    },
  },
];
