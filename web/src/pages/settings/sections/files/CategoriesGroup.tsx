// 分类子页（crates/settings/src/sections/categories.rs）：分类列表、按分类建立文件夹、恢复默认分类。
// 排序：拖动左侧抓手（指针事件，鼠标 / 触屏通用）；抓手获得焦点后也可用上下方向键移动。

import { GripVertical } from 'lucide-react'
import { useRef, useState } from 'react'
import type { KeyboardEvent, PointerEvent } from 'react'
import { useT } from '../../../../i18n'
import { categoryIconByKey } from '../../../../lib/category-icons'
import { cn } from '../../../../lib/cn'
import type { CustomCategoryDto } from '../../../../lib/rpc'
import { Badge, Button, Icon, confirmDialog } from '../../../../ui'
import { PathText } from '../../../../ui/PathText'
import { SettingsCustomRow, SettingsRow, SettingsSection, settingText, useDaemonValue, useSettingsReadOnly } from '../../kit'
import { CategoryDialog } from './CategoryDialog'
import {
  applyAutoDirs,
  builtinDefaults,
  displayName,
  reorderCategories,
  useCategories,
  writeCategories,
} from './categoryModel'

/** 页标题右侧的「添加分类」。 */
export function AddCategoryButton() {
  const t = useT()
  const readOnly = useSettingsReadOnly()
  const [open, setOpen] = useState(false)
  return (
    <>
      <Button variant="primary" disabled={readOnly} onClick={() => setOpen(true)}>
        {t('addCategory')}
      </Button>
      {open ? <CategoryDialog existing={null} onClose={() => setOpen(false)} /> : null}
    </>
  )
}

interface Drag {
  id: string
  over: string
}

function CategoryList({ list, disabled }: { list: readonly CustomCategoryDto[]; disabled: boolean }) {
  const t = useT()
  const [editing, setEditing] = useState<CustomCategoryDto | null>(null)
  const [drag, setDrag] = useState<Drag | null>(null)
  const dragRef = useRef<Drag | null>(null)
  const rowRefs = useRef(new Map<string, HTMLDivElement>())

  const move = (from: string, to: string) => {
    const next = reorderCategories(list, from, to)
    if (next) writeCategories(next)
  }
  /** 指针所在的行；越过首尾时取首行 / 末行。 */
  const rowUnder = (clientY: number): string | null => {
    let hit: string | null = null
    for (const entry of list) {
      const rect = rowRefs.current.get(entry.id)?.getBoundingClientRect()
      if (!rect) continue
      if (clientY < rect.bottom) return entry.id
      hit = entry.id
    }
    return hit
  }
  const onHandleDown = (event: PointerEvent<HTMLButtonElement>, id: string) => {
    if (event.pointerType === 'mouse' && event.button !== 0) return
    event.preventDefault()
    event.currentTarget.setPointerCapture(event.pointerId)
    dragRef.current = { id, over: id }
    setDrag(dragRef.current)
  }
  const onHandleMove = (event: PointerEvent<HTMLButtonElement>) => {
    const current = dragRef.current
    if (!current) return
    const over = rowUnder(event.clientY)
    if (over === null || over === current.over) return
    dragRef.current = { id: current.id, over }
    setDrag(dragRef.current)
  }
  const endDrag = (commit: boolean) => {
    const current = dragRef.current
    dragRef.current = null
    setDrag(null)
    if (commit && current) move(current.id, current.over)
  }
  const onHandleKey = (event: KeyboardEvent<HTMLButtonElement>, index: number, id: string) => {
    const step = event.key === 'ArrowUp' ? -1 : event.key === 'ArrowDown' ? 1 : 0
    if (step === 0) return
    event.preventDefault()
    const target = list[index + step]
    if (target) move(id, target.id)
  }

  return (
    <>
      {list.map((entry, index) => {
        const name = displayName(t, entry)
        const details =
          entry.matchMode === 'regex'
            ? `${t('regexLabel')}: ${entry.regexPattern}`
            : entry.matchMode === 'url'
              ? `${t('urlPatternLabel')}: ${entry.urlPattern}`
              : entry.extensions.map((ext) => `.${ext}`).join(', ')
        return (
          <div
            key={entry.id}
            ref={(element) => {
              if (element) rowRefs.current.set(entry.id, element)
              else rowRefs.current.delete(entry.id)
            }}
            className={cn(
              'flex flex-wrap items-center gap-x-2 gap-y-1 rounded-md border border-transparent px-2 py-1 hover:bg-row-hover',
              drag?.id === entry.id && 'opacity-50',
              drag !== null && drag.over === entry.id && drag.id !== entry.id && 'border-primary',
            )}
          >
            <button
              type="button"
              aria-label={`${name} · ${t('moveUpAction')} / ${t('moveDownAction')}`}
              disabled={disabled}
              onPointerDown={(event) => onHandleDown(event, entry.id)}
              onPointerMove={onHandleMove}
              onPointerUp={() => endDrag(true)}
              onPointerCancel={() => endDrag(false)}
              onKeyDown={(event) => onHandleKey(event, index, entry.id)}
              className="inline-flex min-h-control min-w-6 shrink-0 cursor-grab touch-none items-center justify-center rounded-sm text-text-tertiary hover:bg-muted hover:text-foreground active:cursor-grabbing disabled:pointer-events-none coarse:min-h-touch coarse:min-w-touch"
            >
              <Icon icon={GripVertical} size="md" />
            </button>
            <Icon icon={categoryIconByKey(entry.icon)} size="lg" className="shrink-0 text-muted-foreground" />
            <div className="flex min-w-0 flex-1 basis-32 flex-col gap-0.5">
              <div className="flex items-center gap-2 text-sm text-foreground">
                <span className="min-w-0 truncate">{name}</span>
                <Badge className="shrink-0">{t(entry.isBuiltin ? 'builtinCategory' : 'customCategory')}</Badge>
              </div>
              {details ? <div className="truncate text-xs text-muted-foreground">{details}</div> : null}
              {entry.saveDir ? <PathText path={entry.saveDir} className="text-xs text-text-tertiary" /> : null}
            </div>
            <div className="ml-auto flex shrink-0 items-center gap-2">
              <Button variant="outline" disabled={disabled} onClick={() => setEditing(entry)}>
                {t('editCategory')}
              </Button>
              {/* 内置分类不能删除，不摆一排灰掉的按钮。 */}
              {entry.isBuiltin ? null : (
                <Button variant="ghost" className="text-destructive" disabled={disabled} onClick={() => writeCategories(list.filter((item) => item.id !== entry.id))}>
                  {t('delete')}
                </Button>
              )}
            </div>
          </div>
        )
      })}
      {editing ? <CategoryDialog existing={editing} onClose={() => setEditing(null)} /> : null}
    </>
  )
}

export function CategoriesGroup() {
  const t = useT()
  const disabled = useSettingsReadOnly()
  const list = useCategories()
  const defaultDir = useDaemonValue('default_save_dir')

  const reset = async () => {
    const ok = await confirmDialog({
      title: t('setResetBuiltinCategories'),
      description: t('resetAllCategoriesConfirm'),
      intent: 'destructive',
      okLabel: t('setRestore'),
    })
    if (ok) writeCategories(builtinDefaults())
  }

  return (
    <>
      <SettingsSection subtitle={t('setSubCategoriesNote')}>
        <SettingsCustomRow className="flex flex-col gap-0.5 px-2 py-2">
          <CategoryList list={list} disabled={disabled} />
        </SettingsCustomRow>
      </SettingsSection>
      <SettingsSection>
        <SettingsRow {...settingText(t, 'AutoCategoryDirs')} compact>
          <Button
            variant="outline"
            disabled={disabled || defaultDir.trim() === ''}
            onClick={() => {
              const next = applyAutoDirs(list, defaultDir)
              if (next) writeCategories(next)
            }}
          >
            {t('setApply')}
          </Button>
        </SettingsRow>
        <SettingsRow {...settingText(t, 'ResetBuiltinCategories')} compact>
          <Button variant="outline" disabled={disabled} onClick={() => void reset()}>
            {t('setRestore')}
          </Button>
        </SettingsRow>
      </SettingsSection>
    </>
  )
}
