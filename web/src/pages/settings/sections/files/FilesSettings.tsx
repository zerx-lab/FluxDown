// 保存位置（crates/settings/src/sections/files.rs）：默认文件夹、历史记录、分类、设备规则、重名处理；
// 分类、按文件类型选择设备各为一个子页。「沿用上次选择的设备」Web 尚无对应行为。

import { useState } from 'react'
import { useT } from '../../../../i18n'
import { CATEGORY_SAVE_DIR_HISTORY_PREF, SAVE_DIR_HISTORY_ENABLED_PREF, SAVE_DIR_HISTORY_PREF, readCategorySaveDirHistory, readSaveDirHistory } from '../../../../lib/saveDirHistory'
import { daemonSyncKey, prefSyncKey } from '../../../../lib/settingsCatalog'
import { Button } from '../../../../ui'
import {
  DaemonEnumRow,
  PrefSwitchRow,
  SettingsKids,
  SettingsPage,
  SettingsRow,
  SettingsSection,
  SettingsSwitchRow,
  SubpageRow,
  TextField,
  WIDTH_CONTROL,
  settingText,
  setDaemon,
  setPref,
  subpageTitle,
  useDaemonValue,
  usePrefBoolean,
  usePrefRaw,
  useSettingsReadOnly,
} from '../../kit'
import { AddCaptureRuleButton, CaptureDeviceRules } from './CaptureDeviceRules'
import { CAPTURE_DEVICE_RULES_PREF, parseCaptureDeviceRules } from './captureDeviceRule'
import { AddCategoryButton, CategoriesGroup } from './CategoriesGroup'
import { useCategories } from './categoryModel'
import { DirPickerDialog } from './DirPickerDialog'
import { DropFolderSection } from './DropFolderSection'

function DefaultSaveDirRow() {
  const t = useT()
  const dir = useDaemonValue('default_save_dir')
  const [picking, setPicking] = useState(false)
  const text = settingText(t, 'DefaultSaveDir')
  return (
    <>
      <SettingsRow {...text} syncKey={daemonSyncKey('default_save_dir')}>
        <div className={`flex items-center gap-2 ${WIDTH_CONTROL}`}>
          <TextField value={dir} aria-label={text.title} className="min-w-0 flex-1 mobile:w-auto desktop:w-auto" onCommit={(next) => setDaemon('default_save_dir', next)} />
          <Button variant="outline" className="shrink-0" onClick={() => setPicking(true)}>
            {t('browse')}
          </Button>
        </div>
      </SettingsRow>
      <DirPickerDialog open={picking} onOpenChange={setPicking} initialPath={dir} onPick={(path) => setDaemon('default_save_dir', path)} />
    </>
  )
}

/** 「记住用过的文件夹」+ 从属的清空行：关掉开关后旧记录仍在，清空前保持展开。 */
function SaveDirHistoryRows() {
  const t = useT()
  const readOnly = useSettingsReadOnly()
  const enabled = usePrefBoolean(SAVE_DIR_HISTORY_ENABLED_PREF, true)
  const folders = Math.max(
    readSaveDirHistory(usePrefRaw(SAVE_DIR_HISTORY_PREF)).length,
    Object.keys(readCategorySaveDirHistory(usePrefRaw(CATEGORY_SAVE_DIR_HISTORY_PREF))).length,
  )
  const clear = () => {
    setPref(SAVE_DIR_HISTORY_PREF, null)
    setPref(CATEGORY_SAVE_DIR_HISTORY_PREF, null)
  }
  return (
    <SettingsKids
      open={enabled || folders > 0}
      row={
        <SettingsSwitchRow
          {...settingText(t, 'SaveDirHistory')}
          checked={enabled}
          switchDisabled={readOnly}
          syncKey={prefSyncKey(SAVE_DIR_HISTORY_ENABLED_PREF)}
          onCheckedChange={(next) => setPref(SAVE_DIR_HISTORY_ENABLED_PREF, next)}
        />
      }
    >
      <SettingsRow title={t('setClearSaveDirHistory')} description={t('setFolderHistoryCount', { n: folders })} compact>
        <Button variant="outline" disabled={readOnly || folders === 0} onClick={clear}>
          {t('setClear')}
        </Button>
      </SettingsRow>
    </SettingsKids>
  )
}

function FolderSections() {
  const t = useT()
  const categoryCount = useCategories().length
  const ruleCount = parseCaptureDeviceRules(usePrefRaw(CAPTURE_DEVICE_RULES_PREF)).length
  return (
    <>
      <SettingsSection title={t('setSecFolders')} wide>
        <DefaultSaveDirRow />
        <PrefSwitchRow prefKey="download.remember_last_save_dir" fallback={false} name="RememberLastSaveDir" />
        <SaveDirHistoryRows />
        <SubpageRow tab="categories" name="Categories" value={t('setValueCount', { n: categoryCount })} />
      </SettingsSection>
      <DropFolderSection />
      <SettingsSection title={t('setSecDevices')}>
        <SubpageRow tab="devices" name="DeviceRules" value={ruleCount === 0 ? t('setValueUnset') : t('setValueRules', { n: ruleCount })} />
      </SettingsSection>
      <SettingsSection>
        <DaemonEnumRow configKey="file_exists_behavior" name="FileExistsBehavior" labelPrefix="fileExists" />
      </SettingsSection>
    </>
  )
}

export function FilesSettings() {
  const t = useT()
  return (
    <SettingsPage
      title={t('setPageFiles')}
      subpages={[
        { id: 'categories', label: subpageTitle(t, 'Categories'), content: <CategoriesGroup />, action: <AddCategoryButton /> },
        { id: 'devices', label: subpageTitle(t, 'DeviceRules'), content: <CaptureDeviceRules />, action: <AddCaptureRuleButton /> },
      ]}
    >
      <FolderSections />
    </SettingsPage>
  )
}
