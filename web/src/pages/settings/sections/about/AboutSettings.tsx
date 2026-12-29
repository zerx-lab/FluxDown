// 关于（GPUI `crates/settings/src/sections/about.rs`）：版本卡片、更新、官网 / 捐赠 / 开源许可 / 协议版本。
// 更新由 agent 驱动（后台检查 / 下载 / 校验），
// 这里按 `snapshot.update` 展示状态，并提供「更新并重启」、取消下载、手动升级入口（Docker / NAS 为页内说明）。
// 「推荐软件」只推荐桌面应用，Web 不显示。

import { useState } from 'react'
import { useI18n, useT } from '../../../../i18n'
import { copyText } from '../../../../lib/copy'
import { diagnosticText } from '../../../../lib/diagnosticInfo'
import { rpc, useRpcSelector } from '../../../../lib/rpc'
import type { ReleaseNoteDto } from '../../../../lib/rpc'
import { Button, Dialog, SegmentedTabs, toast } from '../../../../ui'
import { rpcErrorText } from '../../../../lib/rpcErrorText'
import { localizedReleaseBody, releaseDate, releaseNoteBlocks, stripVersionHeading } from '../../../../lib/releaseNotes'
import { prefSyncKey } from '../../../../lib/settingsCatalog'
import { useUpdateStatus } from '../../../../lib/update'
import { canCancel, canInstall, downloadPercent, manualLine, manualUrl, pausedLine, statusLine, updateLineText } from '../../../../lib/updateView'
import {
  PrefSwitchRow,
  SettingsCustomRow,
  SettingsKids,
  SettingsLinkRow,
  SettingsPage,
  SettingsRow,
  SettingsSection,
  setPref,
  settingText,
  useSettingsReadOnly,
  usePrefBoolean,
  usePrefString,
} from '../../kit'

const DONATE = 'https://fluxdown.com/sponsor'
const WEBSITE = 'https://fluxdown.com'
/** 服务端资产随统一的 `vX.Y.Z` release 发布（更早版本在 `server-v*` release）。 */
const SERVER_RELEASES = 'https://github.com/zerx-lab/FluxDown/releases'
/** 对端国家：DB-IP lite 地理库（CC BY 4.0 署名）与国旗图标（flag-icons，MIT）。 */
const OPEN_SOURCE = [
  { name: 'IP Geolocation by DB-IP', label: 'db-ip.com', url: 'https://db-ip.com' },
  { name: 'flag-icons (MIT)', label: 'GitHub', url: 'https://github.com/lipis/flag-icons' },
] as const

function openUrl(url: string) {
  window.open(url, '_blank', 'noopener,noreferrer')
}

/** 一个版本的更新说明：标题统一为「v版本 + 发布日期」，正文按界面语言取段并去掉重复的版本标题。 */
function ReleaseNote({ note, locale, divided }: { note: ReleaseNoteDto; locale: string; divided: boolean }) {
  const date = releaseDate(note.publishedAt)
  const blocks = releaseNoteBlocks(stripVersionHeading(localizedReleaseBody(note.body, locale), note.version))
  return (
    <div className={divided ? 'flex flex-col gap-2 border-t border-border pt-4' : 'flex flex-col gap-2'}>
      <div className="flex items-baseline gap-2">
        <span className="text-sm font-semibold text-foreground">v{note.version}</span>
        {date ? <span className="text-xs tabular text-muted-foreground">{date}</span> : null}
      </div>
      <div className="flex flex-col gap-2 break-words text-xs leading-relaxed text-foreground">
        {blocks.map((block, index) => {
          switch (block.kind) {
            case 'heading':
              return (
                <div key={index} className="pt-1 font-medium">
                  {block.text}
                </div>
              )
            case 'list':
              return (
                <ul key={index} className="flex list-disc flex-col gap-1 pl-5 marker:text-muted-foreground">
                  {block.items.map((item, itemIndex) => (
                    <li key={itemIndex} style={item.depth > 0 ? { marginLeft: `${item.depth * 1.25}rem` } : undefined}>
                      {item.text}
                    </li>
                  ))}
                </ul>
              )
            case 'paragraph':
              return (
                <p key={index} className="whitespace-pre-line">
                  {block.lines.join('\n')}
                </p>
              )
          }
        })}
      </div>
    </div>
  )
}

/** 版本卡片：图标、版本与更新状态，右侧操作按钮；下方是计费网络暂停或手动升级说明，以及下载进度。 */
function VersionRow() {
  const t = useT()
  const { locale } = useI18n()
  const disabled = useSettingsReadOnly()
  const channel = usePrefString('general.update_channel', 'stable')
  const hello = useRpcSelector((state) => state.hello)
  const version = hello?.serviceVersion ?? ''
  const status = useUpdateStatus()
  const [busy, setBusy] = useState<'check' | 'install' | 'cancel' | null>(null)
  const [notesOpen, setNotesOpen] = useState(false)

  const run = async (kind: 'check' | 'install' | 'cancel', action: () => Promise<unknown>) => {
    if (busy) return
    setBusy(kind)
    try {
      // 结果经 `updateChanged` 事件进入快照，这里只负责报错。
      await action()
    } catch (error) {
      toast.error(rpcErrorText(error, t))
    } finally {
      setBusy(null)
    }
  }

  const checking = busy === 'check' || status?.phase === 'checking'
  // 「检查中」由检查按钮的 loading 承担，状态文字不再重复显示。
  const line = status && !checking ? statusLine(status) : null
  // 计费网络暂停只出现在可一键更新的版本上，与手动升级说明不会同时出现，共用一行。
  const note = status ? (pausedLine(status) ?? manualLine(status)) : null
  const percent = status?.phase === 'downloading' ? downloadPercent(status) : null
  const url = status ? manualUrl(status) : null
  const notes = status?.notes ?? []
  const current = version ? `v${version}` : '—'

  return (
    <>
      <SettingsCustomRow>
        <div className="flex w-full flex-wrap items-center gap-3">
          <img src="/favicon.svg" alt="" className="size-10 shrink-0" draggable={false} />
          <div className="flex min-w-[160px] flex-1 flex-col gap-0.5">
            <div className="text-sm font-semibold text-foreground">FluxDown</div>
            <div role="status" className="text-xs tabular text-muted-foreground">
              {line ? `${current} · ${updateLineText(t, line)}` : current}
            </div>
          </div>
          <div className="flex flex-wrap items-center justify-end gap-2">
            <Button
              variant="ghost"
              onClick={() => {
                copyText(diagnosticText({ serviceVersion: version, protocolVersion: hello?.protocolVersion ?? null, status, locale, userAgent: navigator.userAgent }))
                toast.success(t('diagnosticInfoCopied'))
              }}
            >
              {t('copyDiagnosticInfo')}
            </Button>
            {notes.length > 0 ? (
              <Button variant="ghost" onClick={() => setNotesOpen(true)}>
                {t('viewReleaseNotes')}
              </Button>
            ) : null}
            {status && canCancel(status) ? (
              <Button loading={busy === 'cancel'} disabled={disabled || busy !== null} onClick={() => void run('cancel', () => rpc.agent.update.cancel())}>
                {t('cancel')}
              </Button>
            ) : null}
            {status && canInstall(status) ? (
              <Button variant="primary" loading={busy === 'install'} disabled={disabled || busy !== null} onClick={() => void run('install', () => rpc.agent.update.install())}>
                {t('updateRestartNow')}
              </Button>
            ) : null}
            {url ? (
              <Button variant="primary" onClick={() => openUrl(url)}>
                {t('updateFailedOpenSite')}
              </Button>
            ) : null}
            <Button
              loading={checking}
              disabled={disabled || checking}
              onClick={() => void run('check', () => rpc.agent.update.check({ channel: channel === 'frontier' ? 'frontier' : 'stable' }))}
            >
              {t('checkUpdate')}
            </Button>
          </div>
        </div>
        {note ? <p className="pt-2 text-xs text-muted-foreground">{updateLineText(t, note)}</p> : null}
        {percent === null ? null : (
          <div role="progressbar" aria-valuemin={0} aria-valuemax={100} aria-valuenow={percent} className="mt-2 h-1 w-full overflow-hidden rounded-sm bg-nav-hover">
            <div className="h-full rounded-sm bg-primary transition-[width]" style={{ width: `${percent}%` }} />
          </div>
        )}
      </SettingsCustomRow>
      {/* 更新日志放进对话框滚动阅读（GPUI 为独立更新窗口），不在关于页里展开长列表。 */}
      <Dialog open={notesOpen && notes.length > 0} onOpenChange={setNotesOpen} title={t('viewReleaseNotes')} size="lg">
        <div className="flex flex-col gap-4 pb-2">
          {notes.slice(0, 10).map((note, index) => (
            <ReleaseNote key={note.version} note={note} locale={locale} divided={index > 0} />
          ))}
        </div>
      </Dialog>
    </>
  )
}

function UpdateChannelRow() {
  const t = useT()
  const text = settingText(t, 'UpdateChannel')
  const value = usePrefString('general.update_channel', 'stable')
  return (
    <SettingsRow {...text} syncKey={prefSyncKey('general.update_channel')}>
      <SegmentedTabs
        aria-label={text.title}
        value={value}
        items={[
          { value: 'stable', label: t('updateChannelStable') },
          { value: 'frontier', label: t('updateChannelFrontier') },
        ]}
        onValueChange={(next) => setPref('general.update_channel', next)}
      />
    </SettingsRow>
  )
}

/** 第三方数据 / 素材署名：专有名词署名行，按原文显示。 */
function OpenSourceRow() {
  const t = useT()
  const [open, setOpen] = useState(false)
  return (
    <>
      <SettingsLinkRow title={t('setMobileOpenSource')} onOpen={() => setOpen(true)} />
      <Dialog open={open} onOpenChange={setOpen} title={t('setMobileOpenSource')}>
        <div className="flex flex-col gap-2 pb-2">
          {OPEN_SOURCE.map((source) => (
            <div key={source.url} className="flex items-center justify-between gap-3">
              <span className="min-w-0 text-sm text-foreground">{source.name}</span>
              <Button className="shrink-0" onClick={() => openUrl(source.url)}>
                {source.label}
              </Button>
            </div>
          ))}
        </div>
      </Dialog>
    </>
  )
}

export function AboutSettings() {
  const t = useT()
  const hello = useRpcSelector((state) => state.hello)
  const update = useUpdateStatus()
  const autoCheck = usePrefBoolean('general.auto_check_update', true)
  const silentSupported = update != null && (
    update.installKind === 'windowsSetup'
    || update.installKind === 'windowsPortable'
    || update.installKind === 'macosApp'
    || update.installKind === 'linuxAppImage'
    || update.installKind === 'linuxPortable'
  )

  return (
    <SettingsPage title={t('setPageAbout')}>
      <SettingsSection>
        <VersionRow />
      </SettingsSection>
      <SettingsSection title={t('setSecUpdates')}>
        <UpdateChannelRow />
        <SettingsKids open={silentSupported && autoCheck} row={<PrefSwitchRow prefKey="general.auto_check_update" fallback name="AutoCheckUpdate" />}>
          <PrefSwitchRow prefKey="general.silent_auto_update" fallback={false} name="SilentAutoUpdate" />
        </SettingsKids>
      </SettingsSection>
      <SettingsSection>
        <SettingsLinkRow title={t('setOfficialWebsite')} href={WEBSITE} />
        <SettingsLinkRow title={t('setDonateTitle')} href={DONATE} />
        <SettingsLinkRow title={t('webServerReleases')} value="GitHub" href={SERVER_RELEASES} />
        <OpenSourceRow />
        <SettingsRow title={t('setProtocolVersionLabel')} compact>
          <span className="text-xs tabular text-muted-foreground">{hello?.protocolVersion ?? '—'}</span>
        </SettingsRow>
      </SettingsSection>
    </SettingsPage>
  )
}
