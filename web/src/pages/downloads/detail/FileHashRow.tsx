import { CircleAlert, CircleCheck } from 'lucide-react'
import { useEffect, useRef, useState, useSyncExternalStore } from 'react'
import { useT } from '../../../i18n'
import {
  expectedHashLength, fileHashDisplay, fileHashMatchesChecksum, hashAlgorithmLabel, isExpectedHash,
  fileHashVerificationMatch,
} from '../../../lib/fileHash'
import { HASH_ALGORITHMS } from '../../../lib/rpc'
import { Button, Icon, Input, Select, Tooltip } from '../../../ui'
import { computeTaskFileHash } from '../model/actions'
import type { TaskFileHashReply } from '../model/actions'
import type { DownloadTaskView } from '../model/task'
import { CopyButton } from './CopyButton'
import { DetailRow } from './DetailRow'

type HashAlgorithm = (typeof HASH_ALGORITHMS)[number]

const HASH_OPTIONS = HASH_ALGORITHMS.map((algo) => ({ value: algo, label: hashAlgorithmLabel(algo) }))

type Verification = {
  operation: object
  feedback?: TaskFileHashReply
}

// 在途任务集合放在模块级：关闭详情 / 切换任务再回来，按钮仍反映该任务的请求是否在途。
const hashing = new Map<string, object>()
const listeners = new Set<() => void>()

function subscribe(listener: () => void): () => void {
  listeners.add(listener)
  return () => listeners.delete(listener)
}

function setHashing(taskId: string, operation?: object): void {
  if (hashing.get(taskId) === operation) return
  if (operation) hashing.set(taskId, operation)
  else hashing.delete(taskId)
  for (const listener of listeners) listener()
}

/** 已记入在途集合的任务发起计算，结束后撤掉标记。 */
async function finishHash(view: DownloadTaskView, algorithm: HashAlgorithm, notify: boolean, expectedHex?: string) {
  try {
    return await computeTaskFileHash(view, algorithm, { notify, expectedHex })
  } finally {
    setHashing(view.taskId)
  }
}

/** 摘要中间省略时固定保留的尾部字符数（头部按可用宽度截断）。 */
const DIGEST_TAIL = 12

/** 打开详情后停留多久才自动计算（与 GPUI `AUTO_FILE_HASH_DELAY` 一致）：方向键浏览不逐行读盘。 */
const AUTO_HASH_DELAY_MS = 600

/**
 * 常规页「文件哈希」行，与 GPUI 同一布局：标签位是算法下拉（即摘要的标签），值位是
 * `摘要（中间省略，悬浮看全文）[✓/✕] [复制]`；下一行可粘贴期望值并要求主机重新读盘核对。
 * 已计算的摘要及历史核对取任务行；本次核对只接受本次 RPC 的明确结果。
 */
export function FileHashRow({ view }: { view: DownloadTaskView }) {
  const t = useT()
  const computing = useSyncExternalStore(subscribe, () => hashing.has(view.taskId), () => false)
  const recorded = view.fileHash || ''
  const [picked, setPicked] = useState<{ forHash: string; algo: HashAlgorithm } | null>(null)
  const [draft, setDraft] = useState('')
  const [verification, setVerification] = useState<Verification | null>(null)
  const expectedHex = draft.trim()
  const parsed = recorded === '' ? null : fileHashDisplay(recorded)
  const recordedAlgo = parsed?.algo ?? null
  const algorithm = picked && (expectedHex !== '' || picked.forHash === recorded) ? picked.algo : (recordedAlgo ?? 'sha256')
  const valid = isExpectedHash(algorithm, expectedHex)
  const digest = parsed && recordedAlgo === algorithm ? parsed.hex : null
  const checksum = view.dto?.checksum ?? ''
  const match = digest === null || expectedHex !== '' || view.fileMissing ? null : fileHashMatchesChecksum(recorded, checksum)
  const feedback = verification?.feedback
  // The task update can arrive before or after the RPC reply. Keep the reply,
  // but show its verdict only while the row displays the digest it checked.
  const checkedMatch = !computing && !view.fileMissing && feedback && 'result' in feedback
    ? fileHashVerificationMatch(digest === null ? null : recorded, feedback.result) : null

  // A new read supersedes any earlier verdict for this task, including in another detail view.
  useEffect(() => subscribe(() => {
    const operation = hashing.get(view.taskId)
    if (operation) {
      setVerification((previous) => previous?.operation === operation ? previous : null)
    }
  }), [view.taskId])

  async function compute(algo: HashAlgorithm, notify = true) {
    if (hashing.has(view.taskId)) return
    setHashing(view.taskId, {})
    await finishHash(view, algo, notify)
  }

  // 打开即计算：每个任务只发起一次（切到别的任务再回来重新计时），失败后不反复重试。
  // 停留期就把任务记入在途集合，行内直接显示「计算中」，不先闪一下「计算」按钮。
  const autoTried = useRef<string | null>(null)
  const autoEligible = recorded === '' && !view.fileMissing && expectedHex === ''
  useEffect(() => {
    const taskId = view.taskId
    if (!autoEligible || autoTried.current === taskId || hashing.has(taskId)) return
    autoTried.current = taskId
    setHashing(taskId, {})
    let fired = false
    const timer = setTimeout(() => {
      fired = true
      void finishHash(view, algorithm, false)
    }, AUTO_HASH_DELAY_MS)
    return () => {
      if (fired) return
      // 尚未发起就被撤销（离开 / 关闭 / StrictMode 重挂）：撤掉在途标记，下次重新计时。
      clearTimeout(timer)
      setHashing(taskId)
      if (autoTried.current === taskId) autoTried.current = null
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps -- 只按任务与资格重排；算法变化走 pick 即时计算
  }, [view.taskId, autoEligible])

  function pick(next: HashAlgorithm) {
    if (next === algorithm) return
    setPicked({ forHash: recorded, algo: next })
    setVerification(null)
    if (expectedHex === '' && next !== recordedAlgo && !view.fileMissing) void compute(next)
  }

  function editExpected(next: string) {
    if (expectedHex === '' && next.trim() !== '') setPicked({ forHash: recorded, algo: algorithm })
    setDraft(next)
    setVerification(null)
  }

  async function verify() {
    if (!valid || view.fileMissing || hashing.has(view.taskId)) return
    const operation = {}
    setVerification({ operation })
    setHashing(view.taskId, operation)
    const feedback = await finishHash(view, algorithm, false, expectedHex)
    setVerification((previous) => previous?.operation === operation ? { operation, feedback } : previous)
  }

  let value
  const historical = match ? 'fileHashRecordedMatch' : 'fileHashRecordedMismatch'
  if (computing) {
    value = <span className="text-muted-foreground">{t('fileHashComputing')}</span>
  } else if (digest !== null) {
    const head = digest.length > DIGEST_TAIL ? digest.slice(0, -DIGEST_TAIL) : digest
    const tail = digest.length > DIGEST_TAIL ? digest.slice(-DIGEST_TAIL) : ''
    value = (
      <>
        <span className="flex min-w-0 flex-1 font-mono tabular-nums" title={digest}>
          <span className="min-w-0 truncate">{head}</span>
          <span className="shrink-0 whitespace-nowrap">{tail}</span>
        </span>
        {match !== null ? (
          <Tooltip content={t(historical)}>
            <span className="inline-flex shrink-0" aria-label={t(historical)}>
              <Icon icon={match ? CircleCheck : CircleAlert} className={match ? 'text-success' : 'text-destructive'} />
            </span>
          </Tooltip>
        ) : null}
        <CopyButton text={digest} label={t('fileHashCopy')} copiedLabel={t('fileHashCopied')} />
      </>
    )
  } else if (view.fileMissing) {
    value = <span className="text-text-tertiary">{t('fileHashNotComputed')}</span>
  } else {
    value = (
      <Button variant="outline" onClick={() => void compute(algorithm)}>
        {t('fileHashCompute')}
      </Button>
    )
  }

  // 标签位的下拉：去掉边框与背景、沿用标签的 xs 三级文字，负外边距抵消内边距使文字与其它行标签左缘对齐。
  const label = (
    <Select
      className="-ml-2 w-auto border-transparent bg-transparent px-2 text-xs text-text-tertiary"
      aria-label={t('hashAlgorithm')}
      value={algorithm}
      disabled={computing || view.fileMissing}
      options={HASH_OPTIONS}
      onValueChange={pick}
    />
  )

  return (
    <>
      <DetailRow label={label}>
        <div className="flex min-w-0 items-center gap-2">{value}</div>
      </DetailRow>
      <DetailRow label={t('fileHashExpected')}>
        <form className="flex flex-col gap-1" onSubmit={(event) => { event.preventDefault(); void verify() }}>
          <div className="flex min-w-0 items-center gap-2">
            <Input
              aria-label={t('fileHashExpected')}
              autoComplete="off"
              spellCheck={false}
              className="min-w-0 flex-1 font-mono"
              value={draft}
              onChange={(event) => editExpected(event.target.value)}
              disabled={view.fileMissing}
            />
            <Button type="submit" variant="outline" disabled={!valid || computing || view.fileMissing}>
              {t('fileHashVerify')}
            </Button>
          </div>
          <div className="text-xs" role="status">
            {view.fileMissing ? (
              <span className="text-destructive">{t('fileHashVerificationUnavailable')}</span>
            ) : expectedHex !== '' && !valid ? (
              <span className="text-muted-foreground">{t('fileHashExpectedInvalid', { length: String(expectedHashLength(algorithm)) })}</span>
            ) : !computing && feedback && 'error' in feedback ? (
              <span className="text-destructive">{feedback.error}</span>
            ) : checkedMatch !== null ? (
              <span className={checkedMatch ? 'text-success' : 'text-destructive'}>
                {t(checkedMatch ? 'fileHashMatch' : 'fileHashMismatch')}
              </span>
            ) : null}
          </div>
        </form>
      </DetailRow>
    </>
  )
}
