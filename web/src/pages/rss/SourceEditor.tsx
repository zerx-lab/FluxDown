// 订阅编辑器（GPUI `crates/rss/src/editor.rs`）：基本 / 过滤 / 高级三个 Tab，
// 远程目录可直接保存；其余新建来源须先预览。编辑保留只读运行态字段。
// 来源类型（内置 RSS / 插件 provider）与 provider 配置的规则见 `./provider.ts`。
// 桌面居中 Dialog，移动端全屏。

import { CheckCircle2, FolderOpen } from 'lucide-react'
import { useEffect, useLayoutEffect, useMemo, useState } from 'react'
import { useT } from '../../i18n'
import { previewGuidance, type PreviewGuidance } from '../../lib/downloadGuidance'
import { MAIN_QUEUE_ID, RpcError, errorMessage, rpc } from '../../lib/rpc'
import type { PluginDto, QueueDto, RssItemDto, RssSourceDto, RssSourceInput, SubscriptionFolder } from '../../lib/rpc'
import {
  Button,
  Card,
  CheckRow,
  ConfirmFooter,
  Dialog,
  FieldError,
  FieldHint,
  Form,
  FormField,
  FormRow,
  InputWithAction,
  Input,
  OptionGroup,
  OptionRow,
  SegmentedTabs,
  Select,
  Switch,
  Icon,
} from '../../ui'
import { PathText } from '../../ui/PathText'
import { loadItems } from './itemRequests'
import { SourceDirectoryPicker } from '../../shell/RssIntegrations'
import { formatSize, parseSize } from './filter'
import type { RssFilterRule } from './filter'
import { DEFAULT_INTERVAL_MINUTES, DEFAULT_MAX_PER_FETCH, effectiveInterval, intervalLabel, queueLabel } from './format'
import { remoteErrorKey } from '../../lib/remoteError'
import { accountError, RemoteDraft, type PendingHost } from './remoteDraft'
import { FilterPreview } from './FilterPreview'
import { BUILTIN_PROVIDER_ID, SFTP_PROVIDER_ID, isDirectoryProvider, isRemoteProvider, normalizeProviderId, providerChoices, validateProviderConfig } from './provider'
import {
  addressChange, addressForm, candidateBlocksCookies, canRecurse, feedPreview, repeatCount, sameSource, sourceAddress, validationRequest,
  type AddressForm, type FeedChoice,
} from './sourceAddress'
import { SourceAddressFields } from './SourceAddressFields'
import type { ProviderChoice } from './provider'

const INTERVALS = [10, 30, 60, 120, 360, 720, 1440]

type Tab = 'basic' | 'filter' | 'advanced'

interface EditorForm extends AddressForm {
  name: string
  includeExisting: boolean
  saveDir: string
  include: string
  exclude: string
  sizeMin: string
  sizeMax: string
  maxPerFetch: string
  interval: number
  queueId: string
  enabled: boolean
  autoDownload: boolean
  startPaused: boolean
  useRegex: boolean
  smartEpisode: boolean
  sendReferer: boolean
  notifyOnDownload: boolean
}

interface ValidatedFeed {
  title: string
  items: RssItemDto[]
}

function initialForm(source: RssSourceDto | null): EditorForm {
  return {
    ...addressForm(source),
    name: source?.name ?? '',
    // A legacy built-in config is stripped on save, which also resets the engine's first check.
    includeExisting: !!source?.includeExisting && (normalizeProviderId(source.providerId) !== BUILTIN_PROVIDER_ID || !source.providerConfig.trim()),
    saveDir: source?.url.startsWith('folder://') ? '' : source?.saveDir ?? '',
    include: source?.includePattern ?? '',
    exclude: source?.excludePattern ?? '',
    sizeMin: source ? formatSize(source.sizeMinBytes) : '',
    sizeMax: source ? formatSize(source.sizeMaxBytes) : '',
    maxPerFetch: String(source && source.maxPerFetch > 0 ? source.maxPerFetch : DEFAULT_MAX_PER_FETCH),
    interval: source ? effectiveInterval(source) : DEFAULT_INTERVAL_MINUTES,
    queueId: source && source.queueId !== '' ? source.queueId : MAIN_QUEUE_ID,
    enabled: source?.enabled ?? true,
    autoDownload: source?.autoDownload ?? true,
    startPaused: source?.startPaused ?? false,
    useRegex: source?.useRegex ?? false,
    smartEpisode: source?.smartEpisode ?? false,
    sendReferer: source?.sendReferer ?? true,
    notifyOnDownload: source?.notifyOnDownload ?? true,
  }
}

/** 空体积 = 不限（0）；非法返回 null。 */
function sizeField(text: string): number | null {
  return text.trim() === '' ? 0 : parseSize(text)
}

/** 抓取上限：1..=100 的整数。 */
function fetchLimit(text: string): number | null {
  const trimmed = text.trim()
  if (!/^\d+$/.test(trimmed)) return null
  const value = Number(trimmed)
  return value >= 1 && value <= 100 ? value : null
}

function remoteCode(error: unknown) {
  if (error instanceof RpcError) return error.appCode === 'timeout' ? 'remoteTimeout' : error.field?.replace(/^subscription\./, '')
  return error instanceof Error && error.message === 'remoteExpired' ? 'remoteExpired' : undefined
}

function rpcErrorText(error: unknown): string {
  if (error instanceof RpcError && error.appCode) return error.field ? `${error.appCode}: ${error.field}` : error.appCode
  return errorMessage(error)
}

export function SourceEditor({
  open,
  source,
  queues,
  plugins,
  onSaved,
  onOpenChange,
}: {
  open: boolean
  /** null = 新建。 */
  source: RssSourceDto | null
  queues: readonly QueueDto[]
  /** 已安装插件：打开时取一次快照生成来源选项（与 GPUI 一致，编辑期间不随插件变化重排）。 */
  plugins: readonly PluginDto[]
  onSaved: (id: string) => void
  onOpenChange: (open: boolean) => void
}) {
  const t = useT()
  const [form, setForm] = useState<EditorForm>(() => initialForm(source))
  const [choices] = useState<ProviderChoice[]>(() => providerChoices(plugins, source?.providerId ?? ''))
  const [tab, setTab] = useState<Tab>('basic')
  const [validated, setValidated] = useState<ValidatedFeed | null>(null)
  const [feeds, setFeeds] = useState<FeedChoice | null>(null)
  const [diagnosis, setDiagnosis] = useState<PreviewGuidance | null>(null)
  const [validating, setValidating] = useState(false)
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [pickingDir, setPickingDir] = useState(false)
  const [cached, setCached] = useState<readonly RssItemDto[] | null>(null)
  const [cacheFailed, setCacheFailed] = useState(false)
  const [folders, setFolders] = useState<SubscriptionFolder[] | null>(null)
  const [foldersFailed, setFoldersFailed] = useState(false)
  const [folderLoad, setFolderLoad] = useState(0)
  const remoteDirectories = folders !== null
  const [dirty, setDirty] = useState(false)
  const [draft] = useState(() => new RemoteDraft(rpc.agent.subscription.credential))
  const [pending, setPending] = useState<PendingHost | null>(null)
  const existing = source !== null
  const address = sourceAddress(form, folders ?? [], remoteDirectories)
  const folder = address?.folder
  const directory = !!address && isDirectoryProvider(address.providerId)
  const remote = !!address && isRemoteProvider(address.providerId)
  const cookiesBlocked = candidateBlocksCookies(feeds, form.url)
  const unchanged = sameSource(source, address)
  const scopeLocked = unchanged && source?.seeded
  const eligible = !!address && (remote || !!validated || (unchanged && !dirty && (!source?.seeded || !source.lastError)))
  const pluginUnavailable = choices.some((choice) => choice.id === form.providerId && choice.kind === 'missing')

  useEffect(() => {
    let active = true
    rpc.agent.subscription.folders().then(
      (result) => {
        if (active) {
          setFolders(result.remoteDirectories === true ? result.folders : null)
        }
      },
      (error) => {
        if (!active) return
        setFolders(null)
        setFoldersFailed(!(error instanceof RpcError && error.appCode === 'unsupported'))
      },
    )
    return () => { active = false }
  }, [folderLoad])
  useLayoutEffect(() => () => {
    draft.invalidate()
    draft.release()
  }, [draft])

  // Load stored GUIDs only for a preview or an existing source's filter tab.
  const sourceId = source?.sourceId ?? null
  useEffect(() => {
    if (!unchanged || (!validated && (tab !== 'filter' || dirty)) || sourceId === null || cached !== null || cacheFailed) return
    let cancelled = false
    loadItems(sourceId, rpc.daemon.rss.getItems, () => cancelled).then(
      (items) => {
        if (!cancelled) setCached(items)
      },
      () => {
        if (!cancelled) setCacheFailed(true)
      },
    )
    return () => {
      cancelled = true
    }
  }, [tab, sourceId, cached, unchanged, dirty, validated, cacheFailed])

  const update = (changes: Partial<EditorForm>) => setForm((prev) => ({ ...prev, ...changes }))
  const patch = (changes: Partial<EditorForm>) => {
    if (saving) return
    if (pending || (validating && address?.providerId === SFTP_PROVIDER_ID)) {
      draft.invalidate()
      setValidating(false)
      setPending(null)
    }
    update(changes)
  }
  const patchSource = (changes: Partial<AddressForm>) => {
    const next = sourceAddress({ ...form, ...changes }, folders ?? [], remoteDirectories)
    patch({ ...changes, includeExisting: sameSource(source, next) && !!source?.includeExisting })
  }
  const patchRequest = (changes: Partial<AddressForm>, choice: FeedChoice | null = null) => {
    if (saving) return
    draft.invalidate()
    if (changes.credentialRef === '') draft.release()
    setPending(null)
    setValidating(false)
    setError(null)
    setDiagnosis(null)
    setDirty(true)
    setValidated(null)
    if (changes.url !== undefined || changes.folderId !== undefined || changes.providerId !== undefined || changes.providerConfig !== undefined) {
      setFeeds(choice)
      patchSource(changes)
    } else {
      update(changes)
    }
  }
  const refreshFolders = () => {
    if (form.folderId) patchRequest({})
    setFoldersFailed(false)
    setFolders(null)
    setFolderLoad((value) => value + 1)
  }

  const rule = useMemo<RssFilterRule>(
    () => ({
      include: form.include,
      exclude: form.exclude,
      useRegex: form.useRegex,
      smartEpisode: form.smartEpisode,
      sizeMinBytes: sizeField(form.sizeMin) ?? 0,
      sizeMaxBytes: sizeField(form.sizeMax) ?? 0,
    }),
    [form.include, form.exclude, form.useRegex, form.smartEpisode, form.sizeMin, form.sizeMax],
  )
  const previewItems = validated?.items ?? (unchanged && !dirty ? cached : null) ?? []
  const repeats = useMemo(() => validated ? repeatCount(validated.items, unchanged && cached ? cached : []) : 0,
    [validated, unchanged, cached])

  const fail = (target: Tab, key: string) => {
    setTab(target)
    setError(t(key))
  }

  const remoteFailure = (code: string | undefined, savingSource = false) => {
    if (code === 'remoteExpired' || code === 'remoteChallengeExpired') setPending(null)
    if (code === 'remoteExpired') {
      draft.release()
      update({ auth: 'account', username: '', password: '', credentialRef: '', recursive: false })
      setValidated(null)
    }
    fail('basic', remoteErrorKey(code) ?? (savingSource ? 'rssRemoteSaveFailed' : 'rssRemoteTestFailed'))
  }

  const prepare = async (url: string, revision: string) => {
    const ref = await draft.prepare(form, url, source?.sourceId)
    if (ref === null || draft.revision !== revision) return null
    if (form.auth === 'account') update({ auth: 'stored', username: '', password: '', credentialRef: ref })
    return ref
  }

  const validate = async (challenge?: PendingHost) => {
    if (saving || validating || pluginUnavailable || (feeds && !feeds.selected)) return
    if (!address) return fail('basic', !remoteDirectories ? 'webChangeUrlErrInvalidUrl' : form.folderId ? 'rssFolderUnavailable' : 'rssSourceInvalid')
    if (form.providerId !== BUILTIN_PROVIDER_ID && validateProviderConfig(form.providerConfig) === null) {
      return fail('basic', 'rssProviderConfigInvalid')
    }
    const missing = remote && accountError(form, address)
    if (missing) return fail('basic', missing)
    if (!challenge) draft.invalidate()
    const revision = draft.revision
    setPending(null)
    setValidating(true)
    setDirty(true)
    setValidated(null)
    setError(null)
    setDiagnosis(null)
    setTab('basic')
    try {
      let ref = remote ? await prepare(address.url, revision) : ''
      if (ref === null || draft.revision !== revision) return
      if (address.providerId === SFTP_PROVIDER_ID) {
        const result = await draft.handshake(address.url, ref, challenge)
        if (!result || draft.revision !== revision) return
        ref = result.credentialRef
        update({ credentialRef: ref })
        if (result.challenge) {
          setTab('basic')
          setPending({ ...result.challenge, revision })
          return
        }
      }
      const request = validationRequest(form, address, source, ref, feeds)
      const response = await rpc.daemon.rss.validate(request, remote)
      if (draft.revision !== revision) return
      if (remote && (response.finding || response.error || response.candidates?.length)) return remoteFailure(response.error || response.finding?.code)
      if (request.discover) {
        const result = feedPreview(response, address.url)
        if (result.kind === 'failure') return setDiagnosis(previewGuidance(result.finding))
        if (result.kind === 'choose') {
          setTab('basic')
          setFeeds(result.choice)
          return
        }
        if (result.url !== address.url) patchSource(addressChange(form, result.url))
      } else if (response.finding || response.candidates?.length) {
        return setDiagnosis(previewGuidance(response.finding))
      } else if (response.error) {
        return setError(response.error)
      }
      setValidated({ title: response.feedTitle, items: response.items })
    } catch (err) {
      if (draft.revision !== revision) return
      if (remote) remoteFailure(remoteCode(err))
      else if (address.providerId === BUILTIN_PROVIDER_ID) setDiagnosis(previewGuidance())
      else setError(directory ? t('rssDirectoryFailed') : rpcErrorText(err))
    } finally {
      if (draft.revision === revision) setValidating(false)
    }
  }

  const save = async () => {
    if (saving || validating) return
    if (!eligible || !address) return fail('basic', 'rssValidateBeforeSave')
    const missing = remote && accountError(form, address)
    if (missing) return fail('basic', missing)
    const min = sizeField(form.sizeMin)
    const max = sizeField(form.sizeMax)
    if (min === null || max === null) return fail('filter', 'rssInvalidNumber')
    if (min > 0 && max > 0 && max < min) return fail('filter', 'rssInvalidSizeRange')
    const limit = fetchLimit(form.maxPerFetch)
    if (limit === null) return fail('advanced', 'rssInvalidNumber')
    const revision = draft.revision
    setError(null)
    setDiagnosis(null)
    setSaving(true)
    try {
      const ref = remote ? await prepare(address.url, revision) : ''
      if (ref === null || draft.revision !== revision) return
      const request = validationRequest(form, address, source, ref, feeds)
      const input: RssSourceInput = {
        ...(source ?? {}),
        providerId: request.providerId ?? BUILTIN_PROVIDER_ID,
        providerConfig: request.providerConfig ?? '',
        url: request.url,
        name: form.name.trim() || (existing ? '' : validated?.title ?? ''),
        enabled: form.enabled,
        autoDownload: form.autoDownload,
        startPaused: form.startPaused,
        intervalMinutes: form.interval,
        queueId: form.queueId,
        saveDir: folder?.saveDir ?? form.saveDir.trim(),
        includeExisting: scopeLocked ? source?.includeExisting ?? false : form.includeExisting,
        includePattern: form.include.trim(),
        excludePattern: form.exclude.trim(),
        useRegex: form.useRegex,
        smartEpisode: form.smartEpisode,
        sizeMinBytes: min,
        sizeMaxBytes: max,
        cookies: request.cookies ?? '',
        userAgent: request.userAgent ?? '',
        proxyUrl: request.proxyUrl ?? '',
        maxPerFetch: limit,
        sendReferer: !directory && form.sendReferer,
        notifyOnDownload: form.notifyOnDownload,
      }
      const id = await draft.commit(async () => {
        if (!source) return (await rpc.daemon.rss.createSource(input)).sourceId
        await rpc.daemon.rss.updateSource({ ...input, sourceId: source.sourceId })
        return source.sourceId
      })
      if (revision !== draft.revision) return
      onSaved(id)
      onOpenChange(false)
    } catch (err) {
      if (revision !== draft.revision) return
      if (remote) remoteFailure(remoteCode(err), true)
      else setError(rpcErrorText(err))
    } finally {
      if (revision === draft.revision) setSaving(false)
    }
  }

  const canSave = !saving && !validating && eligible

  const queueOptions = queues.map((queue) => ({ value: queue.queueId, label: queueLabel(t, queue.queueId, queue.name) }))
  if (!queueOptions.some((option) => option.value === form.queueId)) queueOptions.push({ value: form.queueId, label: form.queueId })
  const intervalValues = INTERVALS.includes(form.interval) ? INTERVALS : [...INTERVALS, form.interval]
  const intervalOptions = intervalValues.map((minutes) => ({ value: String(minutes), label: intervalLabel(t, minutes) }))

  const toggle = (title: string, description: string, checked: boolean, onChange: (value: boolean) => void) => (
    <OptionRow title={title} description={description} control={<Switch checked={checked} onCheckedChange={onChange} aria-label={title} />} />
  )

  const feedback = error ? <FieldError>{error}</FieldError> : diagnosis ? (
    <div role="alert" className="space-y-1">
      <FieldError>{t(`downloadDiag_${diagnosis.code}`, diagnosis.value === undefined ? undefined : { value: diagnosis.value })}</FieldError>
      <FieldHint>{t(`guideStep_${diagnosis.guide}`)}</FieldHint>
      <FieldHint>{t('guideCheck_feedPreview')}</FieldHint>
    </div>
  ) : null

  const basicForm = (
    <>
      <SourceAddressFields form={form} address={address} choices={choices} folders={folders}
        foldersFailed={foldersFailed} refreshFolders={refreshFolders}
        existing={existing} validating={validating} saving={saving} retry={!!error || !!diagnosis} feeds={feeds}
        patch={patchRequest} pending={pending} remoteDirectories={remoteDirectories} validate={(challenge) => void validate(challenge)} />
      {feeds && (
        <fieldset className="min-w-0 space-y-1" disabled={saving}>
          <legend className="text-sm font-medium" aria-live="polite">{t('rss_feedChoose')}</legend>
          <div className="max-h-44 space-y-1 overflow-y-auto">
            {feeds.candidates.map((candidate) => (
              <label key={candidate.url} className="flex cursor-pointer items-start gap-2 rounded px-2 py-1.5 hover:bg-accent has-checked:bg-accent">
                <input type="radio" name="rss-feed" className="mt-1 shrink-0 accent-primary" checked={feeds.selected === candidate}
                  onChange={() => patchRequest(addressChange(form, candidate.url, '', candidate.sameOrigin), { ...feeds, selected: candidate })} />
                <span className="min-w-0 text-sm">
                  {candidate.title && <bdi className="block overflow-hidden text-ellipsis whitespace-pre" title={candidate.title}>{candidate.title}</bdi>}
                  <bdi dir="ltr" className="block break-all whitespace-pre-wrap text-xs text-muted-foreground">{candidate.url}</bdi>
                </span>
              </label>
            ))}
          </div>
        </fieldset>
      )}
      {address && directory && (
        <div className="flex flex-wrap items-center gap-x-4 gap-y-1">
          {address.watchable ? (
            <FormField label={t('rssDetection')} className="w-auto flex-[1_1_12rem]">
              <Select disabled={saving || validating} value={form.watch ? 'watch' : 'poll'} options={[
                { value: 'watch', label: t('rssWatch') }, { value: 'poll', label: t('rssPoll') },
              ]} onValueChange={(value) => patchRequest({ watch: value === 'watch' })} />
            </FormField>
          ) : <FieldHint>{t('rssPoll')}</FieldHint>}
          <CheckRow className="min-w-0 self-end" disabled={saving || validating || !canRecurse(source, address)}
            checked={form.recursive} onCheckedChange={(recursive) => patchRequest({ recursive })}>
            {t('rssIncludeSubfolders')}
          </CheckRow>
        </div>
      )}
      {folder && (
        <OptionGroup>
          <OptionRow title={t('rssAllowBt')} description={t('rssAllowBtHint')}
            control={<Switch disabled={saving || validating} checked={form.allowBt} aria-label={t('rssAllowBt')}
              onCheckedChange={(allowBt) => patchRequest({ allowBt })} />} />
        </OptionGroup>
      )}
      {feedback}
      {validated ? (
        <Card className="flex items-center gap-2 px-3 py-2">
          <Icon icon={CheckCircle2} className="text-success" />
          <div className="flex min-w-0 flex-1 flex-col">
            <span className="truncate text-sm font-medium text-foreground" title={validated.title}>{validated.title || t(address?.label ?? 'rssSourceFeed')}</span>
            <span className="text-xs text-text-tertiary">{t('rssWizardFeedSummary', { n: validated.items.length })}</span>
          </div>
        </Card>
      ) : null}
      {validated && (
        <>
          <div className="max-h-36 space-y-1 overflow-y-auto text-xs text-muted-foreground">
            {validated.items.slice(0, 200).map((item, index) => (
              <div key={index} className="flex min-w-0 gap-2">
                <PathText path={item.title} className="flex-1" />
                {item.enclosureLength > 0 && <span>{formatSize(item.enclosureLength)}</span>}
              </div>
            ))}
          </div>
          {repeats > 0 && <div role="status" className="text-xs text-muted-foreground">{t('rssPreviewRepeats', { n: repeats })}</div>}
          {unchanged && cacheFailed && (
            <div className="flex items-center gap-2" role="alert">
              <FieldError>{t('rssHistoryUnavailable')}</FieldError>
              <Button variant="outline" onClick={() => setCacheFailed(false)}>{t('rssEmptyRetry')}</Button>
            </div>
          )}
          <FieldHint>{t(validated.items.length ? 'rssSourceFilterHint' : remote ? 'rssRemoteEmpty' : 'rssSourceEmpty')}</FieldHint>
        </>
      )}
      {eligible ? (
        <>
          <FormField label={t('rssNameLabel')}>
            <Input value={form.name} placeholder={validated?.title || t('rssNameHint')} onChange={(event) => patch({ name: event.target.value })} />
          </FormField>
          {scopeLocked ? <FieldHint>{t('rssScopeDone')}</FieldHint> : (
            <FormField label={t('rssScope')} hint={t('rssScopeHint')}>
              <Select value={form.includeExisting ? 'all' : 'new'} options={[
                { value: 'new', label: t(directory ? 'rssScopeNewFiles' : 'rssScopeNew') },
                { value: 'all', label: t(directory ? 'rssScopeExistingFiles' : 'rssScopeExisting') },
              ]} onValueChange={(value) => patch({ includeExisting: value === 'all' })} />
            </FormField>
          )}
          <FormRow>
            {(!address?.watchable || !form.watch) && <FormField label={t('rssIntervalLabel')} hint={t('rssIntervalHint')}>
              <Select value={String(form.interval)} options={intervalOptions} onValueChange={(value) => patch({ interval: Number(value) })} />
            </FormField>}
            <FormField label={t('rssQueueLabel')}>
              <Select value={form.queueId} options={queueOptions} onValueChange={(value) => patch({ queueId: value })} />
            </FormField>
          </FormRow>
          {folder ? (
            <FormField label={t('rssSaveDirLabel')} hint={t('rssFolderBoundOutput')}>
              <PathText path={folder.saveDir} className="text-sm" />
            </FormField>
          ) : <FormField label={t('rssSaveDirLabel')} hint={t('rssSaveDirHint')}>
            <InputWithAction
              input={<Input value={form.saveDir} placeholder={t('rssSaveDirHint')} onChange={(event) => patch({ saveDir: event.target.value })} />}
              action={
                <Button variant="outline" icon={FolderOpen} onClick={() => setPickingDir(true)}>
                  {t('browse')}
                </Button>
              }
            />
          </FormField>}
          <div className="flex flex-col gap-1.5">
            <OptionGroup>
              {toggle(t('rssEnabledLabel'), t('rssEnabledDesc'), form.enabled, (enabled) => patch({ enabled }))}
              {toggle(t('rssAutoDownloadLabel'), t('rssAutoDownloadDesc'), form.autoDownload, (autoDownload) => patch({ autoDownload }))}
              {toggle(t('rssStartPausedLabel'), t('rssStartPausedDesc'), form.startPaused, (startPaused) => patch({ startPaused }))}
            </OptionGroup>
            {form.autoDownload && !scopeLocked && <FieldHint>{t(form.includeExisting ? 'rssScopeAllNote' : 'rssScopeNewNote')}</FieldHint>}
          </div>
        </>
      ) : null}
    </>
  )

  const filterForm = (
    <>
      <FormField label={t('rssIncludeLabel')}>
        <Input value={form.include} placeholder={t('rssIncludeHint')} onChange={(event) => patch({ include: event.target.value })} />
      </FormField>
      <FormField label={t('rssExcludeLabel')}>
        <Input value={form.exclude} placeholder={t('rssExcludeHint')} onChange={(event) => patch({ exclude: event.target.value })} />
      </FormField>
      <FormRow>
        <FormField label={t('rssSizeMinLabel')}>
          <Input value={form.sizeMin} placeholder="200M" onChange={(event) => patch({ sizeMin: event.target.value })} />
        </FormField>
        <FormField label={t('rssSizeMaxLabel')}>
          <Input value={form.sizeMax} placeholder="2G" onChange={(event) => patch({ sizeMax: event.target.value })} />
        </FormField>
      </FormRow>
      <OptionGroup>
        {toggle(t('rssUseRegexLabel'), t('rssUseRegexDesc'), form.useRegex, (useRegex) => patch({ useRegex }))}
        {toggle(t('rssSmartEpisodeLabel'), t('rssSmartEpisodeDesc'), form.smartEpisode, (smartEpisode) => patch({ smartEpisode }))}
      </OptionGroup>
      {cacheFailed && unchanged && !dirty && !validated ? (
        <div className="flex items-center gap-2" role="alert">
          <FieldError>{t('localServiceActionFailed')}</FieldError>
          <Button variant="outline" onClick={() => setCacheFailed(false)}>{t('rssEmptyRetry')}</Button>
        </div>
      ) : <FilterPreview rule={rule} items={previewItems} remoteTest={remote && !!validated} />}
    </>
  )

  const advancedForm = (
    <>
      {!directory && <>
      <FormField label={t('rssCookiesLabel')}>
        <Input
          disabled={cookiesBlocked}
          value={cookiesBlocked ? '' : form.cookies}
          placeholder={t('rssCookiesHint')}
          autoCapitalize="off"
          autoCorrect="off"
          spellCheck={false}
          onChange={(event) => patchRequest({ cookies: event.target.value })}
        />
      </FormField>
      <FormField label={t('rssUserAgentLabel')}>
        <Input
          value={form.userAgent}
          placeholder={t('rssInheritGlobalHint')}
          autoCapitalize="off"
          autoCorrect="off"
          spellCheck={false}
          onChange={(event) => patchRequest({ userAgent: event.target.value })}
        />
      </FormField>
        <FormField label={t('rssProxyLabel')}>
          <Input
            value={form.proxyUrl}
            placeholder={t('rssInheritGlobalHint')}
            autoCapitalize="off"
            autoCorrect="off"
            spellCheck={false}
            onChange={(event) => patchRequest({ proxyUrl: event.target.value })}
          />
        </FormField>
      </>}
        <FormField label={t('rssMaxPerFetchLabel')}>
          <Input value={form.maxPerFetch} inputMode="numeric" onChange={(event) => patch({ maxPerFetch: event.target.value })} />
        </FormField>
      <OptionGroup>
        {!directory && toggle(t('rssSendRefererLabel'), t('rssSendRefererDesc'), form.sendReferer, (sendReferer) => patch({ sendReferer }))}
        {toggle(t('rssNotifyLabel'), t('rssNotifyDesc'), form.notifyOnDownload, (notifyOnDownload) => patch({ notifyOnDownload }))}
      </OptionGroup>
    </>
  )

  return (
    <>
      <Dialog
        open={open}
        onOpenChange={onOpenChange}
        title={t(existing ? 'rssManageTitle' : 'rssAddSource')}
        size="lg"
        modalLocked={saving}
        footer={
          <ConfirmFooter
            okLabel={t(existing ? 'confirm' : 'rssWizardSubscribe')}
            onCancel={() => onOpenChange(false)}
            onOk={() => void save()}
            okDisabled={!canSave}
            loading={saving}
          />
        }
      >
        <Form onSubmit={() => void (canSave ? save() : validate())}>
          <SegmentedTabs<Tab>
            value={tab}
            onValueChange={setTab}
            items={[
              { value: 'basic', label: t('rssTabBasic') },
              { value: 'filter', label: t('rssTabFilter') },
              { value: 'advanced', label: t('rssTabAdvanced') },
            ]}
          />
          {tab === 'basic' ? basicForm : tab === 'filter' ? filterForm : advancedForm}
          {tab !== 'basic' && feedback}
        </Form>
      </Dialog>
      <SourceDirectoryPicker
        open={pickingDir}
        onOpenChange={setPickingDir}
        saveDir={form.saveDir}
        onSelect={(saveDir) => patch({ saveDir })}
      />
    </>
  )
}
