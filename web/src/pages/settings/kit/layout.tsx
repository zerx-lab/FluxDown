// 设置页布局原语（GPUI `crates/settings/src/ui.rs` 与 `ui/page.rs`：分类页 → 子页 → 分组卡片 → 设置行 → 从属行）。
// - 每个分类有一个主页面，少用的设置放子页，由主页面里的入口行（SubpageRow）进入；子页由地址栏 `?tab=` 决定；
// - 只在某项开启后才有意义的设置是它的从属行（SettingsKids），主项打开时从下方分叉展开；
// - 主页面首个分组带总开关时，其余分组用 `disabled` 停用但仍可见；
// - 同一分组内控件同宽，要更宽只能整组改（SettingsSection `wide`）。

import { Link, useParams, useSearch } from '@tanstack/react-router'
import { ChevronRight, Info } from 'lucide-react'
import { Children, createContext, isValidElement, useContext, useEffect, useLayoutEffect, useRef, useState } from 'react'
import type { CSSProperties, MouseEvent, ReactNode } from 'react'
import { useT } from '../../../i18n'
import { cn } from '../../../lib/cn'
import { Card, Dialog, Icon, Switch, Tooltip, useIsMobile } from '../../../ui'
import { SyncRowMark } from './SyncRowMark'
import { optionalText } from './util'
import { SETTINGS_ERROR_KEYS, clearSettingsError, useSettingsError, useSettingsReadOnly } from './writeStore'

export interface SettingsSubpageDef {
  id: string
  label: string
  content: ReactNode
  /** 页标题右侧的操作（如「添加分类」）。 */
  action?: ReactNode
  /** 内容占满可用宽度（列表 / 表格类）。 */
  wide?: boolean
}

/** 所在分组被总开关停用。 */
const SectionDisabled = createContext(false)
/** 本行是从属行：标题处画通向主项的分叉线。 */
const InKids = createContext(false)

type Slide = 'below' | 'right' | 'left'
const SLIDE: Record<Slide, string> = {
  below: 'animate-fx-page-below',
  right: 'animate-fx-page-right',
  left: 'animate-fx-page-left',
}

function Banner() {
  const t = useT()
  const error = useSettingsError()
  const readOnly = useSettingsReadOnly()
  if (!error && !readOnly) return null
  const text = error
    ? `${t(SETTINGS_ERROR_KEYS[error.kind])}${error.kind === 'invalidArgument' && error.detail ? `: ${error.detail}` : ''}`
    : t('localServiceDisconnected')
  return (
    <div
      role={error ? 'alert' : 'status'}
      className={cn(
        'flex items-start gap-2 rounded-md border px-3 py-2 text-xs',
        error ? 'border-destructive/40 bg-destructive/10 text-destructive' : 'border-hairline bg-nav-hover text-muted-foreground',
      )}
    >
      <span className="min-w-0 flex-1">{text}</span>
      {error ? (
        <button type="button" className="shrink-0 underline coarse:min-h-touch" onClick={clearSettingsError}>
          {t('close')}
        </button>
      ) : null}
    </div>
  )
}

/**
 * 一个设置分类页：`children` 是主页面，`subpages` 由 `?tab=` 选中；未知 id 回退主页面。
 * 子页标题显示「分类 › 子页」，分类名可点回主页面。写回失败 / 连接只读时标题下显示提示条。
 */
export function SettingsPage({
  title,
  subpages,
  action,
  wide = false,
  children,
}: {
  title: string
  subpages?: readonly SettingsSubpageDef[]
  /** 主页面标题右侧的操作。 */
  action?: ReactNode
  wide?: boolean
  children?: ReactNode
}) {
  const t = useT()
  const mobile = useIsMobile()
  const { tab } = useSearch({ strict: false })
  const { category = '' } = useParams({ strict: false })
  const sub = subpages?.find((entry) => entry.id === tab)
  const place = sub?.id ?? ''
  // 换页方向：进入子页从右侧滑入，返回从左侧，切换分类（重新挂载）从下方。
  const [seen, setSeen] = useState<{ place: string; slide: Slide }>({ place, slide: 'below' })
  if (seen.place !== place) setSeen({ place, slide: place === '' ? 'left' : 'right' })

  // 各页各自记住滚动位置：从子页返回时停在原处。
  const body = useRef<HTMLDivElement>(null)
  const offsets = useRef(new Map<string, number>())
  useLayoutEffect(() => {
    if (body.current) body.current.scrollTop = offsets.current.get(place) ?? 0
  }, [place])

  const pageAction = sub ? sub.action : action
  const width = (sub ? sub.wide : wide) ? 'w-full' : 'mx-auto w-full max-w-[760px]'
  // 移动端标题栏已显示分类名，主页面没有操作时不再重复标题。
  const showHeading = !mobile || sub !== undefined || pageAction !== undefined
  return (
    <div className="flex h-full min-h-0 flex-col bg-surface">
      <header className={cn('shrink-0 px-4 desktop:pr-6 desktop:pl-7', showHeading ? 'pt-4 pb-3' : 'pt-3 empty:hidden')}>
        <div className={cn('flex flex-col gap-3', width)}>
          {showHeading ? (
            <div key={place} className={cn('flex min-h-control items-center gap-3', SLIDE[seen.slide])}>
              {sub ? (
                <nav aria-label={t('settings')} className="min-w-0 flex-1">
                  <ol className="flex min-w-0 items-center gap-1 text-title font-semibold">
                    <li className="shrink-0">
                      <Link to="/settings/$category" params={{ category }} className="rounded-sm text-muted-foreground transition-colors hover:text-foreground focus-visible:underline">
                        {title}
                      </Link>
                    </li>
                    <li className="flex min-w-0 items-center gap-1">
                      <Icon icon={ChevronRight} size="md" className="text-text-tertiary" />
                      <h1 aria-current="page" className="truncate text-foreground">
                        {sub.label}
                      </h1>
                    </li>
                  </ol>
                </nav>
              ) : (
                <h1 className={cn('min-w-0 flex-1 truncate text-title font-semibold text-foreground', mobile && 'invisible')}>{title}</h1>
              )}
              {pageAction ? <div className="flex shrink-0 items-center gap-2">{pageAction}</div> : null}
            </div>
          ) : null}
          <Banner />
        </div>
      </header>
      <div
        ref={body}
        onScroll={(event) => offsets.current.set(place, event.currentTarget.scrollTop)}
        className="min-h-0 flex-1 overflow-x-hidden overflow-y-auto px-4 pt-1 pb-safe desktop:pr-6 desktop:pl-7"
      >
        <div key={place} className={cn('flex flex-col gap-6 pb-6', width, SLIDE[seen.slide])}>
          {sub ? sub.content : children}
        </div>
      </div>
    </div>
  )
}

/** 一组设置：可选小节标题 / 说明 + 一张卡片，行间发丝线两端内缩。 */
export function SettingsSection({
  title,
  subtitle,
  action,
  disabled = false,
  wide = false,
  bare = false,
  children,
  className,
}: {
  title?: string
  subtitle?: string
  /** 标题行右侧的操作。 */
  action?: ReactNode
  /** 总开关已关闭：整组停用但仍可见。 */
  disabled?: boolean
  /** 路径、命令、网址等长输入：整组控件改用 320px。 */
  wide?: boolean
  /** 不套卡片，行内容自带外框。 */
  bare?: boolean
  children: ReactNode
  className?: string
}) {
  const inherited = useContext(SectionDisabled)
  const rows = Children.toArray(children)
  if (rows.length === 0) return null
  return (
    <section className={cn('flex w-full flex-col', className)} {...(wide ? { style: { '--settings-control': '320px' } as CSSProperties } : {})}>
      {title || subtitle || action ? (
        <div className="flex w-full items-center justify-between gap-2 pr-1 pb-2 pl-4">
          <div className="flex min-w-0 flex-col gap-0.5">
            {title ? <h2 className="text-sm font-semibold text-foreground">{title}</h2> : null}
            {subtitle ? <p className="text-xs text-muted-foreground">{subtitle}</p> : null}
          </div>
          {action ? <div className="flex shrink-0 items-center gap-2">{action}</div> : null}
        </div>
      ) : null}
      <SectionDisabled value={disabled || inherited}>
        {bare ? (
          <div className="flex w-full flex-col gap-2">{rows}</div>
        ) : (
          <Card className="flex w-full flex-col overflow-hidden [&>*+*]:relative [&>*+*]:after:pointer-events-none [&>*+*]:after:absolute [&>*+*]:after:inset-x-4 [&>*+*]:after:top-0 [&>*+*]:after:h-px [&>*+*]:after:bg-hairline">
            {rows}
          </Card>
        )}
      </SectionDisabled>
    </section>
  )
}

/**
 * 从属行的分叉线：左边框是主干，下边框通向行标题。主干画得足够长，由 SettingsKids 的容器裁到主项下沿，
 * 因此各行高度变化时无需测量。几何同 GPUI `BranchStyle`（主干 5.75、末端 18、缩进 28、圆角 8、线宽 1.5）。
 */
function BranchLine({ className }: { className: string }) {
  return (
    <span
      aria-hidden
      className={cn(
        'pointer-events-none absolute bottom-1/2 h-[4000px] w-[13px] rounded-bl-[8px] border-b-[1.5px] border-l-[1.5px] border-border transition-colors duration-200',
        'group-hover/kid:z-10 group-hover/kid:border-primary group-data-[play=true]/kids:animate-fx-branch-line motion-reduce:transition-none',
        className,
      )}
    />
  )
}

/**
 * 主项及其从属行：`open` 时从属行从主项下方分叉展开，收起动画结束后卸载。
 * 进入页面时已打开的不播放动画。
 */
export function SettingsKids({ row, open, children }: { row: ReactNode; open: boolean; children: ReactNode }) {
  const [state, setState] = useState({ open, mounted: open, play: false })
  if (state.open !== open) setState({ open, mounted: true, play: open })
  const panel = useRef<HTMLDivElement>(null)
  const closing = !state.open && state.mounted
  useEffect(() => {
    const element = panel.current
    if (!closing || !element) return
    let cancelled = false
    // 减弱动效时没有过渡，立即卸载。
    void Promise.allSettled(element.getAnimations().map((animation) => animation.finished)).then(() => {
      if (!cancelled) setState((current) => (current.open ? current : { ...current, mounted: false }))
    })
    return () => {
      cancelled = true
    }
  }, [closing])
  const kids = Children.toArray(children)
  return (
    <div className="w-full">
      {row}
      {state.mounted ? (
        <div
          ref={panel}
          inert={!state.open}
          data-play={state.play}
          className={cn(
            'group/kids grid transition-[grid-template-rows,opacity] duration-300 ease-[cubic-bezier(0.16,1,0.3,1)] motion-reduce:transition-none',
            state.play && 'starting:grid-rows-[0fr] starting:opacity-0',
            state.open ? 'grid-rows-[1fr] opacity-100' : 'grid-rows-[0fr] opacity-0',
          )}
        >
          <div className="relative min-h-0 overflow-hidden">
            <InKids value={true}>
              {kids.map((kid, index) => (
                <div
                  key={(isValidElement(kid) ? kid.key : null) ?? index}
                  className="group/kid w-full pl-7 last:pb-2"
                  style={{ '--fx-branch-index': index } as CSSProperties}
                >
                  {kid}
                </div>
              ))}
            </InKids>
          </div>
        </div>
      ) : null}
    </div>
  )
}

export interface SettingsExplain {
  /** 「?」的悬停提示。 */
  hint: string
  title: string
  /** 空行分段；段首「引导语：」/「Lead: 」加粗成小标题。 */
  body: string
}

/** 标题旁的「?」：点击打开说明对话框。 */
function ExplainButton({ explain }: { explain: SettingsExplain }) {
  const [open, setOpen] = useState(false)
  return (
    <>
      <Tooltip content={explain.hint}>
        <button
          type="button"
          aria-label={explain.hint}
          onClick={() => setOpen(true)}
          className="inline-flex size-3.5 shrink-0 items-center justify-center rounded-full border border-text-tertiary text-[10px] leading-none font-semibold text-text-tertiary hover:border-foreground hover:text-foreground coarse:size-6"
        >
          ?
        </button>
      </Tooltip>
      <Dialog open={open} onOpenChange={setOpen} title={explain.title}>
        <div className="flex flex-col gap-3 text-sm">
          {explain.body.split('\n\n').map((paragraph) => {
            const match = /^(.*?)(：|: )([\s\S]*)$/.exec(paragraph)
            return (
              <div key={paragraph} className="flex flex-col gap-0.5">
                {match ? <div className="font-semibold text-foreground">{match[1]}</div> : null}
                <p className="whitespace-pre-line text-muted-foreground">{(match ? match[3]! : paragraph).trim()}</p>
              </div>
            )
          })}
        </div>
      </Dialog>
    </>
  )
}

/** 行标题 + 说明。说明完整显示；更长的解释收进信息图标，悬停查看，点击在行内展开。 */
function RowLabel({
  title,
  description,
  help,
  explain,
  syncKey,
}: {
  title: ReactNode
  description?: ReactNode
  help?: string | undefined
  explain?: SettingsExplain | undefined
  syncKey?: string | undefined
}) {
  const kid = useContext(InKids)
  const [open, setOpen] = useState(false)
  return (
    <div className="flex min-w-0 flex-col gap-0.5">
      <div className="relative flex items-center gap-1 text-sm text-foreground">
        {kid ? <BranchLine className="-left-[23px]" /> : null}
        <span className="min-w-0">{title}</span>
        {help ? (
          <Tooltip content={<div className="whitespace-pre-line">{help}</div>}>
            <button
              type="button"
              aria-expanded={open}
              aria-label={help}
              onClick={() => setOpen((value) => !value)}
              className="inline-flex shrink-0 items-center justify-center rounded-sm text-text-tertiary hover:text-foreground coarse:size-8"
            >
              <Icon icon={Info} size="sm" />
            </button>
          </Tooltip>
        ) : null}
        {explain ? <ExplainButton explain={explain} /> : null}
        {syncKey !== undefined ? <SyncRowMark syncKey={syncKey} /> : null}
      </div>
      {description ? <div className="text-xs text-muted-foreground">{description}</div> : null}
      {help && open ? <div className="animate-fx-fade whitespace-pre-line text-xs text-muted-foreground">{help}</div> : null}
    </div>
  )
}

/** 整行可点的行：悬停 / 按下底块相对行内缩 3px。 */
const ACTIVE_ROW =
  'cursor-pointer before:pointer-events-none before:absolute before:inset-[3px] before:rounded-md before:transition-colors hover:before:bg-nav-hover active:before:bg-nav-selected'

/** 点击落在行内自带行为的元素上时，不再触发整行动作。 */
function hitsControl(event: MouseEvent<HTMLElement>): boolean {
  const target = event.target
  // 对话框等浮层经 React 树冒泡到行上，但不在行的 DOM 内。
  if (!(target instanceof Element) || !event.currentTarget.contains(target)) return true
  return target.closest('button, a, input, select, textarea, label') !== null
}

/**
 * 「标题 + 说明 + 右侧控件」行。
 * - 桌面：标题列（保底 160px）与控件同一行；`vertical` 时控件在标题下方独占一行。
 * - 移动端：默认控件换到标题下方全宽；`compact`（开关等小控件）保持同行。
 */
export function SettingsRow({
  title,
  description,
  help,
  explain,
  children,
  footer,
  vertical = false,
  compact = false,
  disabled = false,
  onActivate,
  className,
  syncKey,
}: {
  title: ReactNode
  description?: ReactNode
  /** 标题旁信息图标：悬停查看，点击在行内展开。 */
  help?: string | undefined
  /** 标题旁「?」：点击打开说明对话框。 */
  explain?: SettingsExplain | undefined
  children?: ReactNode
  /** 行下方附加区（随值动态出现的提示等），与本行同属一格。 */
  footer?: ReactNode
  vertical?: boolean
  compact?: boolean
  disabled?: boolean
  /** 点击行内空白处的动作（开关行切换）；键盘操作仍由控件自身承担。 */
  onActivate?: (() => void) | undefined
  className?: string
  /** 此行绑定的同步目录键：同步中的行在标题旁显示云标记，点击切换该键（无键 / 目录外 / 未登录同步时不显示）。 */
  syncKey?: string | undefined
}) {
  const off = useContext(SectionDisabled) || disabled
  const label = <RowLabel title={title} description={description} help={help} explain={explain} syncKey={syncKey} />
  return (
    <div
      inert={off}
      className={cn('relative w-full transition-opacity', off && 'opacity-50', onActivate && ACTIVE_ROW, className)}
      onClick={onActivate ? (event) => (hitsControl(event) ? undefined : onActivate()) : undefined}
    >
      <div
        className={cn(
          'relative w-full px-4',
          vertical ? 'flex flex-col gap-2 py-3' : 'flex min-h-[calc(var(--fx-density-control)+20px)] gap-3 py-2 desktop:items-center desktop:gap-6',
          !vertical && !compact && 'mobile:flex-col mobile:py-3',
          !vertical && compact && 'items-center coarse:min-h-touch',
        )}
      >
        <div className={cn('min-w-0', !vertical && 'flex-1 desktop:min-w-[160px]')}>{label}</div>
        {children ? <div className={cn('min-w-0', vertical ? 'w-full' : compact ? 'shrink-0' : 'mobile:w-full desktop:max-w-full')}>{children}</div> : null}
      </div>
      {footer === undefined ? null : <div className="relative px-4">{footer}</div>}
    </div>
  )
}

/** 开关行：整行可点切换。 */
export function SettingsSwitchRow({
  title,
  checked,
  onCheckedChange,
  switchDisabled = false,
  ...row
}: {
  title: string
  description?: ReactNode
  help?: string | undefined
  explain?: SettingsExplain | undefined
  checked: boolean
  onCheckedChange: (checked: boolean) => void
  footer?: ReactNode
  /** 整行停用并变淡。 */
  disabled?: boolean
  /** 只停用开关本身（只读连接）。 */
  switchDisabled?: boolean
  syncKey?: string | undefined
}) {
  return (
    <SettingsRow title={title} compact {...row} onActivate={switchDisabled ? undefined : () => onCheckedChange(!checked)}>
      <Switch checked={checked} disabled={switchDisabled} onCheckedChange={onCheckedChange} aria-label={title} />
    </SettingsRow>
  )
}

/**
 * 入口行：右侧显示当前值与箭头，整行可点。
 * `tab` 进入本分类的子页，`href` 在新标签页打开网址，`onOpen` 执行动作（打开对话框等）。
 */
export function SettingsLinkRow({
  title,
  description,
  value,
  disabled = false,
  ...target
}: {
  title: ReactNode
  description?: ReactNode
  value?: ReactNode
  disabled?: boolean
} & ({ tab: string } | { href: string } | { onOpen: () => void })) {
  const { category = '' } = useParams({ strict: false })
  const off = useContext(SectionDisabled) || disabled
  const className = cn(
    'relative flex min-h-[calc(var(--fx-density-control)+20px)] w-full items-center gap-6 px-4 py-2 text-left transition-opacity coarse:min-h-touch',
    'focus-visible:outline-2 focus-visible:-outline-offset-2 focus-visible:outline-ring',
    ACTIVE_ROW,
    off && 'opacity-50',
  )
  const content = (
    <>
      <div className="relative min-w-0 flex-1 desktop:min-w-[160px]">
        <RowLabel title={title} description={description} />
      </div>
      <span className="relative flex min-w-0 items-center gap-1 text-sm text-muted-foreground">
        {value ? <span className="min-w-0 max-w-[320px] truncate">{value}</span> : null}
        <Icon icon={ChevronRight} size="md" />
      </span>
    </>
  )
  if ('tab' in target) {
    return (
      <Link to="/settings/$category" params={{ category }} search={{ tab: target.tab }} inert={off} className={className}>
        {content}
      </Link>
    )
  }
  if ('href' in target) {
    return (
      <a href={target.href} target="_blank" rel="noreferrer" inert={off} className={className}>
        {content}
      </a>
    )
  }
  return (
    <button type="button" inert={off} onClick={target.onOpen} className={className}>
      {content}
    </button>
  )
}

/** 子页入口行（GPUI `SectionContext::subpage`）：标题 `setSub{name}`，可缺省的说明 `…Desc`。 */
export function SubpageRow({ tab, name, value, disabled = false }: { tab: string; name: string; value?: ReactNode; disabled?: boolean }) {
  const t = useT()
  return <SettingsLinkRow title={t(`setSub${name}`)} description={optionalText(t, `setSub${name}Desc`)} value={value} tab={tab} disabled={disabled} />
}

/** 整行自渲染（列表、按钮组）。 */
export function SettingsCustomRow({ children, className }: { children: ReactNode; className?: string }) {
  const kid = useContext(InKids)
  const off = useContext(SectionDisabled)
  return (
    <div inert={off} className={cn('relative w-full px-4 py-3 transition-opacity', off && 'opacity-50', className)}>
      {kid ? <BranchLine className="-left-[7px]" /> : null}
      {children}
    </div>
  )
}
