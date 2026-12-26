// 推介页共用小部件（GPUI referral/render.rs）：加载骨架 / 加载失败 / 空状态 / 分页条。

import { ChevronLeft, ChevronRight, Gift } from 'lucide-react'
import type { ReactNode } from 'react'
import { useT } from '../../../../i18n'
import { Button, Icon } from '../../../../ui'
import { SettingsCustomRow, SettingsSection } from '../../kit'
import { pageCount, REFERRAL_PAGE_SIZE } from '../account/billing'
import { Notice } from '../account/parts'

const SKELETON_ROWS = [0, 1, 2]

export function LoadingBlock() {
  return (
    <SettingsSection>
      {SKELETON_ROWS.map((row) => (
        <SettingsCustomRow key={row} className="py-2">
          <div className="flex flex-col gap-1">
            <div className="h-5 w-36 animate-pulse rounded-sm bg-muted" />
            <div className="h-4 w-56 max-w-full animate-pulse rounded-sm bg-muted" />
          </div>
        </SettingsCustomRow>
      ))}
    </SettingsSection>
  )
}

export function LoadFailed({ message, onRetry }: { message: string; onRetry: () => void }) {
  const t = useT()
  return (
    <div className="flex flex-col items-center gap-3 py-4">
      <Notice tone="destructive">{message}</Notice>
      <Button onClick={onRetry}>{t('accountDevicesRetry')}</Button>
    </div>
  )
}

export function ReferralEmpty({ children }: { children: ReactNode }) {
  return (
    <div className="flex flex-col items-center gap-2 py-8 text-center">
      <Gift strokeWidth={1.5} className="size-8 text-text-tertiary" aria-hidden />
      <div className="text-sm text-muted-foreground">{children}</div>
    </div>
  )
}

/** 多页时才渲染：上一页 / 「第 x / y 页」/ 下一页。 */
export function Pager({ page, total, onPage }: { page: number; total: number; onPage: (page: number) => void }) {
  const t = useT()
  const pages = pageCount(total, REFERRAL_PAGE_SIZE)
  if (pages <= 1) return null
  return (
    <div className="flex items-center justify-center gap-3">
      <Button variant="ghost" iconOnly aria-label={t('progressWindowPrevious')} disabled={page <= 1} onClick={() => onPage(page - 1)}>
        <Icon icon={ChevronLeft} />
      </Button>
      <span className="text-xs text-muted-foreground tabular">{t('accountReferralPageIndicator', { x: page, y: pages })}</span>
      <Button variant="ghost" iconOnly aria-label={t('progressWindowNext')} disabled={page >= pages} onClick={() => onPage(page + 1)}>
        <Icon icon={ChevronRight} />
      </Button>
    </div>
  )
}
