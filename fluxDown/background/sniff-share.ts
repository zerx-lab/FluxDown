/**
 * 嗅探规则分享的纯逻辑：可用性判定与桌面端应答解析（NMH 调用本身在 host.ts）。
 * 只依赖类型与 isRecord，便于单测。
 */
import { isRecord } from "@/utils/guards";
import type { RemoteMode } from "@/utils/settings";
import type {
  HostCapabilities,
  SniffShareDisplayStatus,
  SniffShareDto,
  SniffShareFailure,
  SniffShareIssue,
  SniffShareReply,
  SniffShareResult,
  SniffSharesList,
} from "./protocol";

export type SniffShareAction = "sniff_rule_share" | "sniff_rule_shares" | "sniff_rule_withdraw";

function str(value: unknown): string | undefined {
  return typeof value === "string" ? value : undefined;
}

function strOrNull(value: unknown): string | null {
  return typeof value === "string" ? value : null;
}

function strings(value: unknown): string[] {
  return Array.isArray(value) ? value.filter((v): v is string => typeof v === "string") : [];
}

export function failure(code: string, message: string, issues: SniffShareIssue[] = []): SniffShareFailure {
  return { ok: false, code, message, issues };
}

/** 非扩展页（网页里的内容脚本）调用分享接口时的应答。 */
export function refusedShare(): SniffShareFailure {
  return failure("forbidden", "forbidden");
}

interface GateInput {
  action: SniffShareAction;
  android: boolean;
  remoteMode: RemoteMode;
  caps: Pick<HostCapabilities, "connected" | "actions">;
}

/**
 * 分享只走本机桌面端（NMH）：远程服务器模式与 Android 没有这条通道；桌面端已连接且明确声明了动作清单却没有该动作 = 版本过旧。
 * 动作清单为空 / 未知（握手没带清单）时放行，真发过去由桌面端的 `unknown action` 应答判定（见 `interpretShareReply`）。
 * `sniff_rule_share` 允许拉起未运行的桌面端，所以「未连接」不拦截它；另两个动作不拉起 App，未连接即不可达。
 */
export function gateSniffShare(input: GateInput): SniffShareFailure | null {
  if (input.android || input.remoteMode === "always") {
    return failure("desktop_required", "sharing needs the local FluxDown desktop app");
  }
  if (input.caps.connected && input.caps.actions.length > 0 && !input.caps.actions.includes(input.action)) {
    return failure("host_outdated", `the desktop app does not support ${input.action}`);
  }
  if (!input.caps.connected && input.action !== "sniff_rule_share") {
    return failure("host_unavailable", "the desktop app is not reachable");
  }
  return null;
}

/** 问题条目：缺 `code` / `message` 的丢弃，其余可选字段只保留字符串。 */
export function parseIssues(raw: unknown): SniffShareIssue[] {
  if (!Array.isArray(raw)) return [];
  const out: SniffShareIssue[] = [];
  for (const item of raw) {
    if (!isRecord(item)) continue;
    const code = str(item.code);
    if (code === undefined) continue;
    const issue: SniffShareIssue = { code, message: str(item.message) ?? "" };
    for (const key of ["ruleId", "localRuleId", "param", "test", "setId", "sample"] as const) {
      const value = str(item[key]);
      if (value !== undefined) issue[key] = value;
    }
    out.push(issue);
  }
  return out;
}

const DISPLAY_STATUSES: Record<SniffShareDisplayStatus, true> = {
  pending: true,
  active: true,
  rejected: true,
  delisted: true,
  withdrawn: true,
};
const STORED_STATUSES: Record<SniffShareDto["status"], true> = { active: true, delisted: true, withdrawn: true };
const REVISION_STATUSES: Record<SniffShareDto["latest"]["status"], true> = {
  pending: true,
  approved: true,
  rejected: true,
  superseded: true,
  withdrawn: true,
};

/** 分享条目：关键字段缺失 / 非法返回 null（调用方丢弃该条或判整个应答异常）。 */
export function parseShareDto(raw: unknown): SniffShareDto | null {
  if (!isRecord(raw)) return null;
  const { id, title, status, displayStatus, latest } = raw;
  if (typeof id !== "string" || typeof title !== "string") return null;
  if (typeof status !== "string" || !Object.hasOwn(STORED_STATUSES, status)) return null;
  if (typeof displayStatus !== "string" || !Object.hasOwn(DISPLAY_STATUSES, displayStatus)) return null;
  if (!isRecord(latest) || typeof latest.revision !== "number") return null;
  if (typeof latest.status !== "string" || !Object.hasOwn(REVISION_STATUSES, latest.status)) return null;
  const published = raw.publishedRevision;
  return {
    id,
    key: str(raw.key) ?? "",
    title,
    description: str(raw.description) ?? "",
    sites: strings(raw.sites),
    status: status as SniffShareDto["status"],
    displayStatus: displayStatus as SniffShareDisplayStatus,
    listed: raw.listed === true,
    ruleIds: strings(raw.ruleIds),
    publishedRevision: typeof published === "number" ? published : null,
    latest: {
      revision: latest.revision,
      status: latest.status as SniffShareDto["latest"]["status"],
      submittedAt: str(latest.submittedAt) ?? "",
      reviewedAt: strOrNull(latest.reviewedAt),
      reviewNote: strOrNull(latest.reviewNote),
    },
    delistReason: strOrNull(raw.delistReason),
    createdAt: str(raw.createdAt) ?? "",
    updatedAt: str(raw.updatedAt) ?? "",
  };
}

export function parseShareResult(data: unknown): SniffShareResult | null {
  if (!isRecord(data)) return null;
  const share = parseShareDto(data.share);
  return share ? { share, warnings: parseIssues(data.warnings) } : null;
}

export function parseSharesList(data: unknown): SniffSharesList | null {
  if (!isRecord(data) || !Array.isArray(data.shares)) return null;
  const shares: SniffShareDto[] = [];
  for (const item of data.shares) {
    const share = parseShareDto(item);
    if (share) shares.push(share);
  }
  return { signedIn: data.signedIn === true, shares };
}

export function parseWithdrawResult(data: unknown): { share: SniffShareDto } | null {
  if (!isRecord(data)) return null;
  const share = parseShareDto(data.share);
  return share ? { share } : null;
}

interface RawReply {
  success: boolean;
  message?: string;
  data?: unknown;
}

/**
 * 桌面端应答 → 扩展侧应答。失败优先取 `data.code`（桌面端 / FluxCloud 的稳定代码）；
 * 没有代码时按传输层语义归类：旧桌面端（`unknown action`）、不可达、其它。
 */
export function interpretShareReply<T>(
  reply: RawReply,
  parse: (data: unknown) => T | null,
  unreachable: boolean,
): SniffShareReply<T> {
  const message = reply.message ?? "";
  if (reply.success) {
    const data = parse(reply.data);
    return data === null ? failure("host_error", "unexpected reply from the desktop app") : { ok: true, data };
  }
  if (isRecord(reply.data)) {
    const code = str(reply.data.code);
    if (code !== undefined) return failure(code, message, parseIssues(reply.data.issues));
  }
  if (message.startsWith("unknown action")) return failure("host_outdated", message);
  if (unreachable && message !== "timeout") return failure("host_unavailable", message);
  return failure("host_error", message || "request failed");
}
