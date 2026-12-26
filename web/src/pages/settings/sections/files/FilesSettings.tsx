// 保存位置（crates/settings/src/sections/files.rs）：默认文件夹、历史记录、重名处理；
// 分类、按文件类型选择设备各为一个子页。「沿用上次选择的设备」Web 尚无对应行为。

import { useSearch } from '@tanstack/react-router'
import { useState } from 'react'
import { useT } from '../../../../i18n'
import { CATEGORY_SAVE_DIR_HISTORY_PREF, SAVE_DIR_HISTORY_ENABLED_PREF, SAVE_DIR_HISTORY_PREF, readCategorySaveDirHistory, readSaveDirHistory } from '../../../../lib/saveDirHistory'
import { daemonSyncKey, prefSyncKey } from '../../../../lib/settingsCatalog'
import { Button, Switch } from '../../../../ui'
import {
  DaemonEnumRow,
  PrefSwitchRow,
  SettingsPage,
  SettingsRow,
  SettingsSection,
  TextField,
  settingText,
  setDaemon,
  setPref,
  useDaemonValue,
  usePrefBoolean,
  usePrefRaw,
  useSettingsReadOnly,
} from '../../kit'
import { CaptureDeviceRules } from './CaptureDeviceRules'
import { CategoriesGroup } from './CategoriesGroup'
import { DirPickerDialog } from './DirPickerDialog'

function DefaultSaveDirRow() {
  const t = useT()
  const dir = useDaemonValue('default_save_dir')
  const [picking, setPicking] = useState(false)
  const text = settingText(t, 'DefaultSaveDir')
  return (
    <>
      <SettingsRow {...text} syncKey={daemonSyncKey('default_save_dir')}>
        <div className="flex w-full items-center gap-2 desktop:w-[420px]">
          <TextField value={dir} aria-label={text.title} className="min-w-0 flex-1 desktop:w-auto" onCommit={(next) => setDaemon('default_save_dir', next)} />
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
  const text = settingText(t, 'SaveDirHistory')
  const clear = () => {
    setPref(SAVE_DIR_HISTORY_PREF, null)
    setPref(CATEGORY_SAVE_DIR_HISTORY_PREF, null)
  }
  return (
    <>
      <SettingsRow {...text} compact syncKey={prefSyncKey(SAVE_DIR_HISTORY_ENABLED_PREF)}>
        <Switch checked={enabled} disabled={readOnly} aria-label={text.title} onCheckedChange={(next) => setPref(SAVE_DIR_HISTORY_ENABLED_PREF, next)} />
      </SettingsRow>
      {enabled || folders > 0 ? (
        <SettingsRow title={t('setClearSaveDirHistory')} description={t('setFolderHistoryCount', { n: folders })} compact>
          <Button variant="outline" disabled={readOnly || folders === 0} onClick={clear}>
            {t('setClear')}
          </Button>
        </SettingsRow>
      ) : null}
    </>
  )
}

function FolderSections() {
  const t = useT()
  return (
    <>
      <SettingsSection title={t('setSecFolders')}>
        <DefaultSaveDirRow />
        <PrefSwitchRow prefKey="download.remember_last_save_dir" fallback={false} name="RememberLastSaveDir" />
        <SaveDirHistoryRows />
      </SettingsSection>
      <SettingsSection>
        <DaemonEnumRow configKey="file_exists_behavior" name="FileExistsBehavior" labelPrefix="fileExists" />
      </SettingsSection>
    </>
  )
}

export function FilesSettings() {
  const t = useT()
  const readOnly = useSettingsReadOnly()
  const { tab } = useSearch({ strict: false })
  return (
    <SettingsPage
      title={t('setPageFiles')}
      {...(tab ? { initialTabId: tab } : {})}
      tabs={[
        { id: 'folders', label: t('setPageFiles'), content: <FolderSections /> },
        { id: 'categories', label: t('setSubCategories'), content: <CategoriesGroup disabled={readOnly} /> },
        {
          id: 'devices',
          label: t('setSubDeviceRules'),
          content: (
            <SettingsSection subtitle={t('setSubDeviceRulesNote')}>
              <CaptureDeviceRules />
            </SettingsSection>
          ),
        },
      ]}
    />
  )
}
