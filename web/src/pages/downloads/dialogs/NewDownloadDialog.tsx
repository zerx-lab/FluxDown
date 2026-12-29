// 新建下载：字段、顺序与提交语义对齐 GPUI `pages/new_download.rs`（纯规则见 `model.ts`）。
//
// - 固定高度的多行链接框（一行一条，支持 `out=` / `checksum=` 选项行）、打开 .torrent（浏览器选文件 → blob 上传）、导入 TXT 文件；
// - 保存目录 + 服务端目录选择器；文件名、线程数各占一行；「高级」折叠区（HTTP 认证 / 代理 / UA / Cookie / 校验 / 请求头 / 忽略 TLS）；
// - 底栏：取消、「稍后下载」分体按钮（队列菜单）、主按钮「开始下载」分体按钮（队列菜单）；
// - 单条 http(s) 链接先 `daemon.group.resolvePreview` 探测插件多文件清单，命中则进入清单选择建任务组；
// - 外部捕获（`agent.capture.*`）作为链接行并入表单，提交时经 `agent.capture.resolve` 确认，关闭时未确认的一并忽略。

import { ChevronDown, ChevronRight, FileText, FolderOpen, Plus, Sprout, TriangleAlert, X } from 'lucide-react'
import { useEffect, useMemo, useRef, useState } from 'react'
import type { ChangeEvent } from 'react'
import { useT } from '../../../i18n'
import { APPLICATION_ERROR_CODE, INVALID_PARAMS_CODE } from '../../../lib/rpc/protocol/error'
import { CUSTOM_CATEGORIES_PREF_KEY, LATER_QUEUE_ID, MAIN_QUEUE_ID, METHOD, RpcError, call, rpc, rpcStore, useAgent, useConfigValues, useConnection, useDaemon, useTasksLoading } from '../../../lib/rpc'
import { LAST_CATEGORY_MODE_PREF, autoFollowDir, categoryModeFromPreference, categoryModePreference, eligibleRoute, matchedCategory, modeDir, pickableCategories, routeBaseDir, routeFollows, routeFromCategories, routeSaveDir } from '../../../lib/categoryRoute'
import type { CategoryPickMode } from '../../../lib/categoryRoute'
import { categoriesFromPreference } from '../model/categories'
import { exportTaskInfo } from '../model/actions'
import { taskInfoHeader } from '../model/taskInfo'
import { cloudPresenceKnown } from '../../../lib/cloud-presence'
import { describeUploadError, recordingFailure } from '../../../lib/rpcErrorText'
import { ThreadsRiskCallout } from '../../../lib/ThreadsRiskCallout'
import type { AgentSnapshot, CloudDevice, DaemonPreflightCreateResult, JsonValue, LinkDeviceInfo, PendingCaptureDto, QueueDto, ResolvePreviewResponse } from '../../../lib/rpc'
import { UserAgentPresetControl } from '../../userAgent/UserAgentPresetControl'
import { Button, Dialog, DialogFooter, FieldError, FieldHint, FieldLabel, Form, FormField, FormRow, Icon, Input, InputWithAction, OptionGroup, OptionRow, Select, Spinner, Switch, Textarea, toast } from '../../../ui'
import type { MenuEntry } from '../../../ui'
import { FsPickerDialog } from './FsPickerDialog'
import { ManifestSelectDialog } from './ManifestSelectDialog'
import type { ManifestBaseOptions } from './ManifestSelectDialog'
import { DEFAULT_HASH_ALGORITHM, HASH_ALGORITHMS, MAX_THREADS, PROXY_CHOICES, THREAD_PRESETS } from './model'
import type { DraftOptions, ProxyChoice, RenameDraft, ThreadChoice, UrlDraft, UrlEntry } from './model'
import {
  activeRename, appendLiteralEntries, batchExportRow, buildBatch, buildRequests, captureEntry,
  captureNameSuggestions, captureResolveParams, capturedReferrer, checkDraftPreflight, checksumSpec,
  customSegments, dispatchInput, downloadFileName, draftLookups, draftPreflight, editUrlDraft, isHttpUrl, isMagnetUrl,
  manualProxyUrl, parseEntries, parseFlvInput, parseUrlDraft, preflightFileName, proxyWire, recordingFileName, removeDraftUrls, threadChoiceFromSegments,
} from './model'
import { applyHints, emptyHints, emptyTracking, hintsEqual, planFieldFill } from './aria2c'
import type { FillTracking, RequestHints } from './aria2c'
import { IMPORT_CHUNK_SIZE, importNotice, runImport } from './importRunner'
import type { ImportProgress } from './importRunner'
import { SplitButton } from './SplitButton'
import { capturesShown, closeNewDownload, openNewDownload, openSeedLocal } from './store'
import type { NewDownloadSession } from './store'
import { isTorrentFile, submitTorrentFiles } from './torrents'
import { SaveDirCombo } from './SaveDirCombo'
import { CategoryPicker } from './CategoryPicker'
import {
  CATEGORY_SAVE_DIR_HISTORY_PREF,
  SAVE_DIR_HISTORY_ENABLED_PREF,
  SAVE_DIR_HISTORY_PREF,
  readCategorySaveDirHistory,
  readSaveDirHistory,
  recordCategorySaveDir,
  recordSaveDir,
  saveDirChoices,
} from '../../../lib/saveDirHistory'
import { accountErrorKey } from '../../settings/sections/account/errorText'
import { buildRemoteTargets, captureAllowsRemote, captureContextUnavailable, captureGroup, checkRemoteSaveDir, dispatchRoute, dispatchSequentially, inferredDestinationStillApplies, isRoutedCapture, LOCAL_TARGET, linkDispatchParams, localCaptureSaveDir, markUnsentCaptures, pathExample, reconcileCaptures, remainingCaptureGroups, remoteDispatchParams, resolveDownloadDestination, routedCaptureParams } from './target'
import type { CaptureDeliveryEvidence, RemoteTarget } from './target'
import { queueLabel } from './utils'

/** resolvePreview 探测超时（对齐桌面端 90s）：超时 / 异常 / 空清单 / error 均静默回退直接建任务。 */
const RESOLVE_PREVIEW_TIMEOUT_MS = 90_000
const SITE_AUTH_LOOKUP_DEBOUNCE_MS = 250
const DOWNLOAD_LOOKUP_DEBOUNCE_MS = 250
/** 失败原因最多渲染的行数（超出的只显示计数，避免上万行 DOM）。 */
const MAX_FAILURE_ROWS = 50

const EMPTY_CAPTURES: readonly PendingCaptureDto[] = []
const EMPTY_QUEUES: readonly QueueDto[] = []
const EMPTY_CLOUD: readonly CloudDevice[] = []
const EMPTY_LINKED: readonly LinkDeviceInfo[] = []

interface FormContext {
  saveDir: string
  queueId: string
  segments: number
}

/** 开启「记住上次目录」且有记录时沿用；队列优先入参、其次配置 `default_queue_id`、最后主队列。 */
function buildContext(snapshot: AgentSnapshot | null, wantedQueue: string | undefined): FormContext {
  const config = snapshot?.daemon.config.values ?? {}
  const prefs = (snapshot?.preferences.values ?? {}) as Record<string, unknown>
  const cfg = (key: string) => (config[key] ?? '').trim()
  const remember = prefs['download.remember_last_save_dir'] === true
  const last = typeof prefs['download.last_save_dir'] === 'string' ? (prefs['download.last_save_dir'] as string) : ''
  const saveDir = remember && last !== '' ? last : cfg('default_save_dir') || snapshot?.daemon.runtimeStats.saveDir || ''
  const queueId = wantedQueue ?? (cfg('default_queue_id') || MAIN_QUEUE_ID)
  const queueSegments = snapshot?.daemon.queues.find((queue) => queue.queueId === queueId)?.defaultSegments ?? 0
  const segments = queueSegments > 0 ? queueSegments : Number.parseInt(cfg('default_segments'), 10) || 0
  return { saveDir, queueId, segments }
}

interface HeaderRow {
  id: number
  key: string
  value: string
}

export function NewDownloadDialog({ session }: { session: NewDownloadSession }) {
  const t = useT()
  const context = useMemo(() => buildContext(rpcStore.peek().snapshot, session.queueId), [session.queueId])
  const config = useConfigValues()
  const manualProxy = useMemo(() => manualProxyUrl(config), [config])
  const queues = useDaemon((daemon) => [...daemon.queues].sort((a, b) => a.position - b.position), EMPTY_QUEUES, (a, b) => a.length === b.length && a.every((item, index) => item === b[index]))
  const pendingCaptures = useAgent((snapshot) => snapshot.pendingCaptures, EMPTY_CAPTURES)
  const cloudDevices = useAgent((snapshot) => snapshot.cloudDevices, EMPTY_CLOUD)
  const linkedDevices = useAgent((snapshot) => snapshot.linkedDevices, EMPTY_LINKED)
  const cloudConnection = useAgent((snapshot) => snapshot.cloudConnection, undefined)
  const localReady = useConnection().phase === 'ready'
  const cloudReady = cloudPresenceKnown(cloudConnection, localReady)
  const [targetValue, setTargetValue] = useState(session.target ?? LOCAL_TARGET)
  const [inferredCapture, setInferredCapture] = useState<string | null>(null)
  const [ruleConfirmed, setRuleConfirmed] = useState(false)
  const [targetEdited, setTargetEdited] = useState(false)
  const [retryTargetPinned, setRetryTargetPinned] = useState(false)
  const [captures, setCaptures] = useState<PendingCaptureDto[]>([])
  const [captureDelivery, setCaptureDelivery] = useState<ReadonlyMap<string, CaptureDeliveryEvidence>>(() => new Map())
  const [retiredUrls, setRetiredUrls] = useState<ReadonlySet<string>>(() => new Set())
  const routed = captures.some(isRoutedCapture)
  const exactTarget = targetEdited || retryTargetPinned
  const inferredTarget = inferredCapture !== null
  const pinnedTarget = exactTarget || inferredTarget
  const mergePaired = !routed && !(pinnedTarget && targetValue.startsWith('link:'))
  const remoteTargets = useMemo(
    () => buildRemoteTargets(cloudDevices, linkedDevices, { cloud: cloudReady, local: localReady }, mergePaired),
    [cloudDevices, linkedDevices, cloudReady, localReady, mergePaired],
  )
  const { target, unavailable: unavailableTarget } = resolveDownloadDestination(
    targetValue, remoteTargets, pinnedTarget, routed || session.target !== undefined,
  )
  const [remoteSaveDir, setRemoteSaveDir] = useState('')
  const historyEnabled = useAgent((snapshot) => snapshot.preferences.values[SAVE_DIR_HISTORY_ENABLED_PREF] !== false, true)
  const historyValue = useAgent((snapshot) => snapshot.preferences.values[SAVE_DIR_HISTORY_PREF], undefined)
  const saveDirHistory = useMemo(() => (historyEnabled ? readSaveDirHistory(historyValue) : null), [historyEnabled, historyValue])
  const categoryHistoryValue = useAgent((snapshot) => snapshot.preferences.values[CATEGORY_SAVE_DIR_HISTORY_PREF], undefined)
  const categoryHistory = useMemo(() => readCategorySaveDirHistory(categoryHistoryValue), [categoryHistoryValue])

  const [urlDraft, setUrlDraft] = useState<UrlDraft>(() => ({
    text: session.initialUrls.join('\n'),
    literalUrls: new Set(session.initialUrls),
  }))
  const [saveDir, setSaveDir] = useState(context.saveDir)
  const [threads, setThreads] = useState<ThreadChoice>(() => threadChoiceFromSegments(context.segments))
  const [customThreads, setCustomThreads] = useState(context.segments > 0 ? String(context.segments) : '')
  const [renameDraft, setRenameDraft] = useState<RenameDraft>(null)
  const [advancedOpen, setAdvancedOpen] = useState(false)
  const [httpUser, setHttpUser] = useState('')
  const [httpPassword, setHttpPassword] = useState('')
  const [saveSiteAuth, setSaveSiteAuth] = useState(false)
  const [proxyChoice, setProxyChoice] = useState<ProxyChoice>('follow')
  const [customProxy, setCustomProxy] = useState('')
  const [ignoreTls, setIgnoreTls] = useState(false)
  const [userAgent, setUserAgent] = useState('')
  const [cookie, setCookie] = useState('')
  const [referrer, setReferrer] = useState('')
  const [hashAlgorithm, setHashAlgorithm] = useState(DEFAULT_HASH_ALGORITHM)
  const [checksum, setChecksum] = useState('')
  const [headers, setHeaders] = useState<HeaderRow[]>([])
  const headerSeq = useRef(0)
  const [phase, setPhase] = useState<'idle' | 'resolving' | 'submitting'>('idle')
  const [failures, setFailures] = useState<{ url: string; message: string }[]>([])
  const [failureOverflow, setFailureOverflow] = useState(0)
  const [notice, setNotice] = useState<string | null>(null)
  const [progress, setProgress] = useState<ImportProgress | null>(null)
  const [cancelling, setCancelling] = useState(false)
  const importAbort = useRef<AbortController | null>(null)
  const remoteAbort = useRef<AbortController | null>(null)
  const [manifest, setManifest] = useState<{ preview: ResolvePreviewResponse; sourceUrl: string; base: ManifestBaseOptions } | null>(null)
  const [pickerOpen, setPickerOpen] = useState(false)
  const [busyFiles, setBusyFiles] = useState(false)
  const torrentInput = useRef<HTMLInputElement>(null)
  const txtInput = useRef<HTMLInputElement>(null)
  const resolveToken = useRef(0)

  const [recordFlv, setRecordFlv] = useState(false)
  const { text } = urlDraft
  const parsed = useMemo(() => recordFlv ? parseFlvInput(urlDraft.text) : parseUrlDraft(urlDraft, captures), [recordFlv, urlDraft, captures])
  const entries = useMemo(() => retiredUrls.size === 0 ? parsed.entries :
    parsed.entries.filter((entry) => !retiredUrls.has(entry.url)), [parsed.entries, retiredUrls])

  // aria2c 命令带出的 Cookie / UA / 请求头回填到高级字段（规则同桌面端，见 `aria2c.ts`）：
  // 与上次处理的 hints 相同则不处理；用户编辑过的字段 / 行不再覆盖。
  const lastHints = useRef<RequestHints>(emptyHints())
  const fillTracking = useRef<FillTracking>(emptyTracking())
  useEffect(() => {
    if (hintsEqual(parsed.hints, lastHints.current)) return
    lastHints.current = parsed.hints
    const result = applyHints({ cookie, userAgent, rows: headers }, fillTracking.current, parsed.hints, () => {
      headerSeq.current += 1
      return headerSeq.current
    })
    fillTracking.current = result.tracking
    if (result.cookie !== cookie) setCookie(result.cookie)
    if (result.userAgent !== userAgent) setUserAgent(result.userAgent)
    if (result.rows.length !== headers.length || result.rows.some((row, index) => row !== headers[index])) setHeaders(result.rows)
    if (result.filled) setAdvancedOpen(true)
    // eslint-disable-next-line react-hooks/exhaustive-deps -- 仅在命令头部信息变化时回填，表单当前值取渲染时快照
  }, [parsed.hints])

  // 「来源页」框只有这一份回填记录（`planFieldFill`）：aria2c 命令带 `--referer` / `Referer` 头时用命令的值，
  // 否则单条外部捕获取捕获的来源页；两者都没有时清掉带入值（批量各捕获由 agent 沿用自己的来源页）。
  // 带入的值在折叠的「高级」里，展开让用户看得到发出去的内容。
  const referrerHint = parsed.hints.referrer || capturedReferrer(entries, captures)
  const lastReferrerHint = useRef('')
  const referrerFilled = useRef<string | null>(null)
  useEffect(() => {
    if (referrerHint === lastReferrerHint.current) return
    lastReferrerHint.current = referrerHint
    const plan = planFieldFill(referrer, referrerFilled.current, referrerHint)
    if (plan.kind === 'forget') {
      referrerFilled.current = null
    } else if (plan.kind === 'set') {
      setReferrer(plan.value)
      referrerFilled.current = plan.value
      setAdvancedOpen(true)
    } else if (plan.kind === 'clear') {
      setReferrer('')
      referrerFilled.current = null
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps -- 仅在捕获来源页变化时处理，表单当前值取渲染时快照
  }, [referrerHint])
  const count = entries.length
  const batch = count > 1
  const allMagnet = count > 0 && entries.every((entry) => isMagnetUrl(entry.url))
  const busy = phase !== 'idle' || busyFiles
  const remoteDirCheck = target ? checkRemoteSaveDir(remoteSaveDir, target.pathStyle) : 'ok'
  const inferredApplies = inferredTarget &&
    inferredDestinationStillApplies(targetValue, captures, entries, parsed.rangeLimitExceeded)
  const routingBlocked = inferredTarget && (
    !target || !inferredApplies ||
    entries.some((entry) => {
      const capture = captures.find((item) => item.url === entry.url)
      return !capture || !captureAllowsRemote(capture, target, remoteTargets)
    })
  )
  const remoteContextBlocked = Boolean(target && captures.some((capture) =>
    entries.some((entry) => entry.url === capture.url) && !captureAllowsRemote(capture, target, remoteTargets, targetEdited)))
  const hasRoutedCapture = captures.some((capture) =>
    isRoutedCapture(capture) && entries.some((entry) => entry.url === capture.url))
  const routedFormContext = Boolean(target && hasRoutedCapture &&
    (cookie.trim() || referrer.trim() || userAgent.trim() || httpUser || httpPassword ||
      saveSiteAuth || ignoreTls || checksum.trim() || proxyChoice !== 'follow' ||
      headers.some((row) => row.key.trim()) || entries.some((entry) => entry.checksum)))
  const unavailableCapture = captures.find((capture) =>
    captureContextUnavailable(capture, pendingCaptures, captureDelivery) &&
    entries.some((entry) => entry.url === capture.url))
  const localDestination = !target && !unavailableTarget && !inferredTarget
  const awaitingRuleConfirmation = inferredTarget && target !== null && !ruleConfirmed
  const routingError = captures.find((capture) => capture.routingError && entries.some((entry) => entry.url === capture.url))?.routingError
  // Cloud/link dispatch and capture confirmation have no recording contract.
  const manualLocal = localDestination && session.initialUrls.length === 0 && !session.target && captures.length === 0
  const recordingConflict = recordFlv && headers.some(({ key }) => /^(if-)?range$/i.test(key.trim()))
  const canSubmit = (!recordFlv || (manualLocal && !recordingConflict)) &&
    localReady && !unavailableCapture && !unavailableTarget && !awaitingRuleConfirmation &&
    !routedFormContext && !routingBlocked && !remoteContextBlocked && !busy && !parsed.rangeLimitExceeded &&
    count > 0 && (target ? remoteDirCheck === 'ok' : saveDir.trim() !== '')

  const firstEntry = entries[0]
  const firstCapture = firstEntry ? captures.find((capture) => capture.url === firstEntry.url) : undefined
  const singleCapture = count === 1 ? firstCapture : undefined
  const captureId = singleCapture?.transactionId
  const captureFileName = firstCapture?.fileName.trim() ?? ''
  const explicitFileName = firstEntry?.fileName.trim() || captureFileName
  const inspectLocal = localReady && localDestination && !unavailableCapture
  const { probeUrl, preflightUrl, siteUrl } = draftLookups(entries, recordFlv, inspectLocal, explicitFileName)
  const probeScope = useMemo(() => ({ url: probeUrl, captureId }), [probeUrl, captureId])
  const [fileProbe, setFileProbe] = useState<{ scope: typeof probeScope; url: string; fileName: string } | null>(null)
  useEffect(() => {
    if (!probeScope.url) return
    let cancelled = false
    const timer = setTimeout(() => {
      void rpc.daemon.link.probe({ url: probeScope.url }).then((probe) => {
        if (!cancelled) setFileProbe({ scope: probeScope, url: probeScope.url, fileName: probe.verdict === 'resource' ? probe.fileName.trim() : '' })
      }).catch(() => undefined)
    }, DOWNLOAD_LOOKUP_DEBOUNCE_MS)
    return () => {
      cancelled = true
      clearTimeout(timer)
    }
  }, [probeScope])
  const activeProbe = fileProbe?.scope === probeScope ? fileProbe : null
  const nameDraft = activeRename(renameDraft, singleCapture)
  const recordingName = recordFlv ? recordingFileName(nameDraft) : null
  const { value: fileNameValue, override: rename } = recordingName ?? downloadFileName(entries, nameDraft, captureFileName, activeProbe)

  // Task matches take precedence, using the complete host table rather than the visible download rows.
  const tasksLoading = useTasksLoading()
  const duplicateUrl = !recordFlv && localReady && localDestination && !tasksLoading ? entries[0]?.url : undefined
  const duplicateTaskName = useDaemon((daemon) => {
    if (duplicateUrl === undefined) return null
    const task = daemon.tasks.find((item) => item.url === duplicateUrl || item.originUrl === duplicateUrl)
    return task ? task.fileName || duplicateUrl : null
  }, null)
  const { fileName: recognizedFileName, nameHint: preflightNameHint } = recordingName
    ? { fileName: recordingName.output, nameHint: '' }
    : preflightFileName(firstEntry, rename, firstCapture && captureFileName, activeProbe?.fileName ?? '')
  // ── 分类下拉：Auto 模式下目录框跟随识别出的文件名（规则见 `lib/categoryRoute.ts`）──
  const categoriesPref = useAgent((snapshot) => snapshot.preferences.values[CUSTOM_CATEGORIES_PREF_KEY], undefined)
  const categories = useMemo(() => categoriesFromPreference(categoriesPref), [categoriesPref])
  const categoryOptions = useMemo(() => pickableCategories(categories), [categories])
  const categoryRoute = useMemo(() => routeFromCategories(categories), [categories])
  const lastCategoryMode = useAgent((snapshot) => snapshot.preferences.values[LAST_CATEGORY_MODE_PREF], undefined)
  const [categoryMode, setCategoryMode] = useState<CategoryPickMode>(() =>
    categoryModeFromPreference(lastCategoryMode, categoriesFromPreference(rpcStore.peek().snapshot?.preferences.values[CUSTOM_CATEGORIES_PREF_KEY])),
  )
  const categoryModeInitialized = useRef(false)
  /** 程序最近一次写入目录框的值（自动跟随 / 切换模式 / 捕获预填）；目录框与之不等即视为用户手改。 */
  const lastWrittenDir = useRef<string | null>(null)
  /** 用户直接编辑/浏览选择后明确优先于自动路由，包括目录恰为默认或分类目录。 */
  const [saveDirManuallyChosen, setSaveDirManuallyChosen] = useState(false)
  const categoryShown = localDestination
  const predictedUrl = entries[0]?.url ?? ''
  useEffect(() => {
    if (!categoryShown || categoryModeInitialized.current) return
    categoryModeInitialized.current = true
    if (categoryMode.kind === 'category' || categoryMode.kind === 'none') {
      const validMode = categoryMode.kind === 'category' && !categoryOptions.some((category) => category.id === categoryMode.id)
        ? { kind: 'auto' as const }
        : categoryMode
      setCategoryMode(validMode)
      const next = modeDir(validMode, categoryOptions, context.saveDir, predictedDir)
      lastWrittenDir.current = next
      if (validMode.kind === 'category' || validMode.kind === 'none') setSaveDir(next)
    }
    // eslint-disable-next-line react-hooks/exhaustive-deps -- restoration only runs once when local picker becomes visible
  }, [categoryShown])
  const predictedDir = categoryRoute ? routeSaveDir(categoryRoute, recognizedFileName, predictedUrl) : null
  useEffect(() => {
    if (!categoryShown || categoryMode.kind !== 'auto') return
    const next = autoFollowDir(saveDir, context.saveDir, lastWrittenDir.current, predictedDir, saveDirManuallyChosen)
    if (next === null) return
    lastWrittenDir.current = next
    if (next !== saveDir) setSaveDir(next)
    // eslint-disable-next-line react-hooks/exhaustive-deps -- 仅在预测输入 / 模式变化时跟随，目录框当前值取渲染时快照
  }, [categoryShown, categoryMode.kind, predictedDir])
  useEffect(() => {
    if (categoryMode.kind !== 'category' || categoryOptions.some((category) => category.id === categoryMode.id)) return
    setCategoryMode({ kind: 'auto' })
    setSaveDirManuallyChosen(false)
    const next = modeDir({ kind: 'auto' }, categoryOptions, context.saveDir, predictedDir)
    lastWrittenDir.current = next
    setSaveDir(next)
  }, [categoryMode, categoryOptions, context.saveDir, predictedDir])
  const pickCategory = (mode: CategoryPickMode) => {
    setSaveDirManuallyChosen(false)
    setCategoryMode(mode)
    const next = modeDir(mode, categoryOptions, context.saveDir, predictedDir)
    lastWrittenDir.current = next
    setSaveDir(next)
  }
  const chooseSaveDir = (dir: string) => {
    setSaveDirManuallyChosen(true)
    setSaveDir(dir)
  }

  const submissionRoute = eligibleRoute(categoryRoute, categoryMode, saveDirManuallyChosen, saveDir, context.saveDir)
  const preflightVisible = inspectLocal && !busy && manifest === null && !pickerOpen
  const captured = singleCapture !== undefined
  const preflight = useMemo(() => draftPreflight({
    visible: preflightVisible,
    target: LOCAL_TARGET,
    url: preflightUrl,
    fileName: recognizedFileName,
    nameHint: preflightNameHint,
    saveDir,
    offeredDir: context.saveDir,
    route: submissionRoute,
    captured,
  }), [preflightVisible, preflightUrl, recognizedFileName, preflightNameHint, saveDir, context.saveDir, submissionRoute, captured])
  const duplicateKnown = duplicateTaskName !== null
  // Recheck for a new transaction or after a live task appears or disappears.
  const scope = useMemo(() => ({ preflight, duplicateKnown, captureId }), [preflight, duplicateKnown, captureId])
  const [preflightReply, setPreflightReply] = useState<{ scope: typeof scope; result: DaemonPreflightCreateResult } | null>(null)
  const preflightResult = preflightReply?.scope === scope ? preflightReply.result : null
  useEffect(() => {
    const { preflight } = scope
    if (!preflight) return
    const controller = new AbortController()
    const timer = setTimeout(() => {
      void checkDraftPreflight(preflight, rpc.daemon.task.preflightCreate, controller.signal, (result) => {
        setPreflightReply({ scope, result })
      })
    }, DOWNLOAD_LOOKUP_DEBOUNCE_MS)
    return () => {
      clearTimeout(timer)
      controller.abort()
    }
  }, [scope])

  // Keep the older default-folder notice for entries outside the single-link preflight.
  const runtimeSaveDir = useDaemon((daemon) => daemon.runtimeStats.saveDir, '')
  const defaultDownloadDir = config.default_save_dir || runtimeSaveDir
  const fileCheck = useMemo(
    () => preflightVisible && preflight === null && duplicateUrl && duplicateTaskName === null && recognizedFileName !== ''
      ? { url: duplicateUrl, fileName: recognizedFileName, defaultDownloadDir }
      : null,
    [preflightVisible, preflight, duplicateUrl, duplicateTaskName, recognizedFileName, defaultDownloadDir],
  )
  const [fileMatch, setFileMatch] = useState<typeof fileCheck>(null)
  useEffect(() => {
    if (!fileCheck) return
    let cancelled = false
    const timer = setTimeout(() => {
      void rpc.daemon.fs.defaultFileExists({ fileName: fileCheck.fileName }).then((exists) => {
        if (exists && !cancelled) setFileMatch(fileCheck)
      }).catch(() => undefined)
    }, DOWNLOAD_LOOKUP_DEBOUNCE_MS)
    return () => {
      cancelled = true
      clearTimeout(timer)
    }
  }, [fileCheck])

  const duplicateHint = duplicateTaskName !== null
    ? t('newDownloadDuplicateLink', { name: duplicateTaskName })
    : fileMatch && fileMatch === fileCheck
      ? t('newDownloadDefaultFileExists', { name: fileMatch.fileName })
      : null

  // ── 外部捕获并入表单 ──
  const groupsRemaining = remainingCaptureGroups(pendingCaptures.filter((capture) => !capturesShown.has(capture.transactionId) &&
    !captures.some((current) => current.transactionId === capture.transactionId)))
  const capturesRef = useRef<PendingCaptureDto[]>([])
  const captureUrlsShown = useRef(new Set<string>())
  const mounted = useRef(false)
  const injectionsDone = useRef(0)
  const pendingTorrentInjections = useRef<File[][]>([])
  const textRef = useRef(text)
  textRef.current = text
  const editedInferredText = useRef<string | null>(null)

  useEffect(() => {
    if (recordFlv || busy || !localReady) return
    const previous = capturesRef.current
    const reconciled = reconcileCaptures(previous, pendingCaptures, captureDelivery)
    const retired = reconciled.retiredUrls
    if (retired.size > 0) {
      setRetiredUrls((current) => new Set([...current, ...retired]))
      setUrlDraft((draft) => removeDraftUrls(draft, retired))
      setFailures((current) => current.filter((failure) => !retired.has(failure.url)))
      toast.key('captureRoutingDeliveryUncertain', 'warning')
    }
    const emptyDraft = textRef.current.trim() === ''
    const fresh = captureGroup(
      pendingCaptures.filter((capture) => !capturesShown.has(capture.transactionId)),
      // Keep this opening pinned to its group until its own URL lines have been reconciled.
      previous,
      emptyDraft,
      {
        explicitTarget: exactTarget ? targetValue : session.target,
        urlsAlreadyShown: captureUrlsShown.current,
      },
    )
    if (fresh.length > 0) {
      for (const capture of fresh) {
        capturesShown.add(capture.transactionId)
        captureUrlsShown.current.add(capture.url)
      }
      if (emptyDraft) {
        if (!exactTarget) {
          const suggested = fresh[0].suggestedTarget
          setInferredCapture(suggested ? fresh[0].transactionId : null)
          setRuleConfirmed(false)
          setTargetValue(suggested ?? session.target ?? LOCAL_TARGET)
        }
        const dir = fresh[0].saveDir.trim()
        if (dir && !saveDirManuallyChosen) {
          // 捕获方显式指定的目录即使等于自动分类目录也不能被改写。
          if (fresh[0].saveDirExplicit) {
            setSaveDirManuallyChosen(true)
            setSaveDir(dir)
          } else if (categoryMode.kind === 'auto' && categoryRoute && routeFollows(categoryRoute, dir, context.saveDir)) {
            lastWrittenDir.current = dir
            setSaveDir(dir)
          }
        }
      }
      setUrlDraft((current) => {
        const draft = appendLiteralEntries(current, fresh.map((capture) => captureEntry(capture.url, capture.fileName, capture.transactionId)))
        // An existing URL line can also be used to confirm this newly arrived capture.
        const literalUrls = new Set(draft.literalUrls)
        for (const capture of fresh) {
          if (capture.url.includes('[')) literalUrls.add(capture.url)
        }
        return { ...draft, literalUrls }
      })
    }
    const next = fresh.length > 0 ? [...reconciled.captures, ...fresh] : reconciled.captures
    if (next !== previous) {
      capturesRef.current = next
      setCaptures(next)
    }
  }, [recordFlv, busy, localReady, pendingCaptures, categoryMode.kind, categoryRoute, context.saveDir, saveDirManuallyChosen, session.target, exactTarget, targetValue, captureDelivery])

  useEffect(() => {
    if (editedInferredText.current !== text) return
    editedInferredText.current = null
    // Removing the bound links is an edit to the routing intent. Losing a device
    // or retiring a transaction after a receipt is not.
    if (!busy && inferredTarget && !inferredApplies && !retryTargetPinned) {
      setInferredCapture(null)
      setTargetValue(session.target ?? LOCAL_TARGET)
    }
  }, [busy, inferredTarget, inferredApplies, retryTargetPinned, session.target, text])

  // Ignore only captures still owned on actual close, not during StrictMode's effect replay.
  useEffect(() => {
    mounted.current = true
    return () => {
      mounted.current = false
      queueMicrotask(() => {
        if (mounted.current) return
        for (const capture of capturesRef.current) {
          void rpc.agent.capture.resolve({ transactionId: capture.transactionId, accepted: false }).catch(() => undefined)
        }
      })
    }
  }, [])

  useEffect(() => () => {
    const active = remoteAbort.current
    remoteAbort.current = null
    active?.abort()
  }, [])

  // ── 会话期间追加的链接 / 种子 ──
  useEffect(() => {
    for (const injection of session.injections) {
      if (injection.id <= injectionsDone.current) continue
      injectionsDone.current = injection.id
      if (recordFlv) {
        toast.key('recordHttpFlvHint', 'warning')
        continue
      }
      if (injection.urls.length > 0) {
        setUrlDraft((current) => appendLiteralEntries(current, injection.urls
          .filter((url) => !retiredUrls.has(url))
          .map((url) => ({ url, fileName: '', checksum: '' }))))
      }
      if (injection.torrentFiles.length > 0) {
        if (parsed.rangeLimitExceeded) toast.key('urlRangeLimit', 'error')
        pendingTorrentInjections.current.push(injection.torrentFiles)
      }
    }
    if (parsed.rangeLimitExceeded || !localDestination || !localReady || busy) return
    const pending = pendingTorrentInjections.current
    pendingTorrentInjections.current = []
    for (const files of pending) {
      void submitTorrentFiles(files, { saveDir: saveDir.trim(), queueId: context.queueId })
    }
  }, [recordFlv, session.injections, saveDir, context.queueId, parsed.rangeLimitExceeded, localDestination, localReady, busy, retiredUrls])

  // ── 站点凭据自动回填 ──
  const [anonymousSite, setAnonymousSite] = useState<string | null>(null)
  const authDirty = useRef(false)
  const authFilled = useRef(false)
  const usesBrowserAuth =
    count === 1 && captures.some((capture) => capture.url === entries[0].url && capture.headerNames.some((name) => name.toLowerCase() === 'authorization'))
  const siteTarget = siteUrl && !usesBrowserAuth && !inferredCapture && !(target && hasRoutedCapture) ? siteUrl : null

  useEffect(() => {
    setAnonymousSite(null)
    if (authDirty.current) return
    if (siteTarget === null) {
      if (authFilled.current) {
        setHttpUser('')
        setHttpPassword('')
        authFilled.current = false
      }
      return
    }
    let cancelled = false
    const timer = setTimeout(() => {
      rpc.daemon.siteAuth
        .match({ url: siteTarget })
        .then((credential) => {
          if (cancelled || authDirty.current) return
          if (!credential) setAnonymousSite(siteTarget)
          if (credential) {
            setHttpUser(credential.user)
            setHttpPassword(credential.pass)
            authFilled.current = true
          } else if (authFilled.current) {
            setHttpUser('')
            setHttpPassword('')
            authFilled.current = false
          }
        })
        .catch(() => undefined)
    }, SITE_AUTH_LOOKUP_DEBOUNCE_MS)
    return () => {
      cancelled = true
      clearTimeout(timer)
    }
  }, [siteTarget])

  const allowAnonymousName = singleCapture?.plainGet && localReady && localDestination && !unavailableCapture && !ignoreTls &&
    anonymousSite === singleCapture.url && proxyChoice === 'follow' && !httpUser.trim() &&
    !cookie.trim() && !userAgent.trim() && !referrer.trim() && headers.every((row) => !row.key.trim()) &&
    queues.every((queue) => !queue.defaultUserAgent || queue.defaultUserAgent === config.global_user_agent)
  const anonymousName = allowAnonymousName ? activeProbe?.fileName ?? '' : undefined
  const nameSuggestions = useMemo(() => captureNameSuggestions(singleCapture, anonymousName), [singleCapture, anonymousName])

  // ── 表单动作 ──
  const changeThreads = (next: ThreadChoice) => {
    if (next === 'custom' && threads !== 'custom') {
      // 进入自定义：若当前是数字预设则预填，便于快速编辑。
      setCustomThreads(threads === 'auto' ? '' : threads)
    }
    setThreads(next)
  }

  const editUserAgent = (value: string) => setUserAgent(value)

  const segments = threads === 'auto' ? 0 : threads === 'custom' ? customSegments(customThreads) : Math.min(Number(threads), MAX_THREADS)

  const headerMap = (): Record<string, string> => {
    const map: Record<string, string> = {}
    for (const row of headers) {
      const key = row.key.trim()
      if (key !== '') map[key] = row.value.trim()
    }
    return map
  }

  // 分类记忆键：指定分类 = 该分类；自动 = 命中分类；不分类 / 无分类选择器 = 无。
  const memoryCategoryId = !categoryShown
    ? null
    : categoryMode.kind === 'category'
      ? categoryMode.id
      : categoryMode.kind === 'auto'
        ? (matchedCategory(categoryOptions, predictedDir)?.id ?? null)
        : null
  // 保存目录历史（偏好关闭时为空）：该分类记忆在前、全局历史在后，排除当前输入，交给组合框下拉。
  const saveDirOptions = saveDirHistory ? saveDirChoices(memoryCategoryId ? (categoryHistory[memoryCategoryId] ?? []) : [], saveDirHistory, saveDir) : []

  const draftOptions = (later: boolean, queueOverride: string | undefined): DraftOptions => ({
    saveDir: saveDir.trim(),
    segments: recordFlv ? 1 : segments,
    cookies: cookie.trim(),
    referrer: referrer.trim(),
    proxyUrl: proxyWire(proxyChoice, manualProxy, customProxy),
    userAgent: userAgent.trim(),
    queueId: queueOverride ?? (later ? LATER_QUEUE_ID : context.queueId),
    checksum: recordFlv ? '' : checksumSpec(hashAlgorithm, checksum),
    ignoreTlsErrors: ignoreTls,
    headers: headerMap(),
    startPaused: later,
    rename,
    httpUser: httpUser.trim(),
    httpPassword,
    saveSiteAuth,
  })

  const rememberSaveDir = (dir: string) => {
    // 尽力而为：失败不影响建任务；无条件记录，「记住上次目录」开关开启后立即生效。
    const values: Record<string, JsonValue> = { 'download.last_save_dir': dir }
    // 历史（偏好关闭时不记）按提交时的最新快照计算，与 GPUI `record_save_dir_history` 同规则。
    const prefs = rpcStore.peek().snapshot?.preferences.values ?? {}
    if (prefs[SAVE_DIR_HISTORY_ENABLED_PREF] !== false) {
      const next = recordSaveDir(readSaveDirHistory(prefs[SAVE_DIR_HISTORY_PREF]), dir)
      if (next) values[SAVE_DIR_HISTORY_PREF] = next
      // 分类记忆：有分类键且目录框被手改时，记到该分类名下。
      if (memoryCategoryId && saveDirManuallyChosen) {
        const nextByCategory = recordCategorySaveDir(readCategorySaveDirHistory(prefs[CATEGORY_SAVE_DIR_HISTORY_PREF]), memoryCategoryId, dir)
        if (nextByCategory) values[CATEGORY_SAVE_DIR_HISTORY_PREF] = nextByCategory
      }
    }
    void rpc.agent.preferences.patch({ values, sync: false }).catch(() => undefined)
  }

  /** 本机提交未被取消后记录分类模式（与 GPUI `run_submission` 同时机）；取消表单 / 下发到其它设备不记。 */
  const rememberCategoryMode = () => {
    void rpc.agent.preferences.patch({ values: { [LAST_CATEGORY_MODE_PREF]: categoryModePreference(categoryMode) }, sync: false }).catch(() => undefined)
  }

  // Retry entries are already resolved: a command or captured URL with brackets must stay literal.
  const retryEntries = (retained: readonly UrlEntry[]) => {
    if (batch) {
      // A batch shrinking to one failed entry must not revive unused single-file overrides.
      setRenameDraft(null)
      setChecksum('')
    }
    setUrlDraft(appendLiteralEntries({ text: '', literalUrls: new Set() }, retained))
  }

  const recordCaptureDelivery = (id: string, evidence?: CaptureDeliveryEvidence) => {
    setCaptureDelivery((current) => {
      const previous = current.get(id)
      if (previous === evidence || (previous === 'receiptLost' && evidence === 'notSent')) return current
      const next = new Map(current)
      if (evidence) next.set(id, evidence)
      else next.delete(id)
      return next
    })
  }

  const forgetCapture = (id: string) => {
    recordCaptureDelivery(id)
    capturesRef.current = capturesRef.current.filter((capture) => capture.transactionId !== id)
    setCaptures(capturesRef.current)
  }

  /** Keep only proven refusals and unsent entries available to retry. */
  const submitRemote = async (remote: RemoteTarget) => {
    setNotice(null)
    setFailureOverflow(0)
    setFailures([])
    setPhase('submitting')
    const route = dispatchRoute(remote)
    const controller = new AbortController()
    remoteAbort.current = controller
    setCancelling(false)
    setProgress({ total: entries.length, done: 0, failed: 0, retry: null })
    const summary = await dispatchSequentially(entries, async (entry) => {
      const input = dispatchInput(entry, rename)
      const capture = capturesRef.current.find((item) => item.url === entry.url)
      if (capture && captureContextUnavailable(capture, rpcStore.peek().snapshot?.pendingCaptures ?? EMPTY_CAPTURES, captureDelivery)) {
        throw new RpcError({ code: INVALID_PARAMS_CODE, message: 'The original browser request is no longer available' })
      }
      if (capture && !captureAllowsRemote(capture, remote, remoteTargets, targetEdited)) {
        throw new RpcError({ code: INVALID_PARAMS_CODE, message: 'The capture requires local confirmation' })
      }
      if (capture && isRoutedCapture(capture)) {
        try {
          const receipt = await rpc.agent.capture.resolve(
            routedCaptureParams(capture, input, remoteSaveDir, remote.value),
          )
          forgetCapture(capture.transactionId)
          return receipt && typeof receipt === 'object' && 'accepted' in receipt &&
            receipt.accepted === true && receipt.deliveryStatus === undefined
            ? true
            : undefined
        } catch (error) {
          if (error instanceof RpcError && error.requestDelivery) {
            if (error.requestDelivery === 'receiptLost') recordCaptureDelivery(capture.transactionId, 'receiptLost')
            throw error
          }
          const { connection, snapshot } = rpcStore.peek()
          if (connection.phase === 'ready' && snapshot &&
            !snapshot.pendingCaptures.some((item) => item.transactionId === capture.transactionId)) {
            forgetCapture(capture.transactionId)
            return undefined
          }
          // capture.resolve validates the form independently of the downstream dispatch.
          if (error instanceof RpcError && error.code === APPLICATION_ERROR_CODE &&
            error.data?.code === 'invalidArgument' && error.reason === undefined) {
            throw new RpcError({ code: INVALID_PARAMS_CODE, message: error.message })
          }
          throw error
        }
      }
      if (inferredCapture && !capture) {
        throw new RpcError({ code: INVALID_PARAMS_CODE, message: 'Choose a target for the added links' })
      }
      try {
        const taskId = route.via === 'cloud'
          ? (await rpc.agent.remote.dispatch(remoteDispatchParams(remote.id, input, remoteSaveDir)))?.task?.id
          : (await rpc.agent.link.dispatch(linkDispatchParams(route.fingerprint, input, remoteSaveDir)))?.taskId
        if (capture) recordCaptureDelivery(capture.transactionId)
        return taskId
      } catch (error) {
        if (capture && error instanceof RpcError && error.requestDelivery === 'receiptLost') {
          recordCaptureDelivery(capture.transactionId, 'receiptLost')
        }
        throw error
      }
    }, controller.signal, (done, failed) => {
      if (remoteAbort.current === controller) setProgress({ total: entries.length, done, failed, retry: null })
    })
    if (remoteAbort.current !== controller) return
    remoteAbort.current = null
    setProgress(null)
    if (summary.uncertain.length > 0) {
      const urls = summary.uncertain.map((entry) => entry.url)
      for (const url of urls) captureUrlsShown.current.add(url)
      setRetiredUrls((current) => new Set([...current, ...urls]))
      toast.key('dispatchDeliveryUncertain', 'warning')
    }
    if (summary.unsent.length > 0) {
      const owned = capturesRef.current
      setCaptureDelivery((current) => markUnsentCaptures(owned, summary.unsent, current))
      setNotice(summary.disconnected
        ? t('localServiceDisconnected')
        : t('importCancelled', { added: summary.ok.toLocaleString(), total: entries.length.toLocaleString() }))
    }
    if (summary.failed.length === 0 && summary.unsent.length === 0) {
      if (summary.uncertain.length === 0) {
        if (route.via === 'link') toast.key('linkDispatchedToDevice', 'success', { device: remote.name })
        else toast.key(remote.online === false ? 'downloadToDispatchedOffline' : 'downloadToDispatched', 'success', { count: summary.ok, device: remote.name })
      }
      closeNewDownload()
      return
    }
    const failed = summary.failed.map(({ item, reason }) => ({ entry: item, key: accountErrorKey(reason) }))
    if (summary.uncertain.length === 0 && summary.unsent.length === 0 && summary.ok > 0 && failed.length > 0) {
      toast.key('downloadToPartial', 'warning', { ok: summary.ok, failed: failed.length, device: remote.name })
    }
    setTargetValue(remote.value)
    setRetryTargetPinned(true)
    retryEntries([...failed.map((item) => item.entry), ...summary.unsent])
    setFailures(failed.slice(0, MAX_FAILURE_ROWS).map((item) => ({ url: item.entry.url, message: t(item.key) })))
    setFailureOverflow(Math.max(0, failed.length - MAX_FAILURE_ROWS))
    setPhase('idle')
  }

  const submit = async (later: boolean, queueOverride?: string) => {
    if (!canSubmit) return
    if (inferredCapture && !target) return
    if (target) {
      await submitRemote(target)
      return
    }
    setFailures([])
    setFailureOverflow(0)
    setNotice(null)
    const options = draftOptions(later, queueOverride)
    const requests = buildRequests(entries, options)
    if (recordFlv) {
      setPhase('submitting')
      const request = requests[0]
      if (submissionRoute) request.saveDir = routeBaseDir(submissionRoute, options.saveDir, context.saveDir)
      try {
        await rpc.daemon.task.recordFlv({ request, categoryRoute: submissionRoute ?? undefined })
      } catch (error) {
        const failure = recordingFailure(error, t)
        if (failure.dismiss) {
          toast.warning(failure.message)
          closeNewDownload()
          return
        }
        setNotice(failure.message)
        setPhase('idle')
        return
      }
      rememberSaveDir(options.saveDir)
      rememberCategoryMode()
      closeNewDownload()
      return
    }

    // 单条 http(s) 链接（非外部捕获）：先探测是否为多文件清单。
    const single = requests.length === 1 ? requests[0] : null
    if (single && isHttpUrl(single.url) && !captures.some((capture) => capture.url === single.url)) {
      const token = ++resolveToken.current
      setPhase('resolving')
      try {
        const preview = await call<ResolvePreviewResponse>(
          METHOD.DAEMON_GROUP_RESOLVE_PREVIEW,
          {
            url: single.url,
            cookies: options.cookies || undefined,
            referrer: options.referrer || undefined,
            userAgent: options.userAgent || undefined,
            extraHeaders: Object.keys(options.headers).length > 0 ? options.headers : undefined,
          },
          { timeoutMs: RESOLVE_PREVIEW_TIMEOUT_MS },
        )
        if (token !== resolveToken.current) return // 用户取消了探测
        if (!preview.error && preview.items.length > 0) {
          // Group creation accepts categoryRoute; retain the form's base directory and routing policy.
          setManifest({
            preview,
            sourceUrl: single.url,
            base: {
              saveDir: submissionRoute ? routeBaseDir(submissionRoute, options.saveDir, context.saveDir) : options.saveDir,
              offeredSaveDir: context.saveDir,
              // 「稍后下载」触发的清单：主按钮仍是「开始下载」，必须落到开始队列而非稍后队列。
              queueId: later ? context.queueId : options.queueId,
              segments: options.segments,
              cookies: options.cookies,
              referrer: options.referrer,
              userAgent: options.userAgent,
              proxyUrl: options.proxyUrl,
              headers: options.headers,
              ignoreTlsErrors: options.ignoreTlsErrors,
              categoryRoute: submissionRoute ?? undefined,
            },
          })
          setPhase('idle')
          return
        }
      } catch {
        if (token !== resolveToken.current) return
        // 超时 / 异常：与预解析前完全一致，直接建任务。
      }
    }

    setPhase('submitting')
    // 保留在文本框里的条目（失败 / 未提交）及其错误；外部捕获逐条确认，其余走分块 createMany。
    const retained: { index: number; error: unknown }[] = []
    const consumed = new Set<string>()
    let localDeliveryUncertain = false
    const plain: number[] = []
    for (const [index, request] of requests.entries()) {
      const capture = captures.find((item) => item.url === request.url)
      if (!capture) {
        plain.push(index)
        continue
      }
      request.saveDir = localCaptureSaveDir(capture, request.saveDir ?? '', submissionRoute !== null)
      try {
        const receipt = await rpc.agent.capture.resolve(captureResolveParams(
          capture.transactionId, entries[index], request, rename, submissionRoute === null,
        ))
        recordCaptureDelivery(capture.transactionId)
        consumed.add(capture.transactionId)
        if ('deliveryStatus' in receipt && receipt.deliveryStatus === 'uncertain') localDeliveryUncertain = true
      } catch (error) {
        if (error instanceof RpcError && error.requestDelivery) {
          recordCaptureDelivery(capture.transactionId, error.requestDelivery)
        }
        retained.push({ index, error })
      }
    }
    if (consumed.size > 0) {
      capturesRef.current = capturesRef.current.filter((capture) => !consumed.has(capture.transactionId))
      setCaptures(capturesRef.current)
    }

    // Do not make the first row's category prefill the remembered fallback while captures are still routing.
    rememberSaveDir(options.saveDir)
    if (localDeliveryUncertain) toast.key('captureRoutingDeliveryUncertain', 'warning')
    let noticeText: string | null = null
    let cancelled = false
    if (plain.length > 0) {
      const batch = buildBatch(
        plain.map((index) => entries[index]),
        options,
        entries.length === 1,
      )
      const { items } = batch
      let { common } = batch
      // 分类路由：只对本机提交生效；目录仍是表单初始值 / 分类目录时交给引擎按文件名定落点；
      // 分类下拉选了「不分类」/ 指定分类时用户已显式定目录，不路由。
      if (submissionRoute) common = { ...common, saveDir: routeBaseDir(submissionRoute, options.saveDir, context.saveDir) }
      const controller = new AbortController()
      importAbort.current = controller
      setCancelling(false)
      const chunked = items.length > IMPORT_CHUNK_SIZE
      setProgress(chunked ? { total: items.length, done: 0, failed: 0, retry: null } : null)
      const report = await runImport({
        common,
        items,
        categoryRoute: submissionRoute,
        call: rpc.daemon.task.createMany,
        sleep: (ms) => new Promise<void>((resolve) => setTimeout(resolve, ms)),
        signal: controller.signal,
        onProgress: chunked ? setProgress : undefined,
      })
      importAbort.current = null
      setProgress(null)
      report.outcomes.forEach((outcome, position) => {
        if (outcome.status === 'created') return
        // 失败 → 带原因；未提交（取消 / 重发用尽）→ 只放回文本框。
        const error = outcome.status === 'failed' ? new RpcError({ code: -32000, message: '', data: outcome.error }) : null
        retained.push({ index: plain[position], error })
      })
      const summary = importNotice(report)
      const added = summary.added.toLocaleString()
      const total = summary.total.toLocaleString()
      const reason = summary.error ? describeUploadError(new RpcError({ code: -32000, message: '', data: summary.error }), t) : null
      if (summary.kind === 'cancelled') {
        cancelled = true
        const head = t('importCancelled', { added, total })
        noticeText = reason ? `${head}: ${reason}` : head
        if (retained.length === 0) toast.key('importCancelled', 'success', { added, total })
      } else if (summary.kind === 'partial') {
        const head = t('importPartial', { added, total, failed: summary.failed.toLocaleString() })
        noticeText = reason ? `${head}: ${reason}` : head
      } else if (summary.kind === 'failed') {
        noticeText = reason
      }
    }
    if (!cancelled) rememberCategoryMode()

    if (retained.length === 0) {
      closeNewDownload()
      return
    }
    // 保留未成功的行（含选项行），成功的从文本框移除；失败原因只渲染前若干条。
    retained.sort((a, b) => a.index - b.index)
    retryEntries(retained.map((item) => entries[item.index]))
    const withReason = retained.filter((item) => item.error !== null)
    setFailures(withReason.slice(0, MAX_FAILURE_ROWS).map((item) => ({ url: entries[item.index].url, message: describeUploadError(item.error, t) })))
    setFailureOverflow(Math.max(0, withReason.length - MAX_FAILURE_ROWS))
    setNotice(noticeText)
    setPhase('idle')
  }

  const pickTorrents = async (event: ChangeEvent<HTMLInputElement>) => {
    const files = [...(event.target.files ?? [])].filter(isTorrentFile)
    event.target.value = ''
    if (files.length === 0 || parsed.rangeLimitExceeded || !localDestination || !localReady) return
    setBusyFiles(true)
    try {
      const created = await submitTorrentFiles(files, { saveDir: saveDir.trim(), queueId: context.queueId })
      if (created > 0) {
        rememberCategoryMode()
        closeNewDownload()
      }
    } catch (error) {
      toast.error(describeUploadError(error, t))
    } finally {
      setBusyFiles(false)
    }
  }

  const importTxt = async (event: ChangeEvent<HTMLInputElement>) => {
    const files = [...(event.target.files ?? [])].filter((file) => /\.te?xt$/i.test(file.name))
    event.target.value = ''
    if (files.length === 0) return
    setBusyFiles(true)
    try {
      const imported: UrlEntry[] = []
      for (const file of files) {
        // 单个文件读取失败跳过，继续处理其他文件。
        try {
          imported.push(...parseEntries(await file.text(), true))
        } catch {
          continue
        }
      }
      if (imported.length === 0) {
        toast.key('importTxtNoUrls', 'warning')
        return
      }
      setUrlDraft((current) => appendLiteralEntries(current, imported))
      toast.key('importTxtFound', 'success', { count: imported.length })
    } finally {
      setBusyFiles(false)
    }
  }

  const queueMenu = (later: boolean): MenuEntry[] =>
    queues.map((queue) => ({ type: 'item', key: queue.queueId, label: queueLabel(t, queue), onSelect: () => void submit(later, queue.queueId) }))

  const startQueue = queues.find((queue) => queue.queueId === context.queueId)
  const laterQueue = queues.find((queue) => queue.queueId === LATER_QUEUE_ID)

  const proxyOptions = PROXY_CHOICES.map((choice) => {
    const labels: Record<ProxyChoice, string> = {
      follow: t('taskProxyChoiceFollow'),
      direct: t('taskProxyChoiceDirect'),
      system: t('taskProxyChoiceSystem'),
      globalManual: t('taskProxyChoiceGlobalManual'),
      custom: t('taskProxyChoiceCustom'),
    }
    if (choice === 'globalManual') {
      return manualProxy === ''
        ? { value: choice, label: `${labels[choice]}（${t('proxyNotConfigured')}）`, disabled: true }
        : { value: choice, label: `${labels[choice]} · ${manualProxy}` }
    }
    return { value: choice, label: labels[choice] }
  })

  const threadOptions = [
    { value: 'auto' as ThreadChoice, label: t('auto') },
    ...THREAD_PRESETS.map((value) => ({ value: `${value}` as ThreadChoice, label: String(value) })),
    { value: 'custom' as ThreadChoice, label: t('customThreads') },
  ]



  const showAuth = !batch && !allMagnet
  const startLabel = recordFlv ? t('recordHttpFlv') : count > 1 ? t('startBatchDownload', { count }) : t('startDownload')

  const cancelImport = () => {
    setCancelling(true)
    const active = remoteAbort.current ?? importAbort.current
    active?.abort()
  }
  const progressLabel = !progress
    ? ''
    : cancelling
      ? t('importCancelling')
      : progress.retry
        ? t('importRetrying', { seconds: progress.retry.delaySeconds, attempt: progress.retry.attempt, max: progress.retry.max })
        : t('importProgress', { done: progress.done.toLocaleString(), total: progress.total.toLocaleString() })

  return (
    <>
      <Dialog
        open
        onOpenChange={(open) => !open && !busy && closeNewDownload()}
        size="lg"
        modalLocked={phase === 'submitting'}
        onDropFiles={(files) => {
          if (recordFlv) {
            toast.key('recordHttpFlvHint', 'warning')
            return
          }
          const torrentFiles = files.filter(isTorrentFile)
          if (torrentFiles.length > 0) {
            if (busy) {
              toast.key('torrentDropBusy', 'warning')
              return
            }
            if (!localDestination) {
              toast.key('downloadToTorrentLocalOnly', 'warning')
              return
            }
            openNewDownload({ torrentFiles })
          } else if (files.length > 0) {
            toast.info(t('unsupportedTorrentDropHint'))
          }
        }}
        title={t('newDownload')}
        description={t(recordFlv ? 'recordHttpFlvHint' : 'batchDownloadDesc')}
        footer={
          phase === 'resolving' ? (
            <div className="flex items-center justify-between gap-3">
              <span className="flex min-w-0 items-center gap-2 text-sm text-muted-foreground">
                <Spinner />
                <span className="truncate">{t('manifestResolvingLabel')}</span>
              </span>
              <Button
                variant="outline"
                onClick={() => {
                  resolveToken.current += 1
                  setPhase('idle')
                }}
              >
                {t('manifestResolvingCancel')}
              </Button>
            </div>
          ) : progress ? (
            <div className="flex items-center justify-between gap-3">
              <div className="flex min-w-0 flex-1 flex-col gap-1">
                <span className="truncate text-sm text-muted-foreground tabular">{progressLabel}</span>
                <div
                  role="progressbar"
                  aria-valuemin={0}
                  aria-valuemax={progress.total}
                  aria-valuenow={progress.done}
                  className="h-1.5 w-full overflow-hidden rounded-full bg-hairline"
                >
                  <div className="h-full bg-primary transition-[width]" style={{ width: `${progress.total > 0 ? (progress.done / progress.total) * 100 : 0}%` }} />
                </div>
              </div>
              <Button variant="outline" disabled={cancelling} onClick={cancelImport}>
                {t('cancel')}
              </Button>
            </div>
          ) : (
            <DialogFooter className="flex-wrap">
              {batch ? (
                <Button variant="outline" disabled={busy} onClick={() => exportTaskInfo(entries.map(batchExportRow), taskInfoHeader(t))}>
                  {t('exportTaskInfoTxt')}
                </Button>
              ) : null}
              <Button variant="outline" className="mobile:hidden" disabled={phase === 'submitting'} onClick={closeNewDownload}>
                {t('cancel')}
              </Button>
              {!localDestination ? (
                <Button variant="primary" disabled={!canSubmit} loading={phase === 'submitting'} onClick={() => void submit(false)}>
                  {startLabel}
                </Button>
              ) : null}
              {!localDestination ? null : <SplitButton
                label={t('downloadLater')}
                tooltip={laterQueue ? t('laterIntoQueueTooltip', { name: queueLabel(t, laterQueue) }) : undefined}
                disabled={!canSubmit}
                menu={queueMenu(true)}
                menuTitle={t('downloadLater')}
                menuLabel={t('downloadLater')}
                onClick={() => void submit(true)}
              />}
              {!localDestination ? null : <SplitButton
                variant="primary"
                label={startLabel}
                tooltip={startQueue ? t('startIntoQueueTooltip', { name: queueLabel(t, startQueue) }) : undefined}
                disabled={!canSubmit}
                loading={phase === 'submitting'}
                menu={queueMenu(false)}
                menuTitle={recordFlv ? startLabel : t('startDownload')}
                menuLabel={recordFlv ? startLabel : t('startDownload')}
                onClick={() => void submit(false)}
              />}
            </DialogFooter>
          )
        }
      >
        <Form onSubmit={() => void submit(false)} className="pb-2">
          {groupsRemaining > 0 ? <p role="status" className="text-sm text-muted-foreground">{t('captureRoutingGroupsRemaining', { count: groupsRemaining })}</p> : null}
          {unavailableCapture ? <p role="status" className="break-all text-sm text-amber-600">{t('captureRoutingOriginalContextLost', { url: unavailableCapture.url })}</p> : null}
          {unavailableTarget || routingBlocked || remoteContextBlocked || routedFormContext || routingError ? (
            <p role="status" className="text-sm text-amber-600">
              {t(remoteContextBlocked || routedFormContext ? 'captureRoutingContextRequired' :
                unavailableTarget ? 'captureRoutingTargetUnavailable' :
                  routingBlocked ? 'captureRoutingMixedDraft' :
                  routingError === 'captureRoutingContextRequired' ? 'captureRoutingContextRequired' :
                    routingError === 'captureRoutingDispatchFailed' ? 'captureRoutingDispatchFailed' :
                      'captureRoutingTargetUnavailable')}
            </p>
          ) : null}
          {manualLocal && (recordFlv || session.injections.length === 0) ? (
            <OptionGroup>
              <OptionRow
                title={t('recordHttpFlv')}
                control={
                  <Switch
                    checked={recordFlv}
                    disabled={busy || text.trim() !== '' || (!recordFlv && checksum.trim() !== '')}
                    aria-label={t('recordHttpFlv')}
                    onCheckedChange={(checked) => {
                      setNotice(null)
                      setRecordFlv(checked)
                    }}
                  />
                }
              />
            </OptionGroup>
          ) : null}
          {/* 链接 */}
          <div className="flex w-full flex-col gap-1.5">
            <div className="flex items-center justify-between gap-2">
              <FieldLabel htmlFor="new-download-urls">{t('downloadUrl')}</FieldLabel>
              {count > 0 ? <FieldHint>{t('urlCount', { count })}</FieldHint> : null}
            </div>
            <Textarea
              id="new-download-urls"
              rows={3}
              value={text}
              readOnly={phase === 'submitting'}
              spellCheck={false}
              autoFocus
              placeholder={t(recordFlv ? 'downloadUrl' : 'newDownloadUrlPlaceholder')}
              onInput={(event) => {
                // React skips onChange when a selection is replaced with identical text.
                if (event.currentTarget.value === text && urlDraft.prefills?.size) {
                  const caret = event.currentTarget.selectionStart
                  const inserted = (event.nativeEvent as InputEvent).data
                  setUrlDraft((current) => editUrlDraft(current, text, caret, inserted))
                }
              }}
              onChange={(event) => {
                const { value, selectionStart } = event.currentTarget
                if (inferredTarget) editedInferredText.current = value
                const inserted = (event.nativeEvent as InputEvent).data
                setUrlDraft((current) => editUrlDraft(current, value, selectionStart, inserted))
              }}
              onKeyDown={(event) => {
                if (event.key === 'Enter' && !event.nativeEvent.isComposing && (event.metaKey || event.ctrlKey)) {
                  event.preventDefault()
                  void submit(false)
                }
              }}
              className="resize-none overflow-y-auto font-mono text-xs"
            />
            {!recordFlv ? <FieldHint>{t('urlRangeHint')}</FieldHint> : null}
            {recordingConflict ? <FieldError>{t('taskHeaders')}: {t('localServiceInvalidArgument')} (Range / If-Range)</FieldError> : null}
            {parsed.rangePreview ? (
              <FieldHint className="min-w-0 font-mono">
                <div className="truncate whitespace-pre" title={parsed.rangePreview.first}>{parsed.rangePreview.first}</div>
                {parsed.rangePreview.first !== parsed.rangePreview.last ? (
                  <>
                    <div aria-hidden="true">…</div>
                    <div className="truncate whitespace-pre" title={parsed.rangePreview.last}>{parsed.rangePreview.last}</div>
                  </>
                ) : null}
              </FieldHint>
            ) : null}
            {parsed.rangeLimitExceeded ? <FieldError>{t('urlRangeLimit')}</FieldError> : null}
            {!parsed.rangeLimitExceeded && text.trim() !== '' && count === 0 ? (
              <FieldError>{t(recordFlv ? 'recordHttpFlvHint' : 'newDownloadNoValidUrl')}</FieldError>
            ) : null}
            {duplicateHint ? (
              <div role="status" className="flex items-start gap-2 rounded-md border border-warning/30 bg-warning/8 px-3 py-2 text-sm text-warning">
                <Icon icon={TriangleAlert} size="md" className="shrink-0" />
                <span className="min-w-0 whitespace-pre-wrap break-all">{duplicateHint}</span>
              </div>
            ) : null}
            {captures.length > 0 ? <FieldHint>{t('newDownloadCaptureContextHint')}</FieldHint> : null}
            {notice ? <FieldError className="break-all">{notice}</FieldError> : null}
            {failures.map((failure, index) => (
              <FieldError key={`${index}:${failure.url}`} className="break-all">
                {failure.url} — {failure.message}
              </FieldError>
            ))}
            {failureOverflow > 0 ? <FieldHint>… +{failureOverflow.toLocaleString()}</FieldHint> : null}
            {!recordFlv ? <div className="flex flex-wrap gap-2">
              <Button variant="ghost" icon={FolderOpen} disabled={busy || parsed.rangeLimitExceeded || !localDestination} onClick={() => torrentInput.current?.click()}>
                {t('openTorrentFile')}
              </Button>
              <Button
                variant="ghost"
                icon={Sprout}
                disabled={busy || !localDestination}
                onClick={() => {
                  closeNewDownload()
                  openSeedLocal()
                }}
              >
                {t('seedLocalTitle')}
              </Button>
              <Button variant="ghost" icon={FileText} disabled={busy} onClick={() => txtInput.current?.click()}>
                {t('importTxtFile')}
              </Button>
              <input ref={torrentInput} type="file" accept=".torrent,application/x-bittorrent" multiple hidden onChange={(event) => void pickTorrents(event)} />
              <input ref={txtInput} type="file" accept=".txt,.text,text/plain" multiple hidden onChange={(event) => void importTxt(event)} />
            </div> : null}
          </div>

          {/* 下载到：本服务器 / 云账号其他设备 / 已配对设备 */}
          {!recordFlv && (remoteTargets.length > 0 || unavailableTarget) ? (
            <FormField
              label={t('downloadTo')}
              htmlFor="new-download-target"
              hint={target
                ? [target.online === null ? t('devicePresenceUnknown') : target.online ? '' : t('downloadToOfflineHint'), t('downloadToRemoteOptionsIgnored')].filter(Boolean).join(' ')
                : t('downloadToHint')}
            >
              <Select
                id="new-download-target"
                value={target ? target.value : unavailableTarget ? targetValue : LOCAL_TARGET}
                options={[
                  ...(unavailableTarget ? [{ value: targetValue, label: t('captureRoutingDeviceUnavailable'), disabled: true }] : []),
                  { value: LOCAL_TARGET, label: t('webDownloadToServer') },
                  ...remoteTargets.map((item) => ({
                    value: item.value,
                    label: `${item.name} · ${item.kind === 'link' ? `${t('deviceLocalTag')} · ` : ''}${t(item.online === null ? 'devicePresenceUnknown' : item.online ? 'deviceOnline' : 'deviceOffline')}`,
                  })),
                ]}
                aria-label={t('downloadTo')}
                disabled={busy}
                onValueChange={(value) => {
                  setTargetEdited(true)
                  setRetryTargetPinned(false)
                  setInferredCapture(null)
                  setTargetValue(value)
                }}
              />
              {inferredCapture && target ? (
                <div className="mt-2 flex flex-wrap items-center gap-2">
                  <span className="rounded bg-muted px-2 py-1 text-xs">{t('captureRoutingByRule')}</span>
                  {awaitingRuleConfirmation ? (
                    <Button type="button" variant="outline" disabled={busy} onClick={() => setRuleConfirmed(true)}>
                      {t('captureRoutingConfirmDestination')}
                    </Button>
                  ) : null}
                </div>
              ) : null}
            </FormField>
          ) : null}

          {/* 保存目录：本服务器用服务端目录选择器；远端为目标设备路径（空 = 目标默认目录） */}
          {target ? (
            <FormField
              label={t('saveDir')}
              htmlFor="new-download-save-dir"
              hint={t('downloadToRemoteDirHint')}
              {...(remoteDirCheck === 'notAbsolute' ? { error: t('downloadToPathInvalid', { example: pathExample(target.pathStyle) }) } : {})}
            >
              <InputWithAction
                input={
                  <Input
                    id="new-download-save-dir"
                    value={remoteSaveDir}
                    placeholder={target.defaultSaveDir ? t('downloadToRemoteDirDefault', { dir: target.defaultSaveDir }) : t('downloadToRemoteDirUseDefault')}
                    spellCheck={false}
                    invalid={remoteDirCheck !== 'ok'}
                    onChange={(event) => setRemoteSaveDir(event.target.value)}
                  />
                }
                action={
                  <Button icon={FolderOpen} disabled title={t('downloadToRemoteBrowseDisabled')}>
                    {t('browse')}
                  </Button>
                }
              />
            </FormField>
          ) : localDestination ? (
            <FormField label={t('saveDir')} htmlFor="new-download-save-dir">
              <InputWithAction
                input={
                  <div className="flex flex-wrap items-center gap-2">
                    <CategoryPicker mode={categoryMode} options={categoryOptions} predicted={predictedDir} onChange={pickCategory} />
                    <div className="min-w-[14rem] flex-1">
                      <SaveDirCombo
                        id="new-download-save-dir"
                        value={saveDir}
                        placeholder={t('selectSaveDir')}
                        choices={saveDirOptions}
                        label={t('saveDirRecent')}
                        onChange={chooseSaveDir}
                      />
                    </div>
                  </div>
                }
                action={
                  <Button icon={FolderOpen} onClick={() => setPickerOpen(true)}>
                    {t('browse')}
                  </Button>
                }
              />
              {preflightResult?.fileConflict === true ? (
                <FieldHint className="text-warning"><span role="status">{t('downloadPreflightFileExists')}</span></FieldHint>
              ) : null}
            </FormField>
          ) : null}

          {/* 文件名：独占一行（与保存目录同宽），批量隐藏 */}
          {!batch ? (
            <FormField label={t('renameOptional')} htmlFor="new-download-rename">
              <Input
                id="new-download-rename"
                name="fileName"
                value={fileNameValue}
                placeholder={t('autoDetectFilename')}
                dir="auto"
                autoComplete="off"
                autoCorrect="off"
                autoCapitalize="none"
                spellCheck={false}
                onInput={(event) => {
                  if (event.currentTarget.value === fileNameValue) setRenameDraft(fileNameValue)
                }}
                onChange={(event) => setRenameDraft(event.target.value)}
                onBlur={(event) => {
                  // Keep the field blank while the user replaces its contents.
                  if (event.currentTarget.value.trim() === '') setRenameDraft(null)
                }}
              />
              {singleCapture && nameSuggestions.map(({ label, fileName, extension }) => (
                <Button
                  key={label}
                  type="button"
                  className="w-full min-w-0 justify-start text-start"
                  title={fileName}
                  disabled={busy}
                  onClick={() => setRenameDraft({ transactionId: singleCapture.transactionId, fileName })}
                >
                  <span className="max-w-[45%] shrink-0 truncate text-xs text-text-tertiary">{t(label)}</span>
                  <bdi className="flex min-w-0" dir="ltr">
                    <span className="truncate whitespace-pre" dir="auto">{extension ? fileName.slice(0, -extension.length) : fileName}</span>
                    <span className="shrink-0">{extension}</span>
                  </bdi>
                </Button>
              ))}
              {preflightResult?.activeDuplicate === true && duplicateTaskName === null ? (
                <FieldHint className="text-warning"><span role="status">{t('downloadPreflightDuplicate')}</span></FieldHint>
              ) : null}
            </FormField>
          ) : null}

          {/* 线程数：独占一行，全磁力隐藏；过高时下方风险提示 */}
          {!recordFlv && !allMagnet ? (
            <div className="flex flex-col">
              <FormField label={t('threads')}>
                <div className="flex items-center gap-2">
                  <div className={threads === 'custom' ? 'w-26 shrink-0' : 'min-w-0 flex-1'}>
                    <Select value={threads} options={threadOptions} aria-label={t('threads')} onValueChange={changeThreads} />
                  </div>
                  {threads === 'custom' ? (
                    <Input
                      className="min-w-0 flex-1"
                      inputMode="numeric"
                      value={customThreads}
                      placeholder={t('customRangeHint', { min: 1, max: MAX_THREADS })}
                      aria-label={t('customThreads')}
                      onChange={(event) => setCustomThreads(event.target.value.replace(/[^0-9]/g, ''))}
                    />
                  ) : null}
                </div>
              </FormField>
              <ThreadsRiskCallout segments={segments} />
            </div>
          ) : null}

          {/* 高级 */}
          <div className="flex w-full flex-col gap-4">
            <button
              type="button"
              className="flex min-h-control w-full items-center gap-1 text-left coarse:min-h-touch"
              aria-expanded={advancedOpen}
              onClick={() => setAdvancedOpen((open) => !open)}
            >
              <Icon icon={advancedOpen ? ChevronDown : ChevronRight} size="md" className="text-text-tertiary" />
              <span className="text-sm font-medium">{t('taskProxyAdvanced')}</span>
              <span className="ml-2 h-px flex-1 bg-hairline" />
            </button>
            {advancedOpen ? (
              <>
                {showAuth ? (
                  <FormField
                    label={t('taskHttpAuth')}
                    hint={usesBrowserAuth ? t('newDownloadCaptureAuthHint') : t('taskHttpAuthDesc')}
                  >
                    <FormRow>
                      <Input
                        value={httpUser}
                        placeholder={t('taskHttpAuthUser')}
                        autoComplete="off"
                        spellCheck={false}
                        aria-label={t('taskHttpAuthUser')}
                        onChange={(event) => {
                          authDirty.current = true
                          authFilled.current = false
                          setHttpUser(event.target.value)
                        }}
                      />
                      <Input
                        type="password"
                        value={httpPassword}
                        placeholder={t('taskHttpAuthPassword')}
                        autoComplete="new-password"
                        aria-label={t('taskHttpAuthPassword')}
                        onChange={(event) => {
                          authDirty.current = true
                          authFilled.current = false
                          setHttpPassword(event.target.value)
                        }}
                      />
                    </FormRow>
                  </FormField>
                ) : null}

                <FormField label={t('taskProxy')} hint={t('taskProxyDesc')}>
                  <div className="flex flex-col gap-2">
                    <Select value={proxyChoice} options={proxyOptions} aria-label={t('taskProxy')} onValueChange={setProxyChoice} />
                    {proxyChoice === 'custom' ? (
                      <Input value={customProxy} placeholder={t('taskProxyPlaceholder')} spellCheck={false} aria-label={t('taskProxy')} onChange={(event) => setCustomProxy(event.target.value)} />
                    ) : null}
                  </div>
                </FormField>

                <FormField label={t('userAgent')} hint={t('userAgentTaskPlaceholder')}>
                  <UserAgentPresetControl value={userAgent} onChange={editUserAgent} />
                </FormField>

                <FormField label={t('taskCookie')} htmlFor="new-download-cookie" hint={t('taskCookieDesc')}>
                  <Textarea id="new-download-cookie" rows={3} value={cookie} spellCheck={false} placeholder={t('taskCookiePlaceholder')} onChange={(event) => setCookie(event.target.value)} />
                </FormField>

                <FormField label={t('taskReferrer')} htmlFor="new-download-referrer" hint={t('taskReferrerDesc')}>
                  <Input id="new-download-referrer" value={referrer} placeholder={t('taskReferrerPlaceholder')} spellCheck={false} onChange={(event) => setReferrer(event.target.value)} />
                </FormField>

                {!recordFlv ? <FormField label={t('taskChecksum')} hint={t('taskChecksumDesc')}>
                  <div className="flex flex-col gap-2 min-[560px]:flex-row">
                    <div className="min-[560px]:w-[140px] min-[560px]:shrink-0">
                      <Select value={hashAlgorithm} options={HASH_ALGORITHMS.map((algo) => ({ value: algo, label: algo }))} aria-label={t('taskChecksum')} onValueChange={setHashAlgorithm} />
                    </div>
                    <Input value={checksum} placeholder={t('taskChecksumPlaceholder')} spellCheck={false} aria-label={t('taskChecksum')} onChange={(event) => setChecksum(event.target.value)} />
                  </div>
                </FormField> : null}

                <FormField label={t('taskHeaders')} hint={t('taskHeadersDesc')}>
                  <div className="flex flex-col gap-2">
                    {headers.map((row) => (
                      <div key={row.id} className="flex items-center gap-2">
                        <Input
                          className="w-2/5 min-w-0 shrink-0 min-[560px]:w-[168px]"
                          value={row.key}
                          placeholder={t('taskHeadersKeyPlaceholder')}
                          spellCheck={false}
                          aria-label={t('taskHeadersKeyPlaceholder')}
                          onChange={(event) => setHeaders((rows) => rows.map((item) => (item.id === row.id ? { ...item, key: event.target.value } : item)))}
                        />
                        <Input
                          value={row.value}
                          placeholder={t('taskHeadersValuePlaceholder')}
                          spellCheck={false}
                          aria-label={t('taskHeadersValuePlaceholder')}
                          onChange={(event) => setHeaders((rows) => rows.map((item) => (item.id === row.id ? { ...item, value: event.target.value } : item)))}
                        />
                        <Button variant="ghost" iconOnly title={t('delete')} aria-label={t('delete')} onClick={() => setHeaders((rows) => rows.filter((item) => item.id !== row.id))}>
                          <Icon icon={X} />
                        </Button>
                      </div>
                    ))}
                    <div>
                      <Button
                        icon={Plus}
                        onClick={() => {
                          headerSeq.current += 1
                          setHeaders((rows) => [...rows, { id: headerSeq.current, key: '', value: '' }])
                        }}
                      >
                        {t('taskHeadersAdd')}
                      </Button>
                    </div>
                  </div>
                </FormField>

                <OptionGroup>
                  {showAuth ? <OptionRow title={t('taskHttpAuthSaveForSite')} control={<Switch checked={saveSiteAuth} onCheckedChange={setSaveSiteAuth} aria-label={t('taskHttpAuthSaveForSite')} />} /> : null}
                  <OptionRow
                    title={t('taskIgnoreTlsErrors')}
                    description={t('taskIgnoreTlsErrorsDesc')}
                    control={<Switch checked={ignoreTls} onCheckedChange={setIgnoreTls} aria-label={t('taskIgnoreTlsErrors')} />}
                  />
                </OptionGroup>
              </>
            ) : null}
          </div>
          <button type="submit" className="hidden" tabIndex={-1} aria-hidden />
        </Form>
      </Dialog>

      {manifest ? (
        <ManifestSelectDialog
          preview={manifest.preview}
          sourceUrl={manifest.sourceUrl}
          base={manifest.base}
          queues={queues}
          onCancel={() => setManifest(null)}
          onCreated={() => {
            rememberSaveDir(manifest.base.saveDir)
            rememberCategoryMode()
            closeNewDownload()
          }}
        />
      ) : null}
      <FsPickerDialog open={pickerOpen} onOpenChange={setPickerOpen} initialPath={saveDir} onSelect={chooseSaveDir} />
    </>
  )
}
