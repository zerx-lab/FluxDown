import { useState } from 'react'
import type { ReactNode } from 'react'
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

export function AutoCountRow({
  configKey,
  name,
  customDefault,
  footer,
}: {
  configKey: 'default_segments' | 'cdn_max_nodes'
  name: string
  customDefault: number
  footer?: (value: number) => ReactNode
}) {
  const t = useT()
  const value = useDaemonNumber(configKey)
  const readOnly = useSettingsReadOnly()
  const [lastCustom, setLastCustom] = useState(customDefault)
  const field = daemonConfigField(configKey)
  const text = settingText(t, name)
  const { title } = text
  const auto = value === 0
  return (
    <SettingsRow {...text} footer={footer?.(value)} syncKey={daemonSyncKey(configKey)}>
      <div className={`flex items-center gap-1 ${WIDTH_CONTROL}`}>
        {!auto ? (
          <NumberField
            value={value}
            min={1}
            {...(field?.max !== undefined ? { max: field.max } : {})}
            aria-label={`${title} · ${t('customThreads')}`}
            disabled={readOnly}
            className="animate-fx-fade min-w-0 flex-1 mobile:w-auto desktop:w-auto"
            onCommit={(next) => {
              if (!readOnly) setDaemonNumber(configKey, next)
            }}
          />
        ) : null}
        <DropdownField
          value={auto ? 'auto' : 'custom'}
          options={[{ value: 'auto', label: t('auto') }, { value: 'custom', label: t('customThreads') }]}
          aria-label={title}
          disabled={readOnly}
          className={auto ? 'mobile:w-full desktop:w-full' : 'shrink-0 mobile:w-28 desktop:w-[92px]'}
          onValueChange={(mode) => {
            if (readOnly || (mode === 'auto') === auto) return
            if (mode === 'auto') {
              setLastCustom(value)
              setDaemonNumber(configKey, 0)
            } else {
              setDaemonNumber(configKey, Math.min(field?.max ?? lastCustom, Math.max(1, lastCustom)))
            }
          }}
        />
      </div>
    </SettingsRow>
  )
}
