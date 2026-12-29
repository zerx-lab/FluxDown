// 现有主题解析结果 → 契约的 `ThemeSnapshot`：值与 Rust `resolved_token_map` 同形（颜色 `#rrggbbaa`、
// 长度为 px 数值、字符串、阴影数组）。

import { TOKENS } from '@gpui-theme/registry'
import { tokenValueJson } from '@gpui-theme/value'
import type { AppearancePreferences, ThemeModeName } from '../../../theme/appearance'
import { resolveTokens } from '../../../theme/tokens'
import type { ThemeSnapshot } from '../../../../../packages/plugin-ui/src/protocol'

let revision = 0

export function themeSnapshot(prefs: AppearancePreferences, mode: ThemeModeName): ThemeSnapshot {
  const values = resolveTokens(prefs, mode)
  const scale = prefs.uiScalePercent / 100
  const tokens: ThemeSnapshot['tokens'] = {}
  for (const spec of TOKENS) {
    const value = values.get(spec.path)
    if (!value) continue
    // 界面缩放只作用于 `scales` 长度，与页面自身的 `--fx-*` 一致。
    tokens[spec.path] =
      value.type === 'number' && spec.scales ? Math.round(value.value * scale * 100) / 100 : (tokenValueJson(value) as string | number | unknown[])
  }
  revision += 1
  return { revision, dark: mode === 'dark', tokens }
}
