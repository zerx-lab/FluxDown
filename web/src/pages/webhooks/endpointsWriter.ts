// Webhook 端点的 Web 写入器（全页共用一个，写入串行化）。

import { webConfigListDeps } from '../../lib/webConfigList'
import { createEndpointsWriter } from './endpoints'

export const { upsertEndpoint, setEndpointEnabled, removeEndpoint } = createEndpointsWriter(webConfigListDeps)
