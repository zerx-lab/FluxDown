import { useState } from 'react'
import { useT } from '../../../../i18n'
import { daemonConfigField } from '../../../../lib/rpc'
import {
  DropdownField,
  NumberField,
  SettingsRow,
  WIDTH_CONTROL,
  settingText,
  setDaemonNumber,
  useDaemonNumber,
  useSettingsReadOnly,
} from '../../kit'
import { daemonSyncKey } from '../../../../lib/settingsCatalog'
import { RETENTION_CUSTOM, retentionCustomTarget, retentionModeId } from './retention'

const KEY = 'completed_record_retention_days'

/** 已完成记录保留天数：预设下拉 + 「自定义」天数输入（GPUI sections/retention.rs）。 */
export function RetentionRow() {
  const t = useT()
  const value = useDaemonNumber(KEY)
  const readOnly = useSettingsReadOnly()
  // 会话内「自定义模式」标记：值恰好等于预设时仍留在自定义态，避免输入中途控件切换。
  const [customFlag, setCustomFlag] = useState(false)
  const max = daemonConfigField(KEY)?.max ?? 3650
  const text = settingText(t, 'CompletedRecordRetention')
  const { title } = text
  const mode = retentionModeId(value, customFlag)
  const custom = mode === RETENTION_CUSTOM
  return (
    <SettingsRow {...text} syncKey={daemonSyncKey(KEY)}>
      <div className={`flex items-center gap-1 ${WIDTH_CONTROL}`}>
        {custom ? (
          <NumberField
            value={value}
            min={1}
            max={max}
            unit={t('retentionDaysUnit')}
            aria-label={`${title} · ${t('retentionCustom')}`}
            disabled={readOnly}
            className="animate-fx-fade min-w-0 flex-1 mobile:w-auto desktop:w-auto"
            onCommit={(next) => {
              if (!readOnly) setDaemonNumber(KEY, next)
            }}
          />
        ) : null}
        <DropdownField
          value={mode}
          options={[
            { value: '0', label: t('retentionNever') },
            { value: '-1', label: t('retentionImmediate') },
            { value: '1', label: t('retentionDay1') },
            { value: '7', label: t('retentionDay7') },
            { value: '30', label: t('retentionDay30') },
            { value: RETENTION_CUSTOM, label: t('retentionCustom') },
          ]}
          aria-label={title}
          disabled={readOnly}
          className={custom ? 'shrink-0 mobile:w-28 desktop:w-[92px]' : 'mobile:w-full desktop:w-full'}
          onValueChange={(next) => {
            if (readOnly || next === mode) return
            if (next === RETENTION_CUSTOM) {
              setCustomFlag(true)
              setDaemonNumber(KEY, retentionCustomTarget(value, max))
            } else {
              setCustomFlag(false)
              setDaemonNumber(KEY, Number(next))
            }
          }}
        />
      </div>
    </SettingsRow>
  )
}
