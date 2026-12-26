// 账户页共用小部件（GPUI `crates/account/src/ui.rs`）：提示条、列表空行、在线状态点。

import { CircleAlert, Info } from 'lucide-react'
import type { ReactNode } from 'react'
import { cn } from '../../../../lib/cn'
import { Icon } from '../../../../ui'
import { SettingsCustomRow } from '../../kit'

export type NoticeTone = 'info' | 'warning' | 'destructive'

const NOTICE_TONE: Record<NoticeTone, string> = {
  info: 'border-info/35 bg-info/8 [&>svg]:text-info',
  warning: 'border-warning/35 bg-warning/8 [&>svg]:text-warning',
  destructive: 'border-destructive/35 bg-destructive/8 [&>svg]:text-destructive',
}

/** 内联提示条：语气色底与描边 + 图标 + 正文。 */
export function Notice({ tone, children, className }: { tone: NoticeTone; children: ReactNode; className?: string }) {
  return (
    <div className={cn('flex w-full items-start gap-2 rounded-md border px-3 py-2', NOTICE_TONE[tone], className)}>
      <Icon icon={tone === 'info' ? Info : CircleAlert} size="md" className="mt-0.5 shrink-0" />
      <span className="min-w-0 flex-1 text-sm break-words text-foreground">{children}</span>
    </div>
  )
}

/** 列表卡片无内容时的占位行。 */
export function EmptyRow({ children }: { children: ReactNode }) {
  return (
    <SettingsCustomRow className="py-4">
      <div className="text-center text-xs text-muted-foreground">{children}</div>
    </SettingsCustomRow>
  )
}

export function PresenceDot({ online }: { online: boolean }) {
  return <span className={cn('size-2 shrink-0 rounded-full', online ? 'bg-success' : 'bg-text-tertiary')} aria-hidden />
}
