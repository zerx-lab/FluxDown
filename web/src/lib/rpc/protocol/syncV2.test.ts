// 云同步 v2 协议镜像：方法名与 method.rs 逐字一致，DTO 字段 / 枚举变体与 Rust 源码同名（camelCase wire）。
import { describe, expect, test } from 'bun:test'
import { METHOD } from './method'

// tsconfig 未引入 Bun 类型，仅声明测试用到的最小接口。
declare const Bun: { file(path: URL): { text(): Promise<string> } }

const rust = (relative: string) => Bun.file(new URL(`../../../../../native/protocol/src/${relative}`, import.meta.url)).text()
const ts = (relative: string) => Bun.file(new URL(relative, import.meta.url)).text()

const camel = (name: string) => name.replace(/_([a-z0-9])/g, (_, letter: string) => letter.toUpperCase())
const lowerFirst = (name: string) => name.charAt(0).toLowerCase() + name.slice(1)

/** Rust `pub struct Name { pub field: T, … }` 的 wire 字段名（serde camelCase）。 */
function rustFields(source: string, name: string): string[] {
  const body = new RegExp(`pub struct ${name} \\{([\\s\\S]*?)\\n\\}`).exec(source)?.[1]
  expect(body === undefined).toBe(false)
  return [...(body as string).matchAll(/^ {4}pub (\w+):/gm)].map((match) => camel(match[1] as string))
}

/** TS `export interface Name { field?: T; … }` 顶层字段名。 */
function tsFields(source: string, name: string): string[] {
  const body = new RegExp(`export interface ${name} \\{([\\s\\S]*?)\\n\\}`).exec(source)?.[1]
  expect(body === undefined).toBe(false)
  return [...(body as string).matchAll(/^ {2}(\w+)\??:/gm)].map((match) => match[1] as string)
}

/** Rust 单元变体枚举 `pub enum Name { A, B }` 的 wire 值（serde camelCase）。 */
function rustVariants(source: string, name: string): string[] {
  const body = new RegExp(`pub enum ${name} \\{([\\s\\S]*?)\\n\\}`).exec(source)?.[1]
  expect(body === undefined).toBe(false)
  return [...(body as string).matchAll(/^ {4}([A-Z]\w*),/gm)].map((match) => lowerFirst(match[1] as string))
}

/** TS 字符串字面量联合 `export type Name = 'a' | 'b'`。 */
function tsUnion(source: string, name: string): string[] {
  const body = new RegExp(`export type ${name} =([\\s\\S]*?);`).exec(source)?.[1]
  expect(body === undefined).toBe(false)
  return [...(body as string).matchAll(/'(\w+)'/g)].map((match) => match[1] as string)
}

const sorted = (values: string[]) => [...values].sort()

const SYNC_METHODS = [
  'AGENT_SYNC_ACK_GENERATION',
  'AGENT_SYNC_SCOPE',
  'AGENT_SYNC_SET_COLLECTION_POLICY',
  'AGENT_SYNC_PENDING',
  'AGENT_SYNC_ACCEPT_PENDING',
  'AGENT_SYNC_DISMISS_PENDING',
  'AGENT_SYNC_OVERWRITE_CLOUD',
  'AGENT_SYNC_RESTORE_FROM_CLOUD',
  'AGENT_SYNC_HISTORY',
  'AGENT_SYNC_REVERT',
  'DAEMON_PLUGIN_REMOVALS',
] as const

describe('云同步 v2 协议镜像与 Rust 对齐', () => {
  test('方法常量与 method.rs 逐字一致，且都在 ALL_METHODS 里', async () => {
    const source = await rust('method.rs')
    const all = /pub const ALL_METHODS: &\[&str\] = &\[([\s\S]*?)\];/.exec(source)?.[1] ?? ''
    for (const name of SYNC_METHODS) {
      const wire = new RegExp(`pub const ${name}: &str = "([^"]+)"`).exec(source)?.[1]
      expect(wire === undefined).toBe(false)
      expect(METHOD[name]).toBe(wire as string)
      expect(all.includes(name)).toBe(true)
    }
  })

  test('agent.rs DTO 字段与 agent.ts 同名', async () => {
    const rs = await rust('agent.rs')
    const mirror = await ts('./agent.ts')
    for (const name of [
      'SyncScopeDto',
      'SyncScopeGroupDto',
      'SyncScopeItemDto',
      'SyncCollectionPolicyDto',
      'SyncPendingDto',
      'SyncBulkPlanDto',
      'SyncBulkChangeDto',
      'SyncHistoryEntryDto',
    ]) {
      expect(sorted(tsFields(mirror, name))).toEqual(sorted(rustFields(rs, name)))
    }
    // SyncStatusDto 在 TS 侧还镜像更早的字段：新增字段必须都在
    for (const field of ['pendingGeneration', 'pendingCount']) {
      expect(tsFields(mirror, 'SyncStatusDto').includes(field)).toBe(true)
      expect(rustFields(rs, 'SyncStatusDto').includes(field)).toBe(true)
    }
  })

  test('agent.rs 枚举变体与 agent.ts 联合同名', async () => {
    const rs = await rust('agent.rs')
    const mirror = await ts('./agent.ts')
    const pairs: [string, string][] = [
      ['SyncScopeItemKind', 'SyncScopeItemKind'],
      ['SyncScopeItemState', 'SyncScopeItemState'],
      ['SyncPendingKind', 'SyncPendingKind'],
      ['SyncIncoming', 'SyncIncoming'],
      ['SyncDeletes', 'SyncDeletes'],
    ]
    for (const [rustName, tsName] of pairs) {
      expect(sorted(tsUnion(mirror, tsName))).toEqual(sorted(rustVariants(rs, rustName)))
    }
  })

  test('params 与 agent.rs 参数结构同名', async () => {
    const rs = await rust('agent.rs')
    const mirror = await ts('./params.ts')
    for (const name of ['SyncCollectionPolicyParams', 'SyncPendingIdParams', 'SyncAcceptPendingParams', 'SyncBulkParams', 'SyncHistoryRevertParams', 'SyncLocalOnlyParams']) {
      expect(sorted(tsFields(mirror, name))).toEqual(sorted(rustFields(rs, name)))
    }
    expect(sorted(tsUnion(mirror, 'SyncPrefer'))).toEqual(sorted(rustVariants(rs, 'SyncPrefer')))
  })

  test('daemon.rs 插件同步 DTO 与 plugin.ts 同名', async () => {
    const rs = await rust('daemon.rs')
    const mirror = await ts('./plugin.ts')
    for (const name of ['PluginRemovalsDto', 'PluginSettingsUpdateResultDto', 'PluginSettingRejectionDto']) {
      expect(sorted(tsFields(mirror, name))).toEqual(sorted(rustFields(rs, name)))
    }
    expect(tsFields(mirror, 'PluginDto').includes('origin')).toBe(true)
    expect(rustFields(rs, 'PluginDto').includes('origin')).toBe(true)
    expect(tsFields(mirror, 'SettingFieldDto').includes('sync')).toBe(true)
    expect(rustFields(rs, 'SettingFieldDto').includes('sync')).toBe(true)
    // origin 取值与 PluginDto 文档注释一致
    expect(sorted(tsUnion(mirror, 'PluginOrigin'))).toEqual(['dev', 'legacy', 'local', 'market', 'private'])
  })
})
