import { describe, expect, test } from 'bun:test'
import { DAEMON_SYNC_KEYS, daemonSyncKey, normalizeDaemonValue, prefSyncKey, resolveDaemonOverlay, SYNCED_PREF_KEYS } from '../../../lib/settingsCatalog'

// tsconfig 未引入 Bun 类型，仅声明测试用到的最小接口。
declare const Bun: { file(path: URL): { text(): Promise<string> } }

// 镜像契约：native/protocol/src/settings.rs 的 SYNC_SETTING_SPECS。
async function readSyncSpecs(): Promise<{ prefs: Set<string>; daemon: Map<string, string> }> {
  const source = await Bun.file(new URL('../../../../../native/protocol/src/settings.rs', import.meta.url)).text()
  const start = source.indexOf('pub const SYNC_SETTING_SPECS')
  const block = source.slice(start, source.indexOf('\n];', start))
  const prefs = new Set<string>()
  const daemon = new Map<string, string>()
  for (const match of block.matchAll(/spec2?!\(\s*"([^"]+)"\s*,\s*(\w+)\s*(?:,\s*"([^"]+)"\s*)?(?:,\s*(?:true|false)\s*)?,?\s*\)/g)) {
    const [, key, owner, storage] = match
    // 集合范围键(rss.sources 等)不是偏好:成员镜像见 `lib/syncMember.ts`。
    if (key === undefined || owner === 'Collection') continue
    if (owner === 'Daemon' && storage !== undefined) daemon.set(storage, key)
    else prefs.add(key)
  }
  return { prefs, daemon }
}

describe('同步目录镜像', () => {
  test('SYNCED_PREF_KEYS 与 Rust 偏好/agent 所有的同步项一致（含 custom_categories）', async () => {
    const specs = await readSyncSpecs()
    expect([...SYNCED_PREF_KEYS].sort()).toEqual([...specs.prefs].sort())
  })

  test('DAEMON_SYNC_KEYS 与 Rust daemon 所有的同步项一致', async () => {
    const specs = await readSyncSpecs()
    expect(Object.fromEntries(specs.daemon)).toEqual({ ...DAEMON_SYNC_KEYS })
  })
})

test('仅空串可清空 BT 子文件规则，纯空白不能清空', () => {
  const key = 'bt_file_rule_policy'
  expect(normalizeDaemonValue(key, '')).toBe('')
  expect(normalizeDaemonValue(key, ' \t\n') instanceof Error).toBe(true)
  expect(normalizeDaemonValue(key, '\u0085') instanceof Error).toBe(true)
  expect(normalizeDaemonValue(key, '\u0085 {} \t')).toBe('{}')
  expect(normalizeDaemonValue(key, '\uFEFF')).toBe('\uFEFF')
})

describe('resolveDaemonOverlay', () => {
  test('无覆盖值返回 undefined', () => {
    expect(resolveDaemonOverlay(undefined, '1', '2')).toBeUndefined()
  })

  test('快照未动或已追上覆盖值时保留覆盖', () => {
    expect(resolveDaemonOverlay('5', '1', '1')).toBe('5')
    expect(resolveDaemonOverlay('5', '1', '5')).toBe('5')
    expect(resolveDaemonOverlay('5', '1', undefined)).toBe('5')
  })

  test('快照被外部改成第三个值时覆盖作废', () => {
    expect(resolveDaemonOverlay('5', '1', '9')).toBeUndefined()
  })
})

describe('设置行同步键', () => {
  test('daemon 配置键映射到目录键,目录外为 undefined', () => {
    expect(daemonSyncKey('proxy_mode')).toBe('proxy.mode')
    expect(daemonSyncKey('proxy_password')).toBeUndefined()
    expect(daemonSyncKey('no_such_key')).toBeUndefined()
  })

  test('偏好键本身就是目录键,目录外为 undefined', () => {
    expect(prefSyncKey('general.locale')).toBe('general.locale')
    expect(prefSyncKey('window.width')).toBeUndefined()
  })
})
