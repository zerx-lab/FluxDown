// 成员键与 `native/protocol/src/sync_collections.rs` 对齐：常量逐字核对，向量由
// `echo -n alice@bili | shasum -a 256`（前 24 位十六进制）得出，与 Rust `member_key` 同一算法。
import { describe, expect, test } from 'bun:test'
import {
  COLLECTION_SCOPES,
  MEMBER_SEGMENT_LEN,
  PLUGINS_SCOPE,
  PLUGIN_SETTINGS_SCOPE,
  RSS_SOURCES_SCOPE,
  WEBHOOK_ENDPOINTS_SCOPE,
  collectionScopeOf,
  syncMemberKey,
} from './syncMember'

// tsconfig 未引入 Bun 类型，仅声明测试用到的最小接口。
declare const Bun: { file(path: URL): { text(): Promise<string> } }

describe('syncMemberKey', () => {
  test('固定向量：sha256("alice@bili") 前 24 位', () => {
    expect(syncMemberKey(PLUGINS_SCOPE, 'alice@bili')).toBe('plugins.installed.289a396bc2e2a53be05e6296')
    expect(syncMemberKey(PLUGIN_SETTINGS_SCOPE, 'alice@bili')).toBe('plugins.settings.289a396bc2e2a53be05e6296')
    expect(syncMemberKey(RSS_SOURCES_SCOPE, 'alice@bili-x')).toBe('rss.sources.8df0a3ef8a1ab0e9aaecf115')
  })

  test('键段恒为 24 位小写十六进制，并能反查所属集合', () => {
    for (const scope of COLLECTION_SCOPES) {
      const key = syncMemberKey(scope, '作者@bilibili-插件')
      expect(/^[0-9a-f]{24}$/.test(key.slice(scope.length + 1))).toBe(true)
      expect(collectionScopeOf(key)).toBe(scope)
    }
    expect(collectionScopeOf('rss.sources')).toBeNull()
    expect(collectionScopeOf('rss.sources.xyz')).toBeNull()
    expect(collectionScopeOf('rss.sources.ABCDEFABCDEFABCDEFABCDEF')).toBeNull()
    expect(collectionScopeOf('download.default_segments')).toBeNull()
  })

  test('范围键与段长与 Rust 源文件一致', async () => {
    const source = await Bun.file(new URL('../../../native/protocol/src/sync_collections.rs', import.meta.url)).text()
    const constant = (name: string) => new RegExp(`pub const ${name}: &str = "([^"]+)";`).exec(source)?.[1]
    expect(constant('RSS_SOURCES_SCOPE')).toBe(RSS_SOURCES_SCOPE)
    expect(constant('WEBHOOK_ENDPOINTS_SCOPE')).toBe(WEBHOOK_ENDPOINTS_SCOPE)
    expect(constant('PLUGINS_SCOPE')).toBe(PLUGINS_SCOPE)
    expect(constant('PLUGIN_SETTINGS_SCOPE')).toBe(PLUGIN_SETTINGS_SCOPE)
    expect(Number(/const MEMBER_SEGMENT_LEN: usize = (\d+);/.exec(source)?.[1])).toBe(MEMBER_SEGMENT_LEN)
  })
})
