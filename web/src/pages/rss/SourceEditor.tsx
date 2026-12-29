// 订阅编辑器（GPUI `crates/rss/src/editor.rs`）：基本 / 过滤 / 高级三个 Tab，
// 新建须先验证订阅地址（验证结果绑定其请求参数，输入变化即失效），编辑保留只读运行态字段。
// 表单校验与 wire 输入见 `./sourceForm.ts`，来源类型与 provider 配置的规则见 `./provider.ts`。
// 桌面居中 Dialog，移动端全屏。

import { CheckCircle2, FolderOpen } from 'lucide-react'
import { useEffect, useMemo, useRef, useState } from 'react'
import { useT } from '../../i18n'
import { RpcError, errorMessage, rpc } from '../../lib/rpc'
import type { PluginDto, QueueDto, RssItemDto, RssSourceDto, RssValidateRequest } from '../../lib/rpc'
import {
  Button,
  Card,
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
import { FsPickerDialog } from '../downloads/dialogs/FsPickerDialog'
import { intervalLabel, queueLabel } from './format'
import { FilterPreview } from './FilterPreview'
import { BUILTIN_PROVIDER_ID, providerChoices } from './provider'
import type { ProviderChoice } from './provider'
import { buildSourceInput, filterRuleOf, initialSourceForm, intervalChoices, sameValidateRequest, validateRequestIssue, validateRequestOf } from './sourceForm'
import type { SourceForm, SourceFormTab } from './sourceForm'

interface ValidatedFeed {
  request: RssValidateRequest
  title: string
  items: RssItemDto[]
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
  onOpenChange,
}: {
  open: boolean
  /** null = 新建。 */
  source: RssSourceDto | null
  queues: readonly QueueDto[]
  /** 已安装插件：打开时取一次快照生成来源选项（与 GPUI 一致，编辑期间不随插件变化重排）。 */
  plugins: readonly PluginDto[]
  onOpenChange: (open: boolean) => void
}) {
  const t = useT()
  const [form, setForm] = useState<SourceForm>(() => initialSourceForm(source))
  const [choices] = useState<ProviderChoice[]>(() => providerChoices(plugins, source?.providerId ?? ''))
  const [tab, setTab] = useState<SourceFormTab>('basic')
  const [validated, setValidated] = useState<ValidatedFeed | null>(null)
  const [validating, setValidating] = useState(false)
  const [saving, setSaving] = useState(false)
  const [error, setError] = useState<string | null>(null)
  const [pickingDir, setPickingDir] = useState(false)
  const [cached, setCached] = useState<readonly RssItemDto[] | null>(null)
  const formRef = useRef(form)
  formRef.current = form

  const existing = source !== null
  const request = validateRequestOf(form)
  const validOk = validated !== null && sameValidateRequest(validated.request, request)

  // 既有订阅的过滤预览用已缓存条目；首次进入「过滤」Tab 时才拉取。
  const sourceId = source?.sourceId ?? null
  useEffect(() => {
    if (tab !== 'filter' || sourceId === null || cached !== null) return
    let cancelled = false
    rpc.daemon.rss.getItems({ sourceId }).then(
      (items) => {
        if (!cancelled) setCached(items)
      },
      () => {
        if (!cancelled) setCached([])
      },
    )
    return () => {
      cancelled = true
    }
  }, [tab, sourceId, cached])

  const patch = (changes: Partial<SourceForm>) => setForm((prev) => ({ ...prev, ...changes }))
  /** 会改变验证请求的字段：同时清掉旧错误。 */
  const patchRequest = (changes: Partial<SourceForm>) => {
    setError(null)
    patch(changes)
  }

  const { include, exclude, useRegex, smartEpisode, sizeMin, sizeMax } = form
  const rule = useMemo(
    () => filterRuleOf({ include, exclude, useRegex, smartEpisode, sizeMin, sizeMax }),
    [include, exclude, useRegex, smartEpisode, sizeMin, sizeMax],
  )
  const previewItems = useMemo<readonly RssItemDto[]>(() => {
    if (cached !== null && cached.length > 0) return cached
    return validated?.items ?? []
  }, [cached, validated])

  const validate = async () => {
    if (validating || saving) return
    const sent = validateRequestOf(formRef.current)
    const issue = validateRequestIssue(sent)
    if (issue !== null) {
      setTab('basic')
      setError(t(issue))
      return
    }
    setValidating(true)
    setValidated(null)
    setError(null)
    try {
      const response = await rpc.daemon.rss.validate(sent)
      // 编辑过程中即使旧请求晚到，也不接受与当前输入不同的结果。
      if (!sameValidateRequest(validateRequestOf(formRef.current), sent)) return
      if (response.error === '') {
        setValidated({ request: sent, title: response.feedTitle, items: response.items })
        setTab('basic')
      } else {
        setError(response.error)
      }
    } catch (err) {
      if (sameValidateRequest(validateRequestOf(formRef.current), sent)) setError(rpcErrorText(err))
    } finally {
      setValidating(false)
    }
  }

  const save = async () => {
    if (saving || validating) return
    const result = buildSourceInput(form, source, validOk ? validated.title : null)
    if (!result.ok) {
      setTab(result.tab)
      setError(t(result.key))
      return
    }
    const { input } = result
    setError(null)
    setSaving(true)
    try {
      if (source) await rpc.daemon.rss.updateSource({ ...input, sourceId: source.sourceId })
      else await rpc.daemon.rss.createSource(input)
      onOpenChange(false)
    } catch (err) {
      setError(rpcErrorText(err))
    } finally {
      setSaving(false)
    }
  }

  const canValidate = !validating && !saving && request.url !== ''
  const canSave = !saving && !validating && (existing || validOk)

  const queueOptions = queues.map((queue) => ({ value: queue.queueId, label: queueLabel(t, queue.queueId, queue.name) }))
  if (!queueOptions.some((option) => option.value === form.queueId)) queueOptions.push({ value: form.queueId, label: form.queueId })
  const intervalOptions = intervalChoices(form.interval).map((minutes) => ({ value: String(minutes), label: intervalLabel(t, minutes) }))

  const toggle = (title: string, description: string, checked: boolean, onChange: (value: boolean) => void) => (
    <OptionRow title={title} description={description} control={<Switch checked={checked} onCheckedChange={onChange} aria-label={title} />} />
  )

  const builtin = form.providerId === BUILTIN_PROVIDER_ID
  const currentChoice = choices.find((choice) => choice.id === form.providerId)
  const providerLabel = (choice: ProviderChoice) => (choice.kind === 'builtin' ? t('rssProviderBuiltin') : choice.kind === 'plugin' ? choice.name : choice.id)
  const providerHint =
    currentChoice?.kind === 'plugin'
      ? t('rssProviderPluginHint')
      : currentChoice?.kind === 'missing'
        ? t('rssProviderUnavailable', { id: form.providerId })
        : undefined

  const basicForm = (
    <>
      {choices.length > 1 ? (
        <FormField label={t('rssProviderLabel')} hint={providerHint}>
          <Select
            value={form.providerId}
            options={choices.map((choice) => ({ value: choice.id, label: providerLabel(choice) }))}
            onValueChange={(value) => {
              if (value !== form.providerId) {
                setValidated(null)
                patchRequest({ providerId: value })
              }
            }}
          />
        </FormField>
      ) : null}
      <FormField
        label={t(builtin ? 'rssUrlLabel' : 'rssProviderUrlLabel')}
        hint={existing ? undefined : t(validating ? 'rssWizardValidating' : 'rssEditorAuthHint')}
      >
        <InputWithAction
          input={
            <Input
              value={form.url}
              placeholder={t('rssUrlHint')}
              inputMode="url"
              autoCapitalize="off"
              autoCorrect="off"
              spellCheck={false}
              autoFocus={!existing}
              onChange={(event) => patchRequest({ url: event.target.value })}
            />
          }
          action={
            <Button variant="outline" loading={validating} disabled={!canValidate} onClick={() => void validate()}>
              {t('rssWizardValidate')}
            </Button>
          }
        />
      </FormField>
      {builtin ? null : (
        <FormField label={t('rssProviderConfigLabel')} hint={t('rssProviderConfigHint')}>
          <Input
            value={form.providerConfig}
            placeholder={t('rssProviderConfigPlaceholder')}
            autoCapitalize="off"
            autoCorrect="off"
            spellCheck={false}
            onChange={(event) => patchRequest({ providerConfig: event.target.value })}
          />
        </FormField>
      )}
      {validOk && !existing ? (
        <Card className="flex items-center gap-2 px-3 py-2">
          <Icon icon={CheckCircle2} className="text-success" />
          <div className="flex min-w-0 flex-1 flex-col">
            <span className="truncate text-sm font-medium text-foreground">{validated.title}</span>
            <span className="text-xs text-text-tertiary">{t('rssWizardFeedSummary', { n: validated.items.length })}</span>
          </div>
        </Card>
      ) : null}
      {existing || validOk ? (
        <>
          <FormField label={t('rssNameLabel')}>
            <Input value={form.name} placeholder={t('rssNameHint')} onChange={(event) => patch({ name: event.target.value })} />
          </FormField>
          <FormRow>
            <FormField label={t('rssIntervalLabel')} hint={t('rssIntervalHint')}>
              <Select value={String(form.interval)} options={intervalOptions} onValueChange={(value) => patch({ interval: Number(value) })} />
            </FormField>
            <FormField label={t('rssQueueLabel')}>
              <Select value={form.queueId} options={queueOptions} onValueChange={(value) => patch({ queueId: value })} />
            </FormField>
          </FormRow>
          <FormField label={t('rssSaveDirLabel')} hint={t('rssSaveDirHint')}>
            <InputWithAction
              input={<Input value={form.saveDir} placeholder={t('rssSaveDirHint')} onChange={(event) => patch({ saveDir: event.target.value })} />}
              action={
                <Button variant="outline" icon={FolderOpen} onClick={() => setPickingDir(true)}>
                  {t('browse')}
                </Button>
              }
            />
          </FormField>
          <div className="flex flex-col gap-1.5">
            <OptionGroup>
              {toggle(t('rssEnabledLabel'), t('rssEnabledDesc'), form.enabled, (enabled) => patch({ enabled }))}
              {toggle(t('rssAutoDownloadLabel'), t('rssAutoDownloadDesc'), form.autoDownload, (autoDownload) => patch({ autoDownload }))}
              {toggle(t('rssStartPausedLabel'), t('rssStartPausedDesc'), form.startPaused, (startPaused) => patch({ startPaused }))}
            </OptionGroup>
            <FieldHint>{t('rssWizardSeedNote')}</FieldHint>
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
      <FilterPreview rule={rule} items={previewItems} />
    </>
  )

  const advancedForm = (
    <>
      <FormField label={t('rssCookiesLabel')}>
        <Input
          value={form.cookies}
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
      <FormRow>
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
        <FormField label={t('rssMaxPerFetchLabel')}>
          <Input value={form.maxPerFetch} inputMode="numeric" onChange={(event) => patch({ maxPerFetch: event.target.value })} />
        </FormField>
      </FormRow>
      <OptionGroup>
        {toggle(t('rssSendRefererLabel'), t('rssSendRefererDesc'), form.sendReferer, (sendReferer) => patch({ sendReferer }))}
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
          <SegmentedTabs<SourceFormTab>
            value={tab}
            onValueChange={setTab}
            items={[
              { value: 'basic', label: t('rssTabBasic') },
              { value: 'filter', label: t('rssTabFilter') },
              { value: 'advanced', label: t('rssTabAdvanced') },
            ]}
          />
          {tab === 'basic' ? basicForm : tab === 'filter' ? filterForm : advancedForm}
          {error ? <FieldError>{error}</FieldError> : null}
        </Form>
      </Dialog>
      <FsPickerDialog
        open={pickingDir}
        onOpenChange={setPickingDir}
        initialPath={form.saveDir.trim()}
        onSelect={(path) => {
          patch({ saveDir: path })
          setPickingDir(false)
        }}
      />
    </>
  )
}
