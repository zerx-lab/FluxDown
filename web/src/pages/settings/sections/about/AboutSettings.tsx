// 关于（GPUI `crates/settings/src/sections/about.rs`）：版本、软件更新、官网与捐赠链接、开源署名。
// 更新由 agent 驱动（后台检查 / 下载 / 校验），
// 这里按 `snapshot.update` 展示状态，并提供「更新并重启」、取消下载、手动升级入口（Docker / NAS 为页内说明）。

import { useState } from 'react'
import { useI18n, useT } from '../../../../i18n'
import { copyText } from '../../../../lib/copy'
import { diagnosticText } from '../../../../lib/diagnosticInfo'
import { rpc, useRpcSelector } from '../../../../lib/rpc'
import type { ReleaseNoteDto } from '../../../../lib/rpc'
import { Button, Dialog, toast } from '../../../../ui'
import { rpcErrorText } from '../../../../lib/rpcErrorText'
import { localizedReleaseBody, releaseDate, releaseNoteBlocks, stripVersionHeading } from '../../../../lib/releaseNotes'
import { useUpdateStatus } from '../../../../lib/update'
import { canCancel, canInstall, manualLine, manualUrl, statusLine, updateLineText } from '../../../../lib/updateView'
import { PrefDropdownRow, PrefSwitchRow, SettingsPage, SettingsRow, SettingsSection, useSettingsReadOnly, usePrefBoolean, usePrefString } from '../../kit'

const DONATE = 'https://fluxdown.com/sponsor'
const WEBSITE = 'https://fluxdown.com'
/** 服务端资产随统一的 `vX.Y.Z` release 发布（更早版本在 `server-v*` release）。 */
const SERVER_RELEASES = 'https://github.com/zerx-lab/FluxDown/releases'
/** 对端国家：DB-IP lite 地理库（CC BY 4.0 署名）与国旗图标（flag-icons，MIT）。 */
const DB_IP = 'https://db-ip.com'
const FLAG_ICONS = 'https://github.com/lipis/flag-icons'

function openUrl(url: string) {
  window.open(url, '_blank', 'noopener,noreferrer')
}

function LinkButtons({ links }: { links: readonly { label: string; url: string }[] }) {
  return (
    <div className="flex flex-wrap gap-2">
      {links.map((link) => (
        <Button key={link.url} onClick={() => openUrl(link.url)}>
          {link.label}
        </Button>
      ))}
    </div>
  )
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

function UpdateRow() {
  const t = useT()
  const { locale } = useI18n()
  const disabled = useSettingsReadOnly()
  const channel = usePrefString('general.update_channel', 'stable')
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
  // 「检查中」由检查按钮的 loading 承担，状态行不再重复显示。
  const lines = status ? [checking ? null : statusLine(status), manualLine(status)].flatMap((line) => (line ? [updateLineText(t, line)] : [])) : []
  const url = status ? manualUrl(status) : null
  const notes = status?.notes ?? []

  return (
    <>
      <SettingsRow title={t('checkUpdate')} description={t('checkUpdateDesc')}>
        <div className="flex flex-col gap-1.5 desktop:items-end">
          {lines.map((line) => (
            <span key={line} className="text-xs text-muted-foreground desktop:text-right">
              {line}
            </span>
          ))}
          <div className="flex flex-wrap items-center gap-2 desktop:justify-end">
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
      </SettingsRow>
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

export function AboutSettings() {
  const t = useT()
  const { locale } = useI18n()
  const hello = useRpcSelector((state) => state.hello)
  const version = hello?.serviceVersion ?? ''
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
        <SettingsRow title={t('currentVersion')}>
          <div className="flex flex-wrap items-center gap-2 desktop:justify-end">
            <span className="text-sm tabular text-foreground">{version ? `v${version}` : '—'}</span>
            <Button
              onClick={() => {
                copyText(diagnosticText({ serviceVersion: version, protocolVersion: hello?.protocolVersion ?? null, status: update, locale, userAgent: navigator.userAgent }))
                toast.success(t('diagnosticInfoCopied'))
              }}
            >
              {t('copyDiagnosticInfo')}
            </Button>
          </div>
        </SettingsRow>
        <UpdateRow />
      </SettingsSection>
      <SettingsSection title={t('setSecUpdates')}>
        <PrefDropdownRow
          prefKey="general.update_channel"
          fallback="stable"
          name="UpdateChannel"
          options={[
            { value: 'stable', label: t('updateChannelStable') },
            { value: 'frontier', label: t('updateChannelFrontier') },
          ]}
        />
        <PrefSwitchRow prefKey="general.auto_check_update" fallback name="AutoCheckUpdate" />
        {silentSupported && autoCheck ? <PrefSwitchRow prefKey="general.silent_auto_update" fallback={false} name="SilentAutoUpdate" /> : null}
      </SettingsSection>
      <SettingsSection>
        <SettingsRow title={t('setOfficialWebsite')}>
          <LinkButtons links={[{ label: t('setOpen'), url: WEBSITE }]} />
        </SettingsRow>
        <SettingsRow title={t('setDonateTitle')}>
          <LinkButtons links={[{ label: t('setOpen'), url: DONATE }]} />
        </SettingsRow>
        <SettingsRow title={t('webServerReleases')}>
          <LinkButtons links={[{ label: 'GitHub', url: SERVER_RELEASES }]} />
        </SettingsRow>
        <SettingsRow title="IP Geolocation by DB-IP">
          <LinkButtons links={[{ label: 'db-ip.com', url: DB_IP }]} />
        </SettingsRow>
        <SettingsRow title="flag-icons (MIT)">
          <LinkButtons links={[{ label: 'GitHub', url: FLAG_ICONS }]} />
        </SettingsRow>
      </SettingsSection>
    </SettingsPage>
  )
}
