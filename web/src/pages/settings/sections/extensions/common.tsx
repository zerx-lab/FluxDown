// 插件页共用的版式小积木（对应 GPUI `crates/extensions/src/ui.rs`）：图标块、状态与风险标签、
// 提示条、分区标题、列表卡片、搜索框与市场安装按钮。

import { CircleAlert, Search, Shield, TriangleAlert, X } from 'lucide-react'
import type { LucideIcon } from 'lucide-react'
import type { ReactNode } from 'react'
import { useT } from '../../../../i18n'
import { cn } from '../../../../lib/cn'
import { copyText } from '../../../../lib/copy'
import type { MarketEntryDto } from '../../../../lib/rpc'
import { Badge, Button, Card, Icon, Input, Tooltip } from '../../../../ui'
import { riskKeys, safeHttpUrl } from './logic'
import type { MarketAction } from './logic'

/** 图标按钮：桌面悬浮提示，触屏靠 aria-label；命中区随指针档位放大。次要图标灰，`destructive` 悬浮变危险色。 */
export function IconButton({
  icon,
  label,
  onClick,
  disabled,
  loading,
  destructive = false,
}: {
  icon: LucideIcon
  label: string
  onClick: () => void
  disabled?: boolean
  loading?: boolean
  destructive?: boolean
}) {
  return (
    <Tooltip content={label}>
      <Button
        variant="ghost"
        iconOnly
        aria-label={label}
        onClick={onClick}
        disabled={disabled}
        loading={loading}
        className={cn('text-muted-foreground', destructive ? 'hover:text-destructive' : 'hover:text-foreground')}
      >
        {loading ? null : <Icon icon={icon} size="md" />}
      </Button>
    </Tooltip>
  )
}

/** 主页地址的展示文本：去掉协议、`www.` 与末尾斜杠；链接目标仍用原地址。 */
function displayUrl(url: string): string {
  const trimmed = url.trim()
  const short = trimmed.replace(/^[a-z][a-z\d+.-]*:\/\//i, '').replace(/^www\./, '').replace(/\/+$/, '')
  return short === '' ? trimmed : short
}

/** 外链：只放行 http(s)，其余原样当文本展示；长 URL 截断而不撑破布局。`short` = 列表行的缩略灰色样式。 */
export function ExtLink({ href, short = false, className }: { href: string; short?: boolean; className?: string }) {
  const safe = safeHttpUrl(href)
  const text = short ? displayUrl(href) : href
  if (!safe) return <span className={cn('min-w-0 max-w-full truncate text-xs text-muted-foreground', className)}>{text}</span>
  return (
    <a
      href={safe}
      target="_blank"
      rel="noopener noreferrer"
      className={cn(
        'min-w-0 max-w-full truncate text-xs',
        short ? 'text-muted-foreground underline decoration-muted-foreground/40 hover:text-foreground' : 'text-accent-text hover:underline',
        className,
      )}
    >
      {text}
    </a>
  )
}

/** 列表卡片：一张 surface 卡片内纵向排列各行，行间 hairline 分隔。 */
export function ListCard({ children }: { children: ReactNode }) {
  return <Card className="flex w-full flex-col overflow-hidden [&>*+*]:border-t [&>*+*]:border-hairline">{children}</Card>
}

/** 分区标题：可选计数与说明，标题与行文字共用一条左边线。 */
export function SectionHeader({ title, count, hint }: { title: string; count?: number; hint?: string }) {
  return (
    <div className="flex w-full flex-col gap-0.5 pt-3 pl-4">
      <div className="flex items-center gap-2">
        <h2 className="text-sm font-semibold text-foreground">{title}</h2>
        {count === undefined ? null : <span className="tabular text-xs text-muted-foreground">{count}</span>}
      </div>
      {hint ? <p className="text-xs text-muted-foreground">{hint}</p> : null}
    </div>
  )
}

/** 图标块：圆角浅底上的线性图标；`dimmed` 表示插件 / 组件未在运行。 */
export function Tile({ icon, dimmed = false, className }: { icon: LucideIcon; dimmed?: boolean; className?: string }) {
  return (
    <span className={cn('flex size-9 shrink-0 items-center justify-center rounded-md bg-muted', dimmed ? 'text-text-tertiary' : 'text-foreground', className)}>
      <Icon icon={icon} />
    </span>
  )
}

export type StatusTone = 'success' | 'warning' | 'destructive' | 'muted'

const DOT: Record<StatusTone, string> = {
  success: 'bg-success',
  warning: 'bg-warning',
  destructive: 'bg-destructive',
  muted: 'bg-muted-foreground',
}

/** 状态：圆点 + 文字。 */
export function StatusDot({ tone, children }: { tone: StatusTone; children: ReactNode }) {
  return (
    <span className="inline-flex shrink-0 items-center gap-1 text-xs text-muted-foreground">
      <span className={cn('size-1.5 shrink-0 rounded-full', DOT[tone])} aria-hidden />
      {children}
    </span>
  )
}

/** 风险等级标签（盾牌 + 名称，悬停给出说明）：standard 中性、elevated warning、full destructive。 */
export function RiskBadge({ risk }: { risk: string }) {
  const t = useT()
  const keys = riskKeys(risk)
  return (
    <span title={t(keys.tooltip)} className="inline-flex shrink-0">
      <Badge tone={risk === 'full' ? 'destructive' : risk === 'elevated' ? 'warning' : 'neutral'} className="gap-1">
        <Icon icon={Shield} size="sm" />
        {t(keys.label)}
      </Badge>
    </span>
  )
}

const NOTICE: Record<'info' | 'warning' | 'destructive', { box: string; icon: string }> = {
  info: { box: 'bg-info/8', icon: 'text-info' },
  warning: { box: 'bg-warning/8', icon: 'text-warning' },
  destructive: { box: 'bg-destructive/8', icon: 'text-destructive' },
}

/** 整条提示：浅色底 + 图标 + 文字，可带一个操作。 */
export function Notice({ tone, action, children }: { tone: keyof typeof NOTICE; action?: ReactNode; children: ReactNode }) {
  return (
    <div role="status" className={cn('flex w-full flex-wrap items-center gap-2 rounded-md px-2 py-1', NOTICE[tone].box)}>
      <Icon icon={TriangleAlert} size="sm" className={NOTICE[tone].icon} />
      <div className="min-w-0 flex-[1_1_10rem] whitespace-pre-wrap break-words text-xs text-foreground">{children}</div>
      {action}
    </div>
  )
}

/** 状态行：着色图标 + xs 文字（文字保持二级色，只有图标承载状态色）。 */
export function StatusLine({ icon = CircleAlert, iconClass = 'text-destructive', children }: { icon?: LucideIcon; iconClass?: string; children: ReactNode }) {
  return (
    <div className="flex w-full min-w-0 items-start gap-2 text-xs text-muted-foreground">
      <span className="flex h-[1.25em] flex-none items-center">
        <Icon icon={icon} size="md" className={iconClass} />
      </span>
      <div className="min-w-0 flex-1 break-words">{children}</div>
    </div>
  )
}

/** 安装 / 重载失败提示：原因 + 复制 / 关闭。 */
export function InstallFailure({ message, onClose }: { message: string; onClose: () => void }) {
  const t = useT()
  return (
    <div role="alert" className="flex w-full min-w-0 flex-col items-start gap-1">
      <Notice tone="destructive">{message}</Notice>
      <div className="flex gap-2">
        <Button variant="outline" onClick={() => copyText(message)}>{t('pluginLoadErrorCopy')}</Button>
        <Button variant="ghost" onClick={onClose}>{t('close')}</Button>
      </div>
    </div>
  )
}

/** 市场式搜索框（公开市场与专属插件区共用）：搜索图标 / 清除按钮；`onChange` 收到清除后的空串。 */
export function MarketSearchInput({ value, onChange }: { value: string; onChange: (value: string) => void }) {
  const t = useT()
  return (
    <Input
      inputMode="search"
      className="coarse:pr-12"
      value={value}
      placeholder={t('marketSearchPlaceholder')}
      aria-label={t('marketSearchPlaceholder')}
      onChange={(event) => onChange(event.target.value)}
      trailing={
        value === '' ? (
          <span className="pr-2 text-text-tertiary">
            <Icon icon={Search} size="md" />
          </span>
        ) : (
          <Button variant="ghost" iconOnly className="text-muted-foreground hover:text-foreground" aria-label={t('componentsManualPathClear')} onClick={() => onChange('')}>
            <Icon icon={X} size="md" />
          </Button>
        )
      }
    />
  )
}

const ACTION_KEYS: Record<MarketAction, string> = {
  install: 'marketInstallButton',
  update: 'marketUpdateButton',
  installed: 'marketInstalledButton',
  unavailable: 'marketUnavailableButton',
  needsAppUpdate: 'marketNeedsAppUpdate',
}

/** 市场安装 / 更新按钮：按状态取文案与外观，不同文案保持最小同宽。 */
export function MarketActionButton({
  entry,
  action,
  pending,
  disabled,
  onClick,
}: {
  entry: MarketEntryDto
  action: MarketAction
  pending: boolean
  disabled: boolean
  onClick: () => void
}) {
  const t = useT()
  const actionable = action === 'install' || action === 'update'
  const key = pending && actionable ? (action === 'update' ? 'marketUpdatingButton' : 'marketInstallingButton') : ACTION_KEYS[action]
  return (
    <Button
      variant={action === 'install' ? 'primary' : 'outline'}
      className="min-w-[76px] shrink-0"
      loading={pending}
      disabled={!actionable || pending || disabled}
      onClick={onClick}
    >
      {t(key, { version: entry.minAppVersion })}
    </Button>
  )
}
