// 任务信息的制表符文本（复制到剪贴板 / 导出为文件共用）。

import { copyableShareUrl } from './task'
import type { DownloadTaskView } from './task'

function taskInfoCell(value: string, clipboard: boolean): string {
  // Keep spreadsheet pastes from interpreting untrusted text as formulas or quoted cells.
  const prefix = clipboard && /^[=+\-@"]/.test(value.trimStart()) ? "'" : ''
  return prefix + value.replaceAll('\\', '\\\\').replaceAll('\t', '\\t').replaceAll('\n', '\\n').replaceAll('\r', '\\r')
}

type TaskInfoFields = Pick<DownloadTaskView, 'name' | 'url' | 'originUrl' | 'sizeBytes'>
export type TaskInfoRow = Omit<TaskInfoFields, 'sizeBytes'> & { sizeBytes: number | null }

export function taskInfoRow({ name, url, originUrl, sizeBytes }: TaskInfoFields): TaskInfoRow {
  return { name, url, originUrl, sizeBytes: sizeBytes > 0 ? sizeBytes : null }
}

export type TaskInfoHeader = readonly [name: string, url: string, size: string]

export function taskInfoHeader(translate: (key: string) => string): TaskInfoHeader {
  return [translate('taskInfoColumnName'), translate('taskInfoColumnUrl'), translate('taskInfoColumnSize')]
}

export function taskInfoText(
  views: readonly TaskInfoRow[],
  header: TaskInfoHeader,
  clipboard = true,
): string {
  return [
    header.map((label) => taskInfoCell(label, false)).join('\t'),
    ...views.map((view) =>
      `${taskInfoCell(view.name, clipboard)}\t${taskInfoCell(copyableShareUrl(view), clipboard)}\t${view.sizeBytes ?? ''}`,
    ),
  ].join('\n')
}
