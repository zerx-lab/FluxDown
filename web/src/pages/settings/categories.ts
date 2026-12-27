// 设置分类注册表（分组、顺序、标题与图标对齐 GPUI `crates/settings/src/view.rs` 的 build_pages）。
// 通知、快捷键两页在 Web 没有可用项，不出现。路由 `/settings/$category` 的 `$category` 即这里的 `id`。

import { AppWindow, ClipboardList, Code, Download, Folder, Gauge, Globe, Info, Link, Magnet, Network, Package, Palette, SlidersHorizontal, User } from 'lucide-react'
import type { LucideIcon } from 'lucide-react'
import type { ComponentType } from 'react'
import { AboutSettings } from './sections/about'
import { AccountSettings } from './sections/account'
import { ApiSettings } from './sections/api'
import { AppearanceSettings } from './sections/appearance'
import { BtSettings } from './sections/bt'
import { CaptureSettings } from './sections/capture'
import { DoctorSettings } from './sections/doctor'
import { Ed2kSettings } from './sections/ed2k'
import { ExtensionsSettings } from './sections/extensions'
import { FilesSettings } from './sections/files'
import { GeneralSettings } from './sections/general'
import { ProxySettings } from './sections/proxy'
import { SitesSettings } from './sections/sites'
import { SpeedSettings } from './sections/speed'
import { TasksSettings } from './sections/tasks'

export type SettingsCategoryId =
  | 'account'
  | 'general'
  | 'appearance'
  | 'capture'
  | 'tasks'
  | 'files'
  | 'speed'
  | 'proxy'
  | 'sites'
  | 'bt'
  | 'ed2k'
  | 'extensions'
  | 'api'
  | 'doctor'
  | 'about'

export interface SettingsCategory {
  id: SettingsCategoryId
  labelKey: string
  /** 侧栏分组标题键（GPUI `NavGroup::title_key`）；账户置顶、无标题。 */
  groupKey?: 'settingsNavApp' | 'settingsNavDownload' | 'settingsNavNetwork' | 'settingsNavSystem'
  icon: LucideIcon
  /** 分类内容组件。 */
  Component: ComponentType
  /** 设置搜索的补充词条键；分类标题及其 `…Keywords` 键总是参与匹配。 */
  searchKeys?: readonly string[]
}

export const SETTINGS_CATEGORIES: readonly SettingsCategory[] = [
  { id: 'account', labelKey: 'setPageAccount', icon: User, Component: AccountSettings },
  { id: 'general', labelKey: 'setPageGeneral', groupKey: 'settingsNavApp', icon: SlidersHorizontal, Component: GeneralSettings },
  { id: 'appearance', labelKey: 'setPageAppearance', groupKey: 'settingsNavApp', icon: Palette, Component: AppearanceSettings },
  { id: 'capture', labelKey: 'setPageCapture', groupKey: 'settingsNavDownload', icon: AppWindow, Component: CaptureSettings },
  { id: 'tasks', labelKey: 'setPageTasks', groupKey: 'settingsNavDownload', icon: Download, Component: TasksSettings },
  { id: 'files', labelKey: 'setPageFiles', groupKey: 'settingsNavDownload', icon: Folder, Component: FilesSettings, searchKeys: ['dropFolderTitle', 'dropRuleTitle'] },
  { id: 'speed', labelKey: 'setPageSpeed', groupKey: 'settingsNavDownload', icon: Gauge, Component: SpeedSettings },
  { id: 'proxy', labelKey: 'setPageNetwork', groupKey: 'settingsNavNetwork', icon: Network, Component: ProxySettings },
  { id: 'sites', labelKey: 'setPageSites', groupKey: 'settingsNavNetwork', icon: Globe, Component: SitesSettings },
  { id: 'bt', labelKey: 'setPageBt', groupKey: 'settingsNavNetwork', icon: Magnet, Component: BtSettings },
  { id: 'ed2k', labelKey: 'setPageEd2k', groupKey: 'settingsNavNetwork', icon: Link, Component: Ed2kSettings },
  { id: 'extensions', labelKey: 'setPagePlugins', groupKey: 'settingsNavSystem', icon: Package, Component: ExtensionsSettings },
  { id: 'api', labelKey: 'setPageApi', groupKey: 'settingsNavSystem', icon: Code, Component: ApiSettings },
  { id: 'doctor', labelKey: 'setPageDoctor', groupKey: 'settingsNavSystem', icon: ClipboardList, Component: DoctorSettings, searchKeys: ['downloadDiagTitle', 'webDiagDescription', 'doctorTitle', 'webDiagAliases'] },
  { id: 'about', labelKey: 'setPageAbout', groupKey: 'settingsNavSystem', icon: Info, Component: AboutSettings },
]

/** 已撤销的分类 id → 承接其大部分内容的分类（旧链接 / 书签重定向）。 */
export const MOVED_CATEGORIES: Readonly<Record<string, SettingsCategoryId>> = {
  download: 'tasks',
  referral: 'account',
}

export function findSettingsCategory(id: string): SettingsCategory | undefined {
  return SETTINGS_CATEGORIES.find((category) => category.id === id)
}
