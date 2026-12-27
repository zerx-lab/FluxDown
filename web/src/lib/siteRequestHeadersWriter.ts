// 站点请求头规则的 Web 写入器（全页共用一个，写入串行化）。

import { createSiteRequestHeadersWriter } from './siteRequestHeaders'
import { webConfigListDeps } from './webConfigList'

export const patchSiteRequestHeaders = createSiteRequestHeadersWriter(webConfigListDeps)
