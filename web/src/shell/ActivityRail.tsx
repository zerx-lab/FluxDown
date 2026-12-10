// 活动栏（桌面）：48px 宽、chrome 底；上 / 下两个可自定义区域（railTop / railBottom），
// 默认路由在上、动作（账户 / 设置）在下。两个区域合计不足两个可见条目时整条隐藏（与 GPUI
// `chrome.rs::render_activity_bar` 同规则；编辑态除外，否则无处可拖回）。
// 选中项：中性底 `navSelected` + 图标 `navSelectedIcon`（强调色只落在图标上）。

import { ChromeMenuArea } from './ChromeEdit'
import { useChromeEdit } from './chromeStore'
import { ChromeZoneView } from './ChromeZone'
import { useChromeZoneItems } from './useChromeZoneItems'

const ZONE = 'flex flex-col items-center gap-1'
/** 活动栏至少要有这么多可见条目才显示：只剩一个入口时没有可切换的对象。 */
const RAIL_MIN_ITEMS = 2

export function ActivityRail() {
  const { editing } = useChromeEdit()
  const top = useChromeZoneItems('railTop')
  const bottom = useChromeZoneItems('railBottom')
  if (top.length + bottom.length < RAIL_MIN_ITEMS && !editing) return null
  return (
    <ChromeMenuArea>
      <nav aria-label="Activity" className="flex w-rail shrink-0 flex-col items-center justify-between gap-1 bg-chrome py-2 pl-safe">
        <ChromeZoneView zone="railTop" className={ZONE} keepEmpty />
        <ChromeZoneView zone="railBottom" className={ZONE} keepEmpty />
      </nav>
    </ChromeMenuArea>
  )
}
