// 通用（crates/settings/src/sections/general.rs）：语言与单位、启动、后台、隐私。
// 开机自启 / 启动时隐藏 / 关闭到托盘 / 托盘下载状态是桌面专属，不出现在 Web；
// 保持唤醒由下载端 agent 执行（server 模式同样生效），保留。

import { useT } from '../../../../i18n'
import { LOCALE_PREF_KEY, useI18n } from '../../../../i18n'
import { prefSyncKey } from '../../../../lib/settingsCatalog'
import { setFileSizeUnits, useFileSizeUnits } from '../../../../lib/useFileSizeUnits'
import {
  DaemonSwitchRow,
  DropdownField,
  PrefSwitchRow,
  SettingsPage,
  SettingsRow,
  SettingsSection,
  settingText,
  setPref,
  usePrefString,
  useSettingsReadOnly,
} from '../../kit'

function LanguageRow() {
  const t = useT()
  const { languages } = useI18n()
  const value = usePrefString(LOCALE_PREF_KEY, 'system')
  const options = [{ value: 'system', label: t('languageSystem') }, ...languages.map((language) => ({ value: language.code, label: language.name }))]
  const text = settingText(t, 'Language')
  return (
    <SettingsRow {...text} syncKey={prefSyncKey(LOCALE_PREF_KEY)}>
      <DropdownField value={value} options={options} aria-label={text.title} onValueChange={(next) => setPref(LOCALE_PREF_KEY, next, { immediate: true })} />
    </SettingsRow>
  )
}

function FileSizeUnitsRow() {
  const t = useT()
  const disabled = useSettingsReadOnly()
  const units = useFileSizeUnits()
  const options = [
    { value: 'legacy', label: t('fileSizeUnitsLegacy') },
    { value: 'iec', label: t('fileSizeUnitsIec') },
  ]
  const text = settingText(t, 'FileSizeUnits')
  return (
    <SettingsRow {...text} disabled={disabled}>
      <DropdownField
        value={units}
        options={options}
        aria-label={text.title}
        onValueChange={(next) => setFileSizeUnits(next === 'iec' ? 'iec' : 'legacy')}
      />
    </SettingsRow>
  )
}

export function GeneralSettings() {
  const t = useT()
  return (
    <SettingsPage title={t('setPageGeneral')}>
      <SettingsSection>
        <LanguageRow />
        <FileSizeUnitsRow />
      </SettingsSection>
      <SettingsSection title={t('setSecStartup')}>
        <DaemonSwitchRow configKey="auto_resume_on_start" name="AutoResumeOnStart" />
      </SettingsSection>
      <SettingsSection title={t('setSecBackground')}>
        <PrefSwitchRow prefKey="download.keep_awake" fallback={false} name="KeepAwakeWhileDownloading" />
      </SettingsSection>
      <SettingsSection title={t('setSecPrivacy')}>
        <PrefSwitchRow prefKey="analytics_enabled" fallback name="AnalyticsEnabled" />
      </SettingsSection>
    </SettingsPage>
  )
}
