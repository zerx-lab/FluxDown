// BT 防吸血名字规则的 Web 写入器（全页共用一个，写入串行化）。

import { createClientRulesWriter } from './btGuardClientRules'
import { webConfigListDeps } from './webConfigList'

export const { upsertClientRule, removeClientRule, moveClientRule } = createClientRulesWriter(webConfigListDeps)
