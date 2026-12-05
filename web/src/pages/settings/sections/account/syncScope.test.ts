import { describe, expect, test } from 'bun:test'
import type { SyncCollectionPolicyDto, SyncPendingDto, SyncScopeDto, SyncScopeItemDto } from '../../../../lib/rpc'
import { PLUGINS_SCOPE, RSS_SOURCES_SCOPE, WEBHOOK_ENDPOINTS_SCOPE, syncMemberKey } from '../../../../lib/syncMember'
import {
  KNOWN_GROUP_IDS,
  acceptParams,
  camelKey,
  canDeclareUrlNoCredentials,
  collectionPolicy,
  consentPending,
  credentialDrafts,
  credentialValues,
  fillFieldLabel,
  filterScope,
  findScopeItem,
  groupLabelKey,
  groupToggleRequest,
  groupToggleState,
  hasCredentialsToggle,
  hasSyncableSettings,
  hostDeviceName,
  humanizeKey,
  itemBadge,
  itemText,
  keyText,
  pendingActions,
  pinPlugins,
  pluginSyncKeys,
  pluginToggleView,
  prefillInputs,
  rowSyncItem,
  syncedMember,
  unavailableReasonKey,
} from './syncScope'

// tsconfig 未引入 Bun 类型，仅声明测试用到的最小接口。
declare const Bun: { file(path: URL): { text(): Promise<string>; json(): Promise<Record<string, string>> } }

const ROOT = '../../../../../../'

const item = (overrides: Partial<SyncScopeItemDto> & Pick<SyncScopeItemDto, 'key'>): SyncScopeItemDto => ({
  kind: 'setting',
  label: overrides.key,
  synced: true,
  defaultSynced: true,
  overridden: false,
  state: 'synced',
  ...overrides,
})

const translate = (key: string) => ({ syncScopeRss: '订阅 / RSS', btMseMode: 'MSE 模式', rssUrlLabel: '订阅链接', webhookFieldUrl: '推送地址' })[key] ?? key

describe('同步范围：协议与文案对齐', () => {
  test('组 id 与 Rust SyncGroup::id 一致', async () => {
    const source = await Bun.file(new URL(`${ROOT}native/protocol/src/settings.rs`, import.meta.url)).text()
    const body = /pub fn id\(self\) -> &'static str \{([\s\S]*?)\n    \}/.exec(source)?.[1] ?? ''
    const rust = [...body.matchAll(/=> "([^"]+)"/g)].map((match) => match[1] as string)
    expect(rust.length > 0).toBe(true)
    expect([...KNOWN_GROUP_IDS].sort()).toEqual([...rust].sort())
    expect(groupLabelKey('somethingNew')).toBe('syncScopeOther')
  })

  test('界面用到的 sync* 文案键在 en / zh 里都存在', async () => {
    const en = await Bun.file(new URL(`${ROOT}assets/i18n/en.json`, import.meta.url)).json()
    const zh = await Bun.file(new URL(`${ROOT}assets/i18n/zh.json`, import.meta.url)).json()
    const files = [
      'syncScope.ts',
      'SyncScopeDialog.tsx',
      'SyncPreferDialog.tsx',
      'SyncPendingDialog.tsx',
      'SyncBulkDialog.tsx',
      'SyncHistoryDialog.tsx',
      'CloudFeaturesCard.tsx',
    ].map((file) => Bun.file(new URL(file, import.meta.url)).text())
    const plugin = Bun.file(new URL('../extensions/PluginSyncToggles.tsx', import.meta.url)).text()
    const used = new Set<string>()
    for (const text of await Promise.all([...files, plugin])) {
      for (const match of text.matchAll(/['"`](sync[A-Z][A-Za-z]+)['"`]/g)) used.add(match[1] as string)
    }
    expect(used.size > 30).toBe(true)
    const missing = [...used].filter((key) => en[key] === undefined || zh[key] === undefined)
    expect(missing).toEqual([])
  })
})

describe('同步范围：组开关', () => {
  const items = [
    item({ key: 'bt.mse_mode' }),
    item({ key: 'bt.upload_slots', synced: false, state: 'local' }),
    item({ key: 'bt.utp_congestion', state: 'unsupported', reason: 'featureMissing' }),
  ]

  test('不可切换项不参与组状态；混合状态点击恢复同步且只提交真正变化的键', () => {
    expect(groupToggleState(items)).toBe('mixed')
    expect(groupToggleRequest(items)).toEqual({ keys: ['bt.upload_slots'], localOnly: false })
  })

  test('全部同步时点击整组转本设备专属；全本机时全部恢复同步', () => {
    const synced = [item({ key: 'a' }), item({ key: 'b' })]
    expect(groupToggleState(synced)).toBe('sync')
    expect(groupToggleRequest(synced)).toEqual({ keys: ['a', 'b'], localOnly: true })
    const local = [item({ key: 'a', synced: false, state: 'local' }), item({ key: 'b', synced: false, state: 'local' })]
    expect(groupToggleState(local)).toBe('local')
    expect(groupToggleRequest(local)).toEqual({ keys: ['a', 'b'], localOnly: false })
  })

  test('没有可切换项 = 无状态、无请求', () => {
    const none = [item({ key: 'a', state: 'unsyncable', reason: 'devMode' })]
    expect(groupToggleState(none)).toBeNull()
    expect(groupToggleRequest(none)).toBeNull()
    expect(groupToggleState([])).toBeNull()
  })
})

describe('同步范围：徽标与原因', () => {
  test('各状态的徽标与文案键', () => {
    expect(itemBadge(item({ key: 'a' }))).toBeNull()
    expect(itemBadge(item({ key: 'a', state: 'dirty' }))).toEqual({ tone: 'accent', labelKey: 'syncStateDirty' })
    // 设置项的「仅本机」由开关表达；成员 / 集合才叠徽标
    expect(itemBadge(item({ key: 'a', synced: false, state: 'local' }))).toBeNull()
    expect(itemBadge(item({ key: 'a', kind: 'member', synced: false, state: 'local' }))).toEqual({ tone: 'neutral', labelKey: 'syncStateLocal' })
    expect(itemBadge(item({ key: 'a', kind: 'member', state: 'pending', reason: 'credentials' }))).toEqual({ tone: 'warning', labelKey: 'syncPendingCredentials' })
    expect(itemBadge(item({ key: 'a', kind: 'member', state: 'pending', reason: 'consent' }))?.labelKey).toBe('syncPendingConsent')
    expect(itemBadge(item({ key: 'a', kind: 'member', state: 'pending', reason: 'needsPlugin' }))?.labelKey).toBe('syncPendingNeedsPlugin')
    expect(itemBadge(item({ key: 'a', state: 'tooLarge' }))?.labelKey).toBe('syncStateTooLarge')
  })

  test('不支持 / 无法同步的原因码', () => {
    expect(unavailableReasonKey({ state: 'unsyncable', reason: 'localPackage' })).toBe('syncReasonLocalPackage')
    expect(unavailableReasonKey({ state: 'unsyncable', reason: 'devMode' })).toBe('syncReasonDevMode')
    expect(unavailableReasonKey({ state: 'unsyncable' })).toBe('syncStateUnsyncable')
    expect(unavailableReasonKey({ state: 'unsupported', reason: 'needsAppUpdate' })).toBe('syncReasonNeedsAppUpdate')
    expect(unavailableReasonKey({ state: 'unsupported', reason: 'featureMissing' })).toBe('syncStateUnsupported')
    expect(unavailableReasonKey({ state: 'synced' })).toBeNull()
  })

  test('显示文案：成员原样（空名回退键）、集合按范围键、设置项按键查文案', () => {
    expect(itemText('rss.sources', 'collection', 'rss.sources', translate)).toBe('订阅 / RSS')
    expect(itemText('rss.sources.abc', 'member', '我的 订阅', translate)).toBe('我的 订阅')
    expect(itemText('rss.sources.abc', 'member', '', translate)).toBe('rss.sources.abc')
    expect(itemText('bt.mse_mode', 'setting', 'bt.mse_mode', translate)).toBe('MSE 模式')
    // 没有现成文案：取末段、下划线换空格、首字母大写
    expect(itemText('bt.unknown_thing', 'setting', 'bt.unknown_thing', translate)).toBe('Unknown thing')
    expect(camelKey('bt.enable_dht')).toBe('btEnableDht')
    expect(humanizeKey('bt.enable_dht')).toBe('Enable dht')
    // 批量变更 / 变更记录只有 (key, label)：成员键显示名称，其余按键查文案
    expect(keyText(pluginSyncKeys('alice@bili').install, '哔哩哔哩', translate)).toBe('哔哩哔哩')
    expect(keyText('bt.mse_mode', 'bt.mse_mode', translate)).toBe('MSE 模式')
  })

  test('缺省策略 = 自动加入 / 跟随删除 / RSS 自动下载 / 不同步凭据', () => {
    expect(collectionPolicy({})).toEqual({ incoming: 'auto', deletes: 'follow', rssAutoDownload: true, syncCredentials: false })
    expect(collectionPolicy({ policy: { incoming: 'ask', deletes: 'keep', rssAutoDownload: false, syncCredentials: true } })).toEqual({
      incoming: 'ask',
      deletes: 'keep',
      rssAutoDownload: false,
      syncCredentials: true,
    })
  })

  test('旧 agent 的策略缺 syncCredentials 字段 → false', () => {
    const legacy = { incoming: 'ask', deletes: 'keep', rssAutoDownload: false } as SyncCollectionPolicyDto
    expect(collectionPolicy({ policy: legacy }).syncCredentials).toBe(false)
  })

  test('凭据开关只属于 RSS / Webhook / 插件配置集合，不含插件安装', () => {
    expect(hasCredentialsToggle('rss.sources')).toBe(true)
    expect(hasCredentialsToggle('webhooks.endpoints')).toBe(true)
    expect(hasCredentialsToggle('plugins.settings')).toBe(true)
    expect(hasCredentialsToggle('plugins.installed')).toBe(false)
  })
})

describe('同步范围：搜索与查找', () => {
  const scope: SyncScopeDto = {
    groups: [
      { id: 'bt', items: [item({ key: 'bt.mse_mode' }), item({ key: 'bt.upload_slots' })] },
      {
        id: 'rss',
        items: [
          item({
            key: 'rss.sources',
            kind: 'collection',
            children: [item({ key: 'rss.sources.aaaaaaaaaaaaaaaaaaaaaaaa', kind: 'member', label: 'Nyaa 番剧' })],
          }),
        ],
      },
    ],
  }

  test('空查询原样返回；按显示文案 / 键 / 成员名命中', () => {
    expect(filterScope(scope.groups, '  ', translate)).toHaveLength(2)
    expect(filterScope(scope.groups, 'MSE', translate).map((group) => group.items.map((entry) => entry.key))).toEqual([['bt.mse_mode']])
    expect(filterScope(scope.groups, 'upload', translate)[0]?.items.map((entry) => entry.key)).toEqual(['bt.upload_slots'])
    const member = filterScope(scope.groups, 'nyaa', translate)
    expect(member).toHaveLength(1)
    expect(member[0]?.items[0]?.children?.map((entry) => entry.label)).toEqual(['Nyaa 番剧'])
    expect(filterScope(scope.groups, '不存在', translate)).toEqual([])
  })

  test('命中组名保留整组；按同步键深度查找', () => {
    const wholeGroup = filterScope(scope.groups, 'BitTorrent', (key) => (key === 'syncScopeBt' ? 'BitTorrent' : key))
    expect(wholeGroup.map((group) => group.id)).toEqual(['bt'])
    expect(wholeGroup[0]?.items).toHaveLength(2)
    expect(findScopeItem(scope, 'rss.sources.aaaaaaaaaaaaaaaaaaaaaaaa')?.label).toBe('Nyaa 番剧')
    expect(findScopeItem(scope, 'nope')).toBeUndefined()
    expect(findScopeItem(null, 'bt.mse_mode')).toBeUndefined()
  })
})

describe('同步范围：待处理动作', () => {
  test('每类待处理项的动作集合', () => {
    expect(pendingActions('credentials')).toEqual(['fill', 'dismiss'])
    expect(pendingActions('incoming')).toEqual(['accept', 'dismiss'])
    expect(pendingActions('bulkDelete')).toEqual(['follow', 'keep', 'restore'])
    expect(pendingActions('consent')).toEqual(['dismiss'])
    expect(pendingActions('needsPlugin')).toEqual(['dismiss'])
  })

  test('「地址不含凭据」只在 RSS 订阅缺 url 的补填表单里提供', () => {
    const rss = 'rss.sources.289a396bc2e2a53be05e6296'
    const missingUrl = ['cookies', 'url']
    expect(canDeclareUrlNoCredentials({ kind: 'credentials', key: rss, missingFields: missingUrl })).toBe(true)
    expect(canDeclareUrlNoCredentials({ kind: 'credentials', key: rss, missingFields: ['cookies'] })).toBe(false)
    expect(canDeclareUrlNoCredentials({ kind: 'credentials', key: rss })).toBe(false)
    expect(canDeclareUrlNoCredentials({ kind: 'credentials', key: 'webhooks.endpoints.289a396bc2e2a53be05e6296', missingFields: missingUrl })).toBe(false)
    expect(canDeclareUrlNoCredentials({ kind: 'credentials', key: 'plugins.settings.289a396bc2e2a53be05e6296', missingFields: missingUrl })).toBe(false)
    expect(canDeclareUrlNoCredentials({ kind: 'incoming', key: rss, missingFields: missingUrl })).toBe(false)
    expect(canDeclareUrlNoCredentials({ kind: 'needsPlugin', key: rss, missingFields: missingUrl })).toBe(false)
  })

  test('补填字段显示名：集合表单已有文案优先，其余由字段名推导', () => {
    const rss = 'rss.sources.289a396bc2e2a53be05e6296'
    const hook = 'webhooks.endpoints.289a396bc2e2a53be05e6296'
    expect(fillFieldLabel(rss, 'url', translate)).toBe('订阅链接')
    expect(fillFieldLabel(hook, 'url', translate)).toBe('推送地址')
    expect(fillFieldLabel(hook, 'sign_secret', (key) => key)).toBe('webhookFieldSign')
    expect(fillFieldLabel('plugins.settings.289a396bc2e2a53be05e6296', 'provider_config', translate)).toBe('Provider config')
    expect(fillFieldLabel(rss, 'proxy_url', translate)).toBe('Proxy url')
  })

  test('补填值：每个缺失字段非空；headers 为 JSON 对象文本时按对象提交', () => {
    expect(credentialValues(['cookies'], {})).toBeNull()
    expect(credentialValues(['cookies', 'url'], { cookies: 'a=b', url: '  ' })).toBeNull()
    expect(credentialValues(['cookies', 'url'], { cookies: ' a=b ', url: 'https://x.example/rss?k=1' })).toEqual({
      cookies: 'a=b',
      url: 'https://x.example/rss?k=1',
    })
    expect(credentialValues(['headers'], { headers: '{"Authorization":"Bearer x"}' })).toEqual({ headers: { Authorization: 'Bearer x' } })
    expect(credentialValues(['headers'], { headers: 'not json' })).toEqual({ headers: 'not json' })
    expect(credentialValues(['headers'], { headers: '[1]' })).toEqual({ headers: '[1]' })
  })

  test('acceptPending 参数：批量删除带 action，补填带 values，其余只带 id', () => {
    expect(acceptParams({ id: 'p1' }, 'follow')).toEqual({ id: 'p1', action: 'follow' })
    // 「地址不含凭据」仍须带补填值（缺失字段含 url），与 action 同发
    expect(acceptParams({ id: 'p1' }, 'urlHasNoCredentials', { url: 'https://x.example/rss' })).toEqual({
      id: 'p1',
      values: { url: 'https://x.example/rss' },
      action: 'urlHasNoCredentials',
    })
    expect(acceptParams({ id: 'p1' }, 'restore')).toEqual({ id: 'p1', action: 'restore' })
    expect(acceptParams({ id: 'p1' }, 'fill', { cookies: 'a=b' })).toEqual({ id: 'p1', values: { cookies: 'a=b' } })
    expect(acceptParams({ id: 'p1' }, 'accept')).toEqual({ id: 'p1' })
  })
})

describe('同步范围：插件开关', () => {
  test('成员键：scope + "." + sha256(identity) 前 24 位十六进制', () => {
    expect(pluginSyncKeys('alice@bili')).toEqual({
      install: 'plugins.installed.289a396bc2e2a53be05e6296',
      settings: 'plugins.settings.289a396bc2e2a53be05e6296',
    })
  })

  const keys = pluginSyncKeys('alice@bili')
  const scope: SyncScopeDto = {
    groups: [
      {
        id: 'plugins',
        items: [
          item({ key: 'plugins.installed', kind: 'collection', synced: false, state: 'local', children: [item({ key: keys.install, kind: 'member', synced: true })] }),
          item({ key: 'plugins.settings', kind: 'collection', synced: true }),
        ],
      },
    ],
  }

  test('本机包 / 开发模式没有云端成员，直接给出原因', () => {
    expect(pluginToggleView('local', scope, keys.install, 'plugins.installed')).toEqual({ checked: false, blockedKey: 'syncReasonLocalPackage', loading: false })
    expect(pluginToggleView('dev', scope, keys.install, 'plugins.installed').blockedKey).toBe('syncReasonDevMode')
  })

  test('读成员项；成员未出现时回退集合范围项；范围树未载入时为加载态', () => {
    expect(pluginToggleView('market', scope, keys.install, 'plugins.installed')).toEqual({ checked: true, blockedKey: null, loading: false })
    expect(pluginToggleView('market', scope, keys.settings, 'plugins.settings')).toEqual({ checked: true, blockedKey: null, loading: false })
    expect(pluginToggleView('market', null, keys.install, 'plugins.installed').loading).toBe(true)
    expect(pluginToggleView('market', { groups: [] }, keys.install, 'plugins.installed').blockedKey).toBe('syncStateUnsupported')
  })

  test('成员状态为无法同步 / 不支持时不可切换', () => {
    const blocked: SyncScopeDto = {
      groups: [{ id: 'plugins', items: [item({ key: keys.install, kind: 'member', synced: false, state: 'unsyncable', reason: 'localPackage' })] }],
    }
    expect(pluginToggleView('legacy', blocked, keys.install, 'plugins.installed')).toEqual({ checked: false, blockedKey: 'syncReasonLocalPackage', loading: false })
  })

  test('只有带可同步设置项（sync !== false）的插件才显示配置开关', () => {
    expect(hasSyncableSettings([])).toBe(false)
    expect(hasSyncableSettings([{ sync: false }, { sync: false }])).toBe(false)
    expect(hasSyncableSettings([{ sync: false }, {}])).toBe(true)
    expect(hasSyncableSettings([{ sync: true }])).toBe(true)
  })
})

describe('同步范围：行内呈现', () => {
  const pendingItem = (overrides: Partial<SyncPendingDto> & Pick<SyncPendingDto, 'id' | 'kind' | 'key'>): SyncPendingDto => ({
    label: overrides.key,
    missingFields: [],
    ...overrides,
  })

  test('设置行云标记：目录内且可切换的设置项才有；成员 / 不支持 / 目录外没有', () => {
    const scope: SyncScopeDto = {
      groups: [
        {
          id: 'bt',
          items: [
            item({ key: 'bt.mse_mode' }),
            item({ key: 'bt.upload_slots', state: 'unsupported', synced: false }),
            item({ key: RSS_SOURCES_SCOPE, kind: 'collection' }),
          ],
        },
      ],
    }
    expect(rowSyncItem(scope, 'bt.mse_mode')?.key).toBe('bt.mse_mode')
    expect(rowSyncItem(scope, 'bt.upload_slots')).toBeNull()
    expect(rowSyncItem(scope, RSS_SOURCES_SCOPE)).toBeNull()
    expect(rowSyncItem(scope, 'bt.nope')).toBeNull()
    expect(rowSyncItem(scope, undefined)).toBeNull()
    expect(rowSyncItem(null, 'bt.mse_mode')).toBeNull()
  })

  test('订阅 / 端点「已同步」徽标：成员键由本机 id 算出，只认同步中且无异常的成员', () => {
    const key = syncMemberKey(RSS_SOURCES_SCOPE, 'src-1')
    const scope = (overrides: Partial<SyncScopeItemDto>): SyncScopeDto => ({
      groups: [{ id: 'rss', items: [item({ key: RSS_SOURCES_SCOPE, kind: 'collection', children: [item({ key, kind: 'member', lastDevice: 'PC', ...overrides })] })] }],
    })
    expect(syncedMember(scope({}), RSS_SOURCES_SCOPE, 'src-1')?.lastDevice).toBe('PC')
    expect(syncedMember(scope({ state: 'dirty' }), RSS_SOURCES_SCOPE, 'src-1')).not.toBeNull()
    expect(syncedMember(scope({ synced: false, state: 'local' }), RSS_SOURCES_SCOPE, 'src-1')).toBeNull()
    expect(syncedMember(scope({ state: 'pending' }), RSS_SOURCES_SCOPE, 'src-1')).toBeNull()
    expect(syncedMember(scope({}), RSS_SOURCES_SCOPE, 'other')).toBeNull()
    expect(syncedMember(scope({}), WEBHOOK_ENDPOINTS_SCOPE, 'src-1')).toBeNull()
    expect(syncedMember(null, RSS_SOURCES_SCOPE, 'src-1')).toBeNull()
  })

  test('草稿占位行：只取同一集合下的 credentials 待处理项', () => {
    const rss = syncMemberKey(RSS_SOURCES_SCOPE, 'a')
    const hook = syncMemberKey(WEBHOOK_ENDPOINTS_SCOPE, 'b')
    const pending = [
      pendingItem({ id: '1', kind: 'credentials', key: rss }),
      pendingItem({ id: '2', kind: 'credentials', key: hook }),
      pendingItem({ id: '3', kind: 'incoming', key: rss }),
    ]
    expect(credentialDrafts(pending, RSS_SOURCES_SCOPE).map((entry) => entry.id)).toEqual(['1'])
    expect(credentialDrafts(pending, WEBHOOK_ENDPOINTS_SCOPE).map((entry) => entry.id)).toEqual(['2'])
    expect(credentialDrafts(null, RSS_SOURCES_SCOPE)).toEqual([])
  })

  test('补填表单预填：共享字段里已有的非空字符串值', () => {
    expect(prefillInputs(['url', 'cookies'], { url: 'https://x/rss', name: 'n' })).toEqual({ url: 'https://x/rss' })
    expect(prefillInputs(['url'], { url: '' })).toEqual({})
    expect(prefillInputs(['url'], null)).toEqual({})
    expect(prefillInputs(['url'], undefined)).toEqual({})
    expect(prefillInputs(['url'], ['url'])).toEqual({})
  })

  test('插件页：待授权的同步插件计数、置顶与稳定顺序', () => {
    const pending = [
      pendingItem({ id: '1', kind: 'consent', key: syncMemberKey(PLUGINS_SCOPE, 'bob@two') }),
      pendingItem({ id: '2', kind: 'consent', key: syncMemberKey(PLUGINS_SCOPE, 'carol@absent') }),
      pendingItem({ id: '3', kind: 'incoming', key: syncMemberKey(PLUGINS_SCOPE, 'alice@one') }),
    ]
    const result = consentPending(pending, ['alice@one', 'bob@two', 'dave@three'])
    expect(result.count).toBe(2)
    expect([...result.identities]).toEqual(['bob@two'])
    const plugins = [{ identity: 'alice@one' }, { identity: 'bob@two' }, { identity: 'dave@three' }]
    expect(pinPlugins(plugins, result.identities).map((plugin) => plugin.identity)).toEqual(['bob@two', 'alice@one', 'dave@three'])
    expect(pinPlugins(plugins, new Set())).toBe(plugins)
    expect(consentPending(null, ['alice@one'])).toEqual({ count: 0, identities: new Set() })
  })

  test('同步页主机名：isCurrent 的设备名，空白 / 缺失为 null', () => {
    expect(hostDeviceName([{ name: 'Phone', isCurrent: false }, { name: ' NAS ', isCurrent: true }])).toBe('NAS')
    expect(hostDeviceName([{ name: 'Phone', isCurrent: false }])).toBeNull()
    expect(hostDeviceName([{ name: '  ', isCurrent: true }])).toBeNull()
    expect(hostDeviceName([])).toBeNull()
  })
})
