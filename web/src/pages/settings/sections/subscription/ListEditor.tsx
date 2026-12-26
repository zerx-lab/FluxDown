// 列表编辑行（GPUI `subscription::list_item`）：多行文本框，每行一个条目，改动即按存储格式写回。

import { useState } from 'react'
import { useT } from '../../../../i18n'
import { daemonSyncKey } from '../../../../lib/settingsCatalog'
import { Textarea } from '../../../../ui'
import { SettingsRow, optionalText, setDaemon, useDaemonValue } from '../../kit'
import { listToStored, listToText } from './listFormat'
import type { ListFormat } from './listFormat'

export function ListEditorRow({
  configKey,
  titleKey,
  descKey,
  placeholderKey,
  format,
  disabled,
  description,
}: {
  configKey: string
  titleKey: string
  descKey: string
  placeholderKey: string
  format: ListFormat
  disabled?: boolean
  /** 覆盖 `descKey` 的说明（如停用原因）。 */
  description?: string | undefined
}) {
  const t = useT()
  const stored = useDaemonValue(configKey)
  // 聚焦时保留正在编辑的文本：尾随换行、重复项等不改变存储值，不能被回显覆盖。
  const [draft, setDraft] = useState<string | null>(null)
  const title = t(titleKey)

  return (
    <SettingsRow
      title={title}
      description={description ?? optionalText(t, descKey)}
      vertical
      disabled={disabled}
      syncKey={daemonSyncKey(configKey)}
    >
      <Textarea
        aria-label={title}
        rows={6}
        value={draft ?? listToText(format, stored)}
        placeholder={t(placeholderKey)}
        autoComplete="off"
        autoCapitalize="off"
        autoCorrect="off"
        spellCheck={false}
        disabled={disabled}
        onFocus={() => setDraft(listToText(format, stored))}
        onChange={(event) => {
          const text = event.target.value
          setDraft(text)
          const next = listToStored(format, text)
          if (next !== stored) setDaemon(configKey, next)
        }}
        onBlur={() => setDraft(null)}
      />
    </SettingsRow>
  )
}
