// 任务链路标签 → 文案（Auto 路由、站点规则、全局 / 任务级代理与 BT 会话出口）；未知值原样返回。

import type { TFunction } from '../i18n/types'

const EXACT_KEYS: Readonly<Record<string, string>> = {
  'rule:direct': 'taskRouteRuleDirect',
  'rule:system': 'taskRouteRuleSystem',
  'rule:manual': 'taskRouteRuleManual',
  'rule:custom': 'taskRouteRuleCustom',
  'global:direct': 'taskRouteGlobalDirect',
  'global:bypass': 'taskRouteGlobalBypass',
  'global:manual': 'taskRouteGlobalManual',
  'global:system': 'taskRouteGlobalSystem',
  'global:pac': 'taskRouteGlobalPac',
  'task:proxy': 'taskRouteTaskProxy',
  'task:direct': 'taskRouteTaskDirect',
  'protocol:direct': 'taskRouteProtocolDirect',
  'protocol:proxy': 'taskRouteProtocolProxy',
}

const BT_KEYS: Readonly<Record<string, string>> = {
  'bt:direct': 'taskRouteBtDirect',
  'bt:trackers:manual': 'taskRouteBtTrackersManual',
  'bt:trackers:system': 'taskRouteBtTrackersSystem',
  'bt:all:manual': 'taskRouteBtAllManual',
  'bt:all:system': 'taskRouteBtAllSystem',
}

const BASE_KEYS: Readonly<Record<string, string>> = {
  direct: 'taskRouteDirect',
  'direct:sampled': 'taskRouteDirectSampled',
  'direct:pinned': 'taskRouteDirectPinned',
  'direct:failover': 'taskRouteDirectFailover',
  'proxy:cached': 'taskRouteProxyCached',
  'proxy:sampled': 'taskRouteProxySampled',
  'proxy:failover': 'taskRouteProxyFailover',
}

/** BT 会话的出口；其他出口为 `null`。 */
export function btRouteLabel(t: TFunction, route: string): string | null {
  const key = BT_KEYS[route]
  return key ? t(key) : null
}

/** BT 会话以外的出口；BT 会话的为 `null`。移动端的商店版不含 BT，公共页面只用这一个。 */
export function transferRouteLabel(t: TFunction, route: string): string | null {
  if (route.startsWith('bt:')) return null
  // 整串精确匹配必须先于后缀拆分，否则 `rule:system` 会被误拆。
  const exactKey = EXACT_KEYS[route]
  if (exactKey) return t(exactKey)
  let base = route
  let via: string | null = null
  if (route.endsWith(':system')) {
    base = route.slice(0, -':system'.length)
    via = t('taskRouteViaSystem')
  } else if (route.endsWith(':manual')) {
    base = route.slice(0, -':manual'.length)
    via = t('taskRouteViaManual')
  }
  const key = BASE_KEYS[base]
  const label = key ? t(key) : route
  return via === null ? label : `${label} · ${via}`
}

export function routeLabel(t: TFunction, route: string): string {
  return btRouteLabel(t, route) ?? transferRouteLabel(t, route) ?? route
}
