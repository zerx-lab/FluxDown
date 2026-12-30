import { describe, expect, test } from 'bun:test'
import {
  addressChange, addressForm, candidateBlocksCookies, canRecurse, feedPreview, providerChange, repeatCount, sameSource, sourceAddress, validationRequest,
} from './sourceAddress'
import type { AddressForm } from './sourceAddress'

const folder = {
  id: '1599d773-e387-44db-ba54-34af18fc1400',
  path: String.raw`\\nas\共享  目录\输入`,
  saveDir: String.raw`D:\保存  目录\输出`,
}

function resolve(changes: Partial<AddressForm>) {
  const form = { ...addressForm(null), ...changes }
  const address = sourceAddress(form, [folder], true)
  if (!address) throw new Error('Expected a supported source')
  return { address, request: validationRequest(form, address, null) }
}

describe('subscription addresses', () => {
  test('repeat feedback counts known GUIDs and repeats within the preview without reducing signed URLs to their paths', () => {
    const stored = { guid: 'https://host/file?key=one' }
    const fresh = { guid: 'https://host/file?key=two' }
    expect(repeatCount([stored, fresh, fresh], [stored])).toBe(2)
    expect(repeatCount([stored, fresh], [])).toBe(0)
  })

  test('only an explicit selection from the current accessible list may reach a folder', () => {
    const form = addressForm(null)
    for (const url of ['/home/资料', 'file:///etc', 'smb://nas/private', 'D:\\Downloads', folder.path, `folder://${folder.id}`, '../other']) {
      expect(sourceAddress({ ...form, url }, [folder], true)).toBeNull()
    }
    form.folderId = folder.id
    expect(sourceAddress(form, [], true)).toBeNull()
    expect(sourceAddress(form, [{ ...folder, saveDir: ' ' }], true)).toBeNull()
    expect(sourceAddress(form, [{ ...folder, id: 'replacement' }], true)).toBeNull()
    const { request, address } = resolve({ folderId: folder.id, allowBt: true, watch: true, cookies: 'secret', proxyUrl: 'private' })
    expect(address.folder?.saveDir).toBe(folder.saveDir)
    expect(address.label).toBe('rssSourceShare')
    expect(request).toEqual({
      providerId: 'fluxdown.folder', url: `folder://${folder.id}`, cookies: '', proxyUrl: '', userAgent: '',
      providerConfig: JSON.stringify({ allowBt: true, watch: false, recursive: false }),
    })
  })

  test('only an existing recursive grant for the same folder can be retained or narrowed', () => {
    const source = { sourceId: 'saved', providerId: 'fluxdown.folder', url: `folder://${folder.id}`, providerConfig: '{"recursive":true}' }
    const form = addressForm(source)
    const { address } = resolve(form)
    expect(canRecurse(source, address)).toBe(true)
    const request = validationRequest(form, address, source)
    expect(request.sourceId).toBe(source.sourceId)
    expect(JSON.parse(request.providerConfig ?? '').recursive).toBe(true)
    const narrowed = validationRequest({ ...form, recursive: false }, address, source)
    expect(JSON.parse(narrowed.providerConfig ?? '').recursive).toBe(false)
    for (const other of [null, { ...source, url: 'folder://other' }, { ...source, providerId: 'fluxdown.ftp' },
      { ...source, providerConfig: '{}' }, { ...source, providerConfig: '{"recursive":"true"}' }]) {
      expect(canRecurse(other, address)).toBe(false)
      expect(JSON.parse(validationRequest(form, address, other).providerConfig ?? '').recursive).toBe(false)
    }
  })

  test('FTP recursion is opt-in for new sources and survives editing', () => {
    const url = 'ftp://host/files/'
    const { address, request } = resolve({ url, recursive: true })
    expect(request.sourceId).toBeUndefined()
    expect(JSON.parse(request.providerConfig ?? '').recursive).toBe(true)
    const source = { sourceId: 'ftp', providerId: 'fluxdown.ftp', url, providerConfig: '{"recursive":true}' }
    const edited = validationRequest(addressForm(source), address, source)
    expect(edited.sourceId).toBe(source.sourceId)
    expect(JSON.parse(edited.providerConfig ?? '').recursive).toBe(true)
  })

  test('FTP rejects embedded login, malformed locations and unsupported schemes before credential storage', () => {
    const form = addressForm(null)
    for (const url of ['ftp://name:pass@host/files', 'ftp://name@host/', 'ftp://@host/', 'ftp:host', 'ftp:///dir',
      'ftp://host/?token=secret', 'ftp://host/#key', 'ftp://host:70000/', 'ftps://host:0/', 'file://host/', 'https:opaque']) {
      expect(sourceAddress({ ...form, url }, [], true)).toBeNull()
    }
  })

  test('a directory request strips unrelated headers, raw credentials and folder-only switches', () => {
    const url = 'ftp://host:2121/%E8%B5%84%E6%96%99/'
    const secrets = { username: 'private-user', password: 'private-password', credentialRef: 'ref',
      providerConfig: 'private', cookies: 'private', userAgent: 'private', proxyUrl: 'private', allowBt: true, watch: true }
    const { request } = resolve({ ...secrets, url, auth: 'stored' })
    expect(request).toEqual({
      providerId: 'fluxdown.ftp', url, cookies: '', proxyUrl: '', userAgent: '',
      providerConfig: JSON.stringify({ allowBt: false, watch: false, recursive: false, credentialRef: 'ref' }),
    })
    expect(JSON.parse(resolve({ ...secrets, url, auth: 'anonymous' }).request.providerConfig ?? '')).toEqual({ allowBt: false, watch: false, recursive: false })
  })

  test('remote protocols keep the precise directory URL, mode, recursion and bound reference on edit', () => {
    for (const [url, providerId, label] of [
      ['dav://例子.test/资料  集/', 'fluxdown.dav', 'rssSourceDav'],
      ['davs://host:8443/אב/%F0%9F%8C%8D/', 'fluxdown.dav', 'rssSourceDavs'],
      ['sftp://[::1]:2222/大/小/', 'fluxdown.sftp', 'rssSourceSftp'],
      ['ftps://host:21/files/', 'fluxdown.ftps', 'rssSourceFtpsExplicit'],
      ['FTPS://[::1]:990/files/', 'fluxdown.ftps', 'rssSourceFtpsImplicit'],
    ] as const) {
      const source = { sourceId: 'saved', url, providerId, providerConfig: '{"recursive":true,"credentialRef":"bound"}' }
      const form = addressForm(source)
      const { address, request } = resolve(form)
      expect(address.label).toBe(label)
      expect(request).toMatchObject({ url, providerId, providerConfig: source.providerConfig, cookies: '', userAgent: '', proxyUrl: '' })
      expect(request.discover).toBeUndefined()
      const away = { ...form, ...addressChange(form, 'ftp://other/') }
      expect(addressChange(away, url)).toMatchObject({ auth: providerId === 'fluxdown.sftp' ? 'account' : 'anonymous', credentialRef: '', recursive: false })
    }
  })

  test('all directory protocols require an explicit host capability, including FTP', () => {
    for (const scheme of ['ftp', 'dav', 'davs', 'sftp', 'ftps']) {
      const draft = { ...addressForm(null), url: `${scheme}://host/files/` }
      expect(sourceAddress(draft, [])).toBeNull()
      expect(sourceAddress(draft, [], false)).toBeNull()
      expect(sourceAddress(draft, [], true)?.providerId).toBe(`fluxdown.${scheme === 'davs' ? 'dav' : scheme}`)
    }
  })

  test('unsupported hosts reject saved local and shared grants but retain feeds and plugins', () => {
    const saved = addressForm({ sourceId: 'saved', providerId: 'fluxdown.folder', url: `folder://${folder.id}`, providerConfig: '{}' })
    for (const path of ['/home/资料', folder.path]) {
      const grants = [{ ...folder, path }]
      expect(sourceAddress(saved, grants)).toBeNull()
      expect(sourceAddress(saved, grants, false)).toBeNull()
      expect(sourceAddress(saved, grants, true)?.folder?.path).toBe(path)
    }
    const form = addressForm(null)
    expect(sourceAddress({ ...form, url: 'https://host/feed' }, [], false)?.providerId).toBe('rss')
    for (const url of ['channel:science', 'ftp://host/']) {
      expect(sourceAddress({ ...form, providerId: 'plugin', url }, [], false)?.providerId).toBe('plugin')
    }
  })

  test('remote roots reject embedded credentials, ambiguous ports and path escapes before account entry', () => {
    for (const scheme of ['dav', 'davs', 'sftp', 'ftps']) {
      for (const suffix of ['@host/', 'u:p@host/', 'host:65536/', 'host:0/', 'host:/', 'host/?hidden', 'host/#fragment',
        'host/%2E%2e/', 'host/a%5cb/', 'host/a%2Fb/', 'host/../', 'host/line%0A/', 'host/%xx/', '/local']) {
        expect(sourceAddress({ ...addressForm(null), url: `${scheme}://${suffix}` }, [], true)).toBeNull()
      }
    }
  })

  test('feed format belongs to the parser, and an explicit plugin wins over link detection', () => {
    const url = 'https://例子.test/stream?token=a%2Bb'
    expect(resolve({ url, cookies: 'session', providerConfig: 'unused' }).request).toMatchObject({ providerId: 'rss', url, providerConfig: '', cookies: 'session' })
    for (const providerUrl of [url, 'channel:123']) {
      const { request } = resolve({ url: providerUrl, providerId: 'plugin', providerConfig: ' {"id":3} ' })
      expect(request).toMatchObject({ providerId: 'plugin', url: providerUrl, providerConfig: '{"id":3}' })
    }
  })

  test('an unselected list or a failed feed is never a validated empty feed', () => {
    const page = 'https://site.test/news'
    const url = 'https://site.test/feed'
    const candidates = [{ title: 'News', url, sameOrigin: true }, { title: 'News', url: 'https://other.test/rss', sameOrigin: false }]
    const response = { url: page, feedTitle: '', items: [], error: '', candidates }
    expect(feedPreview(response, page)).toEqual({ kind: 'choose', choice: { page, candidates } })
    expect(feedPreview({ ...response, candidates: [], url }, page)).toEqual({ kind: 'validated', url })
    expect(feedPreview({ ...response, candidates: undefined, url, error: 'token=secret' }, page).kind).toBe('failure')
    expect(feedPreview({ ...response, finding: { code: 'feedLimit', level: 'error', layer: 'protocol' } }, page).kind).toBe('failure')
    for (const unsafe of ['file:///not-a-feed', 'https://user:secret@host/feed', 'ftp://host', '']) {
      expect(feedPreview({ ...response, candidates: [], url: unsafe }, page).kind).toBe('failure')
      expect(feedPreview({ ...response, candidates: [{ title: '', url: unsafe, sameOrigin: true }] }, page).kind).toBe('failure')
    }
  })

  test('candidate previews bind the original page, retain egress and never revive old credentials on reselection', () => {
    const page = 'https://例子.test/news'
    const form = { ...addressForm(null), url: page, cookies: 'session', providerConfig: 'private', proxyUrl: 'http://proxy.test' }
    expect(resolve(form).request.discover).toBe(true)
    const same = 'https://例子.test:443/feed?token=a%2Bb'
    const local = { ...form, ...addressChange(form, same) }
    expect(local.cookies).toBe('session')
    expect(addressChange(form, same, '', false).cookies).toBe('')
    for (const url of ['https://other.test/rss', 'https://例子.test:444/feed', 'http://例子.test/feed']) {
      const selected = { ...local, ...addressChange(local, url) }
      const { address } = resolve(selected)
      expect(selected.providerConfig).toBe('')
      const candidate = { title: '', url, sameOrigin: false }
      const feeds = { page, candidates: [candidate], selected: candidate }
      expect(candidateBlocksCookies(feeds, url)).toBe(true)
      expect(candidateBlocksCookies({ ...feeds, selected: { ...candidate, sameOrigin: true } }, url)).toBe(true)
      expect(validationRequest({ ...selected, cookies: 'unverified' }, address, null, '', feeds)).toMatchObject({
        discover: true, discoveryPage: page, url, cookies: '', providerConfig: '', proxyUrl: form.proxyUrl,
      })
      const back = { ...selected, ...addressChange(selected, same) }
      expect(resolve(back).request).toMatchObject({ url: same, cookies: '', providerConfig: '', proxyUrl: form.proxyUrl })
    }
  })

  test('explicit plugins keep an ordinary web address only and never opt into discovery', () => {
    const form = { ...addressForm(null), url: 'https://site.test/news', cookies: 'old', providerConfig: 'private', credentialRef: 'old' }
    const plugin = { ...form, ...providerChange(form, 'plugin') }
    expect(plugin).toMatchObject({ url: form.url, providerId: 'plugin', cookies: '', providerConfig: '', credentialRef: '' })
    expect(resolve(plugin).request.discover).toBeUndefined()
    for (const url of ['ftp://site.test/folder', 'folder://id', 'https://user:secret@site.test/']) {
      expect(providerChange({ ...form, url }, 'plugin').url).toBe('')
    }
  })

  test('same-origin candidate cookies are preserved only when the host and local origin checks agree', () => {
    const page = 'https://site.test/news'
    const url = 'https://site.test:443/rss'
    const candidate = { title: '', url, sameOrigin: true }
    const feeds = { page, candidates: [candidate], selected: candidate }
    const form = { ...addressForm(null), url, cookies: 'session' }
    const { address } = resolve(form)
    expect(candidateBlocksCookies(feeds, url)).toBe(false)
    expect(validationRequest(form, address, null, '', feeds).cookies).toBe('session')
    const denied = { ...feeds, selected: { ...candidate, sameOrigin: false } }
    expect(candidateBlocksCookies(denied, url)).toBe(true)
    expect(validationRequest(form, address, null, '', denied).cookies).toBe('')
  })

  test('plugin channel changes invalidate history consent, unlike directory options or authentication', () => {
    const source = { providerId: 'plugin', url: 'channel:news', providerConfig: '{"id":1}' }
    expect(sameSource(source, resolve({ ...source, cookies: 'new', providerConfig: ' {"id":1} ' }).address)).toBe(true)
    expect(sameSource(source, resolve({ ...source, providerConfig: '{"id":2}' }).address)).toBe(false)
    expect(sameSource(source, resolve({ ...source, providerConfig: '' }).address)).toBe(false)
    const ftp = { providerId: 'fluxdown.ftp', url: 'ftp://host/files', providerConfig: '{"recursive":true}' }
    expect(sameSource(ftp, resolve({ url: ftp.url, recursive: false }).address)).toBe(true)
  })

  test('changing a feed URL or provider resets the first-check choice, not cookies', () => {
    const source = { providerId: '', url: 'https://host/feed', providerConfig: '' }
    expect(sameSource(source, resolve({ url: source.url, cookies: 'updated' }).address)).toBe(true)
    expect(sameSource(source, resolve({ url: `${source.url}?other` }).address)).toBe(false)
    expect(sameSource(source, resolve({ url: source.url, providerId: 'plugin' }).address)).toBe(false)
    expect(sameSource(null, resolve({ url: source.url }).address)).toBe(false)
  })
})
