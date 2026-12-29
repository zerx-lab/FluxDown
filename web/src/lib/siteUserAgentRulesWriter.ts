// 站点 User-Agent 规则的 Web 写入器（全页共用一个，写入串行化）。

import { createSiteUserAgentRulesWriter } from './siteUserAgentRules'
import { webConfigListDeps } from './webConfigList'

export const editSiteUserAgentRules = createSiteUserAgentRulesWriter(webConfigListDeps)
