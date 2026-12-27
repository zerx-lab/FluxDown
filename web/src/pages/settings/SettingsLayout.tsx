// 设置：Web 里是整页（没有独立窗口）。桌面 = 左侧 200px 分类导航 + 内容；
// 移动端 = `/settings` 显示分类列表，进入分类后整屏内容 + 标题栏返回键。
// 分类内容见 categories.ts；此文件只负责布局与导航，不含具体设置项。

import { Link, Navigate, Outlet, useLocation, useNavigate, useParams, useSearch } from '@tanstack/react-router'
import { ChevronLeft, ChevronRight } from 'lucide-react'
import { Fragment, useLayoutEffect, useRef, useState } from 'react'
import { useT } from '../../i18n'
import { cn } from '../../lib/cn'
import { useConnection } from '../../lib/rpc'
import { TitleBarSlot } from '../../shell'
import { Button, Icon, Input, Spinner, useIsMobile } from '../../ui'
import { MOVED_CATEGORIES, SETTINGS_CATEGORIES, findSettingsCategory } from './categories'

function CategoryList({ activeId }: { activeId: string | null }) {
  const t = useT()
  const [search, setSearch] = useState('')
  const query = search.trim().toLowerCase()
  const visible = query ? SETTINGS_CATEGORIES.filter((category) => {
    const keys = [category.labelKey, `${category.labelKey}Keywords`]
    if (category.groupKey) keys.push(category.groupKey)
    if (category.id === 'doctor') keys.push('downloadDiagTitle', 'webDiagDescription', 'doctorTitle', 'webDiagAliases')
    return keys.some((key) => t(key).toLowerCase().includes(query))
  }) : SETTINGS_CATEGORIES
  const list = useRef<HTMLUListElement>(null)
  // 选中底块随选中项滑动（GPUI `SlidingHighlight`）；移动端列表没有选中项。
  const [highlight, setHighlight] = useState<{ top: number; height: number } | null>(null)
  useLayoutEffect(() => {
    const element = list.current
    if (!element) return
    const measure = () => {
      const row = element.querySelector<HTMLElement>('[aria-current="page"]')?.parentElement
      setHighlight(row ? { top: row.offsetTop, height: row.offsetHeight } : null)
    }
    measure()
    const observer = new ResizeObserver(measure)
    observer.observe(element)
    return () => observer.disconnect()
  }, [activeId, query, t])
  return (
    <ul ref={list} className="relative flex flex-col gap-0.5">
      {highlight ? (
        <li
          aria-hidden
          className="pointer-events-none absolute inset-x-0 top-0 rounded-[var(--fx-components-nav-item-radius)] bg-nav-selected transition-[translate,height] duration-300 ease-[cubic-bezier(0.16,1,0.3,1)] motion-reduce:transition-none"
          style={{ translate: `0 ${highlight.top}px`, height: highlight.height }}
        />
      ) : null}
      <li className="pb-1">
        <Input type="search" aria-label={t('settingsSearchHint')} placeholder={t('settingsSearchHint')} value={search} onChange={(event) => setSearch(event.target.value)} />
      </li>
      {!visible.length ? <li className="p-2 text-sm text-muted-foreground">{t('settingsSearchNoResults')}</li> : null}
      {visible.map((category, index) => {
        const active = category.id === activeId
        const heading = category.groupKey !== visible[index - 1]?.groupKey ? category.groupKey : undefined
        return (
          <Fragment key={category.id}>
            {heading ? <li className="flex h-[34px] shrink-0 items-end px-2 pb-1 text-caption font-medium text-text-tertiary mobile:px-3">{t(heading)}</li> : null}
            <li className="relative">
              <Link
                to="/settings/$category"
                params={{ category: category.id }}
                aria-current={active ? 'page' : undefined}
                className={cn(
                  'flex h-nav-row items-center gap-2 rounded-[var(--fx-components-nav-item-radius)] px-2 text-sm text-foreground transition-colors hover:bg-nav-hover mobile:min-h-touch mobile:gap-3 mobile:px-3',
                  active && 'hover:bg-transparent',
                )}
              >
                <Icon icon={category.icon} className={cn('text-muted-foreground', active && 'text-nav-selected-icon')} />
                <span className="min-w-0 flex-1 truncate">{t(category.labelKey)}</span>
                <Icon icon={ChevronRight} className="text-text-tertiary desktop:hidden" />
              </Link>
            </li>
          </Fragment>
        )
      })}
    </ul>
  )
}

/** `/settings` 索引：桌面跳到「通用」（GPUI `DEFAULT_PAGE`），移动端显示分类列表。 */
export function SettingsIndex() {
  const mobile = useIsMobile()
  if (!mobile) return <Navigate to="/settings/$category" params={{ category: 'general' }} replace />
  return (
    <div className="h-full overflow-y-auto">
      <div className="p-2">
        <CategoryList activeId={null} />
      </div>
    </div>
  )
}

export function SettingsLayout() {
  const t = useT()
  const mobile = useIsMobile()
  const navigate = useNavigate()
  const { pathname } = useLocation()
  const { tab } = useSearch({ strict: false })
  const activeId = pathname.startsWith('/settings/') ? (pathname.split('/')[2] ?? null) : null
  const active = activeId ? findSettingsCategory(activeId) : undefined

  return (
    <div className="flex h-full min-h-0">
      <TitleBarSlot>
        {mobile && active ? (
          <>
            <Button variant="ghost" iconOnly aria-label={t('back')} onClick={() => (tab ? navigate({ to: '/settings/$category', params: { category: active.id } }) : navigate({ to: '/settings' }))}>
              <Icon icon={ChevronLeft} />
            </Button>
            <span className="min-w-0 flex-1 truncate text-sm font-medium text-foreground">{t(active.labelKey)}</span>
          </>
        ) : (
          <span className="min-w-0 flex-1 truncate text-sm font-medium text-foreground">{t('settings')}</span>
        )}
      </TitleBarSlot>
      {mobile ? null : (
        <aside className="w-[200px] shrink-0 overflow-y-auto border-r border-hairline bg-chrome px-2 py-3">
          <CategoryList activeId={activeId} />
        </aside>
      )}
      <div className="min-h-0 min-w-0 flex-1 overflow-hidden">
        <Outlet />
      </div>
    </div>
  )
}

/**
 * 首次连接是否已有结果。刷新或直接打开子页时，页面挂载即发请求会早于连接就绪而报错，所以先等连接；
 * 之后断线重连不再卸载页面，只读处理由各控件负责。
 */
function useConnectionSettled(): boolean {
  const { phase } = useConnection()
  const [settled, setSettled] = useState(false)
  const now = phase !== 'idle' && phase !== 'connecting' && phase !== 'syncing'
  if (now && !settled) setSettled(true)
  return settled || now
}

/** `/settings/$category`：渲染注册表里对应分类的组件；已撤销的分类 id 重定向到承接内容的分类。 */
export function SettingsCategoryRoute() {
  const { category = '' } = useParams({ strict: false })
  const settled = useConnectionSettled()
  const moved = MOVED_CATEGORIES[category]
  if (moved) return <Navigate to="/settings/$category" params={{ category: moved }} replace />
  const entry = findSettingsCategory(category)
  if (!entry) return <Navigate to="/settings" replace />
  if (!settled) {
    return (
      <div className="flex h-full items-center justify-center">
        <Spinner />
      </div>
    )
  }
  const Content = entry.Component
  return <Content />
}
