// 可选卡片（主题、图标包），对应 GPUI `crates/settings/src/ui.rs` 的 `choice_card` / `choice_mark`：
// 描边随选中过渡，悬停 / 按下底色淡入淡出；右下角选中勾始终占位、随选中淡入淡出。

import { Check } from 'lucide-react'
import type { ReactNode } from 'react'
import { cn } from '../../../../lib/cn'
import { Icon } from '../../../../ui'

export function ChoiceCard({
  label,
  selected,
  disabled,
  onSelect,
  children,
}: {
  label: string
  selected: boolean
  disabled: boolean
  onSelect: () => void
  /** 卡片上方的预览。 */
  children: ReactNode
}) {
  return (
    <button
      type="button"
      role="radio"
      aria-checked={selected}
      disabled={disabled}
      onClick={onSelect}
      className={cn(
        'flex w-30 flex-col gap-1 rounded-lg border p-2 text-left transition-colors mobile:w-[calc(50%-0.25rem)]',
        'enabled:cursor-pointer enabled:hover:bg-row-hover enabled:active:bg-nav-selected disabled:opacity-50',
        'focus-visible:outline-2 focus-visible:outline-offset-2 focus-visible:outline-ring',
        selected ? 'border-primary' : 'border-border',
      )}
    >
      {children}
      <span className="flex items-center justify-between gap-1 text-xs text-foreground">
        <span className="min-w-0 truncate">{label}</span>
        <Icon icon={Check} className={cn('shrink-0 text-primary transition-opacity', !selected && 'opacity-0')} />
      </span>
    </button>
  )
}
