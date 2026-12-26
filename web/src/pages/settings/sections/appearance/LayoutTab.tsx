// 外观 › 界面布局（crates/settings/src/sections/layout.rs）：侧边栏、下载列表、功能入口。
// 标题栏菜单栏是桌面专属。

import { useT } from '../../../../i18n'
import { useAgent } from '../../../../lib/rpc'
import { prefSyncKey } from '../../../../lib/settingsCatalog'
import { isHidden } from '../../../../shell/chromeLayout'
import { setChromeItemHidden, useChromeLayout } from '../../../../shell/chromeStore'
import { useAssistantVisible } from '../../../../shell/useVisibleActivityEntries'
import { mergeDevices } from '../../../downloads/model/devices'
import { HIDE_TASK_SOURCE_PREF } from '../../../downloads/model/viewPrefs'
import { usePluginActivityEntries } from '../../../plugins/usePluginContributions'
import { PrefSwitchRow, SettingsSection, SettingsSwitchRow, settingText, setPref, usePrefBoolean, usePrefRaw } from '../../kit'

/** `ui.show_sidebar_devices` 三态：未设置 = 登录或有其他设备（云 + 独立直连）时自动显示；开关显示有效值。 */
function SidebarDevicesRow() {
  const t = useT()
  const raw = usePrefRaw('ui.show_sidebar_devices')
  const loggedIn = useAgent((snapshot) => snapshot.session !== null && snapshot.session !== undefined, false)
  const hasOtherDevices = useAgent(
    (snapshot) => mergeDevices(snapshot.cloudDevices, snapshot.linkedDevices, { cloud: true, local: true }).length > 0,
    false,
  )
  const checked = typeof raw === 'boolean' ? raw : loggedIn || hasOtherDevices
  return (
    <SettingsSwitchRow
      {...settingText(t, 'ShowSidebarDevice')}
      checked={checked}
      onCheckedChange={(next) => setPref('ui.show_sidebar_devices', next)}
      syncKey={prefSyncKey('ui.show_sidebar_devices')}
    />
  )
}

/** 偏好存的是「隐藏」，界面按「显示」呈现。 */
function TaskSourceRow() {
  const t = useT()
  const hidden = usePrefBoolean(HIDE_TASK_SOURCE_PREF, false)
  return (
    <SettingsSwitchRow
      {...settingText(t, 'HideTaskSource')}
      checked={!hidden}
      onCheckedChange={(next) => setPref(HIDE_TASK_SOURCE_PREF, !next)}
      syncKey={prefSyncKey(HIDE_TASK_SOURCE_PREF)}
    />
  )
}

/** 功能入口行：只有标题（GPUI `ActivityBarToggle::Pref`）。 */
function EntryRow({ prefKey, titleKey }: { prefKey: string; titleKey: string }) {
  const t = useT()
  const checked = usePrefBoolean(prefKey, true)
  return <SettingsSwitchRow title={t(titleKey)} checked={checked} onCheckedChange={(next) => setPref(prefKey, next)} syncKey={prefSyncKey(prefKey)} />
}

export function LayoutTab() {
  const t = useT()
  const assistantVisible = useAssistantVisible()
  const pluginEntries = usePluginActivityEntries()
  const layout = useChromeLayout()
  return (
    <>
      <SettingsSection title={t('setSecSidebar')}>
        <PrefSwitchRow prefKey="ui.show_sidebar_status" fallback name="ShowSidebarStatus" />
        <PrefSwitchRow prefKey="ui.show_sidebar_category" fallback name="ShowSidebarCategory" />
        <PrefSwitchRow prefKey="ui.show_sidebar_queues" fallback name="ShowSidebarQueues" />
        <SidebarDevicesRow />
      </SettingsSection>
      <SettingsSection title={t('setSecTaskList')}>
        <TaskSourceRow />
      </SettingsSection>
      <SettingsSection title={t('setSecEntries')} subtitle={t('setSecEntriesDesc')}>
        <EntryRow prefKey="ui.show_activity_rss" titleKey="showActivityRss" />
        <EntryRow prefKey="ui.show_activity_webhooks" titleKey="showActivityWebhooks" />
        {assistantVisible ? <EntryRow prefKey="ui.show_activity_assistant" titleKey="showActivityAssistant" /> : null}
        <EntryRow prefKey="ui.show_activity_account" titleKey="showActivityAccount" />
        {pluginEntries.map((entry) => (
          <SettingsSwitchRow
            key={entry.id}
            title={entry.label}
            description={entry.pluginName}
            checked={!isHidden(layout, entry.id)}
            onCheckedChange={(next) => setChromeItemHidden(entry.id, !next)}
          />
        ))}
      </SettingsSection>
    </>
  )
}
