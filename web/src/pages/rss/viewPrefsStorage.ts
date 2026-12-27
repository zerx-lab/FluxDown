// RSS 视图偏好的浏览器存取（解析与默认值见 sourceView.ts）。

import { DEFAULT_RSS_VIEW_PREFS, parseRssViewPrefs } from './sourceView'
import type { RssViewPrefs } from './sourceView'

const RSS_VIEW_PREFS_STORAGE_KEY = 'fluxdown.web.rss.viewPrefs'

export function readRssViewPrefs(): RssViewPrefs {
  try {
    const raw = window.localStorage.getItem(RSS_VIEW_PREFS_STORAGE_KEY)
    if (!raw) return DEFAULT_RSS_VIEW_PREFS
    return parseRssViewPrefs(JSON.parse(raw))
  } catch {
    return DEFAULT_RSS_VIEW_PREFS
  }
}

export function writeRssViewPrefs(prefs: RssViewPrefs): void {
  try {
    window.localStorage.setItem(RSS_VIEW_PREFS_STORAGE_KEY, JSON.stringify(prefs))
  } catch {
    // 无痕模式或存储配额满时忽略。
  }
}
