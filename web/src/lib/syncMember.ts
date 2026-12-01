// 云同步集合成员键（镜像 `native/protocol/src/sync_collections.rs::member_key`）：
// 成员 id（插件 identity `author@name`、RSS / 端点 id）含 `@` / `-` 等不满足云端键名规则的字符，
// 所以键段 = SHA-256(id) 的前 24 位小写十六进制。`syncMember.test.ts` 与 Rust 源文件核对常量与向量。

import { sha256Hex } from './sha256'

/** RSS 订阅集合范围键。 */
export const RSS_SOURCES_SCOPE = 'rss.sources'
/** Webhook 端点集合范围键。 */
export const WEBHOOK_ENDPOINTS_SCOPE = 'webhooks.endpoints'
/** 插件安装 + 启用集合范围键。 */
export const PLUGINS_SCOPE = 'plugins.installed'
/** 插件配置集合范围键（与安装分开开关）。 */
export const PLUGIN_SETTINGS_SCOPE = 'plugins.settings'

export const COLLECTION_SCOPES: readonly string[] = [
  RSS_SOURCES_SCOPE,
  WEBHOOK_ENDPOINTS_SCOPE,
  PLUGINS_SCOPE,
  PLUGIN_SETTINGS_SCOPE,
]

/** 成员键段长度（十六进制字符数）。 */
export const MEMBER_SEGMENT_LEN = 24

/** 集合成员 id → 同步键：`<范围键>.<sha256(id) 前 24 位十六进制>`。 */
export function syncMemberKey(scope: string, id: string): string {
  return `${scope}.${sha256Hex(id).slice(0, MEMBER_SEGMENT_LEN)}`
}

/** 同步键所属的集合范围键；不是集合成员键时为 `null`。 */
export function collectionScopeOf(key: string): string | null {
  for (const scope of COLLECTION_SCOPES) {
    if (!key.startsWith(`${scope}.`)) continue
    const segment = key.slice(scope.length + 1)
    if (segment.length === MEMBER_SEGMENT_LEN && /^[0-9a-f]+$/.test(segment)) return scope
  }
  return null
}
