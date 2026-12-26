// 设置控件与「绑定到配置键」的行（GPUI `SectionContext::daemon_* / pref_*`）。

import { useEffect, useEffectEvent, useRef, useState } from 'react'
import type { ReactNode } from 'react'
import { useT } from '../../../i18n'
import { cn } from '../../../lib/cn'
import { daemonConfigField } from '../../../lib/rpc'
import { Input, Select } from '../../../ui'
import type { SelectOption } from '../../../ui'
import { SettingsRow, SettingsSwitchRow } from './layout'
import { WIDTH_CONTROL, camel, formatNumber, settingText } from './util'
import {
  setDaemon,
  setDaemonBool,
  setDaemonNumber,
  setPref,
  useDaemonBool,
  useDaemonNumber,
  useDaemonValue,
  usePrefBoolean,
  usePrefString,
} from './writeStore'
import { daemonSyncKey, prefSyncKey } from '../../../lib/settingsCatalog'

// ── 基础控件 ──

/**
 * 数字输入：草稿文本本地维护，解析成功即提交（夹到 min..max），失焦时回显夹取后的值。
 * `unit` 是框内右侧的固定单位；`zeroLabel` 是 0 的含义（如「不限」）：值为 0 时框内留空并以占位文字显示它，清空输入即写入 0。
 */
export function NumberField({
  value,
  min,
  max,
  step = 1,
  unit,
  zeroLabel,
  onCommit,
  disabled,
  className,
  float = false,
  'aria-label': ariaLabel,
}: {
  value: number
  min?: number
  max?: number
  step?: number
  unit?: string
  zeroLabel?: string
  onCommit: (value: number) => void
  disabled?: boolean
  className?: string
  float?: boolean
  'aria-label'?: string
}) {
  const [draft, setDraft] = useState<string | null>(null)
  const clamp = (n: number) => Math.min(max ?? Number.POSITIVE_INFINITY, Math.max(min ?? Number.NEGATIVE_INFINITY, n))
  const blankZero = zeroLabel !== undefined
  const shown = draft ?? (blankZero && value === 0 ? '' : formatNumber(value))
  return (
    <div className={cn('flex items-center gap-2', WIDTH_CONTROL, className)}>
      <Input
        type="number"
        inputMode={float ? 'decimal' : 'numeric'}
        aria-label={ariaLabel}
        value={shown}
        placeholder={zeroLabel}
        min={min}
        max={max}
        step={step}
        disabled={disabled}
        className={cn('min-w-0 flex-1 tabular', blankZero && 'placeholder:text-foreground')}
        trailing={unit ? <span className="pointer-events-none pr-2 text-xs text-muted-foreground">{unit}</span> : undefined}
        onFocus={() => setDraft(blankZero && value === 0 ? '' : formatNumber(value))}
        onChange={(event) => {
          const text = event.target.value
          setDraft(text)
          // 输入中只提交范围内的值；删空、输到一半、越界的草稿留待失焦再钳制。
          const parsed = Number(text)
          if (text.trim() === '' || !Number.isFinite(parsed)) return
          const next = float ? parsed : Math.round(parsed)
          if (next === clamp(next) && next !== value) onCommit(next)
        }}
        onBlur={() => {
          const text = draft ?? ''
          const parsed = Number(text)
          setDraft(null)
          if ((text.trim() === '' && !blankZero) || !Number.isFinite(parsed)) return
          const next = float ? clamp(parsed) : clamp(Math.round(parsed))
          if (next !== value) onCommit(next)
        }}
      />
    </div>
  )
}

/** 文本输入：草稿本地维护；支持失焦、回车或卸载时统一提交。 */
export function TextField({
  value,
  onCommit,
  commitOnBlur = false,
  placeholder,
  disabled,
  className,
  type = 'text',
  invalid,
  trailing,
  'aria-label': ariaLabel,
}: {
  value: string
  onCommit: (value: string) => void
  commitOnBlur?: boolean
  placeholder?: string
  disabled?: boolean
  className?: string
  type?: 'text' | 'password' | 'url'
  invalid?: boolean
  trailing?: ReactNode
  'aria-label'?: string
}) {
  const [draft, setDraft] = useState(value)
  const focused = useRef(false)
  const pendingDraft = useRef<string | undefined>(undefined)
  const commitDraft = () => {
    const pending = pendingDraft.current
    pendingDraft.current = undefined
    if (disabled || pending === undefined || pending === value) return false
    onCommit(pending)
    return true
  }
  const commitOnUnmount = useEffectEvent(() => {
    commitDraft()
  })
  useEffect(() => {
    if (commitOnBlur) return () => commitOnUnmount()
  }, [commitOnBlur])
  useEffect(() => {
    if (!focused.current) setDraft(value)
  }, [value])
  return (
    <Input
      type={type}
      aria-label={ariaLabel}
      value={draft}
      placeholder={placeholder}
      disabled={disabled}
      invalid={invalid}
      trailing={trailing}
      autoComplete={type === 'password' ? 'new-password' : 'off'}
      spellCheck={false}
      className={cn(WIDTH_CONTROL, className)}
      onFocus={() => {
        focused.current = true
      }}
      onChange={(event) => {
        const next = event.target.value
        setDraft(next)
        if (commitOnBlur) pendingDraft.current = next
        else onCommit(next)
      }}
      onKeyDown={(event) => {
        if (commitOnBlur && event.key === 'Enter') event.currentTarget.blur()
      }}
      onBlur={() => {
        focused.current = false
        if (!commitOnBlur || !commitDraft()) setDraft(value)
      }}
    />
  )
}

/** 下拉控件（outline + caret）。 */
export function DropdownField<V extends string>({
  value,
  options,
  onValueChange,
  disabled,
  className,
  'aria-label': ariaLabel,
}: {
  value: V | ''
  options: readonly SelectOption<V>[]
  onValueChange: (value: V) => void
  disabled?: boolean
  className?: string
  'aria-label'?: string
}) {
  return <Select value={value} options={options} onValueChange={onValueChange} disabled={disabled} aria-label={ariaLabel} className={cn(WIDTH_CONTROL, className)} />
}

// ── 绑定到 daemon 配置键的行 ──

/** `name` = 文案名：行文案取 `set{name}` 系列键（`settingText`）。 */
interface RowText {
  name: string
}

export function DaemonSwitchRow({ configKey, name, disabled }: RowText & { configKey: string; disabled?: boolean }) {
  const text = settingText(useT(), name)
  const checked = useDaemonBool(configKey)
  return (
    <SettingsSwitchRow
      {...text}
      checked={checked}
      onCheckedChange={(next) => setDaemonBool(configKey, next)}
      disabled={disabled ?? false}
      syncKey={daemonSyncKey(configKey)}
    />
  )
}

/** 整数/浮点配置：范围取自 `DAEMON_CONFIG_FIELDS`。 */
export function DaemonNumberRow({
  configKey,
  name,
  unit,
  zeroLabel,
  step,
  disabled,
  footer,
}: RowText & { configKey: string; unit?: string; zeroLabel?: string; step?: number; disabled?: boolean; footer?: (value: number) => ReactNode }) {
  const text = settingText(useT(), name)
  const value = useDaemonNumber(configKey)
  const field = daemonConfigField(configKey)
  const float = field?.kind === 'float'
  return (
    <SettingsRow {...text} disabled={disabled} syncKey={daemonSyncKey(configKey)} {...(footer ? { footer: footer(value) } : {})}>
      <NumberField
        value={value}
        {...(field?.min !== undefined ? { min: field.min } : {})}
        {...(field?.max !== undefined ? { max: field.max } : {})}
        step={step ?? 1}
        float={float}
        {...(unit ? { unit } : {})}
        {...(zeroLabel !== undefined ? { zeroLabel } : {})}
        aria-label={text.title}
        onCommit={(next) => setDaemonNumber(configKey, next)}
      />
    </SettingsRow>
  )
}

export function DaemonTextRow({
  configKey,
  name,
  placeholder,
  vertical,
  disabled,
}: RowText & { configKey: string; placeholder?: string; vertical?: boolean; disabled?: boolean }) {
  const text = settingText(useT(), name)
  const value = useDaemonValue(configKey)
  return (
    <SettingsRow {...text} vertical={vertical ?? false} disabled={disabled} syncKey={daemonSyncKey(configKey)}>
      <TextField value={value} placeholder={placeholder} aria-label={text.title} className={cn(vertical && 'w-full desktop:w-full')} onCommit={(next) => setDaemon(configKey, next)} />
    </SettingsRow>
  )
}

/** 枚举下拉：选项取自协议目录。文案优先 `labels`，否则 `{labelPrefix}{CamelValue}`。 */
export function DaemonEnumRow({
  configKey,
  name,
  labelPrefix,
  labels,
  disabled,
}: RowText & {
  configKey: string
  /** i18n 键前缀；与 `labels` 二选一。 */
  labelPrefix?: string
  /** 显式选项文案（技术名等不走 i18n）。缺省项回退 `labelPrefix` 或原值。 */
  labels?: Readonly<Record<string, string>>
  disabled?: boolean
}) {
  const t = useT()
  const text = settingText(t, name)
  const value = useDaemonValue(configKey)
  const options = (daemonConfigField(configKey)?.options ?? []).map((option) => ({
    value: option,
    label: labels?.[option] ?? (labelPrefix !== undefined ? t(`${labelPrefix}${camel(option)}`) : option),
  }))
  return (
    <SettingsRow {...text} disabled={disabled} syncKey={daemonSyncKey(configKey)}>
      <DropdownField value={value} options={options} aria-label={text.title} onValueChange={(next) => setDaemon(configKey, next)} />
    </SettingsRow>
  )
}

// ── 绑定到 agent 偏好的行 ──

export function PrefSwitchRow({ prefKey, fallback, name, disabled, immediate }: RowText & { prefKey: string; fallback: boolean; disabled?: boolean; immediate?: boolean }) {
  const text = settingText(useT(), name)
  const checked = usePrefBoolean(prefKey, fallback)
  return (
    <SettingsSwitchRow
      {...text}
      checked={checked}
      onCheckedChange={(next) => setPref(prefKey, next, { immediate: immediate === true })}
      disabled={disabled ?? false}
      syncKey={prefSyncKey(prefKey)}
    />
  )
}

export function PrefDropdownRow<V extends string>({
  prefKey,
  fallback,
  name,
  options,
  immediate,
}: RowText & { prefKey: string; fallback: V; options: readonly SelectOption<V>[]; immediate?: boolean }) {
  const text = settingText(useT(), name)
  const value = usePrefString(prefKey, fallback)
  return (
    <SettingsRow {...text} syncKey={prefSyncKey(prefKey)}>
      <DropdownField value={value as V} options={options} aria-label={text.title} onValueChange={(next) => setPref(prefKey, next, { immediate: immediate === true })} />
    </SettingsRow>
  )
}
