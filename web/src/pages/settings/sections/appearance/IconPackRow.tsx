// 外观 → 文件图标（crates/settings/src/sections/icon_pack.rs）：图标包卡片 + 样例文件预览，只写偏好。
// Web 取不到系统图标：「系统」卡片仍可选（与桌面同步同一偏好），本端经回退链显示其后的包。

import { HardDrive } from 'lucide-react'
import { useMemo } from 'react'
import { useT } from '../../../../i18n'
import { FILE_ICON_PACK_KEY, PackIconGlyph, SYSTEM_PACK_ID, fileKindOf, iconPackState, resolveFileIcon } from '../../../../lib/icon-pack'
import { Icon } from '../../../../ui'
import { SettingsRow, settingText, setPref, useSettingsReadOnly } from '../../kit'
import { ChoiceCard } from './ChoiceCard'
import { ICON_PACKS, useSelectedIconPack } from './iconPacks'

/** 预览样例：视频、压缩包、文档、程序（同 GPUI `PREVIEW_FILES`）。 */
const PREVIEW_FILES = ['video.mp4', 'archive.zip', 'report.pdf', 'setup.exe']
const PREVIEW_SIZE = '20px'

function PackPreview({ selection }: { selection: string }) {
  const state = useMemo(() => iconPackState(selection), [selection])
  if (selection === `builtin:${SYSTEM_PACK_ID}`) return <Icon icon={HardDrive} className="text-muted-foreground" />
  return PREVIEW_FILES.map((name) => {
    const icon = resolveFileIcon(state, name, fileKindOf(name))
    return icon ? <PackIconGlyph key={name} icon={icon} size={PREVIEW_SIZE} className="text-muted-foreground" /> : null
  })
}

export function IconPackRow() {
  const t = useT()
  const disabled = useSettingsReadOnly()
  const selected = useSelectedIconPack().selection
  const text = settingText(t, 'FileIconPack')
  return (
    <SettingsRow {...text} vertical>
      <div role="radiogroup" aria-label={text.title} className="flex flex-wrap gap-2">
        {ICON_PACKS.map((pack) => (
          <ChoiceCard
            key={pack.selection}
            label={t(pack.labelKey)}
            selected={pack.selection === selected}
            disabled={disabled}
            onSelect={() => setPref(FILE_ICON_PACK_KEY, pack.selection, { immediate: true })}
          >
            <span className="flex h-10 w-full items-center justify-center gap-1 rounded-md bg-background">
              <PackPreview selection={pack.selection} />
            </span>
          </ChoiceCard>
        ))}
      </div>
    </SettingsRow>
  )
}
