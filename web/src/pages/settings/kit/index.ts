// 设置页共享表单套件（WebSettingsA 提供；各分类分区目录 `sections/<name>/` 统一从这里导入）。
export { SettingsCustomRow, SettingsKids, SettingsLinkRow, SettingsPage, SettingsRow, SettingsSection, SettingsSwitchRow, SubpageRow } from './layout'
export type { SettingsExplain, SettingsSubpageDef } from './layout'
export {
  DaemonEnumRow,
  DaemonNumberRow,
  DaemonSwitchRow,
  DaemonTextRow,
  DropdownField,
  NumberField,
  PrefDropdownRow,
  PrefSwitchRow,
  TextField,
} from './fields'
export { WIDTH_CONTROL, camel, formatNumber, onOff, optionalText, settingText, subpageTitle } from './util'
export {
  SETTINGS_ERROR_KEYS,
  clearSettingsError,
  flushSettings,
  setDaemon,
  setDaemonBool,
  setDaemonNumber,
  setPref,
  useDaemonBool,
  useDaemonNumber,
  useDaemonValue,
  usePrefBoolean,
  usePrefNumber,
  usePrefRaw,
  usePrefString,
  useSettingsError,
  useSettingsReadOnly,
} from './writeStore'
export type { SettingsError, SettingsErrorKind } from './writeStore'
