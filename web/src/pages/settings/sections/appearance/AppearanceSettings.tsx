// 外观（crates/settings/src/sections/appearance.rs）：主页面是主题与文字；界面布局、图标各为一个子页。
// 只写偏好（`setPref(..., {immediate})`），ThemeProvider 响应偏好快照即时生效；
// 主题库导入 / 导出 / 删除、主题市场、应用图标与窗口背景是桌面专属，Web 省略。

import { resolveTheme } from '@gpui-theme/resolve'
import type { Hsla, ThemeDocument } from '@gpui-theme/types'
import { colorHex } from '@gpui-theme/value'
import { Check, Palette } from 'lucide-react'
import { useT } from '../../../../i18n'
import { cn } from '../../../../lib/cn'
import { useTheme } from '../../../../theme'
import {
  ACCENT_LABEL_KEYS,
  ACCENT_SCHEMES,
  BUILTIN_THEMES,
  BUILTIN_THEME_LABEL_KEYS,
  COLOR_SCHEME_KEY,
  CUSTOM_COLOR_KEY,
  DARK_THEME_KEY,
  DEFAULT_APPEARANCE,
  LIGHT_THEME_KEY,
  THEME_MODE_KEY,
  UI_SCALE_KEY,
  accentHex,
  builtinAppearance,
  builtinExtends,
} from '../../../../theme'
import type { AccentScheme, BuiltinThemeId, ThemePreference } from '../../../../theme'
import { Icon, SegmentedTabs } from '../../../../ui'
import { ChoiceCard } from './ChoiceCard'
import { FontFamilyRow } from './FontFamilyRow'
import { IconPackRow } from './IconPackRow'
import { useSelectedIconPack } from './iconPacks'
import { LayoutTab } from './LayoutTab'
import { DropdownField, SettingsKids, SettingsPage, SettingsRow, SettingsSection, SubpageRow, settingText, setPref, subpageTitle, useSettingsReadOnly } from '../../kit'
import { prefSyncKey } from '../../../../lib/settingsCatalog'

/** `UI_SCALE_PERCENTS`（crates/theme）。 */
const UI_SCALE_PERCENTS = [80, 90, 100, 110, 120, 130, 150] as const

interface PreviewColors {
  background: string
  surface: string
  border: string
  primary: string
  foreground: string
  mutedForeground: string
}

/** 内置主题原色（不含用户强调色，同 GPUI `BuiltinThemeId::colors()`）。 */
function previewColors(id: BuiltinThemeId): PreviewColors {
  const mode = builtinAppearance(id)
  const document: ThemeDocument = { extends: builtinExtends(id), tokens: {}, dark: {}, light: {}, extra: {} }
  const tokens = resolveTheme(document, mode).tokens
  const color = (path: string): string => {
    const value = tokens.get(path)
    return value?.type === 'color' ? colorHex(value.color satisfies Hsla) : 'transparent'
  }
  return {
    background: color('colors.background'),
    surface: color('colors.surface'),
    border: color('colors.border'),
    primary: color('colors.primary'),
    foreground: color('colors.foreground'),
    mutedForeground: color('colors.mutedForeground'),
  }
}

/** 主题的迷你界面预览（侧栏 + 内容区色条，GPUI `theme_preview`）。 */
function ThemePreview({ colors }: { colors: PreviewColors }) {
  const bar = (width: string, color: string, opacity = 1) => (
    <span className="block h-[3px] rounded-full" style={{ width, background: color, opacity }} />
  )
  return (
    <span className="flex h-[52px] w-full overflow-hidden rounded-md border" style={{ background: colors.background, borderColor: colors.border }}>
      <span className="flex h-full w-7 flex-col items-center justify-center gap-[3px]" style={{ background: colors.surface }}>
        {bar('16px', colors.primary)}
        {bar('16px', colors.mutedForeground, 0.35)}
        {bar('16px', colors.mutedForeground, 0.35)}
      </span>
      <span className="flex h-full flex-1 flex-col justify-center gap-[3px] p-1">
        {bar('100%', colors.foreground, 0.4)}
        {bar('100%', colors.mutedForeground, 0.4)}
        {bar('60%', colors.mutedForeground, 0.4)}
      </span>
    </span>
  )
}

/** 只展示可放进当前明暗槽位的内置预设（与 GPUI 主题选择器一致）。 */
function ThemeCards({ disabled }: { disabled: boolean }) {
  const t = useT()
  const { mode, prefs } = useTheme()
  const slotKey = mode === 'dark' ? DARK_THEME_KEY : LIGHT_THEME_KEY
  const selected = mode === 'dark' ? prefs.darkTheme : prefs.lightTheme
  const presets = BUILTIN_THEMES.filter((id) => builtinAppearance(id) === mode)
  const groupLabel = t(mode === 'dark' ? 'themeDarkTheme' : 'themeLightTheme')
  return (
    <div className="flex w-full flex-col gap-1">
      <div className="text-xs text-muted-foreground">{groupLabel}</div>
      <div role="radiogroup" aria-label={groupLabel} className="flex flex-wrap gap-2">
        {presets.map((id) => (
          <ChoiceCard
            key={id}
            label={t(BUILTIN_THEME_LABEL_KEYS[id])}
            selected={selected === id}
            disabled={disabled}
            onSelect={() => setPref(slotKey, `builtin:${id}`, { immediate: true })}
          >
            <ThemePreview colors={previewColors(id)} />
          </ChoiceCard>
        ))}
      </div>
    </div>
  )
}

function rgbToArgb(rgb: number): number {
  return (0xff000000 | rgb) >>> 0
}

/** 4 个预设色点 + 自定义。 */
function AccentDots({ disabled }: { disabled: boolean }) {
  const t = useT()
  const { prefs } = useTheme()
  return (
    <div role="radiogroup" aria-label={t('setThemeColor')} className="flex flex-wrap gap-2 desktop:justify-end">
      {ACCENT_SCHEMES.map((scheme: AccentScheme) => {
        const selected = prefs.colorScheme === scheme
        const color = accentHex({ ...DEFAULT_APPEARANCE, colorScheme: scheme, customRgb: prefs.customRgb })
        return (
          <button
            key={scheme}
            type="button"
            role="radio"
            aria-checked={selected}
            aria-label={t(ACCENT_LABEL_KEYS[scheme])}
            title={t(ACCENT_LABEL_KEYS[scheme])}
            disabled={disabled}
            onClick={() => setPref(COLOR_SCHEME_KEY, scheme, { immediate: true })}
            className={cn(
              'relative inline-flex size-7 items-center justify-center rounded-full border-2 text-white transition-colors disabled:opacity-50 coarse:size-11',
              selected ? 'border-foreground' : 'hover:border-muted-foreground',
            )}
            style={{ background: color, borderColor: selected ? undefined : color }}
          >
            {selected ? <Icon icon={Check} /> : scheme === 'custom' ? <Icon icon={Palette} /> : null}
          </button>
        )
      })}
    </div>
  )
}

/** 自定义主题色的取色器（原生 color input，触屏可用）。 */
function CustomColorField({ disabled }: { disabled: boolean }) {
  const t = useT()
  const { prefs } = useTheme()
  const hex = `#${prefs.customRgb.toString(16).padStart(6, '0')}`
  return (
    <label className={cn('flex items-center gap-3 text-xs text-muted-foreground', disabled && 'opacity-50')}>
      <span className="tabular uppercase">{hex}</span>
      <input
        type="color"
        aria-label={t('colorCustom')}
        disabled={disabled}
        value={hex}
        onChange={(event) => {
          const rgb = Number.parseInt(event.target.value.slice(1), 16)
          if (Number.isFinite(rgb)) setPref(CUSTOM_COLOR_KEY, rgbToArgb(rgb), { immediate: true })
        }}
        className="h-9 w-14 cursor-pointer rounded-md border border-border bg-transparent p-0.5 coarse:h-11"
      />
    </label>
  )
}

function ThemeModeRow() {
  const t = useT()
  const { prefs } = useTheme()
  const text = settingText(t, 'ThemeMode')
  const items: { value: ThemePreference; label: string }[] = [
    { value: 'system', label: t('themeModeSystem') },
    { value: 'light', label: t('themeModeLight') },
    { value: 'dark', label: t('themeModeDark') },
  ]
  return (
    <SettingsRow {...text} syncKey={prefSyncKey(THEME_MODE_KEY)}>
      <SegmentedTabs aria-label={text.title} items={items} value={prefs.themeMode} onValueChange={(next) => setPref(THEME_MODE_KEY, next, { immediate: true })} />
    </SettingsRow>
  )
}

function UiScaleRow() {
  const t = useT()
  const { prefs } = useTheme()
  const options = UI_SCALE_PERCENTS.map((percent) => ({ value: String(percent), label: `${percent}%` }))
  const text = settingText(t, 'UiScale')
  return (
    <SettingsRow {...text} syncKey={prefSyncKey(UI_SCALE_KEY)}>
      <DropdownField
        value={String(prefs.uiScalePercent)}
        options={options}
        aria-label={text.title}
        onValueChange={(next) => setPref(UI_SCALE_KEY, Number(next) / 100, { immediate: true })}
      />
    </SettingsRow>
  )
}

function ThemeSection() {
  const t = useT()
  const disabled = useSettingsReadOnly()
  const { prefs } = useTheme()
  return (
    <SettingsSection title={t('setSecTheme')}>
      <ThemeModeRow />
      <SettingsRow {...settingText(t, 'ThemeSelection')} vertical>
        <ThemeCards disabled={disabled} />
      </SettingsRow>
      <SettingsKids
        open={prefs.colorScheme === 'custom'}
        row={
          <SettingsRow {...settingText(t, 'ThemeColor')}>
            <AccentDots disabled={disabled} />
          </SettingsRow>
        }
      >
        <SettingsRow title={t('colorCustom')} compact>
          <CustomColorField disabled={disabled} />
        </SettingsRow>
      </SettingsKids>
    </SettingsSection>
  )
}

export function AppearanceSettings() {
  const t = useT()
  const iconPack = useSelectedIconPack()
  return (
    <SettingsPage
      title={t('setPageAppearance')}
      subpages={[
        { id: 'layout', label: subpageTitle(t, 'Layout'), content: <LayoutTab /> },
        {
          id: 'icons',
          label: subpageTitle(t, 'Icons'),
          content: (
            <SettingsSection>
              <IconPackRow />
            </SettingsSection>
          ),
        },
      ]}
    >
      <ThemeSection />
      <SettingsSection title={t('setSecText')}>
        <UiScaleRow />
        <FontFamilyRow />
      </SettingsSection>
      <SettingsSection>
        <SubpageRow tab="layout" name="Layout" />
        <SubpageRow tab="icons" name="Icons" value={t(iconPack.labelKey)} />
      </SettingsSection>
    </SettingsPage>
  )
}
