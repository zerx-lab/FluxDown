// 插件贡献点推导里与界面库无关的部分，Web 与移动端共用（移动端经 `app/src/shared/pluginView.ts` 引入）。
// 与 GPUI `fluxdown_ui_plugin_ui::Contributions` 同规则：只纳入 enabled + Loaded + 授权齐全的插件。

import type { PluginCommandDeclDto, PluginDto, PluginViewDeclDto } from '../../lib/rpc/protocol'

export function pluginUsable(plugin: PluginDto): boolean {
  return plugin.enabled && plugin.loadStatus === 'Loaded' && plugin.consentPending.length === 0 && plugin.consentPendingHosts.length === 0
}

export interface PluginViewRef {
  identity: string
  pluginName: string
  view: PluginViewDeclDto
}

function viewsAt(plugins: readonly PluginDto[], location: string): PluginViewRef[] {
  return plugins.filter(pluginUsable).flatMap((plugin) =>
    plugin.contributions.views
      .filter((view) => view.location === location)
      .map((view) => ({ identity: plugin.identity, pluginName: plugin.name, view })),
  )
}

/** 插件声明的页面（`activity`）。 */
export const activityViews = (plugins: readonly PluginDto[]): PluginViewRef[] => viewsAt(plugins, 'activity')

/** 独立窗口视图（`window`）。 */
export const windowViews = (plugins: readonly PluginDto[]): PluginViewRef[] => viewsAt(plugins, 'window')

// ── 路由 id（GPUI 动态路由与 Web 外壳条目共用）──

export function pluginRouteId(identity: string, viewId: string): string {
  return `plugin:${identity}:${viewId}`
}

export function parsePluginRouteId(id: string): { identity: string; viewId: string } | null {
  if (!id.startsWith('plugin:')) return null
  const rest = id.slice('plugin:'.length)
  const split = rest.lastIndexOf(':')
  if (split <= 0 || split === rest.length - 1) return null
  return { identity: rest.slice(0, split), viewId: rest.slice(split + 1) }
}

/** `navigate()` 可接受的目标：本端有对应页面的内置页名，以及本插件的 `view:<id>`。 */
export function viewRoutes(plugin: PluginDto | undefined, builtins: readonly string[]): string[] {
  const own = plugin?.contributions.views.filter((view) => view.location === 'activity') ?? []
  return [...builtins, ...own.map((view) => `view:${view.id}`)]
}

// ── 详情 tab / 设置视图 ──

export interface PluginDetailTab extends PluginViewRef {
  /** 分段标签值：`plugin:<identity>:<viewId>`。 */
  value: string
}

export function deriveDetailTabs(plugins: readonly PluginDto[]): PluginDetailTab[] {
  return viewsAt(plugins, 'taskDetail').map((ref) => ({ ...ref, value: pluginRouteId(ref.identity, ref.view.id) }))
}

/** 插件的设置视图（至多一个；插件未启用 / 授权不全时仍可设置，故不按 usable 过滤）。 */
export function settingsViewOf(plugin: PluginDto): PluginViewDeclDto | undefined {
  return plugin.contributions.views.find((view) => view.location === 'settings')
}

/** 设置对话框里实际可运行的设置视图：与 GPUI 一致，仅插件可用（已启用且授权齐全）时才有。 */
export function activeSettingsViewOf(plugin: PluginDto): PluginViewDeclDto | undefined {
  return pluginUsable(plugin) ? settingsViewOf(plugin) : undefined
}

/** 插件的登录视图（至多一个）。 */
export function authViewOf(plugin: PluginDto): PluginViewDeclDto | undefined {
  return plugin.contributions.views.find((view) => view.location === 'auth')
}

/** 登录弹窗实际承载的视图：仅插件可用时才有；有则弹窗只承载它，否则走固定登录流程。 */
export function activeAuthViewOf(plugin: PluginDto): PluginViewDeclDto | undefined {
  return pluginUsable(plugin) ? authViewOf(plugin) : undefined
}

/** 插件行是否显示设置按钮：有设置字段，或有可运行的设置视图（同 GPUI `plugins.rs`）。 */
export function hasPluginSettings(plugin: PluginDto): boolean {
  return plugin.settings.length > 0 || activeSettingsViewOf(plugin) !== undefined
}

// ── 命令 ──

export interface PluginCommandRef {
  identity: string
  pluginName: string
  command: PluginCommandDeclDto
}

function commandsWhere(plugins: readonly PluginDto[], pick: (command: PluginCommandDeclDto) => boolean): PluginCommandRef[] {
  return plugins
    .filter(pluginUsable)
    .flatMap((plugin) =>
      plugin.contributions.commands.filter(pick).map((command) => ({ identity: plugin.identity, pluginName: plugin.name, command })),
    )
}

/** 任务右键菜单命令（`taskMenu: true`）。 */
export function deriveTaskCommands(plugins: readonly PluginDto[]): PluginCommandRef[] {
  return commandsWhere(plugins, (command) => command.taskMenu)
}

/** 某插件的页头命令（`palette: true`；Web 没有命令面板，放在插件页页头）。 */
export function derivePaletteCommands(plugin: PluginDto): PluginCommandDeclDto[] {
  return pluginUsable(plugin) ? plugin.contributions.commands.filter((command) => command.palette) : []
}
