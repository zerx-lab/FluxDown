import type { RssFeedCandidate, RssItemDto, RssSourceDto, RssValidateRequest, RssValidateResponse, SubscriptionFolder } from '../../lib/rpc/protocol'
import { BUILTIN_PROVIDER_ID, FOLDER_PROVIDER_ID, FTP_PROVIDER_ID, SFTP_PROVIDER_ID, isDirectoryProvider, isRemoteProvider, normalizeProviderId, remoteLabel, remoteProvider } from './provider'

export interface AddressForm {
  providerId: string
  providerConfig: string
  url: string
  folderId: string
  watch: boolean
  recursive: boolean
  allowBt: boolean
  auth: 'anonymous' | 'stored' | 'account'
  username: string
  password: string
  credentialRef: string
  cookies: string
  userAgent: string
  proxyUrl: string
}

export function directoryConfig(source: Pick<RssSourceDto, 'providerConfig' | 'providerId'> | null) {
  if (!source || !isDirectoryProvider(source.providerId)) return null
  try {
    const value = JSON.parse(source.providerConfig)
    return {
      watch: value?.watch === true,
      recursive: value?.recursive === true,
      allowBt: value?.allowBt === true,
      credentialRef: typeof value?.credentialRef === 'string' ? value.credentialRef : '',
    }
  } catch {
    return null
  }
}

type SavedAddress = Pick<RssSourceDto, 'sourceId' | 'providerId' | 'providerConfig' | 'url'>
  & Partial<Pick<RssSourceDto, 'cookies' | 'userAgent' | 'proxyUrl'>>

export function addressForm(source: SavedAddress | null): AddressForm {
  const id = normalizeProviderId(source?.providerId ?? '')
  const directory = isDirectoryProvider(id)
  const config = directoryConfig(source)
  const credentialRef = isRemoteProvider(id) ? config?.credentialRef ?? '' : ''
  return {
    providerId: directory ? BUILTIN_PROVIDER_ID : id,
    providerConfig: directory ? '' : source?.providerConfig ?? '',
    url: id === FOLDER_PROVIDER_ID ? '' : source?.url ?? '',
    folderId: id === FOLDER_PROVIDER_ID ? source?.url.match(/^folder:\/\/([^/]+)$/)?.[1] ?? '' : '',
    watch: config?.watch ?? true,
    recursive: config?.recursive ?? false,
    allowBt: config?.allowBt ?? false,
    auth: credentialRef ? 'stored' : id === SFTP_PROVIDER_ID ? 'account' : 'anonymous',
    username: '', password: '', credentialRef,
    cookies: source?.cookies ?? '',
    userAgent: source?.userAgent ?? '',
    proxyUrl: source?.proxyUrl ?? '',
  }
}

/** Only local directories support change notifications. */
function canWatch(path: string) {
  return !/^(?:\\\\|\/\/|smb:\/\/|\/mnt\/)/i.test(path)
}

export interface SourceAddress {
  providerId: string
  providerConfig: string
  url: string
  folder: SubscriptionFolder | null
  watchable: boolean
  label: string
}

/** Path recognition never consults a filesystem. Even a pasted grant URL is not a selection. */
export function sourceAddress(form: AddressForm, grants: readonly SubscriptionFolder[], remoteDirectories = false): SourceAddress | null {
  const url = form.url.trim()
  const builtin = form.providerId === BUILTIN_PROVIDER_ID
  if (builtin && form.folderId) {
    if (!remoteDirectories) return null
    const folder = grants.find((entry) => entry.id === form.folderId && entry.saveDir.trim() !== '')
    if (!folder) return null
    const watchable = canWatch(folder.path)
    return { providerId: FOLDER_PROVIDER_ID, providerConfig: '', url: `folder://${folder.id}`, folder, watchable,
      label: watchable ? 'rssSourceFolder' : 'rssSourceShare' }
  }
  if (!url || /^(?:[\\/]|[a-z]:[\\/]|(?:folder|file|smb):)/i.test(url)) return null
  const remote = remoteProvider(url)
  if (builtin && remote && !remoteDirectories) return null
  if (remote || builtin) {
    if (!/^(?:https?|ftps?|sftp|davs?):\/\/[^/\\]/i.test(url) || /[\r\n\t\\]/.test(url)) return null
    try {
      const parsed = new URL(url)
      if (remote) {
        const authority = url.slice(url.indexOf('://') + 3).split('/', 1)[0]
        if (!authority || /[@%]/.test(authority) || authority.endsWith(':') || !parsed.hostname || parsed.port === '0' || /[?#]/.test(url)) return null
        // URL normalizes dot segments, so check the original path before storing credentials.
        for (const part of url.slice(url.indexOf('://') + 3 + authority.length).split('/')) {
          const decoded = decodeURIComponent(part)
          if (decoded === '.' || decoded === '..' || /[\\/\p{Cc}]/u.test(decoded)) return null
        }
      }
    } catch {
      return null
    }
  }
  const providerId = builtin && remote ? remote : form.providerId
  const label = !builtin ? 'rssSourcePlugin' : remote ? remoteLabel(remote, url) : 'rssSourceFeed'
  return { providerId, providerConfig: builtin ? '' : form.providerConfig.trim(), url, folder: null, watchable: false, label }
}

function httpOrigin(url: string) {
  if (!/^https?:\/\/[^/\\]/i.test(url.trim()) || /[\r\n\t\\]/.test(url)) return null
  try {
    const parsed = new URL(url)
    return parsed.username || parsed.password ? null : parsed.origin
  } catch {
    return null
  }
}

/** Never restore credentials from the original source when the user changes back. */
export function addressChange(form: AddressForm, url: string, folderId = '', sameOrigin = true): Partial<AddressForm> {
  const origin = httpOrigin(form.url)
  const clear = !sameOrigin || (origin ? origin !== httpOrigin(url) : form.providerId === BUILTIN_PROVIDER_ID || !!httpOrigin(url))
  return {
    url, folderId, username: '', password: '', credentialRef: '', auth: remoteProvider(url.trim()) === SFTP_PROVIDER_ID ? 'account' : 'anonymous',
    allowBt: false, recursive: false,
    ...(clear && { cookies: '', providerConfig: '' }),
  }
}

export function providerChange(form: AddressForm, providerId: string): Partial<AddressForm> {
  return {
    ...addressChange(form, httpOrigin(form.url) ? form.url : '', '', false),
    providerId, userAgent: '',
  }
}

export interface FeedChoice {
  page: string
  candidates: RssFeedCandidate[]
  selected?: RssFeedCandidate
}

/** The engine drops cookies on cross-origin candidate previews. Never persist untested cookies. */
export function candidateBlocksCookies(feeds: FeedChoice | null, url: string) {
  if (!feeds?.selected) return false
  const origin = httpOrigin(feeds.page)
  return !feeds.selected.sameOrigin || !origin || origin !== httpOrigin(url)
}

export function feedPreview(response: RssValidateResponse, page: string) {
  if (response.error || response.finding) return { kind: 'failure', finding: response.finding } as const
  if (response.candidates?.length) {
    if (!response.candidates.every(({ url }) => httpOrigin(url))) return { kind: 'failure', finding: undefined } as const
    return { kind: 'choose', choice: { page, candidates: response.candidates } } as const
  }
  if (!httpOrigin(response.url)) return { kind: 'failure', finding: undefined } as const
  return { kind: 'validated', url: response.url } as const
}

/** Web may retain or narrow a saved folder grant, never extend it to another source. */
export function canRecurse(source: SavedAddress | null, address: SourceAddress): boolean {
  return isRemoteProvider(address.providerId)
    || (!!address.folder && sameSource(source, address) && directoryConfig(source)?.recursive === true)
}

/** Only a bound reference may enter a validation request or a saved source. */
export function validationRequest(
  form: AddressForm, address: SourceAddress, source: SavedAddress | null, credentialRef = form.credentialRef,
  feeds: FeedChoice | null = null,
): RssValidateRequest {
  const { providerId, url } = address
  const directory = isDirectoryProvider(providerId)
  const providerConfig = directory ? JSON.stringify({
    ...((address.folder || providerId === FTP_PROVIDER_ID) && {
      allowBt: !!address.folder && form.allowBt, watch: address.watchable && form.watch,
    }),
    recursive: form.recursive && canRecurse(source, address),
    ...(isRemoteProvider(providerId) && form.auth !== 'anonymous' && credentialRef ? { credentialRef } : {}),
  }) : address.providerConfig
  return {
    ...(source && { sourceId: source.sourceId }),
    ...(providerId === BUILTIN_PROVIDER_ID && { discover: true, discoveryPage: feeds?.page }),
    url, providerId, providerConfig,
    cookies: directory || candidateBlocksCookies(feeds, url) ? '' : form.cookies.trim(),
    userAgent: directory ? '' : form.userAgent.trim(),
    proxyUrl: directory ? '' : form.proxyUrl.trim(),
  }
}

/** Report only repeats visible in this source or the current preview, not inferred download counts. */
export function repeatCount(preview: readonly Pick<RssItemDto, 'guid'>[], cached: readonly Pick<RssItemDto, 'guid'>[]) {
  const known = new Set(cached.map((item) => item.guid))
  let repeats = 0
  for (const item of preview) {
    if (known.has(item.guid)) repeats++
    else known.add(item.guid)
  }
  return repeats
}

/** Mirrors runtime_reset_on_update: only directory configuration is independent of feed identity. */
export function sameSource(source: Pick<RssSourceDto, 'providerId' | 'providerConfig' | 'url'> | null, address: SourceAddress | null): boolean {
  return !!source && !!address && normalizeProviderId(source.providerId) === address.providerId && source.url.trim() === address.url
    && (isDirectoryProvider(address.providerId) || source.providerConfig.trim() === address.providerConfig)
}
