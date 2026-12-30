// 任务行 / 分组头右键菜单（移植 task_table.rs 的 `context_menu_items` 与 `group_context_menu`）。
// 「打开文件 / 在文件夹中显示」仅在 agent 下发 `agent.openTaskFiles`（同机）时出现；
// 远程 / NAS 连接用浏览器下载已完成文件。

import {
  AppWindow,
  CircleAlert,
  Copy,
  Download,
  FileDown,
  FolderOpen,
  Magnet,
  PanelRight,
  Pause,
  Pen,
  Play,
  RotateCw,
  Square,
  SquareCheck,
  Stethoscope,
  Trash2,
} from 'lucide-react'
import type { GroupDto } from '../../../lib/rpc'
import { runPluginCommand } from '../../plugins/commands'
import type { PluginCommandRef } from '../../plugins/contributions'
import type { MenuEntry } from '../../../ui'
import {
  canOpenGroupFolder,
  canOpenTaskFile,
  canRedownload,
  canRevealTaskFile,
  confirmDeleteGroupWithFiles,
  confirmDeleteWithFiles,
  confirmIgnorePluginRetry,
  copyMagnet,
  canCreateFromTorrent,
  copySourceLink,
  copyUrls,
  createFromTorrent,
  deleteGroup,
  deleteViews,
  downloadViewsFiles,
  exportTorrent,
  isDownloadable,
  isPluginRetryError,
  openGroupFolder,
  openTaskFile,
  pauseGroup,
  pauseViews,
  redownloadViews,
  resumeGroup,
  resumeViews,
  retryFailedInGroup,
  revealTaskFile,
} from '../model/actions'
import { canCopyUrls, canShareTorrent } from '../model/share'
import { remoteCan } from '../model/batchPlan'
import { canEditTaskProperties } from '../model/taskEdit'
import { canPause, canResumeSeeding, isBrowserOnlyUrl, isRecording, isSeeding } from '../model/task'
import type { DownloadTaskView } from '../model/task'
import { anyActive, anyResumable } from '../model/groupTree'
import type { GroupCounts } from '../model/groupTree'
import { openGroupDetail, openTaskEdit } from '../dialogs'

type Translate = (key: string, params?: Record<string, string | number>) => string

const IS_MAC = typeof navigator !== 'undefined' && /Mac|iPhone|iPad/i.test(navigator.platform || navigator.userAgent)

interface TaskMenuContext {
  t: Translate
  views: readonly DownloadTaskView[]
  showDetail: (taskId: string) => void
  diagnose?: (taskId: string) => void
  selectAll?: () => void
  /** 插件贡献的任务右键命令（`taskMenu: true`），位于全选与删除组之间。 */
  pluginCommands?: readonly PluginCommandRef[]
}

const resumeApplies = (view: DownloadTaskView): boolean =>
  (view.state !== 'completed'
    ? view.state !== 'downloading' && !(view.state === 'failed' && isBrowserOnlyUrl(view.url))
    : canResumeSeeding(view)) && remoteCan(view, 'resume')

const pauseApplies = (view: DownloadTaskView): boolean => canPause(view) && remoteCan(view, 'pause')

export function pauseTargetsOnlyRecordings(views: readonly DownloadTaskView[]): boolean {
  return views.length > 0 && views.every(isRecording)
}

/** 「继续」作用的任务全是可恢复做种的已完成任务：菜单项改称「继续做种」（对齐 GPUI `resume_targets_only_seeds`）。 */
export function resumeTargetsOnlySeeds(views: readonly DownloadTaskView[]): boolean {
  const targets = views.filter(resumeApplies)
  return targets.length > 0 && targets.every((view) => view.state === 'completed' && canResumeSeeding(view))
}

/** 「暂停」作用的任务全是做种中 / 排队做种的任务：菜单项改称「停止做种」（对齐 GPUI `pause_targets_only_seeds`）。 */
export function pauseTargetsOnlySeeds(views: readonly DownloadTaskView[]): boolean {
  const targets = views.filter(pauseApplies)
  return targets.length > 0 && targets.every(isSeeding)
}

/** 任务行右键菜单：多选时每一项都要求对全部选中任务成立（交集语义），resume/pause 例外。 */
/** 插件命令分组（含前置分隔线）；无命令返回空数组。 */
export function pluginTaskMenuEntries(t: Translate, commands: readonly PluginCommandRef[], taskIds: readonly string[]): MenuEntry[] {
  if (commands.length === 0) return []
  return [
    { type: 'separator', key: 'sep-plugin' },
    ...commands.map(
      (ref): MenuEntry => ({
        type: 'item',
        key: `plugin:${ref.identity}:${ref.command.id}`,
        label: `${ref.pluginName}: ${ref.command.title}`,
        onSelect: () => void runPluginCommand(t, ref.identity, ref.command.id, [...taskIds]),
      }),
    ),
  ]
}

export function buildTaskMenu({ t, views, showDetail, diagnose, selectAll, pluginCommands = [] }: TaskMenuContext): MenuEntry[] {
  if (views.length === 0) return []
  const entries: MenuEntry[] = []
  const only = views.length === 1 ? views[0] : undefined

  if (views.some(resumeApplies)) {
    const label = resumeTargetsOnlySeeds(views) ? t('seedingResume') : t('resume')
    entries.push({ type: 'item', key: 'resume', label, icon: Play, onSelect: () => void resumeViews(views) })
  }
  if (views.some(pauseApplies)) {
    const recording = pauseTargetsOnlyRecordings(views)
    const label = recording ? t('stopAndSaveRecording') : pauseTargetsOnlySeeds(views) ? t('btSeedStopSeeding') : t('pause')
    entries.push({ type: 'item', key: 'pause', label, icon: recording ? Square : Pause, onSelect: () => void pauseViews(views) })
  }
  if (only && isPluginRetryError(only)) {
    entries.push({
      type: 'item',
      key: 'ignore-plugin-retry',
      label: t('taskIgnorePluginRetry'),
      icon: CircleAlert,
      onSelect: () => void confirmIgnorePluginRetry(only.taskId),
    })
  }
  if (views.every(isDownloadable)) {
    entries.push({
      type: 'item',
      key: 'download-file',
      label: t('webDownloadFile'),
      icon: Download,
      onSelect: () => downloadViewsFiles(views),
    })
  }
  if (only && canCreateFromTorrent(only)) {
    entries.push({
      type: 'item',
      key: 'create-from-torrent',
      label: t('createFromTorrentAction'),
      icon: Magnet,
      onSelect: () => void createFromTorrent(only),
    })
  }
  if (only && canOpenTaskFile(only)) {
    entries.push({
      type: 'item',
      key: 'open-file',
      label: t('openFile'),
      icon: AppWindow,
      onSelect: () => void openTaskFile(only.taskId),
    })
  }
  if (only && canRevealTaskFile(only)) {
    entries.push({
      type: 'item',
      key: 'reveal-file',
      label: t('openFolder'),
      icon: FolderOpen,
      onSelect: () => void revealTaskFile(only.taskId),
    })
  }
  if (only && only.source === 'local' && diagnose) {
    entries.push({ type: 'item', key: 'diagnose', label: t('downloadDiagTitle'), icon: Stethoscope, onSelect: () => diagnose(only.taskId) })
  }
  if (only && canEditTaskProperties(only)) {
    entries.push({ type: 'item', key: 'edit-task', label: t('taskEditTitle'), icon: Pen, onSelect: () => openTaskEdit(only.taskId) })
  }
  if (views.every(canRedownload)) {
    entries.push({
      type: 'item',
      key: 'redownload',
      label: t('redownloadTask'),
      icon: RotateCw,
      onSelect: () => void redownloadViews(views),
    })
  }
  if (canCopyUrls(views)) {
    entries.push({ type: 'item', key: 'copy-url', label: t('copyUrl'), icon: Copy, onSelect: () => copyUrls(views) })
  }
  if (only && canShareTorrent(views)) {
    entries.push({ type: 'item', key: 'copy-magnet', label: t('btCopyMagnet'), icon: Magnet, onSelect: () => void copyMagnet(only) })
    entries.push({ type: 'item', key: 'export-torrent', label: t('btExportTorrent'), icon: FileDown, onSelect: () => void exportTorrent(only) })
  }
  if (selectAll) {
    entries.push({ type: 'separator', key: 'sep-select' })
    entries.push({
      type: 'item',
      key: 'select-all',
      label: t('selectAll'),
      icon: SquareCheck,
      shortcut: IS_MAC ? '⌘A' : 'Ctrl+A',
      onSelect: selectAll,
    })
  }
  const localTaskIds = views.filter((view) => view.source === 'local').map((view) => view.taskId)
  if (localTaskIds.length > 0) entries.push(...pluginTaskMenuEntries(t, pluginCommands, localTaskIds))
  entries.push({ type: 'separator', key: 'sep-delete' })
  entries.push({
    type: 'item',
    key: 'delete',
    label: t('deleteTask'),
    icon: Trash2,
    destructive: true,
    onSelect: () => void deleteViews(views, false),
  })
  entries.push({
    type: 'item',
    key: 'delete-with-files',
    label: t('deleteTaskAndFile'),
    icon: Trash2,
    destructive: true,
    onSelect: () => void confirmDeleteWithFiles(views),
  })
  const firstLocal = views.find((view) => view.source === 'local')
  if (firstLocal) {
    entries.push({
      type: 'item',
      key: 'detail',
      label: t('detail'),
      icon: PanelRight,
      onSelect: () => showDetail(firstLocal.taskId),
    })
  }
  return entries
}

/**
 * 任务组「文件夹行」右键菜单：用全组成员（不受侧栏筛选 / 搜索影响）判定可用项。
 * `counts` 为全组计数；`allViews` 在「打开组文件夹」「重试失败项」点击时才取。
 */
export function buildGroupMenu(
  t: Translate,
  group: GroupDto,
  name: string,
  counts: GroupCounts | undefined,
  allViews: () => readonly DownloadTaskView[],
): MenuEntry[] {
  const groupId = group.groupId
  const entries: MenuEntry[] = []
  if (counts !== undefined && anyActive(counts)) {
    entries.push({ type: 'item', key: 'pause-all', label: t('groupPauseAll'), icon: Pause, onSelect: () => void pauseGroup(groupId) })
  }
  if (counts !== undefined && anyResumable(counts)) {
    entries.push({ type: 'item', key: 'resume-all', label: t('groupResumeAll'), icon: Play, onSelect: () => void resumeGroup(groupId) })
  }
  if (counts !== undefined && counts.failed > 0) {
    entries.push({
      type: 'item',
      key: 'retry-failed',
      label: t('groupRetryFailed'),
      icon: RotateCw,
      onSelect: () => void retryFailedInGroup(allViews(), groupId),
    })
  }
  if (canOpenGroupFolder()) {
    entries.push({
      type: 'item',
      key: 'open-folder',
      label: t('groupOpenFolder'),
      icon: FolderOpen,
      onSelect: () => void openGroupFolder(allViews(), groupId, group.saveDir),
    })
  }
  if (group.sourceUrl !== '') {
    entries.push({
      type: 'item',
      key: 'copy-source',
      label: t('groupCopySourceLink'),
      icon: Copy,
      onSelect: () => copySourceLink(group.sourceUrl),
    })
  }
  entries.push({ type: 'separator', key: 'sep-delete' })
  entries.push({
    type: 'item',
    key: 'delete',
    label: t('groupDelete'),
    icon: Trash2,
    destructive: true,
    onSelect: () => void deleteGroup(groupId, false),
  })
  entries.push({
    type: 'item',
    key: 'delete-with-files',
    label: t('groupDeleteWithFiles'),
    icon: Trash2,
    destructive: true,
    onSelect: () => void confirmDeleteGroupWithFiles(groupId, name),
  })
  entries.push({
    type: 'item',
    key: 'open-group',
    label: t('openGroupInWindowAction'),
    icon: AppWindow,
    onSelect: () => openGroupDetail(groupId),
  })
  return entries
}
