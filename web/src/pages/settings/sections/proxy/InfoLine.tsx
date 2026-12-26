import { Info } from 'lucide-react'
import { cn } from '../../../../lib/cn'
import { Icon } from '../../../../ui'
import { SettingsCustomRow } from '../../kit'

/** info 图标 + 说明文字（行内附加区用）。 */
export function InfoNote({ text, className }: { text: string; className?: string }) {
  return (
    <div className={cn('flex items-start gap-2', className)}>
      <Icon icon={Info} size="md" className="mt-0.5 shrink-0 text-text-tertiary" />
      <span className="min-w-0 flex-1 text-xs text-muted-foreground">{text}</span>
    </div>
  )
}

/** info 图标 + 说明文字的整行。 */
export function InfoLine({ text }: { text: string }) {
  return (
    <SettingsCustomRow>
      <InfoNote text={text} />
    </SettingsCustomRow>
  )
}
