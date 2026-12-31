// 把手机上留着的规则包变成网页脚本的配置。不生效的规则（吊销、停用、过期、没通过校验）在这里去掉：
// 配置拼进每个框架都要编译一次。
import { compileConfig, type SnifferConfig } from "../../../../scripts/sniffer/config";
import { effectiveOfficialPack, type RulePack, type RulePackStore } from "../../../shared/sniffRules";

export interface ConfigOptions {
  communityEnabled: boolean;
  floatButton: boolean;
}

/** 外壳最多收这么长（CONTRACT §3.11）。 */
const MAX_CONFIG_BYTES = 1024 * 1024;

export function snifferConfig(held: RulePackStore, options: ConfigOptions): SnifferConfig {
  const official = held.official && effectiveOfficialPack(held.official) === held.official ? held.official : undefined;
  const slots = [
    { tier: "official", pack: official },
    { tier: "community", pack: held.community },
    { tier: "plugin", pack: held.plugin },
  ] as const;
  const full: SnifferConfig = {
    packs: slots.flatMap(({ tier, pack }) => (pack ? [{ tier, pack }] : [])),
    revocations: held.revocations ?? null,
    ...options,
  };
  const active = new Set<string>();
  for (const entry of compileConfig(full).listRules()) if (entry.status === "active") active.add(entry.rule.id);
  return {
    ...full,
    packs: full.packs.flatMap(({ tier, pack }) => {
      const source = pack as RulePack;
      const rules = Array.isArray(source.rules) ? source.rules.filter((rule) => active.has(rule?.id)) : [];
      // 官方包即使一条不剩也要给：它顶掉脚本里更旧的随包快照。
      return rules.length > 0 || tier === "official" ? [{ tier, pack: { ...source, rules } }] : [];
    }),
  };
}

/** 交给外壳的文本；装不下时依次放弃社区与插件规则，官方规则与吊销总要送到。 */
export function configText(config: SnifferConfig): string {
  const encoder = new TextEncoder();
  let packs = config.packs;
  for (const dropped of ["community", "plugin"] as const) {
    const text = JSON.stringify({ ...config, packs });
    if (encoder.encode(text).length <= MAX_CONFIG_BYTES) return text;
    packs = packs.filter(({ tier }) => tier !== dropped);
  }
  return JSON.stringify({ ...config, packs });
}
