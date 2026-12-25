// 云同步范围树的纯逻辑：渲染数据全部来自 `agent.sync.scope`（组 → 项 → 成员），这里只做
// 派生（组三态、切换参数、状态徽标、待处理动作、搜索过滤、插件成员键）。Rust 侧事实源：
// `native/protocol/src/{agent,settings,sync_collections}.rs`；`syncScope.test.ts` 核对组 id 与文案键。

import type {
  JsonValue,
  SyncAcceptPendingParams,
  SyncBulkAction,
  SyncBulkDeleteAction,
  SyncCollectionPolicyDto,
  SyncHistoryChange,
  SyncPendingDto,
  SyncPendingKind,
  SyncScopeDto,
  SyncScopeGroupDto,
  SyncScopeItemDto,
} from '../../../../lib/rpc/protocol'
import { PLUGINS_SCOPE, PLUGIN_SETTINGS_SCOPE, RSS_SOURCES_SCOPE, WEBHOOK_ENDPOINTS_SCOPE, collectionScopeOf, syncMemberKey } from '../../../../lib/syncMember'

/** 组 id（`SyncGroup::id`）→ 组标题文案键；未知组（新 agent 新增）回退「其他设置」。 */
const GROUP_LABEL_KEYS: Readonly<Record<string, string>> = {
  appearance: 'syncScopeAppearance',
  general: 'syncScopeGeneral',
  ui: 'syncScopeUi',
  download: 'syncScopeDownload',
  notify: 'syncScopeNotify',
  proxy: 'syncScopeProxy',
  bt: 'syncScopeBt',
  btGuard: 'syncScopeBtGuard',
  ed2k: 'syncScopeEd2k',
  categories: 'syncScopeCategories',
  rss: 'syncScopeRss',
  webhooks: 'syncScopeWebhooks',
  plugins: 'syncScopePlugins',
}

export const KNOWN_GROUP_IDS: readonly string[] = Object.keys(GROUP_LABEL_KEYS)

export function groupLabelKey(groupId: string): string {
  return GROUP_LABEL_KEYS[groupId] ?? 'syncScopeOther'
}

/** 集合范围键 → 文案键。 */
const COLLECTION_LABEL_KEYS: Readonly<Record<string, string>> = {
  [RSS_SOURCES_SCOPE]: 'syncScopeRss',
  [WEBHOOK_ENDPOINTS_SCOPE]: 'syncScopeWebhooks',
  [PLUGINS_SCOPE]: 'syncScopePlugins',
  [PLUGIN_SETTINGS_SCOPE]: 'syncPluginSyncSettings',
}

/** 同步键 → 设置页现有文案键的约定写法：`bt.enable_dht` → `btEnableDht`（同 GPUI `camel_key`）。 */
export function camelKey(key: string): string {
  return key
    .split(/[._]/)
    .filter((part) => part !== '')
    .map((part, index) => (index === 0 ? part : part.charAt(0).toUpperCase() + part.slice(1)))
    .join('')
}

/** 字段名 / 键的可读兜底：下划线换空格，首字母大写（`sign_secret` → `Sign secret`）。 */
export function humanizeField(name: string): string {
  const spaced = name.replaceAll('_', ' ')
  return spaced.charAt(0).toUpperCase() + spaced.slice(1)
}

/** 没有现成文案的同步键：取末段再人性化（`bt.enable_dht` → `Enable dht`）。 */
export function humanizeKey(key: string): string {
  const label = humanizeField(key.slice(key.lastIndexOf('.') + 1))
  return label === '' ? key : label
}

/**
 * 项的显示文案：成员 = agent 给的显示名（订阅名 / 插件名，原样显示；空名回退键）；集合 = 范围键对应文案；
 * 设置项 = 设置页现有文案键（同步键的驼峰写法，如 `bt.mse_mode` → `btMseMode`），没有译文时回退可读推导文案。
 */
export function itemText(key: string, kind: SyncScopeItemDto['kind'], label: string, translate: (key: string) => string): string {
  if (kind === 'member') return label === '' ? key : label
  const collectionKey = COLLECTION_LABEL_KEYS[key]
  if (collectionKey !== undefined) return translate(collectionKey)
  const source = label === '' ? key : label
  const camel = camelKey(source)
  const text = translate(camel)
  return text === camel ? humanizeKey(source) : text
}

/** 批量变更 / 变更记录里的 `(key, label)`：集合成员键显示名称，其余按键查文案。 */
export function keyText(key: string, label: string, translate: (key: string) => string): string {
  return itemText(key, collectionScopeOf(key) === null ? 'setting' : 'member', label, translate)
}

// ── 开关 ──

/** 此设备不支持 / 无法同步的项不可切换。 */
export function isSwitchable(item: SyncScopeItemDto): boolean {
  return item.state !== 'unsupported' && item.state !== 'unsyncable'
}

export type SyncGroupToggle = 'sync' | 'local' | 'mixed'

/** 组顶层项（设置键 + 集合范围键）的整体状态；没有可切换项 = `null`。 */
export function groupToggleState(items: readonly SyncScopeItemDto[]): SyncGroupToggle | null {
  const switchable = items.filter(isSwitchable)
  if (switchable.length === 0) return null
  const synced = switchable.filter((item) => item.synced).length
  if (synced === switchable.length) return 'sync'
  return synced === 0 ? 'local' : 'mixed'
}

export interface ToggleRequest {
  keys: string[]
  /** true = 改为本设备专属；false = 恢复同步（需先问以哪一侧为准）。 */
  localOnly: boolean
}

/**
 * 点击组开关后的切换请求：全部同步时整组转本设备专属；其余（本机专属 / 混合）把还没同步的项恢复同步。
 * 只提交真正变化的键。
 */
export function groupToggleRequest(items: readonly SyncScopeItemDto[]): ToggleRequest | null {
  const state = groupToggleState(items)
  if (state === null) return null
  const switchable = items.filter(isSwitchable)
  if (state === 'sync') return { keys: switchable.map((item) => item.key), localOnly: true }
  return { keys: switchable.filter((item) => !item.synced).map((item) => item.key), localOnly: false }
}

// ── 状态徽标 ──

export type SyncBadgeTone = 'neutral' | 'accent' | 'warning'

export interface SyncBadge {
  tone: SyncBadgeTone
  labelKey: string
}

/** 分组三态 → 导航 / 详情头上的状态徽标（与 GPUI `toggle_badge` 一致）。 */
export const GROUP_STATE_BADGES: Readonly<Record<SyncGroupToggle, SyncBadge>> = {
  sync: { tone: 'accent', labelKey: 'syncScopeStateOn' },
  mixed: { tone: 'warning', labelKey: 'syncScopeMixed' },
  local: { tone: 'neutral', labelKey: 'syncStateLocal' },
}

export interface SyncScopeSummary {
  sync: number
  mixed: number
  local: number
}

/** 范围树按组汇总的组数：全部同步 / 部分同步 / 仅本机；没有可切换项的组不计。 */
export function scopeSummary(groups: readonly SyncScopeGroupDto[]): SyncScopeSummary {
  const summary: SyncScopeSummary = { sync: 0, mixed: 0, local: 0 }
  for (const group of groups) {
    const state = groupToggleState(group.items)
    if (state !== null) summary[state] += 1
  }
  return summary
}

const PENDING_REASON_KEYS: Readonly<Record<string, string>> = {
  credentials: 'syncPendingCredentials',
  consent: 'syncPendingConsent',
  needsPlugin: 'syncPendingNeedsPlugin',
}

/** 不可用状态（不支持 / 无法同步）的原因文案键。 */
export function unavailableReasonKey(item: Pick<SyncScopeItemDto, 'state' | 'reason'>): string | null {
  if (item.state === 'unsyncable') {
    if (item.reason === 'localPackage') return 'syncReasonLocalPackage'
    if (item.reason === 'devMode') return 'syncReasonDevMode'
    return 'syncStateUnsyncable'
  }
  if (item.state === 'unsupported') return item.reason === 'needsAppUpdate' ? 'syncReasonNeedsAppUpdate' : 'syncStateUnsupported'
  return null
}

/** 状态徽标；已同步（无需提示）为 `null`。设置项的「仅本机」由开关本身表达，不再叠徽标。 */
export function itemBadge(item: SyncScopeItemDto): SyncBadge | null {
  if (item.state !== 'pending') return settledBadge(item)
  return { tone: 'warning', labelKey: PENDING_REASON_KEYS[item.reason ?? ''] ?? 'syncPendingTitle' }
}

/** 待处理以外的状态徽标；待处理的为 `null`，移动端按自己能做的说明原因。 */
export function settledBadge(item: SyncScopeItemDto): SyncBadge | null {
  switch (item.state) {
    case 'synced':
    case 'pending':
      return null
    case 'dirty':
      return { tone: 'accent', labelKey: 'syncStateDirty' }
    case 'local':
      return item.kind === 'setting' ? null : { tone: 'neutral', labelKey: 'syncStateLocal' }
    case 'tooLarge':
      return { tone: 'warning', labelKey: 'syncStateTooLarge' }
    case 'unsupported':
    case 'unsyncable':
      return { tone: 'neutral', labelKey: unavailableReasonKey(item) ?? 'syncStateUnsyncable' }
  }
}

// ── 集合策略 ──

export const DEFAULT_COLLECTION_POLICY: SyncCollectionPolicyDto = { incoming: 'auto', deletes: 'follow', rssAutoDownload: true, syncCredentials: false }

/** 带「同时同步凭据」开关的集合（`plugins.installed` 不含凭据，不显示）。 */
const CREDENTIAL_COLLECTIONS: readonly string[] = [RSS_SOURCES_SCOPE, WEBHOOK_ENDPOINTS_SCOPE, PLUGIN_SETTINGS_SCOPE]

export function hasCredentialsToggle(collectionKey: string): boolean {
  return CREDENTIAL_COLLECTIONS.includes(collectionKey)
}

/** agent 缺省 `policy` = 默认策略。 */
export function collectionPolicy(item: Pick<SyncScopeItemDto, 'policy'>): SyncCollectionPolicyDto {
  return { ...DEFAULT_COLLECTION_POLICY, ...item.policy }
}

// ── 搜索 ──

/** 按显示文案 / 键 / 成员名过滤；命中组名保留整组，命中集合保留其全部成员。空查询原样返回。 */
export function filterScope(
  groups: readonly SyncScopeGroupDto[],
  query: string,
  translate: (key: string) => string,
): SyncScopeGroupDto[] {
  const needle = query.trim().toLowerCase()
  if (needle === '') return [...groups]
  const hit = (text: string) => text.toLowerCase().includes(needle)
  const itemHit = (item: SyncScopeItemDto) => hit(itemText(item.key, item.kind, item.label, translate)) || hit(item.key)
  const keep = (item: SyncScopeItemDto): SyncScopeItemDto | null => {
    if (itemHit(item)) return item
    const children = (item.children ?? []).map(keep).filter((child): child is SyncScopeItemDto => child !== null)
    return children.length > 0 ? { ...item, children } : null
  }
  const result: SyncScopeGroupDto[] = []
  for (const group of groups) {
    if (hit(translate(groupLabelKey(group.id)))) {
      result.push(group)
      continue
    }
    const items = group.items.map(keep).filter((item): item is SyncScopeItemDto => item !== null)
    if (items.length > 0) result.push({ ...group, items })
  }
  return result
}

const SCOPE_INDEX = new WeakMap<SyncScopeDto, ReadonlyMap<string, SyncScopeItemDto>>()

/** 同步键 → 项（整棵树，含成员）；按范围树引用缓存，设置行 / 成员行反复查询不重复遍历。 */
export function scopeItemIndex(scope: SyncScopeDto): ReadonlyMap<string, SyncScopeItemDto> {
  const cached = SCOPE_INDEX.get(scope)
  if (cached) return cached
  const index = new Map<string, SyncScopeItemDto>()
  const walk = (items: readonly SyncScopeItemDto[]) => {
    for (const item of items) {
      if (!index.has(item.key)) index.set(item.key, item)
      walk(item.children ?? [])
    }
  }
  for (const group of scope.groups) walk(group.items)
  SCOPE_INDEX.set(scope, index)
  return index
}

/** 按同步键在整棵树里找项。 */
export function findScopeItem(scope: SyncScopeDto | null, key: string): SyncScopeItemDto | undefined {
  return scope === null ? undefined : scopeItemIndex(scope).get(key)
}

// ── 待处理 ──

export const PENDING_LABEL_KEYS: Readonly<Record<SyncPendingKind, string>> = {
  credentials: 'syncPendingCredentials',
  consent: 'syncPendingConsent',
  needsPlugin: 'syncPendingNeedsPlugin',
  incoming: 'syncPendingIncoming',
  bulkDelete: 'syncPendingBulkDelete',
}

export type PendingAction = 'fill' | 'accept' | 'dismiss' | 'urlHasNoCredentials' | SyncBulkDeleteAction

/** 每类待处理项可执行的动作：授权 / 缺插件只能忽略（授权在插件页完成、插件在市场安装）。 */
export function pendingActions(kind: SyncPendingKind): PendingAction[] {
  switch (kind) {
    case 'credentials':
      return ['fill', 'dismiss']
    case 'incoming':
      return ['accept', 'dismiss']
    case 'bulkDelete':
      return ['follow', 'keep', 'restore']
    case 'consent':
    case 'needsPlugin':
      return ['dismiss']
  }
}

/**
 * RSS 订阅缺凭据且缺的正是 `url` 时，补填表单多一个「地址不含凭据」提交：用补填的值（含地址）建订阅，
 * 并声明该地址不含凭据，此后地址正常上云。agent 仍要求缺失字段（含 `url`）补全，故不是行级动作。
 */
export function canDeclareUrlNoCredentials(item: Pick<SyncPendingDto, 'kind' | 'key' | 'missingFields'>): boolean {
  return item.kind === 'credentials' && collectionScopeOf(item.key) === RSS_SOURCES_SCOPE && (item.missingFields ?? []).includes('url')
}

/** 补填字段（按集合范围区分）→ 订阅 / Webhook 表单里已有的文案键；其余字段由字段名推导。 */
const FILL_FIELD_KEYS: Readonly<Record<string, Readonly<Record<string, string>>>> = {
  [RSS_SOURCES_SCOPE]: { url: 'rssUrlLabel', cookies: 'rssCookiesLabel' },
  [WEBHOOK_ENDPOINTS_SCOPE]: { url: 'webhookFieldUrl', headers: 'webhookFieldHeaders', sign_secret: 'webhookFieldSign' },
}

/** 补填表单字段的显示名：集合表单里已有的文案，缺失则回退字段名推导（同 GPUI `field_label`）。 */
export function fillFieldLabel(itemKey: string, field: string, translate: (key: string) => string): string {
  const scope = collectionScopeOf(itemKey)
  const key = scope === null ? undefined : FILL_FIELD_KEYS[scope]?.[field]
  return key === undefined ? humanizeField(field) : translate(key)
}

export const PENDING_ACTION_KEYS: Readonly<Record<PendingAction, string>> = {
  fill: 'syncPendingFill',
  accept: 'syncPendingAccept',
  dismiss: 'syncPendingDismiss',
  urlHasNoCredentials: 'syncPendingUrlNoCredentials',
  follow: 'syncBulkDeleteFollow',
  keep: 'syncBulkDeleteKeep',
  restore: 'syncBulkDeleteRestore',
}

/** 补填表单的提交值（字段名 → 值）。 */
export type CredentialValues = Record<string, JsonValue>

/** 补填表单提交值：每个缺失字段都必须有非空内容；`headers` 为 JSON 对象文本时按对象提交。 */
export function credentialValues(missing: readonly string[], inputs: Readonly<Record<string, string>>): CredentialValues | null {
  const values: CredentialValues = {}
  for (const field of missing) {
    const text = (inputs[field] ?? '').trim()
    if (text === '') return null
    values[field] = field === 'headers' ? parseHeaders(text) : text
  }
  return values
}

function parseHeaders(text: string): JsonValue {
  try {
    const parsed: unknown = JSON.parse(text)
    return typeof parsed === 'object' && parsed !== null && !Array.isArray(parsed) ? (parsed as JsonValue) : text
  } catch {
    return text
  }
}

/** `agent.sync.acceptPending` 参数：批量删除带 `action`，补填带 `values`（「地址不含凭据」时与 `action` 同发），其余只带 id。 */
export function acceptParams(item: Pick<SyncPendingDto, 'id'>, action: PendingAction, values?: CredentialValues): SyncAcceptPendingParams {
  if (action === 'follow' || action === 'keep' || action === 'restore') return { id: item.id, action }
  if (action === 'urlHasNoCredentials') return values ? { id: item.id, values, action } : { id: item.id, action }
  return values ? { id: item.id, values } : { id: item.id }
}

// ── 覆盖 / 恢复 / 变更记录 ──

export const BULK_ACTION_KEYS: Readonly<Record<SyncBulkAction, string>> = {
  upload: 'syncBulkActionUpload',
  apply: 'syncBulkActionApply',
  delete: 'syncBulkActionDelete',
}

export const HISTORY_CHANGE_KEYS: Readonly<Record<SyncHistoryChange, string>> = {
  changed: 'syncHistoryChanged',
  added: 'syncHistoryAdded',
  removed: 'syncHistoryRemoved',
}

// ── 插件详情的两个同步开关 ──

export interface PluginSyncKeys {
  /** 安装 + 启用（`plugins.installed.<h>`）。 */
  install: string
  /** 配置（`plugins.settings.<h>`）。 */
  settings: string
}

/** 成员键 = 范围键 + `.` + sha256(identity) 前 24 位十六进制（同 Rust `member_key`）。 */
export function pluginSyncKeys(identity: string): PluginSyncKeys {
  return { install: syncMemberKey(PLUGINS_SCOPE, identity), settings: syncMemberKey(PLUGIN_SETTINGS_SCOPE, identity) }
}

export interface PluginToggleView {
  checked: boolean
  /** 不可切换时的原因文案键；可切换为 `null`。 */
  blockedKey: string | null
  /** 范围树尚未载入。 */
  loading: boolean
}

/**
 * 插件开关的呈现：`origin` 为本机包 / 开发模式的插件没有云端成员，直接给出原因；
 * 其余读范围树里的成员项，成员尚未出现时回退集合范围项（反映该集合当前是否参与同步）。
 */
export function pluginToggleView(
  origin: string | undefined,
  scope: SyncScopeDto | null,
  memberKey: string,
  collectionKey: string,
): PluginToggleView {
  if (origin === 'local') return { checked: false, blockedKey: 'syncReasonLocalPackage', loading: false }
  if (origin === 'dev') return { checked: false, blockedKey: 'syncReasonDevMode', loading: false }
  if (scope === null) return { checked: false, blockedKey: null, loading: true }
  const item = findScopeItem(scope, memberKey) ?? findScopeItem(scope, collectionKey)
  if (item === undefined) return { checked: false, blockedKey: 'syncStateUnsupported', loading: false }
  const blockedKey = isSwitchable(item) ? null : unavailableReasonKey(item)
  return { checked: item.synced, blockedKey, loading: false }
}

/** 插件是否有会随云同步上云的设置项（`sync !== false`）。 */
export function hasSyncableSettings(settings: readonly { sync?: boolean }[]): boolean {
  return settings.some((field) => field.sync !== false)
}

// ── 设置行 / 成员行 / 插件页的行内同步呈现 ──

/**
 * 设置行云标记要显示的项：范围树里有这个键、且此设备可切换时才有（目录外的键、不支持 / 无法同步的项没有标记）。
 */
export function rowSyncItem(scope: SyncScopeDto | null, key: string | undefined): SyncScopeItemDto | null {
  if (key === undefined) return null
  const item = findScopeItem(scope, key)
  return item !== undefined && item.kind === 'setting' && isSwitchable(item) ? item : null
}

/**
 * 集合成员（RSS 订阅 / Webhook 端点）是否在云同步中：成员键由本机成员 id 算出，在范围树里参与同步且没有
 * 待处理 / 异常状态才算。返回该项（取 `lastDevice` 做提示）；否则 `null`。
 */
export function syncedMember(scope: SyncScopeDto | null, scopeKey: string, id: string): SyncScopeItemDto | null {
  if (scope === null) return null
  const item = scopeItemIndex(scope).get(syncMemberKey(scopeKey, id))
  if (item === undefined || item.kind !== 'member' || !item.synced) return null
  return item.state === 'synced' || item.state === 'dirty' ? item : null
}

/** 某集合下等待补填凭据的草稿（不是本机成员，只在待处理里）。 */
export function credentialDrafts(pending: readonly SyncPendingDto[] | null, scopeKey: string): SyncPendingDto[] {
  return (pending ?? []).filter((item) => item.kind === 'credentials' && collectionScopeOf(item.key) === scopeKey)
}

/** 补填表单的初值：共享字段里已有同名字符串值的缺失字段（`fields` 只含共享字段，不含凭据）。 */
export function prefillInputs(missing: readonly string[], fields: JsonValue | undefined): Record<string, string> {
  const inputs: Record<string, string> = {}
  if (typeof fields !== 'object' || fields === null || Array.isArray(fields)) return inputs
  for (const name of missing) {
    const value = fields[name]
    if (typeof value === 'string' && value !== '') inputs[name] = value
  }
  return inputs
}

export interface ConsentPending {
  /** 待授权的同步插件数（待处理里 `consent` 项的个数）。 */
  count: number
  /** 其中本机已装的插件 identity。 */
  identities: ReadonlySet<string>
}

/** 来自云同步、等待本机授权的插件（待处理里 `consent` 项，键 = `plugins.installed.<h>`）。 */
export function consentPending(pending: readonly SyncPendingDto[] | null, identities: readonly string[]): ConsentPending {
  const keys = new Set((pending ?? []).filter((item) => item.kind === 'consent').map((item) => item.key))
  const matched = new Set(identities.filter((identity) => keys.has(syncMemberKey(PLUGINS_SCOPE, identity))))
  return { count: keys.size, identities: matched }
}

/** 把 `pinned` 里的插件稳定地排到最前（其余保持原顺序）。 */
export function pinPlugins<T extends { identity: string }>(plugins: readonly T[], pinned: ReadonlySet<string>): readonly T[] {
  if (pinned.size === 0) return plugins
  return [...plugins.filter((plugin) => pinned.has(plugin.identity)), ...plugins.filter((plugin) => !pinned.has(plugin.identity))]
}

/** 同步页「主机：名称」：agent 所在主机（`isCurrent` 的云端设备）的设备名；未知为 `null`。 */
export function hostDeviceName(devices: readonly { name: string; isCurrent: boolean }[]): string | null {
  const name = devices.find((device) => device.isCurrent)?.name.trim()
  return name ? name : null
}
