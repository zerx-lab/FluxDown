// 图标包的名称与当前选中项（外观主页面的入口行摘要与图标子页共用）。

import { BUILTIN_PACK_IDS, DEFAULT_PACK, useIconPackState } from '../../../../lib/icon-pack'

const LABEL_KEYS: Record<(typeof BUILTIN_PACK_IDS)[number], string> = {
  'zerx-color': 'fileIconPackZerx',
  system: 'fileIconPackSystem',
  lucide: 'fileIconPackLucide',
  material: 'fileIconPackMaterial',
  catppuccin: 'fileIconPackCatppuccin',
  thunder: 'fileIconPackThunder',
}

/** 内置图标包卡片：偏好值与名称文案键。 */
export const ICON_PACKS = BUILTIN_PACK_IDS.map((id) => ({ selection: `builtin:${id}`, labelKey: LABEL_KEYS[id] }))

/** 当前选中的内置图标包；偏好指向未知包时按默认显示。 */
export function useSelectedIconPack() {
  const current = useIconPackState().selection
  return ICON_PACKS.find((pack) => pack.selection === current) ?? ICON_PACKS.find((pack) => pack.selection === DEFAULT_PACK)!
}
