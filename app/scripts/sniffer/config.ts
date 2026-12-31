// 网页脚本的规则配置：界面经 `browser.configure` 交给外壳，外壳原样拼进脚本，每个框架编译一次。
//
// 界面也引用本文件，所以这里不得依赖 DOM，也不得用 `@/` 别名（nsh 的打包不认）。

import {
  BUILTIN_PACK,
  BUNDLED_OFFICIAL_PACK,
  compileBundled,
  compileRules,
  effectiveOfficialPack,
  type CompiledRules,
  type PackSlot,
} from "../../../fluxDown/rules/engine";
import { hostMatchesLower, parseHostPattern } from "../../../fluxDown/rules/glob";
import { RULE_ENGINE_VERSION, type RevocationDoc, type RulePack, type SniffRuleV1 } from "../../../fluxDown/rules/schema";
import { hostOf } from "../../../fluxDown/rules/url";
import { MAX_RULES_PER_PACK } from "../../../fluxDown/rules/validate";

export interface SnifferConfig {
  /**
   * 主机给的规则包原文。builtin 与随包官方快照由脚本自带，不用放进来；
   * `official` 的 sequence 比随包旧时用随包的。
   */
  packs: { tier: "official" | "community" | "plugin"; pack: unknown }[];
  /** 吊销文档原文；没有时社区规则整层不生效。 */
  revocations: unknown | null;
  communityEnabled: boolean;
  /** 在正在播放的视频上显示下载按钮。 */
  floatButton: boolean;
}

/** 整包会被引擎拒收的形状（见 `validatePack`）按没给处理，否则坏的官方包会连随包快照一起顶掉。 */
function packOf(config: SnifferConfig, tier: SnifferConfig["packs"][number]["tier"]): RulePack | undefined {
  const found = config.packs.find((slot) => slot?.tier === tier)?.pack;
  if (found === null || typeof found !== "object") return undefined;
  const pack = found as Partial<RulePack>;
  const usable =
    pack.format === "fluxdown-sniff-pack" &&
    pack.packId === tier &&
    Number.isInteger(pack.engine) &&
    (pack.engine as number) <= RULE_ENGINE_VERSION &&
    Number.isInteger(pack.sequence) &&
    Array.isArray(pack.rules) &&
    pack.rules.length <= MAX_RULES_PER_PACK;
  return usable ? (pack as RulePack) : undefined;
}

/** 去掉在这些网页上永远不会命中的站点规则，省下它们的校验与编译。 */
function relevantTo(pack: RulePack, hosts: string[]): RulePack {
  if (hosts.length === 0) return pack;
  const rules = pack.rules.filter((rule) => {
    const patterns = (rule as Partial<SniffRuleV1> | null)?.match?.pageHost;
    if (!Array.isArray(patterns)) return true;
    return patterns.some((pattern) => {
      const parsed = typeof pattern === "string" ? parseHostPattern(pattern) : null;
      // 写错的模式留给引擎的校验处理。
      return parsed === null || hosts.some((host) => hostMatchesLower(host, parsed));
    });
  });
  return rules.length === pack.rules.length ? pack : { ...pack, rules };
}

function revocationsOf(value: unknown): RevocationDoc | null {
  if (value === null || typeof value !== "object") return null;
  const doc = value as Partial<RevocationDoc>;
  if (doc.format !== "fluxdown-sniff-revocations" || !Array.isArray(doc.entries) || typeof doc.expiresAt !== "string") {
    return null;
  }
  return { ...(doc as RevocationDoc), entries: doc.entries.filter((entry) => entry !== null && typeof entry === "object") };
}

/**
 * 按扩展的规则引擎编译配置；没有配置或配置坏了时用随包规则。
 * `pageUrls` 是本框架会拿去匹配的网页地址，给了就跳过与它们无关的站点规则。
 */
export function compileConfig(config: SnifferConfig | null, pageUrls: readonly string[] = []): CompiledRules {
  try {
    if (config === null || !Array.isArray(config.packs)) return compileBundled();
    const hosts = [...new Set(pageUrls.map(hostOf).filter((host) => host !== ""))];
    const official = effectiveOfficialPack(packOf(config, "official"));
    const packs: PackSlot[] = [
      { tier: "builtin", pack: BUILTIN_PACK },
      // 随包快照不用校验，裁剪它反而要重新校验一遍。
      { tier: "official", pack: official === BUNDLED_OFFICIAL_PACK ? official : relevantTo(official, hosts) },
    ];
    for (const tier of ["community", "plugin"] as const) {
      const pack = packOf(config, tier);
      if (pack) packs.push({ tier, pack: relevantTo(pack, hosts) });
    }
    return compileRules({
      packs,
      overrides: {},
      revocations: revocationsOf(config.revocations),
      options: { sniffImages: false, communityEnabled: config.communityEnabled === true, now: Date.now() },
    });
  } catch {
    return compileBundled();
  }
}
