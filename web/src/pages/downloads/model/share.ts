// 分享入口的可见性与种子文件名（复制下载地址 / 复制磁力链接 / 导出 .torrent）。

import { copyableShareUrl } from './task'
import type { DownloadTaskView } from './task'

/**
 * 「复制下载地址」可见（GPUI `copy_url_visible`）：单选要求有真实链接，且本机 BT 的磁力原文
 * 交给「复制磁力链接」不重复显示；多选没有「复制磁力链接」，有一项可复制即显示。
 */
export function canCopyUrls(views: readonly DownloadTaskView[]): boolean {
  const [only] = views
  if (views.length === 1 && only !== undefined) {
    const url = copyableShareUrl(only)
    return url !== '' && !(canShareTorrent(views) && url.toLowerCase().startsWith('magnet:'))
  }
  return views.some((view) => copyableShareUrl(view) !== '')
}

/** 「复制磁力链接 / 导出 .torrent」：单选的本地 BT 任务（任意状态）。 */
export const canShareTorrent = (views: readonly DownloadTaskView[]): boolean =>
  views.length === 1 && views.every((view) => view.source === 'local' && view.protocol === 'bt')

/** 文件名去掉路径分隔符与保留字符，空名回退 `torrent`。 */
export function torrentFileName(name: string): string {
  // eslint-disable-next-line no-control-regex
  const clean = name.replace(/[\\/:*?"<>|\u0000-\u001f]/g, '_').trim().replace(/^\.+/, '')
  const base = clean === '' ? 'torrent' : clean
  return base.toLowerCase().endsWith('.torrent') ? base : `${base}.torrent`
}
