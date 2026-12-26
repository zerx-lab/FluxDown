// 设置控件的纯工具与样式常量（与组件分文件，避免破坏 Fast Refresh）。

import type { TFunction } from '../../../i18n'

/**
 * 设置行控件的统一宽度（GPUI `CONTROL_WIDTH` 208）：数字、输入、下拉、数字加单位同宽，左右边缘各成一条线；
 * 要更宽只能整组改（`SettingsSection wide` = 320）。移动端一律撑满。
 */
export const WIDTH_CONTROL = 'mobile:w-full desktop:w-[var(--settings-control,208px)]'

/** 翻译键存在才返回文案（GPUI `item()`：描述键不存在则不显示描述）。 */
export function optionalText(t: TFunction, key: string | undefined): string | undefined {
  if (!key) return undefined
  const text = t(key)
  return text === key ? undefined : text
}

/** 标准设置行文案（GPUI `SectionContext::setting`）：标题 `set{name}`，可缺省的说明 `…Desc`、补充说明 `…Help`。 */
export function settingText(t: TFunction, name: string): { title: string; description: string | undefined; help: string | undefined } {
  return { title: t(`set${name}`), description: optionalText(t, `set${name}Desc`), help: optionalText(t, `set${name}Help`) }
}

/** 子页标题（GPUI `SectionContext::subtab`）：`setSub{name}Title`，缺省时与入口行同名。 */
export function subpageTitle(t: TFunction, name: string): string {
  return optionalText(t, `setSub${name}Title`) ?? t(`setSub${name}`)
}

/** 入口行的「已开启 / 未开启」。 */
export function onOff(t: TFunction, on: boolean): string {
  return t(on ? 'setValueOn' : 'setValueOff')
}

/** camelCase 枚举文案键：`delete_files` → `DeleteFiles`。 */
export function camel(value: string): string {
  return value
    .split('_')
    .map((part) => (part ? part[0]!.toUpperCase() + part.slice(1) : ''))
    .join('')
}

/** 数字回显：整数不带小数，浮点噪声最多 9 位（同 GPUI `format_number`）。 */
export function formatNumber(value: number): string {
  const text = value.toFixed(9).replace(/0+$/, '').replace(/\.$/, '')
  return text === '-0' ? '0' : text
}

