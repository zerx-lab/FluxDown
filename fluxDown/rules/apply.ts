/**
 * 把一次取回的规则文档合进已持有的规则包：逐包校验、拒收回滚、plugin 层按 epoch 整体替换、吊销列表只增。
 * 纯逻辑，扩展与手机内置浏览器共用。
 */
import { effectiveOfficialPack } from "./engine";
import type { RevocationDoc, RulePack } from "./schema";
import { validatePack } from "./validate";

/** 已持有的规则包。 */
export interface RulePackStore {
  official?: RulePack;
  community?: RulePack;
  plugin?: RulePack;
  /** `plugin` 包所属的桌面端 epoch；变化说明桌面端数据库被重置，plugin 层须整体替换。 */
  pluginEpoch?: string;
  revocations?: RevocationDoc;
}

/** 一次取回的应答；缺省或 null 的文档表示没有更新的。 */
export interface RulePackReply {
  official?: RulePack | null;
  community?: RulePack | null;
  revocations?: RevocationDoc | null;
  plugin?: RulePack | null;
  /** plugin 层当前序号 / epoch；没有答复 plugin 查询时缺省（此时不得改动 plugin 层）。 */
  pluginSequence?: number | null;
  pluginEpoch?: string | null;
  /** 因应答体积上限本轮被推迟的文档。 */
  deferred?: readonly string[];
}

export interface RuleApplyProblem {
  code: "rollback" | "pack_invalid" | "rules_rejected" | "revocations_invalid";
  tier: "official" | "community" | "plugin" | "revocations";
  count?: number;
  detail?: string;
}

/** 吊销条目的形状：来自 agent 下发的规则文档，但仍按畸形输入防御，避免一条坏条目让整个引擎编译失败。 */
function isRevocationEntry(entry: unknown): boolean {
  if (!entry || typeof entry !== "object") return false;
  if (!("ruleId" in entry) || typeof entry.ruleId !== "string") return false;
  if (!("action" in entry) || (entry.action !== "soft" && entry.action !== "hard")) return false;
  if ("reason" in entry && entry.reason !== undefined && typeof entry.reason !== "string") return false;
  if (!("versions" in entry)) return false;
  const { versions } = entry;
  if (versions === "*") return true;
  return (
    typeof versions === "object" &&
    versions !== null &&
    "max" in versions &&
    typeof versions.max === "number" &&
    Number.isFinite(versions.max)
  );
}

export function isRevocationDoc(value: unknown): value is RevocationDoc {
  if (!value || typeof value !== "object") return false;
  if (!("format" in value) || value.format !== "fluxdown-sniff-revocations") return false;
  if (!("sequence" in value) || !Number.isInteger(value.sequence)) return false;
  if (!("issuedAt" in value) || typeof value.issuedAt !== "string") return false;
  if (!("expiresAt" in value) || typeof value.expiresAt !== "string") return false;
  return "entries" in value && Array.isArray(value.entries) && value.entries.every(isRevocationEntry);
}

/** 校验收到的规则包；不合格返回 false 并记录问题。剔除的规则只计数：存原始包，升级后由编译重新校验恢复。 */
function acceptPack(
  incoming: RulePack,
  tier: "official" | "community" | "plugin",
  problems: RuleApplyProblem[],
): boolean {
  try {
    const { rejected } = validatePack(incoming, tier);
    if (rejected.length > 0) problems.push({ code: "rules_rejected", tier, count: rejected.length });
    return true;
  } catch (e) {
    problems.push({ code: "pack_invalid", tier, detail: e instanceof Error ? e.message : String(e) });
    return false;
  }
}

function applyPlugin(next: RulePackStore, reply: RulePackReply, problems: RuleApplyProblem[]): boolean {
  // 本轮因体积被推迟，或桌面端没答复 plugin 查询：不改动 plugin 层（不把「查不到」当作「已清空」）。
  if (reply.deferred?.includes("plugin") || typeof reply.pluginEpoch !== "string") {
    return false;
  }
  if (next.pluginEpoch !== reply.pluginEpoch) {
    // 桌面端数据库被重置：序号重新计数，倒退不是回滚，整体替换（或清空）plugin 层。
    if (reply.plugin) {
      if (!acceptPack(reply.plugin, "plugin", problems)) return false;
      next.plugin = reply.plugin;
    } else if (reply.pluginSequence === 0) {
      delete next.plugin;
    } else {
      return false;
    }
    next.pluginEpoch = reply.pluginEpoch;
    return true;
  }
  const incoming = reply.plugin;
  if (!incoming) return false;
  const current = next.plugin;
  if (current && incoming.sequence === current.sequence) return false;
  if (current && incoming.sequence < current.sequence) {
    problems.push({ code: "rollback", tier: "plugin" });
    return false;
  }
  if (!acceptPack(incoming, "plugin", problems)) return false;
  next.plugin = incoming;
  return true;
}

export interface AppliedReply {
  next: RulePackStore;
  /** 规则包存储内容是否发生变化（决定要不要写 storage、触发重编译）。 */
  changed: boolean;
  problems: RuleApplyProblem[];
}

/** 把一次应答合进已存规则包；输入不变，只在真正有变化时 `changed`。`remote=false` 只处理 plugin 层。 */
export function applyReply(stored: RulePackStore, reply: RulePackReply, remote: boolean): AppliedReply {
  const next: RulePackStore = { ...stored };
  const problems: RuleApplyProblem[] = [];
  let changed = false;
  if (remote) {
    for (const tier of ["official", "community"] as const) {
      const incoming = reply[tier];
      if (!incoming) continue;
      const current = tier === "official" ? effectiveOfficialPack(stored.official) : stored.community;
      if (current && incoming.sequence === current.sequence) continue;
      if (current && incoming.sequence < current.sequence) {
        problems.push({ code: "rollback", tier });
        continue;
      }
      if (!acceptPack(incoming, tier, problems)) continue;
      next[tier] = incoming;
      changed = true;
    }
    const revocations = reply.revocations;
    if (revocations) {
      if (!isRevocationDoc(revocations)) {
        problems.push({ code: "revocations_invalid", tier: "revocations" });
      } else if (!stored.revocations || revocations.sequence > stored.revocations.sequence) {
        next.revocations = revocations;
        changed = true;
      }
    }
  }
  if (applyPlugin(next, reply, problems)) changed = true;
  return { next, changed, problems };
}
