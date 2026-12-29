// 重命名文件 / 更换下载链接 / 修改线程数 / BT 移动数据 / BT 任务限速：任务级小对话框，引擎稳定错误码映射为本地化文案。

import { useCallback, useEffect, useRef, useState } from 'react'
import type { ReactNode } from 'react'
import { byteUnit } from '../../../lib/fileSizeUnits'
import { useFileSizeUnits } from '../../../lib/useFileSizeUnits'
import { useT } from '../../../i18n'
import type { TFunction } from '../../../i18n'
import { copyText } from '../../../lib/copy'
import { RpcError, TASK_STATUS, rpc, useTask, useTasksLoading } from '../../../lib/rpc'
import { RPC_ERROR_KEYS, rpcErrorKind, rpcErrorText } from '../../../lib/rpcErrorText'
import type { TaskDto } from '../../../lib/rpc'
import { ThreadsRiskCallout } from '../../../lib/ThreadsRiskCallout'
import { Button, ConfirmFooter, Dialog, FieldError, FieldHint, Form, FormField, Input, Spinner, toast } from '../../../ui'
import { PathText } from '../../../ui/PathText'
import { moveTaskStorage, resumeIfFailed } from '../model/actions'
import { shareUrl } from '../model/task'
import { limitKibText, parseTaskSegments, taskLimitsParams, taskRecoverySource } from '../model/taskEdit'
import type { BrowserRecoverySource } from '../model/taskEdit'
import { FsPickerDialog } from './FsPickerDialog'
import { canEditTaskNow, closeAddWebSeed, closeChangeSegments, closeChangeUrl, closeMoveStorage, closeRename, closeTaskLimits } from './store'
import { mapEngineError } from './utils'

/** 引擎稳定错误码 → 文案键（native/engine `rename_task` 契约，错误消息即错误码）。 */
const RENAME_ERRORS: Readonly<Record<string, string>> = {
  'invalid-name': 'renameErrInvalidName',
  'task-active': 'renameErrTaskActive',
  'bt-unsupported': 'renameErrBtUnsupported',
  'target-exists': 'renameErrTargetExists',
  'not-found': 'renameErrNotFound',
}

/** 同上，`change_task_url` 契约。 */
const CHANGE_URL_ERRORS: Readonly<Record<string, string>> = {
  'invalid-url': 'webChangeUrlErrInvalidUrl',
  'task-active': 'webChangeUrlErrTaskActive',
  'task-completed': 'webChangeUrlErrTaskCompleted',
  'bt-unsupported': 'webChangeUrlErrBtUnsupported',
  'protocol-unsupported': 'webChangeUrlErrProtocolUnsupported',
  'protocol-mismatch': 'webChangeUrlErrProtocolMismatch',
  'credential-origin-mismatch': 'errReasonChangeUrlCredentialOrigin',
  'checkpoint-unsupported': 'errReasonChangeUrlCheckpoint',
  'not-found': 'webChangeUrlErrNotFound',
}

interface TaskScopedProps {
  taskId: string
  onClose: () => void
  render: (task: TaskDto) => ReactNode
}

function SingleFieldDialog({
  title,
  label,
  hint,
  placeholder,
  okLabel,
  initial,
  canSubmit,
  submit,
  errors,
  timeoutKey,
  onClose,
  intro,
  afterField,
  describeError = rpcErrorText,
}: {
  title: string
  label: string
  hint?: string
  placeholder: string
  okLabel: string
  initial: string
  canSubmit?: () => boolean
  submit: (value: string) => Promise<unknown>
  errors: Readonly<Record<string, string>>
  timeoutKey?: string
  onClose: () => void
  intro?: ReactNode
  afterField?: string
  describeError?: (error: unknown, t: TFunction) => string
}) {
  const t = useT()
  const [value, setValue] = useState(initial)
  const [error, setError] = useState('')
  const [pending, setPending] = useState(false)

  const confirm = async () => {
    const trimmed = value.trim()
    if (trimmed === '' || pending) return
    if (trimmed === initial) {
      onClose()
      return
    }
    if (canSubmit && !canSubmit()) {
      setError(t('taskEditUnsupported'))
      return
    }
    setPending(true)
    setError('')
    try {
      await submit(trimmed)
      onClose()
    } catch (err) {
      const key = err instanceof RpcError && err.is('timeout') && timeoutKey ? timeoutKey : mapEngineError(err, errors)
      setError(key ? t(key) : describeError(err, t))
      setPending(false)
    }
  }

  return (
    <Dialog
      open
      onOpenChange={(open) => !open && onClose()}
      size="md"
      title={title}
      footer={<ConfirmFooter okLabel={okLabel} okDisabled={value.trim() === ''} loading={pending} onCancel={onClose} onOk={() => void confirm()} />}
    >
      <Form onSubmit={() => void confirm()}>
        {intro}
        <FormField label={label} htmlFor="task-edit-field">
          <Input
            id="task-edit-field"
            value={value}
            placeholder={placeholder}
            spellCheck={false}
            autoFocus
            autoComplete="off"
            onFocus={(event) => event.target.select()}
            onChange={(event) => {
              setValue(event.target.value)
              setError('')
            }}
          />
        </FormField>
        {hint ? <FieldHint>{hint}</FieldHint> : null}
        {error ? <FieldError className="break-all">{error}</FieldError> : null}
        {afterField ? <FieldHint>{afterField}</FieldHint> : null}
        {/* 让回车提交：隐藏的提交按钮 */}
        <button type="submit" className="hidden" tabIndex={-1} aria-hidden />
      </Form>
    </Dialog>
  )
}

export function AddWebSeedDialog({ taskId, session }: { taskId: string; session: number }) {
  const t = useT()
  const onClose = useCallback(() => closeAddWebSeed(session), [session])
  return (
    <TaskScoped
      taskId={taskId}
      onClose={onClose}
      render={() => (
        <SingleFieldDialog
          title={t('btAddWebSeedTitle')}
          label={t('btWebSeedUrl')}
          placeholder="https://"
          hint={t('btAddWebSeedHint')}
          okLabel={t('confirm')}
          initial=""
          errors={{}}
          onClose={onClose}
          submit={(url) => rpc.daemon.task.addWebSeed({ taskId, url })}
        />
      )}
    />
  )
}

export function RenameDialog({ taskId }: { taskId: string }) {
  return <TaskScoped taskId={taskId} onClose={closeRename} render={(task) => <RenameBody taskId={taskId} fileName={task.fileName} />} />
}

function RenameBody({ taskId, fileName }: { taskId: string; fileName: string }) {
  const t = useT()
  return (
    <SingleFieldDialog
      title={t('renameTaskTitle')}
      label={t('colFileName')}
      placeholder={t('renameTaskPlaceholder')}
      okLabel={t('confirm')}
      initial={fileName}
      errors={RENAME_ERRORS}
      timeoutKey="renameTaskTimeout"
      onClose={closeRename}
      canSubmit={() => canEditTaskNow(taskId, 'rename')}
      submit={async (name) => {
        await rpc.daemon.task.rename({ taskId, fileName: name })
        toast.key('renameTaskSuccess', 'success')
      }}
    />
  )
}

export function ChangeUrlDialog({ taskId }: { taskId: string }) {
  return (
    <TaskScoped
      taskId={taskId}
      onClose={closeChangeUrl}
      render={(task) => <ChangeUrlBody taskId={taskId} task={task} />}
    />
  )
}

/** 换链成功后失败任务自动重试（提交时刻的状态；暂停 / 等待保持原状态）。 */
function ChangeUrlBody({ taskId, task }: { taskId: string; task: TaskDto }) {
  const t = useT()
  const http = /^https?:\/\//i.test(task.url)
  const taskUrl = shareUrl(task)
  return (
    <SingleFieldDialog
      title={t('webChangeUrlTitle')}
      label={t('webChangeUrlLabel')}
      placeholder={t('webChangeUrlPlaceholder')}
      okLabel={t('webChangeUrl')}
      initial={http ? '' : task.url}
      intro={http ? <BrowserRecoveryContext key={taskUrl} taskId={taskId} taskUrl={taskUrl} /> : undefined}
      hint={http ? t('webChangeUrlPasteHint') : undefined}
      afterField={t(http ? 'webChangeUrlProgressHint' : 'webChangeUrlRestartHint')}
      describeError={describeChangeUrlError}
      errors={CHANGE_URL_ERRORS}
      canSubmit={() => canEditTaskNow(taskId, 'changeUrl')}
      onClose={closeChangeUrl}
      submit={async (next) => {
        if (next === task.url) return
        await rpc.daemon.task.changeUrl({ taskId, url: next })
        await resumeIfFailed(taskId, task.status === TASK_STATUS.error)
      }}
    />
  )
}

// Older hosts can include the URL or request credentials in diagnostic messages.
function describeChangeUrlError(error: unknown, t: TFunction): string {
  if (!(error instanceof RpcError)) return t('localServiceActionFailed')
  switch (error.data?.reason) {
    case 'changeUrlCredentialOrigin': return t('errReasonChangeUrlCredentialOrigin')
    case 'changeUrlCheckpoint': return t('errReasonChangeUrlCheckpoint')
    default: return t(RPC_ERROR_KEYS[rpcErrorKind(error)])
  }
}

function BrowserRecoveryContext({ taskId, taskUrl }: { taskId: string; taskUrl: string }) {
  const t = useT()
  const [source, setSource] = useState<BrowserRecoverySource | null>()
  useEffect(() => {
    let active = true
    void rpc.daemon.task.editInfo({ taskId }).then(
      (snapshot) => { if (active) setSource(taskRecoverySource(snapshot, taskId, taskUrl)) },
      () => { if (active) setSource(null) },
    )
    return () => { active = false }
  }, [taskId, taskUrl])

  if (!source) {
    return <FieldHint>{t(source === undefined ? 'webChangeUrlSourceLoading' : 'webChangeUrlNoSource')}</FieldHint>
  }

  const { firstRequest, origin, url } = source
  return (
    <FormField
      label={t(firstRequest ? 'webChangeUrlFirstRequest' : 'webChangeUrlBrowserPage')}
      hint={t(firstRequest ? 'webChangeUrlFirstRequestHint' : 'webChangeUrlBrowserPageHint')}
    >
      <div className="min-w-0 truncate text-sm" title={origin}>{origin}</div>
      <div className="flex flex-wrap gap-2">
        <Button type="button" onClick={() => window.open(url, '_blank', 'noopener,noreferrer')}>
          {t(firstRequest ? 'webChangeUrlOpenFirstRequest' : 'detailOpenSourcePage')}
        </Button>
        <Button type="button" onClick={async () => {
          if (await copyText(url)) {
            toast.key(firstRequest ? 'webChangeUrlFirstRequestCopied' : 'detailSourcePageCopied', 'success')
          } else {
            toast.key('copyFileFailed', 'error')
          }
        }}>
          {t(firstRequest ? 'webChangeUrlCopyFirstRequest' : 'detailCopySourcePage')}
        </Button>
      </div>
    </FormField>
  )
}

export function ChangeSegmentsDialog({ taskId }: { taskId: string }) {
  return (
    <TaskScoped
      taskId={taskId}
      onClose={closeChangeSegments}
      render={(task) => <ChangeSegmentsBody taskId={taskId} failed={task.status === TASK_STATUS.error} />}
    />
  )
}

/** 修改线程数：已下进度保留；成功后失败任务自动重试。任务 DTO 不含当前线程数，故输入框留空。 */
function ChangeSegmentsBody({ taskId, failed }: { taskId: string; failed: boolean }) {
  const t = useT()
  const [value, setValue] = useState('')
  const [error, setError] = useState('')
  const [pending, setPending] = useState(false)
  const segments = parseTaskSegments(value)

  const confirm = async () => {
    if (pending) return
    if (segments === null) {
      setError(t('editThreadsInvalid'))
      return
    }
    if (!canEditTaskNow(taskId, 'changeSegments')) {
      setError(t('taskEditUnsupported'))
      return
    }
    setPending(true)
    setError('')
    try {
      await rpc.daemon.task.setSegments({ taskId, segments })
    } catch (err) {
      // 已完成或已不存在的任务：daemon 统一返回 not-found。
      setError(err instanceof RpcError && err.is('notFound') ? t('threadsChangeRejected') : rpcErrorText(err, t))
      setPending(false)
      return
    }
    toast.key('threadsChanged', 'success')
    closeChangeSegments()
    await resumeIfFailed(taskId, failed)
  }

  return (
    <Dialog
      open
      onOpenChange={(open) => !open && closeChangeSegments()}
      size="md"
      title={t('editThreadsTitle')}
      footer={<ConfirmFooter okLabel={t('confirm')} okDisabled={value.trim() === ''} loading={pending} onCancel={closeChangeSegments} onOk={() => void confirm()} />}
    >
      <Form onSubmit={() => void confirm()}>
        <FormField label={t('configuredThreads')} htmlFor="task-segments-field" hint={t('queueDefaultSegmentsHint')}>
          <Input
            id="task-segments-field"
            value={value}
            placeholder="0"
            inputMode="numeric"
            autoFocus
            autoComplete="off"
            onChange={(event) => {
              setValue(event.target.value.replace(/\D/g, ''))
              setError('')
            }}
          />
        </FormField>
        <ThreadsRiskCallout segments={segments ?? 0} />
        <FieldHint>{t('editThreadsResetHint')}</FieldHint>
        {error ? <FieldError className="break-all">{error}</FieldError> : null}
        {/* 让回车提交：隐藏的提交按钮 */}
        <button type="submit" className="hidden" tabIndex={-1} aria-hidden />
      </Form>
    </Dialog>
  )
}

export function MoveStorageDialog({ taskId }: { taskId: string }) {
  return (
    <TaskScoped
      taskId={taskId}
      onClose={closeMoveStorage}
      render={(task) => <MoveStorageBody taskId={taskId} name={task.fileName} saveDir={task.saveDir} />}
    />
  )
}

/**
 * 「移动到…」：先用新建下载同款的服务端目录选择器选目标，再调用慢方法 `daemon.task.moveStorage`；
 * 进行中显示加载态。关掉加载态不会中止移动，结果仍以 toast 反馈。
 */
function MoveStorageBody({ taskId, name, saveDir }: { taskId: string; name: string; saveDir: string }) {
  const t = useT()
  const [target, setTarget] = useState<string | null>(null)
  // 选择器「确定」先回调 onSelect 再关闭自身：选定后的那次关闭不能把对话框整体关掉。
  const chosen = useRef(false)
  // 移动完成时对话框可能已被用户关掉（甚至又为别的任务打开）：只关闭自己。
  const alive = useRef(true)
  useEffect(() => {
    alive.current = true
    return () => {
      alive.current = false
    }
  }, [])

  if (target === null) {
    return (
      <FsPickerDialog
        open
        title={t('btMoveStorageTitle')}
        initialPath={saveDir}
        onOpenChange={(open) => !open && !chosen.current && closeMoveStorage()}
        onSelect={(path) => {
          chosen.current = true
          setTarget(path)
          void moveTaskStorage(taskId, path).finally(() => {
            if (alive.current) closeMoveStorage()
          })
        }}
      />
    )
  }
  return (
    <Dialog open onOpenChange={(open) => !open && closeMoveStorage()} size="md" title={t('btMoveStorageTitle')}>
      <div className="flex min-w-0 items-center gap-2 text-sm">
        <Spinner />
        <span className="min-w-0 break-all">{t('btMoveStorageWorking', { name })}</span>
      </div>
      <PathText path={target} className="mt-2 text-xs text-muted-foreground" />
    </Dialog>
  )
}

export function TaskLimitsDialog({ taskId }: { taskId: string }) {
  return (
    <TaskScoped
      taskId={taskId}
      onClose={closeTaskLimits}
      render={(task) => (
        <TaskLimitsBody taskId={taskId} initial={[limitKibText(task.btDownloadLimitBps), limitKibText(task.seedUploadLimitBps)]} />
      )}
    />
  )
}

/** 任务级限速（KiB/s，0 = 不限）：初值取任务当前值，只下发改动的字段；未改直接关闭。 */
function TaskLimitsBody({ taskId, initial }: { taskId: string; initial: readonly [string, string] }) {
  const units = useFileSizeUnits()
  const t = useT()
  // 初值只在首次渲染时取：轮询 / 事件刷新任务行时不覆盖正在编辑的输入。
  const [first] = useState(initial)
  const [download, setDownload] = useState(first[0])
  const [upload, setUpload] = useState(first[1])
  const [error, setError] = useState('')
  const [pending, setPending] = useState(false)

  const confirm = async () => {
    if (pending) return
    const built = taskLimitsParams(taskId, first, [download, upload])
    if (!built.ok) {
      setError(t('btTaskLimitHint'))
      return
    }
    if (built.params === null) {
      closeTaskLimits()
      return
    }
    setPending(true)
    setError('')
    try {
      await rpc.daemon.task.setBtLimits(built.params)
      closeTaskLimits()
    } catch (err) {
      setError(rpcErrorText(err, t))
      setPending(false)
    }
  }

  const field = (id: string, label: string, value: string, set: (next: string) => void) => (
    <FormField label={label} htmlFor={id}>
      <div className="flex items-center gap-2">
        <Input
          id={id}
          value={value}
          placeholder="0"
          inputMode="numeric"
          autoComplete="off"
          onChange={(event) => {
            set(event.target.value.replace(/\D/g, ''))
            setError('')
          }}
        />
        <span className="shrink-0 text-sm text-muted-foreground">{byteUnit(1, units)}/s</span>
      </div>
    </FormField>
  )

  return (
    <Dialog
      open
      onOpenChange={(open) => !open && closeTaskLimits()}
      size="sm"
      title={t('btTaskLimitsTitle')}
      footer={<ConfirmFooter okLabel={t('confirm')} loading={pending} onCancel={closeTaskLimits} onOk={() => void confirm()} />}
    >
      <Form onSubmit={() => void confirm()}>
        {field('task-limit-download', t('btTaskLimitDownload'), download, setDownload)}
        {field('task-limit-upload', t('btTaskLimitUpload'), upload, setUpload)}
        <FieldHint>{t('btTaskLimitHint')}</FieldHint>
        {error ? <FieldError className="break-all">{error}</FieldError> : null}
        {/* 让回车提交：隐藏的提交按钮 */}
        <button type="submit" className="hidden" tabIndex={-1} aria-hidden />
      </Form>
    </Dialog>
  )
}

/**
 * 任务被删除（快照里消失）时自动关闭；表单初值只在首次渲染时取。
 * 任务表重新载入期间任务暂时不在快照里，不代表被删：保持最后一次见到的任务（表单状态不丢），不关闭。
 */
function TaskScoped({ taskId, onClose, render }: TaskScopedProps) {
  const task = useTask(taskId)
  const loading = useTasksLoading()
  const lastTask = useRef(task)
  if (task) lastTask.current = task
  useEffect(() => {
    if (!task && !loading) onClose()
  }, [task, loading, onClose])
  const shown = task ?? (loading ? lastTask.current : undefined)
  return shown ? render(shown) : null
}
