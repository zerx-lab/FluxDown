// 「组件」子页（对应 GPUI `pages/managed_components.rs`）：每个组件一张卡片（状态行、三种来源并排、
// 所选来源的操作与安装进度），末尾是镜像地址卡。

import { ExternalLink, Film, Info, RotateCw, SquareTerminal, X } from 'lucide-react'
import { useT } from '../../../../i18n'
import { cn } from '../../../../lib/cn'
import type { ComponentKind } from '../../../../lib/rpc'
import { useByteFormatter } from '../../../../lib/useFileSizeUnits'
import { Badge, Button, Card, Icon, Input, InputWithAction, ProgressBar, Select, Spinner } from '../../../../ui'
import { PathText } from '../../../../ui/PathText'
import { IconButton, StatusDot, StatusLine, Tile } from './common'
import { formatBytes } from './logic'
import type { ComponentController, ComponentMirror, SourceView } from './useComponents'

const DESC_KEYS: Record<ComponentKind, string> = { ffmpeg: 'componentsFfmpegDesc', ytdlp: 'componentsYtdlpDesc' }
const RELEASE_URLS: Record<ComponentKind, string> = {
  ffmpeg: 'https://github.com/FFmpeg-Builds/FFmpeg-Builds/releases',
  ytdlp: 'https://github.com/yt-dlp/yt-dlp/releases',
}
const PATH_HINT_KEYS: Record<ComponentKind, string> = {
  ffmpeg: 'componentsManualPathHintFfmpeg',
  ytdlp: 'componentsManualPathHintYtdlp',
}
const INSTALL_DESC_KEYS: Record<ComponentKind, string> = {
  ffmpeg: 'componentsInstallSectionDescFfmpeg',
  ytdlp: 'componentsInstallSectionDescYtdlp',
}
const SOURCES: readonly SourceView[] = ['manual', 'managed', 'system']
const SOURCE_KEYS: Record<SourceView, string> = {
  manual: 'componentsSourceManual',
  managed: 'componentsSourceManaged',
  system: 'componentsSourceSystem',
}

function ReleasesLink({ kind }: { kind: ComponentKind }) {
  const t = useT()
  const label = t('componentsOfficialReleases')
  return (
    <a
      href={RELEASE_URLS[kind]}
      target="_blank"
      rel="noopener noreferrer"
      aria-label={label}
      title={label}
      className="inline-flex size-control shrink-0 items-center justify-center rounded-md text-muted-foreground hover:bg-nav-hover hover:text-foreground coarse:size-touch"
    >
      <Icon icon={ExternalLink} size="md" />
    </a>
  )
}

function ManualPath({ component, stale }: { component: ComponentController; stale: boolean }) {
  const t = useT()
  const busy = stale || component.savingPath
  return (
    <div className="flex w-full flex-col gap-2">
      <p className="text-xs text-muted-foreground">{t('componentsManualPathDesc', { name: component.title })}</p>
      <InputWithAction
        input={
          <Input
            ref={component.pathInput}
            value={component.pathValue}
            disabled={busy}
            placeholder={t(PATH_HINT_KEYS[component.kind])}
            aria-label={t('componentsManualPathLabel')}
            autoCapitalize="off"
            autoCorrect="off"
            spellCheck={false}
            onChange={(event) => component.setPathValue(event.target.value)}
            onBlur={component.syncFromConfig}
            onKeyDown={(event) => {
              if (event.key === 'Enter') void component.savePath(component.pathValue)
            }}
          />
        }
        action={
          <div className="flex items-center gap-2">
            <Button variant="outline" loading={component.savingPath} disabled={busy} onClick={() => void component.savePath(component.pathValue)}>
              {t('componentsManualPathSave')}
            </Button>
            {component.configPath !== '' ? (
              <IconButton
                icon={X}
                label={t('componentsManualPathClear')}
                disabled={busy}
                onClick={() => {
                  component.setPathValue('')
                  void component.savePath('')
                }}
              />
            ) : null}
          </div>
        }
      />
    </div>
  )
}

function ManagedInstall({ component, stale }: { component: ComponentController; stale: boolean }) {
  const t = useT()
  const { kind, status, versions, versionsLoading, versionsError, progress } = component
  if (status && !status.managedSupported) {
    return (
      <div className="flex w-full items-center gap-2">
        <div className="min-w-0 flex-1">
          <StatusLine icon={Info} iconClass="text-muted-foreground">
            {t('componentsManagedUnsupported', { name: component.title })}
          </StatusLine>
        </div>
        <ReleasesLink kind={kind} />
      </div>
    )
  }
  const hasManaged = status !== undefined && status.managedVersion !== ''
  const busy = stale || progress.installing || component.uninstalling
  return (
    <div className="flex w-full flex-col gap-2">
      <p className="text-xs text-muted-foreground">{t(INSTALL_DESC_KEYS[kind])}</p>
      {status && hasManaged ? <p className="text-xs text-muted-foreground">{t('componentsManagedVersionLabel', { version: status.managedVersion })}</p> : null}
      {versionsError ? (
        <div className="flex flex-wrap items-center gap-2">
          <div className="min-w-0 flex-[1_1_12rem]">
            <StatusLine>{t('componentsVersionsLoadFailed', { message: versionsError })}</StatusLine>
          </div>
          <Button variant="outline" loading={versionsLoading} disabled={versionsLoading || stale} onClick={() => void component.fetchVersions()}>
            {t('componentsRetryVersions')}
          </Button>
        </div>
      ) : null}
      <div className="flex flex-wrap items-center gap-2">
        <div className="min-w-[10rem] flex-1">
          <Select
            value={component.selected ?? ''}
            onValueChange={component.setSelected}
            options={versions.map((version) => ({ value: version, label: version }))}
            placeholder={t(versionsLoading ? 'componentsVersionsLoading' : 'componentsVersionSelectPlaceholder')}
            disabled={versions.length === 0 || busy}
            aria-label={t('componentsInstallSectionTitle')}
            className="w-full"
          />
        </div>
        <div className="flex shrink-0 flex-wrap items-center gap-2">
          <IconButton
            icon={RotateCw}
            label={t('componentsFetchVersionsButton')}
            loading={versionsLoading}
            disabled={versionsLoading || stale}
            onClick={() => void component.fetchVersions()}
          />
          <Button variant="primary" loading={progress.installing} disabled={busy} onClick={() => void component.install()}>
            {t(progress.installing ? 'componentsInstalling' : hasManaged ? 'componentsReinstallButton' : 'componentsInstallButton')}
          </Button>
          {hasManaged ? (
            <Button variant="outline" loading={component.uninstalling} disabled={busy} onClick={() => void component.uninstall()}>
              {t('componentsUninstallButton')}
            </Button>
          ) : null}
          <ReleasesLink kind={kind} />
        </div>
      </div>
    </div>
  )
}

function ComponentCard({ component, stale }: { component: ComponentController; stale: boolean }) {
  const t = useT()
  const fmtBytes = useByteFormatter(formatBytes)
  const { kind, title, status, progress } = component
  const available = status !== undefined && status.source !== 'none'
  const inUse = SOURCES.find((source) => source === status?.source)
  const view = component.view ?? inUse ?? 'managed'
  const fraction = progress.total > 0 ? Math.min(1, Math.max(0, progress.downloaded / progress.total)) : null

  const sourceValue = (source: SourceView) => {
    if (source === 'manual') return component.configPath === '' ? t('componentsManualNotSet') : <PathText path={component.configPath} />
    if (source === 'managed') return status?.managedVersion ? `v${status.managedVersion}` : t('componentsManagedNotInstalled')
    return status?.systemPath ? <PathText path={status.systemPath} /> : t('componentsSystemPathNotFound')
  }

  return (
    <Card className="flex w-full flex-col gap-3 p-4">
      <div className="flex w-full items-center gap-3">
        <Tile icon={kind === 'ffmpeg' ? Film : SquareTerminal} dimmed={!available} />
        <div className="flex min-w-0 flex-1 flex-col gap-0.5">
          <div className="text-sm font-medium text-foreground">{title}</div>
          <div className="text-xs text-muted-foreground">{t(DESC_KEYS[kind])}</div>
        </div>
        {status ? (
          <StatusDot tone={available ? 'success' : 'warning'}>{t(available ? 'componentsAvailable' : 'componentsSystemPathNotFound')}</StatusDot>
        ) : null}
      </div>

      {!status ? (
        // 快照已到但没有该组件：daemon 未编译组件支持（或当前平台不可用）。
        stale ? (
          <div className="flex items-center gap-2 text-xs text-muted-foreground">
            <Spinner size="md" />
            {t('componentsStatusLoading')}
          </div>
        ) : (
          <StatusLine iconClass="text-warning">{t('settingsUnsupportedOnPlatform')}</StatusLine>
        )
      ) : !available ? (
        <StatusLine iconClass="text-warning">
          {t(status.managedSupported ? 'componentsStatusNotFound' : 'componentsStatusNotFoundUnsupported', { name: title })}
        </StatusLine>
      ) : (
        <div className="flex min-w-0 items-center gap-1 text-xs text-muted-foreground">
          {status.version ? <span className="tabular shrink-0">v{status.version} ·</span> : null}
          <PathText path={status.path} />
        </div>
      )}

      {status ? (
        <div className="grid w-full grid-cols-[repeat(auto-fit,minmax(140px,1fr))] gap-2">
          {SOURCES.map((source) => (
            <button
              key={source}
              type="button"
              aria-pressed={source === view}
              onClick={() => component.setView(source)}
              className={cn(
                'flex min-w-0 flex-col gap-0.5 rounded-md border p-2 text-left transition-colors hover:bg-row-hover focus-visible:outline-2 focus-visible:outline-ring',
                source === view ? 'border-primary bg-nav-selected' : 'border-hairline',
              )}
            >
              <span className="flex flex-wrap items-center gap-1 text-sm font-medium text-foreground">
                {t(SOURCE_KEYS[source])}
                {source === inUse ? <Badge tone="success">{t('componentsSourceInUse')}</Badge> : null}
              </span>
              <span className="w-full min-w-0 truncate text-xs text-muted-foreground">{sourceValue(source)}</span>
            </button>
          ))}
        </div>
      ) : null}

      <div key={view} className="animate-fx-page-below w-full">
        {view === 'manual' ? (
          <ManualPath component={component} stale={stale} />
        ) : view === 'managed' ? (
          <ManagedInstall component={component} stale={stale} />
        ) : status?.systemPath ? (
          <p className="break-all text-xs text-muted-foreground">{status.systemPath}</p>
        ) : (
          <p className="text-xs text-muted-foreground">{t('componentsSystemPathMissingHint', { name: title })}</p>
        )}
      </div>

      {progress.installing ? (
        <div className="flex w-full flex-col gap-1">
          <ProgressBar value={fraction} />
          <div className="tabular text-caption text-muted-foreground">
            {fraction === null
              ? `${fmtBytes(progress.downloaded)} · ${t('componentsInstallUnknownSize')}`
              : `${(fraction * 100).toFixed(1)}%  ${fmtBytes(progress.downloaded)} / ${fmtBytes(progress.total)}`}
          </div>
        </div>
      ) : null}
    </Card>
  )
}

function MirrorCard({ mirror }: { mirror: ComponentMirror }) {
  const t = useT()
  return (
    <Card className="flex w-full flex-col gap-2 p-4">
      <label className="text-sm font-medium text-foreground" htmlFor="component-mirror">
        {t('mobileComponentMirrorBase')}
      </label>
      <p id="component-mirror-help" className="text-xs text-muted-foreground">
        {t('mobileComponentMirrorBaseDesc')}
      </p>
      <InputWithAction
        input={
          <Input
            id="component-mirror"
            aria-describedby="component-mirror-help"
            value={mirror.value}
            disabled={mirror.busy}
            placeholder={t('mobileComponentMirrorBasePlaceholder')}
            autoCapitalize="off"
            autoCorrect="off"
            spellCheck={false}
            onChange={(event) => mirror.setValue(event.target.value)}
            onKeyDown={(event) => {
              if (event.key === 'Enter') void mirror.save()
            }}
          />
        }
        action={
          <Button variant="outline" loading={mirror.saving} disabled={mirror.busy} onClick={() => void mirror.save()}>
            {t('componentsManualPathSave')}
          </Button>
        }
      />
    </Card>
  )
}

export function ComponentsPage({ components, mirror, stale }: { components: readonly ComponentController[]; mirror: ComponentMirror; stale: boolean }) {
  return (
    <div className="flex w-full flex-col gap-3">
      {components.map((component) => (
        <ComponentCard key={component.kind} component={component} stale={stale} />
      ))}
      <MirrorCard mirror={mirror} />
    </div>
  )
}
