// 站点代理规则的 Web 写入器（全页共用一个，写入串行化）。

import { createProxyRulesWriter } from './proxyRules'
import { webConfigListDeps } from './webConfigList'

export const { upsertRule, setRuleEnabled, removeRule, moveRule } = createProxyRulesWriter(webConfigListDeps)
