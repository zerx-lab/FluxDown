import { useT } from '../../i18n'
import { copyText } from '../../lib/copy'
import type { SubscriptionFolder } from '../../lib/rpc'
import { Button, FieldHint, FormField, FormRow, Input, InputWithAction, Select, toast } from '../../ui'
import { PathText } from '../../ui/PathText'
import { BUILTIN_PROVIDER_ID, FTP_PROVIDER_ID, SFTP_PROVIDER_ID, isRemoteProvider, remoteProvider } from './provider'
import { changeAccount, type PendingHost } from './remoteDraft'
import type { ProviderChoice } from './provider'
import { addressChange, providerChange, type AddressForm, type FeedChoice, type SourceAddress } from './sourceAddress'

interface AddressProps {
  form: AddressForm
  address: SourceAddress | null
  choices: readonly ProviderChoice[]
  folders: readonly SubscriptionFolder[] | null
  foldersFailed: boolean
  refreshFolders: () => void
  existing: boolean
  saving: boolean
  validating: boolean
  retry: boolean
  feeds: FeedChoice | null
  patch: (changes: Partial<AddressForm>) => void
  pending: PendingHost | null
  remoteDirectories: boolean
  validate: (pending?: PendingHost) => void
}

export function SourceAddressFields({ form, address, choices, folders, foldersFailed, refreshFolders,
  existing, saving, validating, retry, feeds, patch, pending, remoteDirectories, validate }: AddressProps) {
  const t = useT()
  const builtin = form.providerId === BUILTIN_PROVIDER_ID
  const currentChoice = choices.find((choice) => choice.id === form.providerId)
  const pluginUnavailable = currentChoice?.kind === 'missing'
  const busy = saving || validating
  const ftp = address?.providerId === FTP_PROVIDER_ID
  const remote = !!address && isRemoteProvider(address.providerId)
  const sftp = address?.providerId === SFTP_PROVIDER_ID
  const label = !builtin ? 'rssProviderUrlLabel' : remoteDirectories ? 'rssSourceAddress' : 'rssUrlLabel'
  const hint = !builtin ? 'rssSourcePlugin'
    : !remoteDirectories ? address?.label ?? (form.url.trim() ? 'webChangeUrlErrInvalidUrl' : 'rssUrlHint')
    : form.folderId && !address ? 'rssFolderUnavailable'
    : !form.url.trim() && !form.folderId ? 'rssRemoteSourceHint'
    : address?.label ?? (remoteProvider(form.url.trim()) ? 'rssRemoteUrlInvalid' : 'rssSourceInvalid')
  const preview = (
    <Button variant="outline" loading={validating} disabled={busy || !address || pluginUnavailable || (!!feeds && !feeds.selected)} onClick={() => validate()}>
      {t(remote ? 'rssRemoteTest' : retry ? 'rssEmptyRetry' : 'rssSourcePreview')}
    </Button>
  )
  return (
    <>
      {choices.length > 1 && (
        <FormField label={t('rssProviderLabel')} hint={pluginUnavailable ? t('rssProviderUnavailable', { id: form.providerId }) : builtin ? undefined : t('rssProviderPluginHint')}>
          <Select value={form.providerId} disabled={saving}
            options={choices.map(({ id, name, kind }) => ({ value: id, label: kind === 'builtin' ? t('rssSourceAuto') : name || id }))}
            onValueChange={(providerId) => patch(providerChange(feeds ? { ...form, url: feeds.page } : form, providerId))} />
        </FormField>
      )}
      <FormField label={t(label)} hint={t(hint)}>
        <InputWithAction input={remoteDirectories && form.folderId ? (
          <div className="flex min-w-0 flex-1 items-center gap-1">
            {address?.folder && <PathText className="flex-1 text-sm" path={address.folder.path} />}
            <Button variant="ghost" disabled={busy} onClick={() => patch(addressChange(form, ''))}>{t('rssChangeAddress')}</Button>
          </div>
        ) : (
          <Input value={form.url} aria-label={t(label)}
            autoCapitalize="off" autoCorrect="off" spellCheck={false} autoFocus={!existing} disabled={saving}
            onChange={(event) => patch(addressChange(form, event.target.value))} />
        )} action={preview} />
      </FormField>
      {builtin && foldersFailed && (
        <div>
          <FieldHint>{t('rssFoldersFailed')}</FieldHint>
          <Button variant="ghost" disabled={busy} onClick={refreshFolders}>{t('rssEmptyRetry')}</Button>
        </div>
      )}
      {builtin && remoteDirectories && (!form.url.trim() || !address) && (
        <details className="min-w-0 text-xs text-muted-foreground" open={!!form.folderId && !address}>
          <summary className="cursor-pointer text-primary">{t('rssFolderAuthorized')}</summary>
          <div className="mt-1 flex max-h-40 flex-col gap-1 overflow-y-auto">
            {folders?.map(({ id, path, saveDir }) => (
              <button key={id} type="button" disabled={busy || !saveDir.trim()} aria-pressed={form.folderId === id}
                className="min-w-0 rounded px-2 py-1 text-left hover:bg-accent aria-pressed:bg-accent"
                onClick={() => patch(addressChange(form, '', id))}>
                <PathText path={path} className="font-medium text-foreground" />
                <PathText path={saveDir} />
              </button>
            ))}
          </div>
          {!folders?.length && <FieldHint>{t('rssFolderUnavailable')}</FieldHint>}
          <Button variant="ghost" disabled={busy} onClick={refreshFolders}>
            {t('rssFoldersRefresh')}
          </Button>
        </details>
      )}
      {address?.folder && <FieldHint>{t('rssFolderReadOnly')}</FieldHint>}
      {remote && (
        <>
          <FieldHint>{t('rssRemoteTestHint')}</FieldHint>
          <FormField label={t(ftp ? 'rssFtpAuth' : 'rssRemoteAuth')} hint={t(ftp ? 'rssFtpAuthHint' : 'rssRemoteAuthHint')}>
            <Select<AddressForm['auth']> value={form.auth} disabled={busy}
              options={[
                ...(form.credentialRef ? [{ value: 'stored' as const, label: t('rssFtpStored') }] : []),
                ...(!sftp ? [{ value: 'anonymous' as const, label: t('rssFtpAnonymous') }] : []),
                { value: 'account', label: t('rssFtpAccount') },
              ]}
              onValueChange={(auth) => patch({ auth, username: '', password: '', credentialRef: '', recursive: false })} />
          </FormField>
          {form.auth === 'account' && (
            <FormRow>
              <FormField label={t('rssFtpUsername')}>
                <Input disabled={busy} autoComplete="off" autoCapitalize="off" spellCheck={false} value={form.username}
                  onChange={(e) => patch(changeAccount(e.target.value))} />
              </FormField>
              <FormField label={t('rssFtpPassword')}>
                <Input disabled={busy} type="password" autoComplete="new-password" value={form.password} onChange={(e) => patch({ password: e.target.value })} />
              </FormField>
            </FormRow>
          )}
        </>
      )}
      {pending && sftp && (
        <section role="alert" className="min-w-0 space-y-2 rounded border border-hairline p-3 text-sm">
          <strong className={pending.previousFingerprint ? 'text-destructive' : undefined}>
            {t(pending.previousFingerprint ? 'rssSftpChangedKey' : 'rssSftpFirstKey')}
          </strong>
          <dl className="grid min-w-0 grid-cols-[minmax(0,2fr)_minmax(0,3fr)] gap-1 text-xs">
            {[
              ['rssSftpHost', pending.host], ['rssSftpPort', String(pending.port)], ['rssSftpAlgorithm', pending.algorithm],
              ['rssSftpPreviousFingerprint', pending.previousFingerprint], ['rssSftpFingerprint', pending.fingerprint],
            ].map(([label, value]) => label && value && (
              <div key={label} className="contents">
                <dt className="wrap-anywhere text-muted-foreground">{t(label)}</dt>
                <dd dir="ltr" className="min-w-0 select-text break-all whitespace-pre-wrap font-mono">
                  <bdi>{value}</bdi>
                  {(label === 'rssSftpPreviousFingerprint' || label === 'rssSftpFingerprint') && (
                    <Button variant="ghost" className="block max-w-full whitespace-normal font-sans"
                      aria-label={`${t('rssSftpCopy')} · ${t(label)}`} onClick={async () => {
                        if (await copyText(value)) toast.key('assistantCopied', 'success')
                        else toast.key('copyFileFailed', 'error')
                      }}>{t('rssSftpCopy')}</Button>
                  )}
                </dd>
              </div>
            ))}
          </dl>
          <FieldHint>{t('rssSftpPendingHint')}</FieldHint>
          <div className="flex flex-wrap gap-2">
            <Button variant="outline" className="h-auto min-h-control max-w-full whitespace-normal" disabled={busy}
              onClick={() => validate(pending)}>{t('rssSftpConfirm')}</Button>
            <Button variant="ghost" disabled={busy} onClick={() => patch({})}>{t('cancel')}</Button>
          </div>
        </section>
      )}
      {(remote || address?.folder) && <FieldHint>{t('rssSourceLocalOnly')}</FieldHint>}
      {!builtin && (
        <FormField label={t('rssProviderConfigLabel')} hint={t('rssProviderConfigHint')}>
          <Input disabled={busy} value={form.providerConfig} autoCapitalize="off" autoCorrect="off" spellCheck={false}
            onChange={(e) => patch({ providerConfig: e.target.value })} />
        </FormField>
      )}
    </>
  )
}
