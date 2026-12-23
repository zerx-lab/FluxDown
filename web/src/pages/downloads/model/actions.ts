// 下载页命令：对应 GPUI 的 DownloadsCommand（downloads_port.rs），全部走 agent /rpc。
// 本地任务 → `daemon.*`；远程任务 → `agent.remote.commandMany`（宿主带 `agent.remoteBatch`）或逐条 `agent.remote.command`。失败统一 toast。
// 「打开文件 / 在文件夹中显示」只在连接带 `agent.openTaskFiles` 能力（agent 与浏览器同机）时提供，
// 其余情况由浏览器下载已完成文件替代；「复制文件」另需 `agent.copyTaskFiles`（同机桌面会话），
// 远程 / NAS 连接不提供（浏览器 Clipboard API 不能写入文件），同样以浏览器下载替代。

import { copyText } from '../../../lib/copy'
import { t } from '../../../i18n'
import {
  CAPABILITY_AGENT_COPY_TASK_FILES,
  CAPABILITY_AGENT_OPEN_TASK_FILES,
  CAPABILITY_AGENT_REMOTE_BATCH,
  CAPABILITY_DAEMON_CREATE_FROM_TORRENT,
  RpcError,
  downloadTaskFile,
  rpc,
  rpcStore,
} from '../../../lib/rpc'
import type { CreateTaskRequest, RemoteCommandParams, TaskHashResult } from '../../../lib/rpc'
import { TransportError } from '../../../lib/rpc/error'
import { confirmDialog, toast } from '../../../ui'
import { toastRpcError } from '../../../lib/rpcToast'
import { rpcErrorKind, rpcErrorText } from '../../../lib/rpcErrorText'
import { planTaskCommand, remoteTaskIds, runRemoteCommands, summarizeRemote } from './batchPlan'
import { folderAnchorMember } from './groupTree'
import { PLUGIN_ERROR_PREFIX, copyableShareUrl, isBrowserOnlyUrl } from './task'
import { pieceEndsParams, pieceOrderTargets, pieceSequentialParams, superSeedingTargets } from './taskEdit'
import type { DownloadTaskView } from './task'

async function guarded(work: () => Promise<unknown>): Promise<boolean> {
  try {
    await work()
    return true
  } catch (error) {
    toastRpcError(error)
    return false
  }
}

async function guardedAll(jobs: readonly (() => Promise<unknown>)[]): Promise<boolean> {
  if (jobs.length === 0) return true
  const results = await Promise.allSettled(jobs.map((job) => job()))
  const failed = results.find((result) => result.status === 'rejected')
  if (failed && failed.status === 'rejected') {
    toastRpcError(failed.reason)
    return false
  }
  return true
}

/**
 * 本地任务（批量 / 单个 RPC）与远程任务同时下发；本地失败取第一个错误 toast，
 * 远程失败聚合为一条 toast（见 `summarizeRemote`）。远程行由 agent 投影即时更新，这里不做乐观改动。
 */
async function runTaskCommand(
  localJobs: readonly (() => Promise<unknown>)[],
  remoteViews: readonly DownloadTaskView[],
  action: RemoteCommandParams['action'],
  deleteFiles = false,
): Promise<boolean> {
  const batch = rpcStore.peek().hello?.capabilities.includes(CAPABILITY_AGENT_REMOTE_BATCH) ?? false
  const ids = remoteTaskIds(remoteViews)
  const [localResults, remote] = await Promise.all([
    Promise.allSettled(localJobs.map((job) => job())),
    runRemoteCommands(ids, action, deleteFiles, {
      batch,
      command: (params) => rpc.agent.remote.command(params),
      commandMany: (params) => rpc.agent.remote.commandMany(params),
    }),
  ])
  const localFailed = localResults.find((result) => result.status === 'rejected')
  if (localFailed && localFailed.status === 'rejected') toastRpcError(localFailed.reason)
  const summary = summarizeRemote(remote, t)
  if (summary) toast[summary.level](summary.text)
  return !localFailed && remote.failed.length === 0
}

export function pauseViews(views: readonly DownloadTaskView[]): Promise<boolean> {
  const plan = planTaskCommand(views, 'pause')
  const [only] = plan.localIds
  const local = plan.batch
    ? [() => rpc.daemon.task.pauseMany(plan.localIds)]
    : only !== undefined
      ? [() => rpc.daemon.task.pause({ taskId: only })]
      : []
  return runTaskCommand(local, plan.remote, 'pause')
}

/** 继续（失败任务同为 resume，UI 上叫重试）。 */
export async function resumeViews(views: readonly DownloadTaskView[]): Promise<boolean> {
  const postView = views.find((view) => view.source === 'local' && view.requestMethod !== '')
  if (postView) {
    const method = postView.requestMethod
    const ok = await confirmDialog({
      title: t('postReplayConfirmTitle', { method }),
      description: t('postReplayConfirmDesc', { method }),
      okLabel: t('postReplayConfirmAction'),
    })
    if (!ok) return false
  }
  const plan = planTaskCommand(views, 'resume')
  const [only] = plan.localIds
  const local = plan.batch
    ? [() => rpc.daemon.task.resumeMany(plan.localIds)]
    : only !== undefined
      ? [() => rpc.daemon.task.resume({ taskId: only })]
      : []
  return runTaskCommand(local, plan.remote, 'resume')
}

export const pauseAll = () => guarded(() => rpc.daemon.task.pauseAll())
export const resumeAll = () => guarded(() => rpc.daemon.task.resumeAll())

export function deleteViews(views: readonly DownloadTaskView[], deleteFiles: boolean): Promise<boolean> {
  const plan = planTaskCommand(views, 'delete')
  const [only] = plan.localIds
  const local = plan.batch
    ? [() => rpc.daemon.task.deleteMany(plan.localIds, deleteFiles)]
    : only !== undefined
      ? [() => rpc.daemon.task.delete({ taskId: only, deleteFiles })]
      : []
  return runTaskCommand(local, plan.remote, 'delete', deleteFiles)
}

/** 「删除任务及文件」二次确认；确认后执行。 */
export async function confirmDeleteWithFiles(views: readonly DownloadTaskView[]): Promise<boolean> {
  if (views.length === 0) return false
  const [only] = views
  const description =
    views.length === 1 && only
      ? t('deleteConfirmDescWithFile', { fileName: only.name })
      : t('batchDeleteConfirmDescWithFile', { count: views.length })
  const ok = await confirmDialog({
    title: t('deleteTaskAndFile'),
    description,
    okLabel: t('delete'),
    intent: 'destructive',
  })
  return ok ? deleteViews(views, true) : false
}

export function moveViewsToQueue(views: readonly DownloadTaskView[], queueId: string): Promise<boolean> {
  return guardedAll(
    views
      .filter((view) => view.source === 'local')
      .map((view) => () => rpc.daemon.queue.moveTask({ taskId: view.taskId, queueId })),
  )
}

/** Boost：同 id 再次调用即取消。只有未结束的任务能优先下载：已完成 / 失败直接提示，不下发命令。 */
export function toggleBoost(view: DownloadTaskView): Promise<boolean> {
  if (view.state === 'completed' || view.state === 'failed') {
    toast.warning(t(view.state === 'completed' ? 'boostTaskCompleted' : 'boostTaskEnded'))
    return Promise.resolve(false)
  }
  return guarded(() => rpc.daemon.queue.boost({ id: view.taskId }))
}

/** 更换链接 / 修改线程数成功后，失败任务立即重试（暂停 / 等待保持原状态）；重试失败 toast。 */
export async function resumeIfFailed(taskId: string, wasFailed: boolean): Promise<boolean> {
  return wasFailed ? guarded(() => rpc.daemon.task.resume({ taskId })) : true
}

/** BT 下载顺序：只对状态不同的任务发 `sequential`；已一致则不下发。 */
export function setPieceOrder(views: readonly DownloadTaskView[], sequential: boolean): Promise<boolean> {
  const targets = pieceOrderTargets(views, sequential)
  if (targets.length === 0) return Promise.resolve(true)
  return guardedAll(targets.map((view) => () => rpc.daemon.task.setPiecePicking(pieceSequentialParams(view.taskId, sequential))))
}

/** BT 先下载首尾：每个任务一次调用，只传该字段。失败走统一 toast。 */
export function setFirstLastPieces(views: readonly DownloadTaskView[], allOn: boolean): Promise<boolean> {
  return guardedAll(views.map((view) => () => rpc.daemon.task.setPiecePicking(pieceEndsParams(view.taskId, allOn))))
}

/** BT 强制重新校验：每个任务一次调用；daemon 受理即返回，全部受理后提示已开始（多选取第一个任务名，同 GPUI）。 */
export async function forceRecheckViews(views: readonly DownloadTaskView[]): Promise<boolean> {
  const ok = await guardedAll(views.map((view) => () => rpc.daemon.task.recheck({ taskId: view.taskId })))
  const first = views[0]
  if (ok && first) toast.info(t('btForceRecheckStarted', { name: first.name }))
  return ok
}

/** BT 超级做种：只对状态不同的任务下发 `enabled`；已一致则不下发。 */
export function setSuperSeeding(views: readonly DownloadTaskView[], enabled: boolean): Promise<boolean> {
  const targets = superSeedingTargets(views, enabled)
  return guardedAll(targets.map((view) => () => rpc.daemon.task.setSuperSeeding({ taskId: view.taskId, enabled })))
}

/** 「移动到…」进行中的任务 id（GPUI `bt_moving`）：同一任务在完成前不再发起第二次移动。 */
const movingStorage = new Set<string>()

/** 该任务是否有一次「移动到…」尚未结束。 */
export function isMovingStorage(taskId: string): boolean {
  return movingStorage.has(taskId)
}

/**
 * 移动任务数据到新的保存目录（慢方法，进行中由调用方显示加载态）：BT 走 BT 会话搬移，其余协议由 daemon 转统一编辑的搬移。
 * 完成后提示新位置；失败走统一错误 toast。目标与当前相同时 daemon 直接返回 ok，这里不另作判断。
 * 同一任务已有移动在进行时直接返回 false、不下发。
 */
export async function moveTaskStorage(taskId: string, saveDir: string): Promise<boolean> {
  if (movingStorage.has(taskId)) return false
  movingStorage.add(taskId)
  try {
    const ok = await guarded(() => rpc.daemon.task.moveStorage({ taskId, saveDir }))
    if (ok) toast.success(t('btMoveStorageDone', { path: saveDir }))
    return ok
  } finally {
    movingStorage.delete(taskId)
  }
}

/** 立即向 tracker 重新汇报；任务不在运行时 daemon 返回 `taskStateConflict`，走统一错误 toast。 */
export async function reannounceTask(taskId: string): Promise<boolean> {
  const ok = await guarded(() => rpc.daemon.task.reannounce({ taskId }))
  if (ok) toast.success(t('btReannounceDone'))
  return ok
}

export function isPluginRetryError(view: DownloadTaskView): boolean {
  return (
    view.state === 'failed' &&
    view.groupId === '' &&
    view.errorMessage.startsWith(PLUGIN_ERROR_PREFIX)
  )
}

export async function confirmIgnorePluginRetry(taskId: string): Promise<boolean> {
  const ok = await confirmDialog({
    title: t('taskIgnorePluginRetryTitle'),
    description: t('taskIgnorePluginRetryMsg'),
    okLabel: t('taskIgnorePluginRetry'),
  })
  return ok ? guarded(() => rpc.daemon.plugin.ignoreRetry({ taskId })) : false
}

/** Only replayable completed or failed tasks on the connected host can be redownloaded. */
export function canRedownload(view: DownloadTaskView): boolean {
  return (
    view.source === 'local' &&
    (view.state === 'completed' || view.state === 'failed') &&
    !view.dto?.recordFlv &&
    // Failed tasks require recreation; completion discards the captured request body.
    view.requestMethod === '' &&
    !isBrowserOnlyUrl(view.url) &&
    !isBrowserOnlyUrl(view.originUrl) &&
    !view.url.startsWith('torrent-file://')
  )
}

/** Let the host restart in place or authorize recreating the task. */
export function redownloadViews(views: readonly DownloadTaskView[]): Promise<boolean> {
  // Match the menu's all-or-nothing eligibility before any restart can remove an original.
  if (!views.every(canRedownload)) return Promise.resolve(false)
  return guardedAll(
    views.map((view) => async () => {
      const dto = view.dto
      if (!dto) return
      // Read the metadata before restartFile can delete the original record.
      const metadata = await rpc.daemon.task.redownloadInfo({ taskId: dto.taskId })
      const receipt = await rpc.daemon.task.restartFile({ taskId: dto.taskId, recreateIfPresent: true })
      if (receipt === false || (typeof receipt === 'object' && receipt?.ok === true)) return
      if (receipt !== true) throw new Error('Restart was not acknowledged')
      const request: CreateTaskRequest = {
        url: dto.originUrl === '' ? dto.url : dto.originUrl,
        fileName: dto.fileName,
        saveDir: dto.saveDir,
        segments: 0,
        cookies: '',
        referrer: dto.referrer,
        proxyUrl: dto.proxyUrl,
        userAgent: '',
        queueId: dto.queueId,
        checksum: dto.checksum,
        ignoreTlsErrors: dto.ignoreTlsErrors,
        startPaused: false,
      }
      await rpc.daemon.task.create({
        request,
        freshDownload: true,
        ...(metadata.hlsHint === true && { hlsHint: true }),
        ...(metadata.nameExplicit === false && { nameIsHint: true }),
        ...(metadata.browserSource && { browserSource: metadata.browserSource }),
      })
    }),
  )
}

export function copyUrls(views: readonly DownloadTaskView[]): void {
  const urls = views.map(copyableShareUrl).filter((url) => url !== '')
  if (urls.length === 0) return
  copyText(urls.join('\n'))
  toast.key('urlCopied', 'success')
}

function taskInfoCell(value: string, clipboard: boolean): string {
  // Keep spreadsheet pastes from interpreting untrusted text as formulas or quoted cells.
  const prefix = clipboard && /^[=+\-@"]/.test(value.trimStart()) ? "'" : ''
  return prefix + value.replaceAll('\\', '\\\\').replaceAll('\t', '\\t').replaceAll('\n', '\\n').replaceAll('\r', '\\r')
}

type TaskInfoFields = Pick<DownloadTaskView, 'name' | 'url' | 'originUrl' | 'sizeBytes'>
type TaskInfoRow = Omit<TaskInfoFields, 'sizeBytes'> & { sizeBytes: number | null }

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

export function exportTaskInfo(views: readonly TaskInfoRow[], header: TaskInfoHeader): void {
  if (views.length === 0) return
  try {
    const url = URL.createObjectURL(new Blob([taskInfoText(views, header, false)], { type: 'text/plain;charset=utf-8' }))
    let anchor: HTMLAnchorElement | undefined
    try {
      anchor = document.createElement('a')
      anchor.href = url
      anchor.download = 'fluxdown-tasks.txt'
      anchor.setAttribute('data-fluxdown-skip', '1')
      document.body.append(anchor)
      anchor.click()
    } finally {
      setTimeout(() => URL.revokeObjectURL(url), 10_000)
      anchor?.remove()
    }
  } catch {
    toast.key('taskInfoExportFailed', 'error')
  }
}

export async function copyTaskInfo(views: readonly DownloadTaskView[], header: TaskInfoHeader): Promise<void> {
  if (views.length === 0) return
  if (await copyText(taskInfoText(views.map(taskInfoRow), header))) {
    toast.key('taskInfoCopied', 'success')
  } else {
    toast.key('copyFileFailed', 'error')
  }
}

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

/** Check the negotiated capability and live host setting for both menu and submission. */
export function canCreateFromTorrent(view: DownloadTaskView): boolean {
  const { hello, snapshot } = rpcStore.peek()
  return hello?.capabilities.includes(CAPABILITY_DAEMON_CREATE_FROM_TORRENT) === true &&
    snapshot?.daemonConnected !== false && snapshot?.daemon.config.values.bt_enabled !== 'false' &&
    view.source === 'local' && view.state === 'completed' && !view.fileMissing &&
    view.protocol !== 'bt' && /^[^/\\]+\.torrent$/i.test(view.name) && !view.name.includes('\0')
}

/** PendingSelections brings the new task into the existing SelectionHost flow. */
export async function createFromTorrent(view: DownloadTaskView): Promise<void> {
  if (!canCreateFromTorrent(view)) return
  try {
    await rpc.daemon.task.createFromTorrent({ taskId: view.taskId })
  } catch (error) {
    if ((error instanceof TransportError && error.requestDelivery === 'receiptLost') ||
        (error instanceof RpcError && error.reason === 'rpcReplyLost')) {
      toast.key('torrentImportUnconfirmed', 'warning')
    } else {
      toastRpcError(error)
    }
  }
}

export async function copyMagnet(view: DownloadTaskView): Promise<void> {
  try {
    const share = await rpc.daemon.task.torrentShare({ taskId: view.taskId, includeTorrent: false })
    copyText(share.magnet)
    toast.key('btMagnetCopied', 'success')
  } catch (error) {
    toastRpcError(error)
  }
}

/** 文件名去掉路径分隔符与保留字符，空名回退 `torrent`。 */
export function torrentFileName(name: string): string {
  // eslint-disable-next-line no-control-regex
  const clean = name.replace(/[\\/:*?"<>|\u0000-\u001f]/g, '_').trim().replace(/^\.+/, '')
  const base = clean === '' ? 'torrent' : clean
  return base.toLowerCase().endsWith('.torrent') ? base : `${base}.torrent`
}

function decodeBase64(b64: string): Uint8Array<ArrayBuffer> {
  const binary = atob(b64)
  const bytes = new Uint8Array(binary.length)
  for (let i = 0; i < binary.length; i += 1) bytes[i] = binary.charCodeAt(i)
  return bytes
}

export async function exportTorrent(view: DownloadTaskView): Promise<void> {
  try {
    const share = await rpc.daemon.task.torrentShare({ taskId: view.taskId, includeTorrent: true })
    if (!share.torrentB64) {
      toast.key('btNoTorrentFile', 'error')
      return
    }
    const url = URL.createObjectURL(new Blob([decodeBase64(share.torrentB64)], { type: 'application/x-bittorrent' }))
    const anchor = document.createElement('a')
    anchor.href = url
    anchor.download = torrentFileName(share.name)
    anchor.setAttribute('data-fluxdown-skip', '1')
    document.body.append(anchor)
    anchor.click()
    anchor.remove()
    setTimeout(() => URL.revokeObjectURL(url), 10_000)
    toast.key('btTorrentExported', 'success')
  } catch (error) {
    toastRpcError(error)
  }
}

/** 只有本地已完成且文件仍在磁盘上的任务有可下载的最终文件。 */
export const isDownloadable = (view: DownloadTaskView): boolean =>
  view.source === 'local' && view.state === 'completed' && !view.fileMissing

/** 浏览器下载已完成文件（替代 GPUI 的「打开文件」）；多文件间隔触发以免被浏览器合并拦截。 */
export function downloadViewsFiles(views: readonly DownloadTaskView[]): void {
  views.filter(isDownloadable).forEach((view, index) => {
    setTimeout(() => downloadTaskFile(view.taskId), index * 400)
  })
}

/**
 * 本连接能否在 agent 所在主机上打开 / 定位任务产物：agent 按连接在 `system.hello` 下发
 * `agent.openTaskFiles`（桌面宿主、headless server 的字面本机来源或运维显式放行）。
 * 菜单在打开时构建，读最新握手结果即可，重连后自动跟随新连接。
 */
const hostOpensTaskFiles = (): boolean =>
  rpcStore.peek().hello?.capabilities.includes(CAPABILITY_AGENT_OPEN_TASK_FILES) ?? false

/** 「打开文件」：本地已完成且文件仍在磁盘上。 */
export const canOpenTaskFile = (view: DownloadTaskView): boolean => hostOpensTaskFiles() && isDownloadable(view)

/** 「在文件夹中显示」：任意本地任务（对齐 GPUI：未完成或文件缺失时定位临时文件 / 保存目录）。 */
export const canRevealTaskFile = (view: DownloadTaskView): boolean => hostOpensTaskFiles() && view.source === 'local'

/** 打开失败且文件已不在：立即重扫，让行上的丢失标记跟上磁盘现状（对齐 GPUI `rescan_files_now`）。 */
export async function openTaskFile(taskId: string): Promise<void> {
  try {
    await rpc.agent.platform.openTask({ taskId })
  } catch (error) {
    if (error instanceof RpcError && error.is('notFound')) rpc.daemon.task.rescan().catch(() => {})
    toastRpcError(error)
  }
}

export const revealTaskFile = (taskId: string) => guarded(() => rpc.agent.platform.revealTask({ taskId }))

/**
 * 「复制文件」：可多选，全部本地已完成且文件仍在（对齐 GPUI `TaskMenuFacts::has_product_on_disk`），
 * 且本连接带 `agent.copyTaskFiles`——agent 所在主机就是浏览器所在机器、有桌面剪贴板。
 */
export const canCopyTaskFiles = (views: readonly DownloadTaskView[]): boolean =>
  views.length > 0 &&
  (rpcStore.peek().hello?.capabilities.includes(CAPABILITY_AGENT_COPY_TASK_FILES) ?? false) &&
  views.every(isDownloadable)

/** 产物以文件写入主机剪贴板；文件已不在时立即重扫（同 `openTaskFile`），失败文案对齐 GPUI `task_copy.rs`。 */
export async function copyTaskFiles(views: readonly DownloadTaskView[]): Promise<void> {
  try {
    await rpc.agent.platform.copyTaskFiles({ taskIds: views.map((view) => view.taskId) })
    toast.success(t('fileCopiedToClipboard'))
  } catch (error) {
    if (error instanceof RpcError && error.is('notFound')) {
      rpc.daemon.task.rescan().catch(() => {})
      toast.error(t('copyFileErrNotFound'))
    } else if (error instanceof RpcError && error.is('unsupported')) {
      toast.error(t('copyFileErrUnsupported'))
    } else {
      toast.error(`${t('copyFileFailed')} ${rpcErrorText(error, t)}`)
    }
  }
}

/** 已损坏文件名文案：前 3 个，超出部分折叠为「等 N 个」（与 GPUI 同规则）。 */
function damagedFilesText(files: readonly string[]): string {
  const shown = files.slice(0, 3).join(', ')
  return files.length > 3 ? t('verifyTaskMoreFiles', { files: shown, count: files.length - 3 }) : shown
}

/** BT 完整性校验：耗时可达数分钟，先提示已开始，结果与失败均以 toast 反馈。 */
export async function verifyTaskIntegrity(view: DownloadTaskView): Promise<void> {
  const name = view.name
  toast.info(t('verifyTaskStarted', { name }))
  try {
    const result = await rpc.daemon.task.verify({ taskId: view.taskId })
    switch (result.status) {
      case 'intact':
        toast.success(t('verifyTaskIntact', { name, count: result.verifiedPieces }))
        break
      case 'damaged':
        toast.warning(
          t('verifyTaskDamaged', {
            name,
            bad: result.badPieces,
            total: result.totalPieces,
            files: damagedFilesText(result.damagedFiles),
          }),
        )
        break
      case 'unverifiable':
        toast.warning(t('verifyTaskUnverifiable', { name }))
        break
    }
  } catch (error) {
    if (error instanceof RpcError && rpcErrorKind(error) === 'conflict') {
      toast.warning(t('verifyTaskBusy', { name }))
    } else {
      toast.error(t('verifyTaskFailed', { name, error: rpcErrorText(error, t) }))
    }
  }
}

export type TaskFileHashReply = { result: TaskHashResult } | { error: string }

/** 手动计算使用通知，核对失败由发起核对的输入行显示原因。 */
export async function computeTaskFileHash(
  view: DownloadTaskView,
  algorithm: string,
  { expectedHex, notify = true }: { expectedHex?: string; notify?: boolean } = {},
): Promise<TaskFileHashReply> {
  const name = view.name
  try {
    const result = await rpc.daemon.task.hash({ taskId: view.taskId, algorithm, expectedHex })
    if (expectedHex !== undefined && typeof result.matches !== 'boolean') {
      return { error: t('fileHashVerificationUnavailable') }
    }
    return { result }
  } catch (error) {
    const conflict = error instanceof RpcError && error.is('conflict')
    const busy = conflict && !error.reason
    const message = conflict && error.reason === 'taskStateConflict'
      ? t('fileHashChanged', { name })
      : busy
        ? t('fileHashBusy', { name })
        : t('fileHashFailed', { name, error: rpcErrorText(error, t) })
    if (notify && expectedHex === undefined) {
      if (busy) toast.warning(message)
      else toast.error(message)
    }
    return { error: message }
  }
}

// ── 任务组 ──

export const pauseGroup = (groupId: string) => guarded(() => rpc.daemon.group.pause({ groupId }))
export const resumeGroup = (groupId: string) => guarded(() => rpc.daemon.group.resume({ groupId }))

/** 组内失败成员逐个恢复。 */
export function retryFailedInGroup(views: readonly DownloadTaskView[], groupId: string): Promise<boolean> {
  return resumeViews(
    views.filter(
      (view) =>
        view.source === 'local' &&
        view.groupId === groupId &&
        view.state === 'failed' &&
        view.requestMethod === '' &&
        !isBrowserOnlyUrl(view.url),
    ),
  )
}

/** 全局失败重试仅接受当前本机失败任务；跳过非 GET（POST）任务，避免批量静默重放表单。 */
export function retryFailedViews(views: readonly DownloadTaskView[]): Promise<boolean> {
  return resumeViews(
    views.filter(
      (view) =>
        view.source === 'local' &&
        view.state === 'failed' &&
        view.requestMethod === '' &&
        !isBrowserOnlyUrl(view.url),
    ),
  )
}

export const deleteGroup = (groupId: string, deleteFiles: boolean) =>
  guarded(() => rpc.daemon.group.delete({ groupId, deleteFiles }))

export async function confirmDeleteGroupWithFiles(groupId: string, groupName: string): Promise<boolean> {
  const ok = await confirmDialog({
    title: t('groupDeleteWithFiles'),
    description: t('deleteConfirmDescWithFile', { fileName: groupName }),
    okLabel: t('delete'),
    intent: 'destructive',
  })
  return ok ? deleteGroup(groupId, true) : false
}

/** 复制任务组来源链接。 */
export function copySourceLink(url: string): void {
  if (url === '') return
  copyText(url)
  toast.key('urlCopied', 'success')
}

/** 「打开组文件夹」：agent 与浏览器同机时可用（与「在文件夹中显示」同一能力）。 */
export const canOpenGroupFolder = (): boolean => hostOpensTaskFiles()

/** 打开任务组文件夹：定位一个位于组根目录的成员，没有则第一个成员。`views` 为全部视图（取该组成员）。 */
export async function openGroupFolder(views: readonly DownloadTaskView[], groupId: string, groupDir: string): Promise<boolean> {
  const members = views.filter((view) => view.source === 'local' && view.groupId === groupId)
  const anchor = folderAnchorMember(members, groupDir)
  return anchor === undefined ? false : revealTaskFile(anchor.taskId)
}
